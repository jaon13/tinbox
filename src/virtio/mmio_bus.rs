//! Pluggable VirtIO-MMIO device bus covering `0xD000_0000..0xD000_5000`.
//!
//! Designed so Phase 1 (`virtio-console`, `virtio-blk`), Phase 2 (`virtio-fs`),
//! and Phase 3 (`virtio-vsock`, `virtio-net`) register uniformly via [`MmioDevice`].

use crate::virtio::queue::IrqAction;
use crate::virtio::{VIRTIO_MMIO_BUS_END, VIRTIO_MMIO_BUS_START};
use crate::whpx::win_ffi::PageBuffer;

/// Trait implemented by all VirtIO-MMIO devices registered on [`MmioBus`].
pub trait MmioDevice: Send {
    /// Human-readable device name for diagnostics.
    fn name(&self) -> &'static str;

    /// Handles an MMIO read at `offset` relative to the device's base GPA.
    fn mmio_read(
        &mut self,
        offset: u32,
        size: usize,
        data: &mut [u8; 8],
        ram: &mut PageBuffer,
    ) -> IrqAction;

    /// Handles an MMIO write at `offset` relative to the device's base GPA.
    fn mmio_write(
        &mut self,
        offset: u32,
        size: usize,
        data: &[u8; 8],
        ram: &mut PageBuffer,
    ) -> IrqAction;

    /// Optional poll hook for devices with asynchronous RX completions (vsock/net).
    fn poll(&mut self, _ram: &mut PageBuffer) -> IrqAction {
        IrqAction::None
    }
}

/// Registered device slot on [`MmioBus`].
pub struct MmioSlot {
    pub base: u64,
    pub size: u64,
    pub gsi: u32,
    pub device: Box<dyn MmioDevice>,
}

/// Pluggable MMIO bus routing guest memory accesses in `0xD000_0000..0xD000_5000`.
#[derive(Default)]
pub struct MmioBus {
    slots: Vec<MmioSlot>,
}

impl MmioBus {
    /// Creates an empty pluggable MMIO bus.
    #[must_use]
    pub fn new() -> Self {
        Self { slots: Vec::new() }
    }

    /// Registers a VirtIO-MMIO device at `[base .. base + size)` wired to IOAPIC `gsi`.
    pub fn register(
        &mut self,
        base: u64,
        size: u64,
        gsi: u32,
        device: Box<dyn MmioDevice>,
    ) -> Result<(), String> {
        if size == 0 {
            return Err("MMIO slot size must be > 0".to_owned());
        }
        let end = base
            .checked_add(size)
            .ok_or_else(|| "MMIO slot end overflow".to_owned())?;
        if base < VIRTIO_MMIO_BUS_START || end > VIRTIO_MMIO_BUS_END {
            return Err(format!(
                "MMIO slot [0x{base:X}..0x{end:X}] outside bus window [0x{VIRTIO_MMIO_BUS_START:X}..0x{VIRTIO_MMIO_BUS_END:X}]"
            ));
        }
        for existing in &self.slots {
            let ex_end = existing.base + existing.size;
            if base < ex_end && existing.base < end {
                return Err(format!(
                    "MMIO slot [0x{base:X}..0x{end:X}] overlaps existing device '{}' [0x{:X}..0x{ex_end:X}]",
                    existing.device.name(),
                    existing.base
                ));
            }
        }
        self.slots.push(MmioSlot {
            base,
            size,
            gsi,
            device,
        });
        Ok(())
    }

    /// Dispatches an MMIO read/write to the matching device slot.
    /// Returns `Some((gsi, IrqAction))` if a registered device handled `gpa`.
    pub fn dispatch(
        &mut self,
        gpa: u64,
        is_write: bool,
        size: usize,
        data: &mut [u8; 8],
        ram: &mut PageBuffer,
    ) -> Option<(u32, IrqAction)> {
        for slot in &mut self.slots {
            if gpa >= slot.base && gpa < slot.base + slot.size {
                let offset = (gpa - slot.base) as u32;
                let irq = if is_write {
                    slot.device.mmio_write(offset, size, data, ram)
                } else {
                    slot.device.mmio_read(offset, size, data, ram)
                };
                return Some((slot.gsi, irq));
            }
        }
        None
    }

