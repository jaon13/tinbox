//! VirtIO-vsock 44-byte wire header encoding and decoding.

use super::{HOST_BUF_ALLOC, VIRTIO_VSOCK_TYPE_STREAM, VMADDR_CID_HOST, VSOCK_HDR_SIZE};

/// Exact 44-byte `struct virtio_vsock_hdr` per VirtIO 1.1/1.2 §5.10.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioVsockHdr {
    pub src_cid: u64,
    pub dst_cid: u64,
    pub src_port: u32,
    pub dst_port: u32,
    pub len: u32,
    pub sock_type: u16,
    pub op: u16,
    pub flags: u32,
    pub buf_alloc: u32,
    pub fwd_cnt: u32,
}

impl VirtioVsockHdr {
    /// Decodes a 44-byte little-endian `virtio_vsock_hdr`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < VSOCK_HDR_SIZE {
            return None;
        }
        Some(Self {
            src_cid: read_u64(buf, 0)?,
            dst_cid: read_u64(buf, 8)?,
            src_port: read_u32(buf, 16)?,
            dst_port: read_u32(buf, 20)?,
            len: read_u32(buf, 24)?,
            sock_type: read_u16(buf, 28)?,
            op: read_u16(buf, 30)?,
            flags: read_u32(buf, 32)?,
            buf_alloc: read_u32(buf, 36)?,
            fwd_cnt: read_u32(buf, 40)?,
        })
    }

    /// Encodes this header into its exact 44-byte little-endian wire layout.
    #[must_use]
    pub fn to_bytes(self) -> [u8; VSOCK_HDR_SIZE] {
        let mut out = [0u8; VSOCK_HDR_SIZE];
        out[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        out[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        out[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        out[24..28].copy_from_slice(&self.len.to_le_bytes());
        out[28..30].copy_from_slice(&self.sock_type.to_le_bytes());
        out[30..32].copy_from_slice(&self.op.to_le_bytes());
        out[32..36].copy_from_slice(&self.flags.to_le_bytes());
        out[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        out[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        out
    }

    /// Builds a host-originated header targeting `guest_cid` with an explicit `buf_alloc`.
    #[must_use]
    pub fn host_to_guest_with_alloc(
        guest_cid: u64,
        host_port: u32,
        guest_port: u32,
        op: u16,
        len: u32,
        flags: u32,
        fwd_cnt: u32,
        buf_alloc: u32,
    ) -> Self {
        Self {
            src_cid: VMADDR_CID_HOST,
            dst_cid: guest_cid,
            src_port: host_port,
            dst_port: guest_port,
            len,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op,
            flags,
            buf_alloc,
            fwd_cnt,
        }
    }

    /// Builds a host-originated header targeting `guest_cid`.
    #[must_use]
    pub fn host_to_guest(
        guest_cid: u64,
        host_port: u32,
        guest_port: u32,
        op: u16,
        len: u32,
        flags: u32,
        fwd_cnt: u32,
    ) -> Self {
        Self::host_to_guest_with_alloc(
            guest_cid,
            host_port,
            guest_port,
            op,
            len,
            flags,
            fwd_cnt,
            HOST_BUF_ALLOC,
        )
    }
}

fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
