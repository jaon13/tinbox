//! Linux FUSE kernel ABI (`include/uapi/linux/fuse.h`, protocol 7.31+) binary structures,
//! opcodes, feature flags, and POSIX negative errno codes for `virtio-fs`.

/// FUSE kernel protocol major version (`FUSE_KERNEL_VERSION`).
pub const FUSE_KERNEL_VERSION: u32 = 7;
/// Highest FUSE minor version negotiated by this device (supports `max_pages` + `flags2`).
pub const FUSE_KERNEL_MINOR_VERSION: u32 = 36;
/// Minimum FUSE minor version required (`FUSE_MAX_PAGES` + modern `virtio-fs`).
pub const FUSE_MIN_MINOR_VERSION: u32 = 31;
/// Root inode node ID (`FUSE_ROOT_ID`).
pub const FUSE_ROOT_ID: u64 = 1;

// --- FUSE opcodes (`enum fuse_opcode`) ---
pub const FUSE_LOOKUP: u32 = 1;
pub const FUSE_FORGET: u32 = 2;
pub const FUSE_GETATTR: u32 = 3;
pub const FUSE_SETATTR: u32 = 4;
pub const FUSE_READLINK: u32 = 5;
pub const FUSE_SYMLINK: u32 = 6;
pub const FUSE_MKNOD: u32 = 8;
pub const FUSE_MKDIR: u32 = 9;
pub const FUSE_UNLINK: u32 = 10;
pub const FUSE_RMDIR: u32 = 11;
pub const FUSE_RENAME: u32 = 12;
pub const FUSE_LINK: u32 = 13;
pub const FUSE_OPEN: u32 = 14;
pub const FUSE_READ: u32 = 15;
pub const FUSE_WRITE: u32 = 16;
pub const FUSE_STATFS: u32 = 17;
pub const FUSE_RELEASE: u32 = 18;
pub const FUSE_FSYNC: u32 = 20;
pub const FUSE_SETXATTR: u32 = 21;
pub const FUSE_GETXATTR: u32 = 22;
pub const FUSE_LISTXATTR: u32 = 23;
pub const FUSE_REMOVEXATTR: u32 = 24;
pub const FUSE_FLUSH: u32 = 25;
pub const FUSE_INIT: u32 = 26;
pub const FUSE_OPENDIR: u32 = 27;
pub const FUSE_READDIR: u32 = 28;
pub const FUSE_RELEASEDIR: u32 = 29;
pub const FUSE_FSYNCDIR: u32 = 30;
pub const FUSE_GETLK: u32 = 31;
pub const FUSE_SETLK: u32 = 32;
pub const FUSE_SETLKW: u32 = 33;
pub const FUSE_ACCESS: u32 = 34;
pub const FUSE_CREATE: u32 = 35;
pub const FUSE_INTERRUPT: u32 = 36;
pub const FUSE_BMAP: u32 = 37;
pub const FUSE_DESTROY: u32 = 38;
pub const FUSE_IOCTL: u32 = 39;
pub const FUSE_POLL: u32 = 40;
pub const FUSE_BATCH_FORGET: u32 = 42;
pub const FUSE_FALLOCATE: u32 = 43;
pub const FUSE_READDIRPLUS: u32 = 44;
pub const FUSE_RENAME2: u32 = 45;
pub const FUSE_LSEEK: u32 = 46;
pub const FUSE_COPY_FILE_RANGE: u32 = 47;
pub const FUSE_SYNCFS: u32 = 50;
pub const FUSE_TMPFILE: u32 = 51;
pub const FUSE_STATX: u32 = 52;

// --- FUSE_INIT feature flags ---
pub const FUSE_ASYNC_READ: u32 = 1 << 0;
pub const FUSE_ATOMIC_O_TRUNC: u32 = 1 << 3;
pub const FUSE_BIG_WRITES: u32 = 1 << 5;
pub const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
pub const FUSE_WRITEBACK_CACHE: u32 = 1 << 16;
pub const FUSE_MAX_PAGES: u32 = 1 << 22;
pub const FUSE_EXPLICIT_INVAL_DATA: u32 = 1 << 25;
pub const FUSE_INIT_EXT: u32 = 1 << 30;

// --- FUSE_OPEN / FUSE_CREATE response `open_flags` ---
pub const FOPEN_DIRECT_IO: u32 = 1 << 0;
pub const FOPEN_KEEP_CACHE: u32 = 1 << 1;
pub const FOPEN_CACHE_DIR: u32 = 1 << 3;

