//! VirtIO-FS (`DeviceID = 26`) over VirtIO-MMIO v2 (`VR02`, `0xD000_2000`, IRQ 7).
//!
//! Exposes a strictly confined host directory into the Linux guest via FUSE-over-VirtIO
//! (`CONFIG_VIRTIO_FS=y`, protocol 7.31+) with configurable `--fs-cache none|auto|always`.

mod device;
mod ops_io;
mod ops_meta;
mod path;

use std::collections::BTreeMap;

use serde::Serialize;

use crate::virtio::fuse_abi::{FOPEN_CACHE_DIR, FOPEN_DIRECT_IO, FOPEN_KEEP_CACHE};

pub use device::VirtioFs;
pub use path::validate_component;

/// Fixed 36-byte mount tag field size in `struct virtio_fs_config` (VirtIO 1.2 §5.11.4).
pub const VIRTIO_FS_TAG_LEN: usize = 36;
pub(super) const VIRTIO_FS_CONFIG_LEN: usize = 40;
pub(super) const DEFAULT_MAX_WRITE: u32 = 131_072;
pub(super) const DEFAULT_MAX_READAHEAD: u32 = 131_072;
pub(super) const DEFAULT_MAX_PAGES: u16 = 32;
pub(super) const FILE_SHARE_ALL: u32 = 0x7;
pub(super) const ERRNO_EXDEV: i32 = -18;
pub(super) const ERRNO_EROFS: i32 = -30;

/// Guest FUSE caching policy controlled via `--fs-cache none|auto|always`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FsCacheMode {
    /// Zero dentry/attr timeout (`0 s`) and `FOPEN_DIRECT_IO` (bypasses guest page cache).
    None,
    /// Short dentry/attr timeout (`1 s`) with standard page-cache revalidation.
    #[default]
    Auto,
    /// Aggressive dentry/attr timeout (`86,400 s`), `FOPEN_KEEP_CACHE`, and `FOPEN_CACHE_DIR`.
    Always,
}

impl FsCacheMode {
    /// Parses `"none"`, `"auto"`, or `"always"` (case-insensitive).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            _ => None,
        }
    }

    /// Returns the lowercase canonical name of this cache mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Auto => "auto",
            Self::Always => "always",
        }
    }

    pub(super) const fn entry_valid_sec(self) -> u64 {
        match self {
            Self::None => 0,
            Self::Auto => 1,
            Self::Always => 86_400,
        }
    }

    pub(super) const fn attr_valid_sec(self) -> u64 {
        match self {
            Self::None => 0,
            Self::Auto => 1,
            Self::Always => 86_400,
        }
    }

    pub(super) const fn file_open_flags(self) -> u32 {
        match self {
            Self::None => FOPEN_DIRECT_IO,
            Self::Auto => 0,
            Self::Always => FOPEN_KEEP_CACHE,
        }
    }

    pub(super) const fn dir_open_flags(self) -> u32 {
        match self {
            Self::None | Self::Auto => 0,
            Self::Always => FOPEN_CACHE_DIR | FOPEN_KEEP_CACHE,
        }
    }
}

/// Shared telemetry counters for [`VirtioFs`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct FsStats {
    pub mount_tag: String,
    pub cache_mode: FsCacheMode,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub hiprio_ops: u64,
    pub request_ops: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub errors: u64,
    pub max_status_seen: u32,
    pub opcode_counts: BTreeMap<String, u64>,
}

#[cfg(test)]
mod tests;
