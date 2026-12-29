//! Pure-Rust uncompressed 4 KiB-block Linux `EROFS` image builder (zero WSL dependency).
//!
//! Applies OCI `.tar.gz` layers in order (files, directories, symlinks, hardlinks, device nodes,
//! permissions/uid/gid, `.wh.<name>` and `.wh..wh..opq` whiteouts), injects `/sbin/whpx-ctr-init`
//! and `/etc/whpx-ctr/{config.json,cmd.txt}`, and writes a Linux kernel-spec EROFS filesystem
//! (`magic = 0xE0F5E1E2`, `blkszbits = 12`, extended 64-byte inodes, `EROFS_INODE_FLAT_PLAIN`,
//! globally sorted per-block dirents).

mod layout;
mod tar_import;
mod vfs;
mod writer;

pub use vfs::encode_cmd_txt;

use std::collections::BTreeMap;

pub const EROFS_SUPER_MAGIC: u32 = 0xE0F5_E1E2;
pub const EROFS_SUPER_OFFSET: usize = 1024;
pub const EROFS_BLOCK_SIZE: usize = 4096;
pub const EROFS_BLKSZBITS: u8 = 12;
pub const EROFS_ISLOT_SIZE: usize = 32;
pub const EROFS_INODE_EXTENDED_SIZE: usize = 64;
pub const EROFS_META_BLKADDR: u32 = 1;
pub const EROFS_ROOT_NID: u16 = 1;

// `i_format` bits: version=1 (extended 64B inode), datalayout=0 (EROFS_INODE_FLAT_PLAIN)
pub(super) const EROFS_IFORMAT_EXTENDED_PLAIN: u16 = 1;

// POSIX mode type masks
pub(super) const S_IFMT: u16 = 0o170000;
pub(super) const S_IFIFO: u16 = 0o010000;
pub(super) const S_IFCHR: u16 = 0o020000;
pub(super) const S_IFDIR: u16 = 0o040000;
pub(super) const S_IFBLK: u16 = 0o060000;
pub(super) const S_IFREG: u16 = 0o100000;
pub(super) const S_IFLNK: u16 = 0o120000;
pub(super) const S_IFSOCK: u16 = 0o140000;

// EROFS dirent file types
pub(super) const EROFS_FT_REG_FILE: u8 = 1;
pub(super) const EROFS_FT_DIR: u8 = 2;
pub(super) const EROFS_FT_CHRDEV: u8 = 3;
pub(super) const EROFS_FT_BLKDEV: u8 = 4;
pub(super) const EROFS_FT_FIFO: u8 = 5;
pub(super) const EROFS_FT_SOCK: u8 = 6;
pub(super) const EROFS_FT_SYMLINK: u8 = 7;

pub(super) const WHITEOUT_PREFIX: &str = ".wh.";
pub(super) const WHITEOUT_OPAQUE: &str = ".wh..wh..opq";

/// Summary statistics produced after writing an EROFS image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErofsBuildSummary {
    pub image_size_bytes: u64,
    pub total_blocks: u32,
    pub inode_count: u64,
    pub meta_blocks: u32,
    pub data_blocks: u32,
}

/// Entry kind extracted from an [`ErofsBuilder`] VFS subtree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractedEntryKind {
    Dir,
    File(Vec<u8>),
    Symlink(Vec<u8>),
}

/// Single VFS entry snapshot preserving POSIX metadata for multi-stage `COPY --from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedVfsEntry {
    /// Relative path inside the extracted subtree (`""` for the matched root node itself).
    pub rel_path: String,
    /// Full POSIX permission bits (`0o7777`, including setuid/setgid/sticky).
    pub perm: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u64,
    pub kind: ExtractedEntryKind,
}

#[derive(Debug, Clone)]
pub(super) struct DirEntryRef {
    pub(super) inode_id: usize,
    pub(super) layer_idx: usize,
}

#[derive(Debug, Clone)]
pub(super) enum NodeKind {
    Dir(BTreeMap<String, DirEntryRef>),
    File(Vec<u8>),
    Symlink(Vec<u8>),
    Device { rdev: u32 },
    Special,
}

#[derive(Debug, Clone)]
pub(super) struct VfsNode {
    pub(super) mode: u16,
    pub(super) uid: u32,
    pub(super) gid: u32,
    pub(super) mtime: u64,
    pub(super) kind: NodeKind,
}

/// In-memory POSIX VFS tree that applies OCI tar layers and serializes to Linux `EROFS`.
#[derive(Debug, Clone)]
pub struct ErofsBuilder {
    pub(super) nodes: Vec<VfsNode>,
    pub(super) layer_counter: usize,
}

impl Default for ErofsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ErofsBuilder {
    /// Creates an empty root filesystem tree (`/`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: vec![VfsNode::dir(0o755, 0, 0, 0)],
            layer_counter: 0,
        }
    }
}

#[cfg(test)]
mod tests;
