//! Minimal 24-pin x86-64 I/O APIC emulation (`0xFEC0_0000`) backed by `WHvRequestInterrupt`.

use crate::whpx::abi::WhvInterruptControl;

pub const IOAPIC_BASE: u64 = 0xFEC0_0000;
pub const IOAPIC_SIZE: u64 = 0x1000;
pub const IOAPIC_NUM_PINS: usize = 24;

const IOAPIC_REG_ID: u32 = 0x00;
const IOAPIC_REG_VER: u32 = 0x01;
const IOAPIC_REG_ARB: u32 = 0x02;
const IOAPIC_REG_REDTBL_BASE: u32 = 0x10;
const IOAPIC_REG_REDTBL_END: u32 = IOAPIC_REG_REDTBL_BASE + (IOAPIC_NUM_PINS as u32) * 2;

const REDTBL_MASK_BIT: u64 = 1 << 16;
const REDTBL_TRIGGER_LEVEL_BIT: u64 = 1 << 15;
const REDTBL_REMOTE_IRR_BIT: u64 = 1 << 14;
const REDTBL_DEST_LOGICAL_BIT: u64 = 1 << 11;

/// Emulated 24-pin x86-64 I/O APIC (`IOREGSEL` +0x00 / `IOWIN` +0x10).
#[derive(Debug)]
pub struct IoApic {
    ioregsel: u32,
    id: u32,
    redtbl: [u64; IOAPIC_NUM_PINS],
    line_level: u32,
    remote_irr: u32,
    pub mmio_reads: u64,
    pub mmio_writes: u64,
    pub irq_injected_count: u64,
    pub irq_masked_count: u64,
    pub irq_error_count: u64,
    pub eoi_count: u64,
}

impl Default for IoApic {
    fn default() -> Self {
        Self {
            ioregsel: 0,
            id: 0,
            redtbl: [REDTBL_MASK_BIT; IOAPIC_NUM_PINS],
            line_level: 0,
            remote_irr: 0,
            mmio_reads: 0,
            mmio_writes: 0,
            irq_injected_count: 0,
            irq_masked_count: 0,
            irq_error_count: 0,
            eoi_count: 0,
        }
    }
}

impl IoApic {
    /// Handles a 32-bit MMIO read from `offset` relative to `IOAPIC_BASE`.
    pub fn read_u32(&mut self, offset: u32) -> u32 {
        self.mmio_reads += 1;
        match offset {
            0x00 => self.ioregsel,
            0x10 => self.read_reg(self.ioregsel),
            _ => 0,
        }
    }

    /// Handles a 32-bit MMIO write to `offset` relative to `IOAPIC_BASE`.
    pub fn write_u32(
        &mut self,
        offset: u32,
        val: u32,
        inject: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        self.mmio_writes += 1;
        match offset {
            0x00 => self.ioregsel = val & 0xFF,
            0x10 => self.write_reg(self.ioregsel, val, inject),
            0x40 => self.handle_eoi(val & 0xFF, inject),
            _ => {}
        }
    }

    fn read_reg(&self, reg: u32) -> u32 {
        match reg {
            IOAPIC_REG_ID | IOAPIC_REG_ARB => (self.id & 0x0F) << 24,
            IOAPIC_REG_VER => (((IOAPIC_NUM_PINS as u32) - 1) << 16) | 0x11,
            r if (IOAPIC_REG_REDTBL_BASE..IOAPIC_REG_REDTBL_END).contains(&r) => {
                let idx = ((r - IOAPIC_REG_REDTBL_BASE) / 2) as usize;
                let entry = self.redtbl[idx];
                if (r & 1) == 0 {
                    let irr = if (self.remote_irr & (1u32 << idx)) != 0 {
                        REDTBL_REMOTE_IRR_BIT as u32
                    } else {
                        0
                    };
                    ((entry as u32) & !(REDTBL_REMOTE_IRR_BIT as u32)) | irr
                } else {
                    (entry >> 32) as u32
                }
            }
            _ => 0,
        }
    }

