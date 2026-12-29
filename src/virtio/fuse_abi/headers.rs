//! Core FUSE headers, attributes, statfs, init handshake, and entry structures.

#[inline]
pub(super) fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

#[inline]
pub(super) fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[inline]
pub(super) fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    let s: [u8; 8] = b.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(s))
}

/// `struct fuse_in_header` (40 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseInHeader {
    pub len: u32,
    pub opcode: u32,
    pub unique: u64,
    pub nodeid: u64,
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
    pub total_extlen: u16,
    pub padding: u16,
}

impl FuseInHeader {
    pub const SIZE: usize = 40;

    /// Parses a little-endian `fuse_in_header` from the start of `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            len: rd_u32(buf, 0)?,
            opcode: rd_u32(buf, 4)?,
            unique: rd_u64(buf, 8)?,
            nodeid: rd_u64(buf, 16)?,
            uid: rd_u32(buf, 24)?,
            gid: rd_u32(buf, 28)?,
            pid: rd_u32(buf, 32)?,
            total_extlen: rd_u16(buf, 36)?,
            padding: rd_u16(buf, 38)?,
        })
    }

    /// Serializes this header into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.opcode.to_le_bytes());
        out.extend_from_slice(&self.unique.to_le_bytes());
        out.extend_from_slice(&self.nodeid.to_le_bytes());
        out.extend_from_slice(&self.uid.to_le_bytes());
        out.extend_from_slice(&self.gid.to_le_bytes());
        out.extend_from_slice(&self.pid.to_le_bytes());
        out.extend_from_slice(&self.total_extlen.to_le_bytes());
        out.extend_from_slice(&self.padding.to_le_bytes());
    }
}

/// `struct fuse_out_header` (16 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseOutHeader {
    pub len: u32,
    pub error: i32,
    pub unique: u64,
}

impl FuseOutHeader {
    pub const SIZE: usize = 16;

    /// Serializes this response header into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.error.to_le_bytes());
        out.extend_from_slice(&self.unique.to_le_bytes());
    }

    /// Parses a little-endian `fuse_out_header` from `buf`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::SIZE {
            return None;
        }
        let err_bytes: [u8; 4] = buf.get(4..8)?.try_into().ok()?;
        Some(Self {
            len: rd_u32(buf, 0)?,
            error: i32::from_le_bytes(err_bytes),
            unique: rd_u64(buf, 8)?,
        })
    }
}

/// `struct fuse_attr` (88 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseAttr {
    pub ino: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub atimensec: u32,
    pub mtimensec: u32,
    pub ctimensec: u32,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u32,
    pub blksize: u32,
    pub flags: u32,
}

impl FuseAttr {
    pub const SIZE: usize = 88;

    /// Serializes this `fuse_attr` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ino.to_le_bytes());
        out.extend_from_slice(&self.size.to_le_bytes());
        out.extend_from_slice(&self.blocks.to_le_bytes());
        out.extend_from_slice(&self.atime.to_le_bytes());
        out.extend_from_slice(&self.mtime.to_le_bytes());
        out.extend_from_slice(&self.ctime.to_le_bytes());
        out.extend_from_slice(&self.atimensec.to_le_bytes());
        out.extend_from_slice(&self.mtimensec.to_le_bytes());
        out.extend_from_slice(&self.ctimensec.to_le_bytes());
        out.extend_from_slice(&self.mode.to_le_bytes());
        out.extend_from_slice(&self.nlink.to_le_bytes());
        out.extend_from_slice(&self.uid.to_le_bytes());
        out.extend_from_slice(&self.gid.to_le_bytes());
        out.extend_from_slice(&self.rdev.to_le_bytes());
        out.extend_from_slice(&self.blksize.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
    }
}

/// `struct fuse_kstatfs` (80 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseKstatfs {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
    pub frsize: u32,
    pub padding: u32,
    pub spare: [u32; 6],
}

impl FuseKstatfs {
    pub const SIZE: usize = 80;

    /// Serializes this `fuse_kstatfs` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.blocks.to_le_bytes());
        out.extend_from_slice(&self.bfree.to_le_bytes());
        out.extend_from_slice(&self.bavail.to_le_bytes());
        out.extend_from_slice(&self.files.to_le_bytes());
        out.extend_from_slice(&self.ffree.to_le_bytes());
        out.extend_from_slice(&self.bsize.to_le_bytes());
        out.extend_from_slice(&self.namelen.to_le_bytes());
        out.extend_from_slice(&self.frsize.to_le_bytes());
        out.extend_from_slice(&self.padding.to_le_bytes());
        for s in self.spare {
            out.extend_from_slice(&s.to_le_bytes());
        }
    }
}

