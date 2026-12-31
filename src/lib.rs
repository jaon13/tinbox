//! `tinbox`: Native Windows WHPX microVM container engine with OCI Registry v2 pull,
//! pure-Rust uncompressed 4 KiB-block Linux `EROFS` builder, external kernel management,
//! and selectable `whpx` / `openvmm` VMM backends.

pub mod build;
pub mod compose;
pub mod container;
pub mod daemon;
pub mod docker_api;
pub mod docker_api_handlers;
pub mod ed25519;
pub mod exec;
pub mod gpu;
pub mod kernel;
pub mod mcp;
pub mod mesh;
pub mod oci;
pub mod proxy;
pub mod remote_docker;
pub mod restart;
pub mod sandbox;
pub mod settings;
pub mod shared_vm;
pub mod tty;
pub mod tui;
pub mod virtio;
pub mod vmm;
pub mod volume;
pub mod vsock_fwd;
pub mod whpx;
pub mod win_pipe;
