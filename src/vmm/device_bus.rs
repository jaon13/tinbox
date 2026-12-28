//! Platform I/O port and MMIO device bus combining legacy PC ports, IOAPIC, and pluggable [`MmioBus`].

use crate::virtio::mmio_bus::MmioBus;
use crate::virtio::queue::IrqAction;
use crate::vmm::ioapic::{IoApic, IOAPIC_BASE, IOAPIC_SIZE};
use crate::whpx::abi::WhvInterruptControl;
use crate::whpx::win_ffi::PageBuffer;

/// Minimal 16550A COM1 UART (`0x3F8..0x3FF`) kept as a diagnostic fallback.
#[derive(Debug, Default)]
pub struct Com1Uart {
    dll: u8,
    dlm: u8,
    ier: u8,
    fcr: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    thre_ip: bool,
    pub tx_bytes: Vec<u8>,
}

impl Com1Uart {
    fn dlab(&self) -> bool {
        (self.lcr & 0x80) != 0
    }

    pub fn read(&mut self, offset: u16) -> u8 {
        match offset {
            0 => {
                if self.dlab() {
                    self.dll
                } else {
                    0
                }
            }
            1 => {
                if self.dlab() {
                    self.dlm
                } else {
                    self.ier
                }
            }
            2 => {
                let fifo = if (self.fcr & 0x01) != 0 { 0xC0 } else { 0x00 };
                let id = if self.thre_ip && (self.ier & 0x02) != 0 {
                    self.thre_ip = false;
                    0x02
                } else {
                    0x01
                };
                fifo | id
            }
            3 => self.lcr,
            4 => self.mcr,
            5 => 0x60,
            6 => 0xB0,
            7 => self.scr,
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, offset: u16, val: u8) {
        match offset {
            0 => {
                if self.dlab() {
                    self.dll = val;
                } else {
                    self.tx_bytes.push(val);
                    self.thre_ip = true;
                }
            }
            1 => {
                if self.dlab() {
                    self.dlm = val;
                } else {
                    self.ier = val & 0x0F;
                    if (self.ier & 0x02) != 0 {
                        self.thre_ip = true;
                    }
                }
            }
            2 => self.fcr = val,
            3 => self.lcr = val,
            4 => self.mcr = val & 0x1F,
            7 => self.scr = val,
            _ => {}
        }
    }

    pub fn irq_pending(&self) -> bool {
        self.thre_ip && (self.ier & 0x02) != 0
    }
}

/// Platform device bus owned by the WHPX `EmulatorContext`.
pub struct DeviceBus {
    pub com1: Com1Uart,
    pub ioapic: IoApic,
    pub mmio_bus: MmioBus,
    port61_gate: u8,
    port61_refresh: bool,
    cmos_index: u8,
    pci_addr: u32,
    pub io_reads: u64,
    pub io_writes: u64,
    pub other_mmio_reads: u64,
    pub other_mmio_writes: u64,
    pub reset_reason: Option<&'static str>,
}

impl DeviceBus {
    /// Creates a `DeviceBus` wrapping a configured pluggable [`MmioBus`].
    #[must_use]
    pub fn new(mmio_bus: MmioBus) -> Self {
        Self {
            com1: Com1Uart::default(),
            ioapic: IoApic::default(),
            mmio_bus,
            port61_gate: 0,
            port61_refresh: false,
            cmos_index: 0,
            pci_addr: 0,
            io_reads: 0,
            io_writes: 0,
            other_mmio_reads: 0,
            other_mmio_writes: 0,
            reset_reason: None,
        }
    }