// --- FUSE_SETATTR `valid` bitmask ---
pub const FATTR_MODE: u32 = 1 << 0;
pub const FATTR_UID: u32 = 1 << 1;
pub const FATTR_GID: u32 = 1 << 2;
pub const FATTR_SIZE: u32 = 1 << 3;
pub const FATTR_ATIME: u32 = 1 << 4;
pub const FATTR_MTIME: u32 = 1 << 5;
pub const FATTR_FH: u32 = 1 << 6;
pub const FATTR_ATIME_NOW: u32 = 1 << 7;
pub const FATTR_MTIME_NOW: u32 = 1 << 8;
pub const FATTR_CTIME: u32 = 1 << 10;

// --- Linux x86_64 open(2) flags ---
pub const LINUX_O_ACCMODE: u32 = 0o3;
pub const LINUX_O_RDONLY: u32 = 0;
pub const LINUX_O_WRONLY: u32 = 1;
pub const LINUX_O_RDWR: u32 = 2;
pub const LINUX_O_CREAT: u32 = 0o100;
pub const LINUX_O_EXCL: u32 = 0o200;
pub const LINUX_O_TRUNC: u32 = 0o1000;
pub const LINUX_O_APPEND: u32 = 0o2000;
pub const LINUX_O_DIRECTORY: u32 = 0o200_000;

// --- Linux renameat2(2) flags ---
pub const RENAME_NOREPLACE: u32 = 1 << 0;
pub const RENAME_EXCHANGE: u32 = 1 << 1;
pub const RENAME_WHITEOUT: u32 = 1 << 2;

// --- POSIX file type mode bits and dirent d_type values ---
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFLNK: u32 = 0o120_000;

pub const DT_UNKNOWN: u32 = 0;
pub const DT_DIR: u32 = 4;
pub const DT_REG: u32 = 8;
pub const DT_LNK: u32 = 10;

// --- Negative Linux POSIX errnos returned in `fuse_out_header.error` ---
pub const ERRNO_ENOENT: i32 = -2;
pub const ERRNO_EIO: i32 = -5;
pub const ERRNO_EBADF: i32 = -9;
pub const ERRNO_EACCES: i32 = -13;
pub const ERRNO_EEXIST: i32 = -17;
pub const ERRNO_ENOTDIR: i32 = -20;
pub const ERRNO_EISDIR: i32 = -21;
pub const ERRNO_EINVAL: i32 = -22;
pub const ERRNO_ENOSPC: i32 = -28;
pub const ERRNO_EROFS: i32 = -30;
pub const ERRNO_ENOSYS: i32 = -38;
pub const ERRNO_ENOTEMPTY: i32 = -39;
pub const ERRNO_ENODATA: i32 = -61;

/// Returns a human-readable FUSE opcode name for telemetry.
#[must_use]
pub fn opcode_name(opcode: u32) -> &'static str {
    match opcode {
        FUSE_LOOKUP => "LOOKUP",
        FUSE_FORGET => "FORGET",
        FUSE_GETATTR => "GETATTR",
        FUSE_SETATTR => "SETATTR",
        FUSE_READLINK => "READLINK",
        FUSE_SYMLINK => "SYMLINK",
        FUSE_MKNOD => "MKNOD",
        FUSE_MKDIR => "MKDIR",
        FUSE_UNLINK => "UNLINK",
        FUSE_RMDIR => "RMDIR",
        FUSE_RENAME => "RENAME",
        FUSE_LINK => "LINK",
        FUSE_OPEN => "OPEN",
        FUSE_READ => "READ",
        FUSE_WRITE => "WRITE",
        FUSE_STATFS => "STATFS",
        FUSE_RELEASE => "RELEASE",
        FUSE_FSYNC => "FSYNC",
        FUSE_SETXATTR => "SETXATTR",
        FUSE_GETXATTR => "GETXATTR",
        FUSE_LISTXATTR => "LISTXATTR",
        FUSE_REMOVEXATTR => "REMOVEXATTR",
        FUSE_FLUSH => "FLUSH",
        FUSE_INIT => "INIT",
        FUSE_OPENDIR => "OPENDIR",
        FUSE_READDIR => "READDIR",
        FUSE_RELEASEDIR => "RELEASEDIR",
        FUSE_FSYNCDIR => "FSYNCDIR",
        FUSE_GETLK => "GETLK",
        FUSE_SETLK => "SETLK",
        FUSE_SETLKW => "SETLKW",
        FUSE_ACCESS => "ACCESS",
        FUSE_CREATE => "CREATE",
        FUSE_INTERRUPT => "INTERRUPT",
        FUSE_BMAP => "BMAP",
        FUSE_DESTROY => "DESTROY",
        FUSE_IOCTL => "IOCTL",
        FUSE_POLL => "POLL",
        FUSE_BATCH_FORGET => "BATCH_FORGET",
        FUSE_FALLOCATE => "FALLOCATE",
        FUSE_READDIRPLUS => "READDIRPLUS",
        FUSE_RENAME2 => "RENAME2",
        FUSE_LSEEK => "LSEEK",
        FUSE_COPY_FILE_RANGE => "COPY_FILE_RANGE",
        FUSE_SYNCFS => "SYNCFS",
        FUSE_TMPFILE => "TMPFILE",
        FUSE_STATX => "STATX",
        _ => "UNKNOWN",
    }
}