/// `struct fuse_statfs_out` (80 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseStatfsOut {
    pub st: FuseKstatfs,
}

impl FuseStatfsOut {
    pub const SIZE: usize = 80;

    /// Serializes this `fuse_statfs_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        self.st.write_to(out);
    }
}

/// `struct fuse_init_in` (64 bytes in protocol 7.36+, 16 bytes in pre-7.36).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseInitIn {
    pub major: u32,
    pub minor: u32,
    pub max_readahead: u32,
    pub flags: u32,
    pub flags2: u32,
    pub unused: [u32; 11],
}

impl FuseInitIn {
    pub const MIN_SIZE: usize = 16;
    pub const FULL_SIZE: usize = 64;

    /// Parses `fuse_init_in` (accepts both 16-byte legacy and 64-byte extended frames).
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < Self::MIN_SIZE {
            return None;
        }
        let flags2 = if buf.len() >= 20 { rd_u32(buf, 16)? } else { 0 };
        Some(Self {
            major: rd_u32(buf, 0)?,
            minor: rd_u32(buf, 4)?,
            max_readahead: rd_u32(buf, 8)?,
            flags: rd_u32(buf, 12)?,
            flags2,
            unused: [0; 11],
        })
    }
}

/// `struct fuse_init_out` (64 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseInitOut {
    pub major: u32,
    pub minor: u32,
    pub max_readahead: u32,
    pub flags: u32,
    pub max_background: u16,
    pub congestion_threshold: u16,
    pub max_write: u32,
    pub time_gran: u32,
    pub max_pages: u16,
    pub map_alignment: u16,
    pub flags2: u32,
    pub max_stack_depth: u32,
    pub request_timeout: u16,
    pub unused: [u16; 11],
}

impl FuseInitOut {
    pub const SIZE: usize = 64;

    /// Serializes this `fuse_init_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.major.to_le_bytes());
        out.extend_from_slice(&self.minor.to_le_bytes());
        out.extend_from_slice(&self.max_readahead.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.max_background.to_le_bytes());
        out.extend_from_slice(&self.congestion_threshold.to_le_bytes());
        out.extend_from_slice(&self.max_write.to_le_bytes());
        out.extend_from_slice(&self.time_gran.to_le_bytes());
        out.extend_from_slice(&self.max_pages.to_le_bytes());
        out.extend_from_slice(&self.map_alignment.to_le_bytes());
        out.extend_from_slice(&self.flags2.to_le_bytes());
        out.extend_from_slice(&self.max_stack_depth.to_le_bytes());
        out.extend_from_slice(&self.request_timeout.to_le_bytes());
        for u in self.unused {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
}

/// `struct fuse_entry_out` (128 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseEntryOut {
    pub nodeid: u64,
    pub generation: u64,
    pub entry_valid: u64,
    pub attr_valid: u64,
    pub entry_valid_nsec: u32,
    pub attr_valid_nsec: u32,
    pub attr: FuseAttr,
}

impl FuseEntryOut {
    pub const SIZE: usize = 128;

    /// Serializes this `fuse_entry_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.nodeid.to_le_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(&self.entry_valid.to_le_bytes());
        out.extend_from_slice(&self.attr_valid.to_le_bytes());
        out.extend_from_slice(&self.entry_valid_nsec.to_le_bytes());
        out.extend_from_slice(&self.attr_valid_nsec.to_le_bytes());
        self.attr.write_to(out);
    }
}

/// `struct fuse_attr_out` (104 bytes).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FuseAttrOut {
    pub attr_valid: u64,
    pub attr_valid_nsec: u32,
    pub dummy: u32,
    pub attr: FuseAttr,
}

impl FuseAttrOut {
    pub const SIZE: usize = 104;

    /// Serializes this `fuse_attr_out` struct into little-endian bytes.
    pub fn write_to(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.attr_valid.to_le_bytes());
        out.extend_from_slice(&self.attr_valid_nsec.to_le_bytes());
        out.extend_from_slice(&self.dummy.to_le_bytes());
        self.attr.write_to(out);
    }
}
