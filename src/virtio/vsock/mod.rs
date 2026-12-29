//! VirtIO-vsock (`DeviceID = 19`) over VirtIO-MMIO v2 (`VR03`, `0xD000_3000`, IRQ 9).
//!
//! Bridges host loopback `TcpListener` ports (`-p <host_port>:<guest_port>`) into guest
//! `AF_VSOCK` stream listeners (`whpx.fwd=<guest_port>`) using the exact 44-byte
//! `virtio_vsock_hdr` wire protocol with full credit-based flow control.

mod async_rx;
mod conn;
mod device;
mod protocol;
mod rx;
mod tx;

use serde::Serialize;

pub use device::VirtioVsock;
pub use protocol::VirtioVsockHdr;

/// Host context identifier (`VMADDR_CID_HOST`).
pub const VMADDR_CID_HOST: u64 = 2;
/// Default guest context identifier exposed in `virtio_vsock_config.guest_cid`.
pub const DEFAULT_GUEST_CID: u64 = 3;
/// Exact wire size of `struct virtio_vsock_hdr` in bytes.
pub const VSOCK_HDR_SIZE: usize = 44;

/// Stream socket type (`VIRTIO_VSOCK_TYPE_STREAM`).
pub const VIRTIO_VSOCK_TYPE_STREAM: u16 = 1;

/// VirtIO-vsock packet opcodes (`enum virtio_vsock_op`).
pub const VIRTIO_VSOCK_OP_INVALID: u16 = 0;
pub const VIRTIO_VSOCK_OP_REQUEST: u16 = 1;
pub const VIRTIO_VSOCK_OP_RESPONSE: u16 = 2;
pub const VIRTIO_VSOCK_OP_RST: u16 = 3;
pub const VIRTIO_VSOCK_OP_SHUTDOWN: u16 = 4;
pub const VIRTIO_VSOCK_OP_RW: u16 = 5;
pub const VIRTIO_VSOCK_OP_CREDIT_UPDATE: u16 = 6;
pub const VIRTIO_VSOCK_OP_CREDIT_REQUEST: u16 = 7;

/// Half-close shutdown flags (`enum virtio_vsock_shutdown`).
pub const VIRTIO_VSOCK_SHUTDOWN_RCV: u32 = 1 << 0;
pub const VIRTIO_VSOCK_SHUTDOWN_SEND: u32 = 1 << 1;

pub(super) const HOST_BUF_ALLOC: u32 = 262_144;
pub(super) const HOST_BUF_ALLOC_FAST: u32 = 1_048_576;
pub(super) const VSOCK_QUEUE_MAX_STD: u16 = 256;
pub(super) const VSOCK_QUEUE_MAX_FAST: u16 = 1024;
pub(super) const VSOCK_SOCK_BUF_BYTES: usize = 1_048_576;
pub(super) const EPHEMERAL_PORT_MIN: u32 = 40_000;
pub(super) const EPHEMERAL_PORT_MAX: u32 = 65_000;
pub(super) const MAX_ACTIVE_CONNS: usize = 128;

/// Host-to-guest TCP-over-vsock port forwarding rule (`-p <host_port>:<guest_port>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PortForwardRule {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Shared telemetry counters for [`VirtioVsock`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct VsockStats {
    pub guest_cid: u64,
    pub port_forwards: Vec<String>,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub max_status_seen: u32,
    pub connections_accepted: u64,
    pub connections_established: u64,
    pub connections_closed: u64,
    pub rst_sent: u64,
    pub rst_received: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub bytes_host_to_guest: u64,
    pub bytes_guest_to_host: u64,
    pub errors: u64,
}

#[cfg(test)]
mod tests;