#[inline]
fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[inline]
fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn fuse_uapi_struct_sizes_match_linux_kernel() {
        assert_eq!(size_of::<FuseInHeader>(), 40);
        assert_eq!(size_of::<FuseOutHeader>(), 16);
        assert_eq!(size_of::<FuseAttr>(), 88);
        assert_eq!(size_of::<FuseKstatfs>(), 80);
        assert_eq!(size_of::<FuseStatfsOut>(), 80);
        assert_eq!(size_of::<FuseInitIn>(), 64);
        assert_eq!(size_of::<FuseInitOut>(), 64);
        assert_eq!(size_of::<FuseEntryOut>(), 128);
        assert_eq!(size_of::<FuseAttrOut>(), 104);
        assert_eq!(size_of::<FuseGetattrIn>(), 16);
        assert_eq!(size_of::<FuseSetattrIn>(), 88);
        assert_eq!(size_of::<FuseForgetIn>(), 8);
        assert_eq!(size_of::<FuseBatchForgetIn>(), 8);
        assert_eq!(size_of::<FuseForgetOne>(), 16);
        assert_eq!(size_of::<FuseMkdirIn>(), 8);
        assert_eq!(size_of::<FuseRenameIn>(), 8);
        assert_eq!(size_of::<FuseRename2In>(), 16);
        assert_eq!(size_of::<FuseOpenIn>(), 8);
        assert_eq!(size_of::<FuseCreateIn>(), 16);
        assert_eq!(size_of::<FuseOpenOut>(), 16);
        assert_eq!(size_of::<FuseReadIn>(), 40);
        assert_eq!(size_of::<FuseWriteIn>(), 40);
        assert_eq!(size_of::<FuseWriteOut>(), 8);
        assert_eq!(size_of::<FuseReleaseIn>(), 24);
        assert_eq!(size_of::<FuseFlushIn>(), 24);
        assert_eq!(size_of::<FuseFsyncIn>(), 16);
        assert_eq!(size_of::<FuseAccessIn>(), 8);
        assert_eq!(size_of::<FuseDirentHeader>(), 24);
        assert_eq!(size_of::<FuseLseekIn>(), 24);
        assert_eq!(size_of::<FuseLseekOut>(), 8);
        assert_eq!(size_of::<FuseGetxattrIn>(), 8);
        assert_eq!(size_of::<FuseGetxattrOut>(), 8);
    }

    #[test]
    fn fuse_uapi_field_offsets_and_alignment_match_linux_kernel() {
        assert_eq!(offset_of!(FuseInHeader, opcode), 4);
        assert_eq!(offset_of!(FuseInHeader, unique), 8);
        assert_eq!(offset_of!(FuseInHeader, nodeid), 16);
        assert_eq!(offset_of!(FuseInHeader, total_extlen), 36);

        assert_eq!(offset_of!(FuseOutHeader, error), 4);
        assert_eq!(offset_of!(FuseOutHeader, unique), 8);

        assert_eq!(offset_of!(FuseAttr, mode), 60);
        assert_eq!(offset_of!(FuseAttr, blksize), 80);
        assert_eq!(offset_of!(FuseAttr, flags), 84);

        assert_eq!(offset_of!(FuseInitOut, max_write), 20);
        assert_eq!(offset_of!(FuseInitOut, max_pages), 28);
        assert_eq!(offset_of!(FuseInitOut, flags2), 32);
        assert_eq!(offset_of!(FuseInitOut, max_stack_depth), 36);
        assert_eq!(offset_of!(FuseInitOut, request_timeout), 40);

        assert_eq!(offset_of!(FuseEntryOut, attr), 40);
        assert_eq!(offset_of!(FuseAttrOut, attr), 16);
        assert_eq!(offset_of!(FuseSetattrIn, size), 16);
        assert_eq!(offset_of!(FuseSetattrIn, mode), 68);
        assert_eq!(offset_of!(FuseOpenOut, backing_id), 12);

        assert_eq!(FuseDirentHeader::aligned_record_len(1), 32);
        assert_eq!(FuseDirentHeader::aligned_record_len(8), 32);
        assert_eq!(FuseDirentHeader::aligned_record_len(9), 40);
    }
}