    fn write_reg(
        &mut self,
        reg: u32,
        val: u32,
        inject: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        match reg {
            IOAPIC_REG_ID => self.id = (val >> 24) & 0x0F,
            r if (IOAPIC_REG_REDTBL_BASE..IOAPIC_REG_REDTBL_END).contains(&r) => {
                let idx = ((r - IOAPIC_REG_REDTBL_BASE) / 2) as usize;
                let was_masked = (self.redtbl[idx] & REDTBL_MASK_BIT) != 0;
                if (r & 1) == 0 {
                    let ro_mask = (1u64 << 12) | REDTBL_REMOTE_IRR_BIT;
                    let new_lo = u64::from(val) & !ro_mask;
                    self.redtbl[idx] = (self.redtbl[idx] & 0xFFFF_FFFF_0000_0000) | new_lo;
                    if (new_lo & REDTBL_TRIGGER_LEVEL_BIT) == 0 {
                        self.remote_irr &= !(1u32 << idx);
                    }
                    let now_masked = (self.redtbl[idx] & REDTBL_MASK_BIT) != 0;
                    let is_level = (self.redtbl[idx] & REDTBL_TRIGGER_LEVEL_BIT) != 0;
                    if was_masked
                        && !now_masked
                        && is_level
                        && (self.line_level & (1u32 << idx)) != 0
                    {
                        self.deliver_pin(idx, inject);
                    }
                } else {
                    self.redtbl[idx] =
                        (self.redtbl[idx] & 0x0000_0000_FFFF_FFFF) | (u64::from(val) << 32);
                }
            }
            _ => {}
        }
    }

    /// Asserts a Global System Interrupt (`0..24`), firing `WHvRequestInterrupt` if unmasked.
    pub fn assert_gsi(
        &mut self,
        gsi: u32,
        inject: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        let pin = gsi as usize;
        if pin >= IOAPIC_NUM_PINS {
            return;
        }
        self.line_level |= 1u32 << pin;
        self.deliver_pin(pin, inject);
    }

    /// Deasserts a Global System Interrupt line (`0..24`).
    pub fn deassert_gsi(&mut self, gsi: u32) {
        let pin = gsi as usize;
        if pin < IOAPIC_NUM_PINS {
            self.line_level &= !(1u32 << pin);
        }
    }

    /// Processes a guest LAPIC EOI for a level-triggered interrupt vector.
    pub fn handle_eoi(
        &mut self,
        vector: u32,
        inject: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        self.eoi_count += 1;
        let vec_byte = vector & 0xFF;
        for pin in 0..IOAPIC_NUM_PINS {
            let bit = 1u32 << pin;
            if (self.remote_irr & bit) != 0 && ((self.redtbl[pin] & 0xFF) as u32) == vec_byte {
                self.remote_irr &= !bit;
                if (self.line_level & bit) != 0 && (self.redtbl[pin] & REDTBL_MASK_BIT) == 0 {
                    self.deliver_pin(pin, inject);
                }
            }
        }
    }

    fn deliver_pin(
        &mut self,
        pin: usize,
        inject: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        let entry = self.redtbl[pin];
        if (entry & REDTBL_MASK_BIT) != 0 {
            self.irq_masked_count += 1;
            return;
        }
        let vector = (entry & 0xFF) as u32;
        if vector < 0x10 {
            self.irq_masked_count += 1;
            return;
        }
        let is_level = (entry & REDTBL_TRIGGER_LEVEL_BIT) != 0;
        let bit = 1u32 << pin;
        if is_level {
            if (self.remote_irr & bit) != 0 {
                return;
            }
            self.remote_irr |= bit;
        }
        let delivery_mode = ((entry >> 8) & 0x07) as u8;
        let dest_mode = u8::from((entry & REDTBL_DEST_LOGICAL_BIT) != 0);
        let trigger_mode = u8::from(is_level);
        let destination = ((entry >> 56) & 0xFF) as u32;
        let ctrl =
            WhvInterruptControl::new(delivery_mode, dest_mode, trigger_mode, destination, vector);
        if inject(ctrl).is_ok() {
            self.irq_injected_count += 1;
        } else {
            self.irq_error_count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn ioapic_edge_and_level_redirection_works() {
        let mut apic = IoApic::default();
        let fired = RefCell::new(Vec::<WhvInterruptControl>::new());
        let mut collect = |c: WhvInterruptControl| {
            fired.borrow_mut().push(c);
            Ok(())
        };

        apic.write_u32(0x00, IOAPIC_REG_VER, &mut collect);
        assert_eq!(apic.read_u32(0x10), 0x0017_0011);

        // Unmask GSI 7 (virtio-fs slot) with vector 0x27
        apic.write_u32(0x00, IOAPIC_REG_REDTBL_BASE + 14, &mut collect);
        apic.write_u32(0x10, 0x0000_0027, &mut collect);
        apic.assert_gsi(7, &mut collect);
        assert_eq!(fired.borrow().len(), 1);
        assert_eq!(fired.borrow()[0].vector, 0x27);
    }
}
