pub mod blk;
pub mod console;
pub mod fs;
pub mod fuse_abi;
pub mod mmio_bus;
pub mod net;
pub mod queue;
pub mod vsock;

/// Fixed 4 KiB VirtIO-MMIO register window size per slot.
pub const VIRTIO_MMIO_SIZE: u64 = 0x1000;
/// Lower bound of the pluggable VirtIO-MMIO device bus (`VR00..VR05`).
pub const VIRTIO_MMIO_BUS_START: u64 = 0xD000_0000;
/// Exclusive upper bound of the pluggable VirtIO-MMIO device bus (`6 * 4 KiB`).
pub const VIRTIO_MMIO_BUS_END: u64 = 0xD000_6000;

/// Fixed VirtIO-MMIO Slot Map (MP-Table ISA IRQs, avoiding RTC IRQ 8).
pub const VIRTIO_CONSOLE_BASE: u64 = 0xD000_0000;
pub const VIRTIO_CONSOLE_IRQ: u32 = 5;
pub const VIRTIO_DEVICE_ID_CONSOLE: u32 = 3;

pub const VIRTIO_BLK_BASE: u64 = 0xD000_1000;
pub const VIRTIO_BLK_IRQ: u32 = 6;
pub const VIRTIO_DEVICE_ID_BLK: u32 = 2;

pub const VIRTIO_FS_BASE: u64 = 0xD000_2000;
pub const VIRTIO_FS_IRQ: u32 = 7;
pub const VIRTIO_DEVICE_ID_FS: u32 = 26;

pub const VIRTIO_VSOCK_BASE: u64 = 0xD000_3000;
pub const VIRTIO_VSOCK_IRQ: u32 = 9;
pub const VIRTIO_DEVICE_ID_VSOCK: u32 = 19;

pub const VIRTIO_NET_BASE: u64 = 0xD000_4000;
pub const VIRTIO_NET_IRQ: u32 = 10;
pub const VIRTIO_DEVICE_ID_NET: u32 = 1;

pub const VIRTIO_BLK_VOL_BASE: u64 = 0xD000_5000;
pub const VIRTIO_BLK_VOL_IRQ: u32 = 11;
