//! FUSE inode, attribute, namespace, forget, lseek, and xattr request/response structs.

use super::headers::{rd_u32, rd_u64};

/// `struct fuse_getattr_in` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseGetattrIn {
    pub getattr_flags: u32,
    pub dummy: u32,
    pub fh: u64,
}

impl FuseGetattrIn {
    pub const SIZE: usize = 16;

    /// Parses `fuse_getattr_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            getattr_flags: rd_u32(buf, 0)?,
            dummy: rd_u32(buf, 4)?,
            fh: rd_u64(buf, 8)?,
        })
    }
}

/// `struct fuse_setattr_in` (88 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseSetattrIn {
    pub valid: u32,
    pub padding: u32,
    pub fh: u64,
    pub size: u64,
    pub lock_owner: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub atimensec: u32,
    pub mtimensec: u32,
    pub ctimensec: u32,
    pub mode: u32,
    pub unused4: u32,
    pub uid: u32,
    pub gid: u32,
    pub unused5: u32,
}

impl FuseSetattrIn {
    pub const SIZE: usize = 88;

    /// Parses `fuse_setattr_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            valid: rd_u32(buf, 0)?,
            padding: rd_u32(buf, 4)?,
            fh: rd_u64(buf, 8)?,
            size: rd_u64(buf, 16)?,
            lock_owner: rd_u64(buf, 24)?,
            atime: rd_u64(buf, 32)?,
            mtime: rd_u64(buf, 40)?,
            ctime: rd_u64(buf, 48)?,
            atimensec: rd_u32(buf, 56)?,
            mtimensec: rd_u32(buf, 60)?,
            ctimensec: rd_u32(buf, 64)?,
            mode: rd_u32(buf, 68)?,
            unused4: rd_u32(buf, 72)?,
            uid: rd_u32(buf, 76)?,
            gid: rd_u32(buf, 80)?,
            unused5: rd_u32(buf, 84)?,
        })
    }
}

/// `struct fuse_forget_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseForgetIn {
    pub nlookup: u64,
}

impl FuseForgetIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_forget_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            nlookup: rd_u64(buf, 0)?,
        })
    }
}

/// `struct fuse_batch_forget_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseBatchForgetIn {
    pub count: u32,
    pub dummy: u32,
}

impl FuseBatchForgetIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_batch_forget_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            count: rd_u32(buf, 0)?,
            dummy: rd_u32(buf, 4)?,
        })
    }
}

/// `struct fuse_forget_one` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseForgetOne {
    pub nodeid: u64,
    pub nlookup: u64,
}

impl FuseForgetOne {
    pub const SIZE: usize = 16;

    /// Parses `fuse_forget_one` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            nodeid: rd_u64(buf, 0)?,
            nlookup: rd_u64(buf, 8)?,
        })
    }
}

/// `struct fuse_mkdir_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseMkdirIn {
    pub mode: u32,
    pub umask: u32,
}

impl FuseMkdirIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_mkdir_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            mode: rd_u32(buf, 0)?,
            umask: rd_u32(buf, 4)?,
        })
    }
}

/// `struct fuse_rename_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseRenameIn {
    pub newdir: u64,
}

impl FuseRenameIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_rename_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            newdir: rd_u64(buf, 0)?,
        })
    }
}

/// `struct fuse_rename2_in` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseRename2In {
    pub newdir: u64,
    pub flags: u32,
    pub padding: u32,
}

impl FuseRename2In {
    pub const SIZE: usize = 16;

    /// Parses `fuse_rename2_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            newdir: rd_u64(buf, 0)?,
            flags: rd_u32(buf, 8)?,
            padding: rd_u32(buf, 12)?,
        })
    }
}

/// `struct fuse_access_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseAccessIn {
    pub mask: u32,
    pub padding: u32,
}

impl FuseAccessIn {
    pub const SIZE: usize = 8;

    /// Parses `fuse_access_in` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        Some(Self {
            mask: rd_u32(buf, 0)?,
            padding: rd_u32(buf, 4)?,
        })
    }
}

/// `struct fuse_lseek_in` (24 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseLseekIn {
    pub fh: u64,
    pub offset: u64,
    pub whence: u32,
    pub padding: u32,
}

/// `struct fuse_lseek_out` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseLseekOut {
    pub offset: u64,
}

/// `struct fuse_getxattr_in` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseGetxattrIn {
    pub size: u32,
    pub padding: u32,
}

/// `struct fuse_getxattr_out` (8 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseGetxattrOut {
    pub size: u32,
    pub padding: u32,
}