    /// Handles a guest x86 I/O port read.
    pub fn io_read(&mut self, port: u16, access_size: u16) -> u32 {
        self.io_reads += 1;
        let raw = match port {
            0x3F8..=0x3FF => {
                let val = u32::from(self.com1.read(port - 0x3F8));
                if !self.com1.irq_pending() {
                    self.ioapic.deassert_gsi(4);
                }
                val
            }
            0x2F8..=0x2FF | 0x3E8..=0x3EF | 0x2E8..=0x2EF => 0xFF,
            0xCF8 => self.pci_addr,
            0xCF9..=0xCFF => 0xFFFF_FFFF,
            0x60 | 0x64 | 0x80 => 0x00,
            0x61 => {
                self.port61_refresh = !self.port61_refresh;
                let toggle = if self.port61_refresh { 0x10 } else { 0x00 };
                u32::from((self.port61_gate & 0x0F) | toggle | 0x20)
            }
            0x70 => u32::from(self.cmos_index),
            0x71 => match self.cmos_index & 0x7F {
                0x0A => 0x26,
                0x0B => 0x02,
                0x0D => 0x80,
                _ => 0x00,
            },
            0x20..=0x21 | 0xA0..=0xA1 | 0x40..=0x43 => 0x00,
            _ => 0xFFFF_FFFF,
        };
        match access_size {
            1 => raw & 0xFF,
            2 => raw & 0xFFFF,
            _ => raw,
        }
    }

    /// Handles a guest x86 I/O port write.
    pub fn io_write(
        &mut self,
        port: u16,
        data: u32,
        inject_irq: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        self.io_writes += 1;
        let byte = (data & 0xFF) as u8;
        match port {
            0x3F8..=0x3FF => {
                self.com1.write(port - 0x3F8, byte);
                if self.com1.irq_pending() {
                    self.ioapic.assert_gsi(4, inject_irq);
                } else {
                    self.ioapic.deassert_gsi(4);
                }
            }
            0xCF8 => self.pci_addr = data,
            0xCF9 => {
                if (byte & 0x04) != 0 || byte == 0x02 || byte == 0x06 || byte == 0x0E {
                    self.reset_reason = Some("io_port_0xcf9_reset");
                }
            }
            0x61 => self.port61_gate = byte & 0x0F,
            0x64 => {
                if byte == 0xFE {
                    self.reset_reason = Some("io_port_0x64_0xfe_reset");
                }
            }
            0x70 => self.cmos_index = byte,
            _ => {}
        }
    }

    /// Handles a guest MMIO read/write, routing IOAPIC and pluggable VirtIO-MMIO slots.
    pub fn mmio_access(
        &mut self,
        gpa: u64,
        is_write: bool,
        access_size: u8,
        data: &mut [u8; 8],
        ram: &mut PageBuffer,
        inject_irq: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        let size = usize::from(access_size).min(8);
        if (IOAPIC_BASE..IOAPIC_BASE + IOAPIC_SIZE).contains(&gpa) {
            let offset = (gpa - IOAPIC_BASE) as u32;
            if is_write {
                let mut bytes = [0u8; 4];
                let n = size.min(4);
                bytes[..n].copy_from_slice(&data[..n]);
                self.ioapic
                    .write_u32(offset, u32::from_le_bytes(bytes), inject_irq);
            } else {
                let bytes = self.ioapic.read_u32(offset).to_le_bytes();
                *data = [0u8; 8];
                let n = size.min(4);
                data[..n].copy_from_slice(&bytes[..n]);
            }
            return;
        }

        if let Some((gsi, irq)) = self.mmio_bus.dispatch(gpa, is_write, size, data, ram) {
            match irq {
                IrqAction::Assert => self.ioapic.assert_gsi(gsi, inject_irq),
                IrqAction::Deassert => self.ioapic.deassert_gsi(gsi),
                IrqAction::None => {}
            }
            return;
        }

        if is_write {
            self.other_mmio_writes += 1;
        } else {
            self.other_mmio_reads += 1;
            *data = [0u8; 8];
        }
    }

    /// Polls all registered MMIO devices for asynchronous RX notifications.
    pub fn poll_mmio_devices(
        &mut self,
        ram: &mut PageBuffer,
        inject_irq: &mut dyn FnMut(WhvInterruptControl) -> Result<(), String>,
    ) {
        let ioapic = &mut self.ioapic;
        self.mmio_bus.poll_all(ram, &mut |gsi, irq| match irq {
            IrqAction::Assert => ioapic.assert_gsi(gsi, inject_irq),
            IrqAction::Deassert => ioapic.deassert_gsi(gsi),
            IrqAction::None => {}
        });
    }
}