    /// Polls all registered devices, invoking `on_irq(gsi, action)` for any transitions.
    pub fn poll_all(&mut self, ram: &mut PageBuffer, on_irq: &mut dyn FnMut(u32, IrqAction)) {
        for slot in &mut self.slots {
            let irq = slot.device.poll(ram);
            if irq != IrqAction::None {
                on_irq(slot.gsi, irq);
            }
        }
    }

    /// Generates Linux `virtio_mmio.device=4K@0x...:irq` kernel command-line arguments
    /// in registration order for all attached devices.
    #[must_use]
    pub fn cmdline_devices(&self) -> Vec<String> {
        self.slots
            .iter()
            .map(|s| {
                let kib = s.size / 1024;
                format!("virtio_mmio.device={kib}K@0x{:x}:{}", s.base, s.gsi)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::{
        VIRTIO_BLK_BASE, VIRTIO_BLK_IRQ, VIRTIO_CONSOLE_BASE, VIRTIO_CONSOLE_IRQ, VIRTIO_FS_BASE,
        VIRTIO_FS_IRQ, VIRTIO_MMIO_SIZE,
    };

    struct DummyDev(&'static str);

    impl MmioDevice for DummyDev {
        fn name(&self) -> &'static str {
            self.0
        }

        fn mmio_read(
            &mut self,
            offset: u32,
            _size: usize,
            data: &mut [u8; 8],
            _ram: &mut PageBuffer,
        ) -> IrqAction {
            data[0..4].copy_from_slice(&offset.to_le_bytes());
            IrqAction::None
        }

        fn mmio_write(
            &mut self,
            _offset: u32,
            _size: usize,
            _data: &[u8; 8],
            _ram: &mut PageBuffer,
        ) -> IrqAction {
            IrqAction::Assert
        }
    }

    #[test]
    fn mmio_bus_registers_dispatches_and_rejects_overlap() {
        let mut bus = MmioBus::new();
        bus.register(
            VIRTIO_CONSOLE_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_CONSOLE_IRQ,
            Box::new(DummyDev("console")),
        )
        .unwrap();
        bus.register(
            VIRTIO_BLK_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_BLK_IRQ,
            Box::new(DummyDev("blk")),
        )
        .unwrap();
        bus.register(
            VIRTIO_FS_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_FS_IRQ,
            Box::new(DummyDev("fs")),
        )
        .unwrap();

        // Overlapping slot rejected
        assert!(bus
            .register(
                VIRTIO_BLK_BASE,
                VIRTIO_MMIO_SIZE,
                VIRTIO_BLK_IRQ,
                Box::new(DummyDev("dup"))
            )
            .is_err());

        // Out-of-bounds slot rejected
        assert!(bus
            .register(0xD000_6000, VIRTIO_MMIO_SIZE, 12, Box::new(DummyDev("oob")))
            .is_err());

        let mut ram = PageBuffer::allocate(4096).unwrap();
        let mut buf = [0u8; 8];
        let res = bus.dispatch(VIRTIO_FS_BASE + 0x10, false, 4, &mut buf, &mut ram);
        assert_eq!(res, Some((VIRTIO_FS_IRQ, IrqAction::None)));
        assert_eq!(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]), 0x10);

        let args = bus.cmdline_devices();
        assert_eq!(
            args,
            vec![
                "virtio_mmio.device=4K@0xd0000000:5",
                "virtio_mmio.device=4K@0xd0001000:6",
                "virtio_mmio.device=4K@0xd0002000:7",
            ]
        );
    }
}
