//! `tinbox`: Native Windows WHPX microVM container engine with OCI Registry v2 pull,
//! pure-Rust uncompressed 4 KiB-block Linux `EROFS` builder, external kernel management,
//! and selectable `whpx` / `openvmm` VMM backends.

pub mod build;
pub mod compose;
pub mod container;
pub mod ed25519;
pub mod exec;
pub mod kernel;
pub mod mesh;
pub mod oci;
pub mod tty;
pub mod tui;
pub mod virtio;
pub mod vmm;
pub mod volume;
pub mod whpx;
