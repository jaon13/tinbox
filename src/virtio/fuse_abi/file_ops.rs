//! FUSE file handle and directory I/O request/response structs.

use super::headers::{rd_u32, rd_u64};

/// `struct fuse_open_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseOpenIn {
    pub flags: u32,
    pub open_flags: u32,
}

impl FuseOpenIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_open_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            flags: rd_u32(buf, 0)?,
            open_flags: rd_u32(buf, 4)?,
        })
    }
}

/// `struct fuse_create_in` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseCreateIn {
    pub flags: u32,
    pub mode: u32,
    pub umask: u32,
    pub open_flags: u32,
}

impl FuseCreateIn {
    pub const SIZE: usize = 16;

    /// Parses `fuse_create_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            flags: rd_u32(buf, 0)?,
            mode: rd_u32(buf, 4)?,
            umask: rd_u32(buf, 8)?,
            open_flags: rd_u32(buf, 12)?,
        })
    }
}

/// `struct fuse_open_out` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseOpenOut {
    pub fh: u64,
    pub open_flags: u32,
    pub backing_id: i32,
}

impl FuseOpenOut {
    pub const SIZE: usize = 16;

    /// Serializes this `fuse_open_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.fh.to_le_bytes());
        out.extend_from_slice(&self.open_flags.to_le_bytes());
        out.extend_from_slice(&self.backing_id.to_le_bytes());
    }
}

/// `struct fuse_read_in` (40 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseReadIn {
    pub fh: u64,
    pub offset: u64,
    pub size: u32,
    pub read_flags: u32,
    pub lock_owner: u64,
    pub flags: u32,
    pub padding: u32,
}

impl FuseReadIn {
    pub const SIZE: usize = 40;

    /// Parses `fuse_read_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            fh: rd_u64(buf, 0)?,
            offset: rd_u64(buf, 8)?,
            size: rd_u32(buf, 16)?,
            read_flags: rd_u32(buf, 20)?,
            lock_owner: rd_u64(buf, 24)?,
            flags: rd_u32(buf, 32)?,
            padding: rd_u32(buf, 36)?,
        })
    }
}

/// `struct fuse_write_in` (40 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseWriteIn {
    pub fh: u64,
    pub offset: u64,
    pub size: u32,
    pub write_flags: u32,
    pub lock_owner: u64,
    pub flags: u32,
    pub padding: u32,
}

impl FuseWriteIn {
    pub const SIZE: usize = 40;

    /// Parses `fuse_write_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            fh: rd_u64(buf, 0)?,
            offset: rd_u64(buf, 8)?,
            size: rd_u32(buf, 16)?,
            write_flags: rd_u32(buf, 20)?,
            lock_owner: rd_u64(buf, 24)?,
            flags: rd_u32(buf, 32)?,
            padding: rd_u32(buf, 36)?,
        })
    }
}

/// `struct fuse_write_out` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseWriteOut {
    pub size: u32,
    pub padding: u32,
}

impl FuseWriteOut {
    pub const SIZE: usize = 8;

    /// Serializes this `fuse_write_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.padding.to_le_bytes());
    }
}

/// `struct fuse_release_in` (24 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseReleaseIn {
    pub fh: u64,
    pub flags: u32,
    pub release_flags: u32,
    pub lock_owner: u64,
}

impl FuseReleaseIn {
    pub const SIZE: usize = 24;

    /// Parses `fuse_release_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            fh: rd_u64(buf, 0)?,
            flags: rd_u32(buf, 8)?,
            release_flags: rd_u32(buf, 12)?,
            lock_owner: rd_u64(buf, 16)?,
        })
    }
}

/// `struct fuse_flush_in` (24 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseFlushIn {
    pub fh: u64,
    pub unused: u32,
    pub padding: u32,
    pub lock_owner: u64,
}

impl FuseFlushIn {
    pub const SIZE: usize = 24;

    /// Parses `fuse_flush_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            fh: rd_u64(buf, 0)?,
            unused: rd_u32(buf, 8)?,
            padding: rd_u32(buf, 12)?,
            lock_owner: rd_u64(buf, 16)?,
        })
    }
}

/// `struct fuse_fsync_in` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseFsyncIn {
    pub fh: u64,
    pub fsync_flags: u32,
    pub padding: u32,
}

impl FuseFsyncIn {
    pub const SIZE: usize = 16;

    /// Parses `fuse_fsync_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            fh: rd_u64(buf, 0)?,
            fsync_flags: rd_u32(buf, 8)?,
            padding: rd_u32(buf, 12)?,
        })
    }
}

/// Fixed header of `struct fuse_dirent` (24 bytes, followed by `name` + 8-byte alignment pad).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseDirentHeader {
    pub ino: u64,
    pub off: u64,
    pub namelen: u32,
    pub typ: u32,
}

impl FuseDirentHeader {
    pub const SIZE: usize = 24;

    /// Computes the 8-byte aligned record length (`FUSE_DIRENT_SIZE`) for a name of `name_len` bytes.
    #[must_use]
    pub const fn aligned_record_len(name_len: usize) -> usize {
        (Self::SIZE + name_len + 7) & !7
    }

    /// Appends this dirent header, name bytes, and 8-byte alignment zero padding to `out`.
    pub fn write_entry_to(&self, name: &[u8], out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ino.to_le_bytes());
        out.extend_from_slice(&self.off.to_le_bytes());
        out.extend_from_slice(&self.namelen.to_le_bytes());
        out.extend_from_slice(&self.typ.to_le_bytes());
        out.extend_from_slice(name);
        let pad = Self::aligned_record_len(name.len()) - (Self::SIZE + name.len());
        out.resize(out.len() + pad, 0);
    }
}
