//! VirtIO-FS (`DeviceID = 26`) over VirtIO-MMIO v2 (`VR02`, `0xD000_2000`, IRQ 7).
//!
//! Exposes a strictly confined host directory into the Linux guest via FUSE-over-VirtIO
//! (`CONFIG_VIRTIO_FS=y`, protocol 7.31+) with configurable `--fs-cache none|auto|always`.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use serde::Serialize;

use crate::virtio::fuse_abi::*;
use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_FS;
use crate::whpx::win_ffi::PageBuffer;

/// Fixed 36-byte mount tag field size in `struct virtio_fs_config` (VirtIO 1.2 §5.11.4).
pub const VIRTIO_FS_TAG_LEN: usize = 36;
const VIRTIO_FS_CONFIG_LEN: usize = 40;
const DEFAULT_MAX_WRITE: u32 = 131_072;
const DEFAULT_MAX_READAHEAD: u32 = 131_072;
const DEFAULT_MAX_PAGES: u16 = 32;
const FILE_SHARE_ALL: u32 = 0x7;
const ERRNO_EXDEV: i32 = -18;
const ERRNO_EROFS: i32 = -30;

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

    const fn entry_valid_sec(self) -> u64 {
        match self {
            Self::None => 0,
            Self::Auto => 1,
            Self::Always => 86_400,
        }
    }

    const fn attr_valid_sec(self) -> u64 {
        match self {
            Self::None => 0,
            Self::Auto => 1,
            Self::Always => 86_400,
        }
    }

    const fn file_open_flags(self) -> u32 {
        match self {
            Self::None => FOPEN_DIRECT_IO,
            Self::Auto => 0,
            Self::Always => FOPEN_KEEP_CACHE,
        }
    }

    const fn dir_open_flags(self) -> u32 {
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

#[derive(Debug, Clone)]
struct InodeEntry {
    rel_path: PathBuf,
    generation: u64,
    nlookup: u64,
    mode_override: Option<u32>,
}

struct FileHandle {
    file: File,
    nodeid: u64,
}

#[derive(Debug, Clone)]
struct DirEntrySnapshot {
    ino: u64,
    typ: u32,
    name: Vec<u8>,
}

struct DirHandle {
    entries: Vec<DirEntrySnapshot>,
}

/// VirtIO-FS (`DeviceID = 26`) device exposing a confined host folder (or virtual multi-root
/// mapping top-level `m0`, `m1`, ... entries to distinct host folders) over FUSE 7.31+.
pub struct VirtioFs {
    transport: MmioTransport,
    mount_tag: String,
    root_canon: PathBuf,
    multi_roots: Option<BTreeMap<String, PathBuf>>,
    cache_mode: FsCacheMode,
    inodes: HashMap<u64, InodeEntry>,
    path_to_nodeid: HashMap<PathBuf, u64>,
    next_nodeid: u64,
    next_generation: u64,
    file_handles: HashMap<u64, FileHandle>,
    dir_handles: HashMap<u64, DirHandle>,
    next_fh: u64,
    local_stats: FsStats,
    stats: Arc<Mutex<FsStats>>,
}

impl VirtioFs {
    /// Creates a new `VirtioFs` device confined strictly to `root_dir` (single-mount fast path).
    pub fn new(
        root_dir: &Path,
        mount_tag: &str,
        cache_mode: FsCacheMode,
    ) -> Result<(Self, Arc<Mutex<FsStats>>), String> {
        if mount_tag.is_empty() || mount_tag.len() > VIRTIO_FS_TAG_LEN {
            return Err(format!(
                "virtio-fs mount tag '{}' must be 1..={VIRTIO_FS_TAG_LEN} UTF-8 bytes",
                mount_tag
            ));
        }
        let root_canon = fs::canonicalize(root_dir).map_err(|e| {
            format!(
                "Failed to canonicalize virtio-fs host directory '{}': {e}",
                root_dir.display()
            )
        })?;
        let meta = fs::metadata(&root_canon).map_err(|e| {
            format!(
                "Failed to stat virtio-fs host directory '{}': {e}",
                root_canon.display()
            )
        })?;
        if !meta.is_dir() {
            return Err(format!(
                "virtio-fs host path '{}' is not a directory",
                root_canon.display()
            ));
        }

        let mut inodes = HashMap::new();
        inodes.insert(
            FUSE_ROOT_ID,
            InodeEntry {
                rel_path: PathBuf::new(),
                generation: 1,
                nlookup: 1,
                mode_override: None,
            },
        );
        let mut path_to_nodeid = HashMap::new();
        path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);

        let local_stats = FsStats {
            mount_tag: mount_tag.to_owned(),
            cache_mode,
            ..FsStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));

        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_FS, VIRTIO_F_VERSION_1, 2),
            mount_tag: mount_tag.to_owned(),
            root_canon,
            multi_roots: None,
            cache_mode,
            inodes,
            path_to_nodeid,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_generation: 2,
            file_handles: HashMap::new(),
            dir_handles: HashMap::new(),
            next_fh: 1,
            local_stats,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    /// Creates a virtual multi-root `VirtioFs` device where top-level entries (`m0`, `m1`, ...)
    /// map to separate strictly-confined host directories.
    pub fn new_multi(
        roots: Vec<(String, PathBuf)>,
        mount_tag: &str,
        cache_mode: FsCacheMode,
    ) -> Result<(Self, Arc<Mutex<FsStats>>), String> {
        if mount_tag.is_empty() || mount_tag.len() > VIRTIO_FS_TAG_LEN {
            return Err(format!(
                "virtio-fs mount tag '{}' must be 1..={VIRTIO_FS_TAG_LEN} UTF-8 bytes",
                mount_tag
            ));
        }
        if roots.is_empty() {
            return Err("virtio-fs multi-root requires at least one host directory".to_owned());
        }
        let mut canon_map = BTreeMap::new();
        for (name, dir) in roots {
            if validate_component(&name).is_err() {
                return Err(format!("Invalid virtio-fs virtual root entry '{name}'"));
            }
            let canon = fs::canonicalize(&dir).map_err(|e| {
                format!(
                    "Failed to canonicalize virtio-fs host directory '{}': {e}",
                    dir.display()
                )
            })?;
            let meta = fs::metadata(&canon).map_err(|e| {
                format!(
                    "Failed to stat virtio-fs host directory '{}': {e}",
                    canon.display()
                )
            })?;
            if !meta.is_dir() {
                return Err(format!(
                    "virtio-fs host path '{}' is not a directory",
                    canon.display()
                ));
            }
            canon_map.insert(name, canon);
        }

        let mut inodes = HashMap::new();
        inodes.insert(
            FUSE_ROOT_ID,
            InodeEntry {
                rel_path: PathBuf::new(),
                generation: 1,
                nlookup: 1,
                mode_override: None,
            },
        );
        let mut path_to_nodeid = HashMap::new();
        path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);

        let local_stats = FsStats {
            mount_tag: mount_tag.to_owned(),
            cache_mode,
            ..FsStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));

        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_FS, VIRTIO_F_VERSION_1, 2),
            mount_tag: mount_tag.to_owned(),
            root_canon: PathBuf::new(),
            multi_roots: Some(canon_map),
            cache_mode,
            inodes,
            path_to_nodeid,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_generation: 2,
            file_handles: HashMap::new(),
            dir_handles: HashMap::new(),
            next_fh: 1,
            local_stats,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    fn is_virtual_root(&self, nodeid: u64) -> bool {
        self.multi_roots.is_some() && nodeid == FUSE_ROOT_ID
    }

    fn virtual_root_attr(&self) -> FuseAttr {
        let count = self.multi_roots.as_ref().map_or(0, BTreeMap::len) as u32;
        FuseAttr {
            ino: FUSE_ROOT_ID,
            size: 4096,
            blocks: 8,
            atime: 0,
            mtime: 0,
            ctime: 0,
            atimensec: 0,
            mtimensec: 0,
            ctimensec: 0,
            mode: S_IFDIR | 0o555,
            nlink: 2 + count,
            uid: 0,
            gid: 0,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn split_multi_rel<'a>(&'a self, rel_path: &Path) -> Result<(&'a Path, PathBuf), i32> {
        let Some(roots) = self.multi_roots.as_ref() else {
            return Ok((self.root_canon.as_path(), rel_path.to_path_buf()));
        };
        let mut comps = rel_path.components();
        let Some(Component::Normal(first)) = comps.next() else {
            return Err(ERRNO_ENOENT);
        };
        let first_str = first.to_str().ok_or(ERRNO_ENOENT)?;
        let root_canon = roots.get(first_str).ok_or(ERRNO_ENOENT)?;
        let sub_rel: PathBuf = comps.collect();
        Ok((root_canon.as_path(), sub_rel))
    }

    fn config_space(&self) -> [u8; VIRTIO_FS_CONFIG_LEN] {
        let mut cfg = [0u8; VIRTIO_FS_CONFIG_LEN];
        let tag_bytes = self.mount_tag.as_bytes();
        let n = tag_bytes.len().min(VIRTIO_FS_TAG_LEN);
        cfg[..n].copy_from_slice(&tag_bytes[..n]);
        cfg[VIRTIO_FS_TAG_LEN..VIRTIO_FS_CONFIG_LEN].copy_from_slice(&1u32.to_le_bytes());
        cfg
    }

    fn sync_stats(&mut self) {
        self.local_stats.total_reads = self.transport.total_reads;
        self.local_stats.total_writes = self.transport.total_writes;
        self.local_stats.queue_notifies = self.transport.queue_notifies;
        self.local_stats.max_status_seen = self.transport.max_status_seen;
        if let Ok(mut st) = self.stats.lock() {
            *st = self.local_stats.clone();
        }
    }

    fn process_queue(&mut self, q_idx: usize, ram: &mut PageBuffer) -> IrqAction {
        let mut processed_any = false;
        while let Some(q) = self.transport.queues.get_mut(q_idx) {
            let popped = match q.pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            let used_len = self.handle_chain(q_idx, &chain, ram);
            if let Some(q) = self.transport.queues.get_mut(q_idx) {
                if q.push_used(ram, head, used_len).is_err() {
                    self.local_stats.errors += 1;
                }
            }
            processed_any = true;
        }
        if processed_any {
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }

    fn handle_chain(&mut self, q_idx: usize, chain: &[VirtDesc], ram: &mut PageBuffer) -> u32 {
        let mut in_buf = Vec::new();
        let mut out_descs: Vec<VirtDesc> = Vec::new();
        let mut max_out_bytes: usize = 0;

        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 {
                if desc.len > 0 {
                    let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) else {
                        self.local_stats.errors += 1;
                        return 0;
                    };
                    in_buf.extend_from_slice(slice);
                }
            } else {
                out_descs.push(desc);
                max_out_bytes = max_out_bytes.saturating_add(desc.len as usize);
            }
        }

        if q_idx == 0 {
            self.local_stats.hiprio_ops += 1;
        } else {
            self.local_stats.request_ops += 1;
        }

        let Some(reply) = self.dispatch_fuse_bytes(&in_buf, max_out_bytes) else {
            return 0;
        };
        if out_descs.is_empty() {
            return 0;
        }
        if reply.len() > max_out_bytes {
            self.local_stats.errors += 1;
            return 0;
        }

        let mut written: usize = 0;
        for desc in out_descs {
            if written >= reply.len() {
                break;
            }
            let chunk = (desc.len as usize).min(reply.len() - written);
            if ram
                .write_at(desc.addr as usize, &reply[written..written + chunk])
                .is_err()
            {
                self.local_stats.errors += 1;
                return written as u32;
            }
            written += chunk;
        }
        written as u32
    }

    /// Processes a raw FUSE request frame (`fuse_in_header + body`) and returns `Some(reply_bytes)`
    /// for requests expecting a reply, or `None` for one-way notifications (`FORGET`/`BATCH_FORGET`).
    pub fn dispatch_fuse_bytes(&mut self, in_buf: &[u8], max_out_bytes: usize) -> Option<Vec<u8>> {
        let Some(hdr) = FuseInHeader::from_bytes(in_buf) else {
            self.local_stats.errors += 1;
            return None;
        };
        let frame_len = (hdr.len as usize).min(in_buf.len());
        let body = if frame_len >= FuseInHeader::SIZE {
            &in_buf[FuseInHeader::SIZE..frame_len]
        } else {
            &[]
        };

        *self
            .local_stats
            .opcode_counts
            .entry(opcode_name(hdr.opcode).to_owned())
            .or_insert(0) += 1;

        match hdr.opcode {
            FUSE_FORGET => {
                self.handle_forget(hdr.nodeid, body);
                return None;
            }
            FUSE_BATCH_FORGET => {
                self.handle_batch_forget(body);
                return None;
            }
            FUSE_INTERRUPT => return None,
            _ => {}
        }

        let max_payload = max_out_bytes.saturating_sub(FuseOutHeader::SIZE);
        let result = self.dispatch_request(&hdr, body, max_payload);
        Some(encode_fuse_reply(hdr.unique, result))
    }

    fn dispatch_request(
        &mut self,
        hdr: &FuseInHeader,
        body: &[u8],
        max_payload: usize,
    ) -> Result<Vec<u8>, i32> {
        match hdr.opcode {
            FUSE_INIT => self.handle_init(body),
            FUSE_LOOKUP => self.handle_lookup(hdr.nodeid, body),
            FUSE_GETATTR => self.handle_getattr(hdr.nodeid, body),
            FUSE_SETATTR => self.handle_setattr(hdr.nodeid, body),
            FUSE_MKDIR => self.handle_mkdir(hdr.nodeid, body),
            FUSE_UNLINK => self.handle_unlink(hdr.nodeid, body),
            FUSE_RMDIR => self.handle_rmdir(hdr.nodeid, body),
            FUSE_RENAME => self.handle_rename(hdr.nodeid, body, false),
            FUSE_RENAME2 => self.handle_rename(hdr.nodeid, body, true),
            FUSE_OPEN => self.handle_open(hdr.nodeid, body),
            FUSE_CREATE => self.handle_create(hdr.nodeid, body),
            FUSE_READ => self.handle_read(body, max_payload),
            FUSE_WRITE => self.handle_write(body),
            FUSE_STATFS => Ok(Self::handle_statfs()),
            FUSE_RELEASE => self.handle_release(body),
            FUSE_FLUSH => self.handle_flush(body),
            FUSE_FSYNC => self.handle_fsync(body),
            FUSE_FSYNCDIR | FUSE_SYNCFS => Ok(Vec::new()),
            FUSE_OPENDIR => self.handle_opendir(hdr.nodeid),
            FUSE_READDIR => self.handle_readdir(body, max_payload),
            FUSE_RELEASEDIR => self.handle_releasedir(body),
            FUSE_ACCESS => self.handle_access(hdr.nodeid),
            FUSE_DESTROY => self.handle_destroy(),
            FUSE_LSEEK | FUSE_GETXATTR | FUSE_LISTXATTR | FUSE_SETXATTR | FUSE_REMOVEXATTR
            | FUSE_STATX | FUSE_READDIRPLUS | FUSE_SYMLINK | FUSE_LINK | FUSE_MKNOD
            | FUSE_READLINK | FUSE_FALLOCATE => Err(ERRNO_ENOSYS),
            _ => Err(ERRNO_ENOSYS),
        }
    }

    fn handle_init(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseInitIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        if req.major != FUSE_KERNEL_VERSION {
            let mut out = Vec::with_capacity(FuseInitOut::SIZE);
            FuseInitOut {
                major: FUSE_KERNEL_VERSION,
                minor: FUSE_KERNEL_MINOR_VERSION,
                ..FuseInitOut::default()
            }
            .write_to(&mut out);
            return Ok(out);
        }

        let negotiated_minor = req
            .minor
            .clamp(FUSE_MIN_MINOR_VERSION, FUSE_KERNEL_MINOR_VERSION);
        let mut supported_flags = FUSE_ASYNC_READ
            | FUSE_ATOMIC_O_TRUNC
            | FUSE_BIG_WRITES
            | FUSE_MAX_PAGES
            | FUSE_INIT_EXT;
        if self.cache_mode == FsCacheMode::Always {
            supported_flags |= FUSE_WRITEBACK_CACHE | FUSE_EXPLICIT_INVAL_DATA;
        }
        let out_flags = req.flags & supported_flags;

        let init_out = FuseInitOut {
            major: FUSE_KERNEL_VERSION,
            minor: negotiated_minor,
            max_readahead: req.max_readahead.min(DEFAULT_MAX_READAHEAD),
            flags: out_flags,
            max_background: 16,
            congestion_threshold: 12,
            max_write: DEFAULT_MAX_WRITE,
            time_gran: 1,
            max_pages: DEFAULT_MAX_PAGES,
            map_alignment: 0,
            flags2: 0,
            max_stack_depth: 0,
            request_timeout: 0,
            unused: [0; 11],
        };
        let mut out = Vec::with_capacity(FuseInitOut::SIZE);
        init_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_forget(&mut self, nodeid: u64, body: &[u8]) {
        if let Some(req) = FuseForgetIn::from_bytes(body) {
            self.forget_inode(nodeid, req.nlookup);
        }
    }

    fn handle_batch_forget(&mut self, body: &[u8]) {
        let Some(hdr) = FuseBatchForgetIn::from_bytes(body) else {
            return;
        };
        let mut off = FuseBatchForgetIn::SIZE;
        for _ in 0..hdr.count {
            let Some(slice) = body.get(off..off + FuseForgetOne::SIZE) else {
                break;
            };
            if let Some(item) = FuseForgetOne::from_bytes(slice) {
                self.forget_inode(item.nodeid, item.nlookup);
            }
            off += FuseForgetOne::SIZE;
        }
    }

    fn forget_inode(&mut self, nodeid: u64, nlookup: u64) {
        if nodeid == FUSE_ROOT_ID {
            return;
        }
        let remove_rel = if let Some(entry) = self.inodes.get_mut(&nodeid) {
            entry.nlookup = entry.nlookup.saturating_sub(nlookup);
            if entry.nlookup == 0 {
                Some(entry.rel_path.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(rel) = remove_rel {
            self.inodes.remove(&nodeid);
            if self.path_to_nodeid.get(&rel) == Some(&nodeid) {
                self.path_to_nodeid.remove(&rel);
            }
        }
    }

    fn handle_lookup(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, _child_host, meta) = self.resolve_existing_child(parent, name)?;
        let (nodeid, generation, mode_override) = self.get_or_insert_inode(&child_rel, None);
        let entry = self.build_entry_out(nodeid, generation, &meta, mode_override);
        let mut out = Vec::with_capacity(FuseEntryOut::SIZE);
        entry.write_to(&mut out);
        Ok(out)
    }

    fn handle_getattr(&self, nodeid: u64, _body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.is_virtual_root(nodeid) {
            let attr_out = FuseAttrOut {
                attr_valid: self.cache_mode.attr_valid_sec(),
                attr_valid_nsec: 0,
                dummy: 0,
                attr: self.virtual_root_attr(),
            };
            let mut out = Vec::with_capacity(FuseAttrOut::SIZE);
            attr_out.write_to(&mut out);
            return Ok(out);
        }
        let (_host_path, meta, mode_override) = self.resolve_inode_path(nodeid)?;
        let attr_out = FuseAttrOut {
            attr_valid: self.cache_mode.attr_valid_sec(),
            attr_valid_nsec: 0,
            dummy: 0,
            attr: build_fuse_attr(nodeid, &meta, mode_override),
        };
        let mut out = Vec::with_capacity(FuseAttrOut::SIZE);
        attr_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_setattr(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        if self.is_virtual_root(nodeid) {
            return Err(ERRNO_EROFS);
        }
        let req = FuseSetattrIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let (host_path, _, _) = self.resolve_inode_path(nodeid)?;

        if (req.valid & FATTR_SIZE) != 0 {
            if (req.valid & FATTR_FH) != 0 {
                if let Some(handle) = self.file_handles.get(&req.fh) {
                    handle
                        .file
                        .set_len(req.size)
                        .map_err(|e| map_io_error(&e))?;
                } else {
                    let f = open_host_file(&host_path, LINUX_O_WRONLY, false, false, false, false)?;
                    f.set_len(req.size).map_err(|e| map_io_error(&e))?;
                }
            } else {
                let f = open_host_file(&host_path, LINUX_O_WRONLY, false, false, false, false)?;
                f.set_len(req.size).map_err(|e| map_io_error(&e))?;
            }
        }

        if (req.valid & FATTR_MODE) != 0 {
            if let Some(entry) = self.inodes.get_mut(&nodeid) {
                entry.mode_override = Some(req.mode & 0o7777);
            }
        }

        let mode_override = self.inodes.get(&nodeid).and_then(|e| e.mode_override);
        let meta = fs::metadata(&host_path).map_err(|e| map_io_error(&e))?;
        let attr_out = FuseAttrOut {
            attr_valid: self.cache_mode.attr_valid_sec(),
            attr_valid_nsec: 0,
            dummy: 0,
            attr: build_fuse_attr(nodeid, &meta, mode_override),
        };
        let mut out = Vec::with_capacity(FuseAttrOut::SIZE);
        attr_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_mkdir(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseMkdirIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let name = extract_cstr_name(body.get(FuseMkdirIn::SIZE..).ok_or(ERRNO_EINVAL)?)?;
        let (child_rel, child_host) = self.resolve_new_child(parent, name)?;
        fs::create_dir(&child_host).map_err(|e| map_io_error(&e))?;
        let meta = fs::metadata(&child_host).map_err(|e| map_io_error(&e))?;
        let mode_bits = Some((req.mode & !req.umask) & 0o7777);
        let (nodeid, generation, mode_override) = self.get_or_insert_inode(&child_rel, mode_bits);
        let entry = self.build_entry_out(nodeid, generation, &meta, mode_override);
        let mut out = Vec::with_capacity(FuseEntryOut::SIZE);
        entry.write_to(&mut out);
        Ok(out)
    }

    fn handle_unlink(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, child_host, meta) = self.resolve_existing_child(parent, name)?;
        if meta.is_dir() {
            return Err(ERRNO_EISDIR);
        }
        fs::remove_file(&child_host).map_err(|e| map_io_error(&e))?;
        self.path_to_nodeid.remove(&child_rel);
        Ok(Vec::new())
    }

    fn handle_rmdir(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, child_host, meta) = self.resolve_existing_child(parent, name)?;
        if !meta.is_dir() {
            return Err(ERRNO_ENOTDIR);
        }
        fs::remove_dir(&child_host).map_err(|e| map_io_error(&e))?;
        self.path_to_nodeid.remove(&child_rel);
        Ok(Vec::new())
    }

    fn handle_rename(&mut self, old_parent: u64, body: &[u8], is_v2: bool) -> Result<Vec<u8>, i32> {
        let (new_parent, flags, names_slice) = if is_v2 {
            let req = FuseRename2In::from_bytes(body).ok_or(ERRNO_EINVAL)?;
            (
                req.newdir,
                req.flags,
                body.get(FuseRename2In::SIZE..).ok_or(ERRNO_EINVAL)?,
            )
        } else {
            let req = FuseRenameIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
            (
                req.newdir,
                0,
                body.get(FuseRenameIn::SIZE..).ok_or(ERRNO_EINVAL)?,
            )
        };

        if (flags & (RENAME_EXCHANGE | RENAME_WHITEOUT)) != 0 {
            return Err(ERRNO_EINVAL);
        }
        if self.is_virtual_root(old_parent) || self.is_virtual_root(new_parent) {
            return Err(ERRNO_EROFS);
        }
        let (old_name, new_name) = extract_two_cstr_names(names_slice)?;
        let (old_rel, old_host, _) = self.resolve_existing_child(old_parent, old_name)?;
        let (new_rel, new_host) = self.resolve_new_child(new_parent, new_name)?;
        if self.multi_roots.is_some() && old_rel.components().next() != new_rel.components().next()
        {
            return Err(ERRNO_EXDEV);
        }

        if (flags & RENAME_NOREPLACE) != 0 && new_host.exists() {
            return Err(ERRNO_EEXIST);
        }
        if let Err(err) = fs::rename(&old_host, &new_host) {
            let replaced = (err.kind() == ErrorKind::AlreadyExists
                || err.kind() == ErrorKind::PermissionDenied)
                && old_host.is_file()
                && new_host.is_file();
            if replaced {
                fs::remove_file(&new_host).map_err(|e| map_io_error(&e))?;
                fs::rename(&old_host, &new_host).map_err(|e| map_io_error(&e))?;
            } else {
                return Err(map_io_error(&err));
            }
        }
        self.remap_renamed_paths(&old_rel, &new_rel);
        Ok(Vec::new())
    }

    fn remap_renamed_paths(&mut self, old_rel: &Path, new_rel: &Path) {
        self.path_to_nodeid.remove(new_rel);
        let mut updates: Vec<(u64, PathBuf, PathBuf)> = Vec::new();
        for (&nid, entry) in &self.inodes {
            if nid == FUSE_ROOT_ID {
                continue;
            }
            if entry.rel_path == old_rel {
                updates.push((nid, entry.rel_path.clone(), new_rel.to_path_buf()));
            } else if let Ok(suffix) = entry.rel_path.strip_prefix(old_rel) {
                updates.push((nid, entry.rel_path.clone(), new_rel.join(suffix)));
            }
        }
        for (nid, prev, next) in updates {
            if self.path_to_nodeid.get(&prev) == Some(&nid) {
                self.path_to_nodeid.remove(&prev);
            }
            if let Some(entry) = self.inodes.get_mut(&nid) {
                entry.rel_path = next.clone();
            }
            self.path_to_nodeid.insert(next, nid);
        }
    }

    fn handle_open(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseOpenIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let (host_path, meta, _) = self.resolve_inode_path(nodeid)?;
        if meta.is_dir() {
            return Err(ERRNO_EISDIR);
        }
        let trunc = (req.flags & LINUX_O_TRUNC) != 0;
        let force_read_for_writeback = self.cache_mode == FsCacheMode::Always;
        let file = open_host_file(
            &host_path,
            req.flags,
            false,
            false,
            trunc,
            force_read_for_writeback,
        )?;
        let fh = self.alloc_fh();
        self.file_handles.insert(fh, FileHandle { file, nodeid });

        let open_out = FuseOpenOut {
            fh,
            open_flags: self.cache_mode.file_open_flags(),
            backing_id: 0,
        };
        let mut out = Vec::with_capacity(FuseOpenOut::SIZE);
        open_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_create(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseCreateIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let name = extract_cstr_name(body.get(FuseCreateIn::SIZE..).ok_or(ERRNO_EINVAL)?)?;
        let (child_rel, child_host) = self.resolve_new_child(parent, name)?;

        let excl = (req.flags & LINUX_O_EXCL) != 0;
        let trunc = (req.flags & LINUX_O_TRUNC) != 0;
        let file = open_host_file(&child_host, req.flags, true, excl, trunc, true)?;
        let meta = file.metadata().map_err(|e| map_io_error(&e))?;

        let mode_bits = Some((req.mode & !req.umask) & 0o7777);
        let (nodeid, generation, mode_override) = self.get_or_insert_inode(&child_rel, mode_bits);
        let fh = self.alloc_fh();
        self.file_handles.insert(fh, FileHandle { file, nodeid });

        let entry = self.build_entry_out(nodeid, generation, &meta, mode_override);
        let open_out = FuseOpenOut {
            fh,
            open_flags: self.cache_mode.file_open_flags(),
            backing_id: 0,
        };
        let mut out = Vec::with_capacity(FuseEntryOut::SIZE + FuseOpenOut::SIZE);
        entry.write_to(&mut out);
        open_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_read(&mut self, body: &[u8], max_payload: usize) -> Result<Vec<u8>, i32> {
        let req = FuseReadIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let handle = self.file_handles.get_mut(&req.fh).ok_or(ERRNO_EBADF)?;
        let cap = (req.size as usize).min(max_payload);
        handle
            .file
            .seek(SeekFrom::Start(req.offset))
            .map_err(|e| map_io_error(&e))?;

        let mut buf = vec![0u8; cap];
        let mut total = 0usize;
        while total < cap {
            match handle.file.read(&mut buf[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(map_io_error(&e)),
            }
        }
        buf.truncate(total);
        self.local_stats.bytes_read += total as u64;
        Ok(buf)
    }

    fn handle_write(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseWriteIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let payload = body.get(FuseWriteIn::SIZE..).ok_or(ERRNO_EINVAL)?;
        let write_len = (req.size as usize).min(payload.len());
        let data = &payload[..write_len];

        let handle = self.file_handles.get_mut(&req.fh).ok_or(ERRNO_EBADF)?;
        handle
            .file
            .seek(SeekFrom::Start(req.offset))
            .map_err(|e| map_io_error(&e))?;
        handle.file.write_all(data).map_err(|e| map_io_error(&e))?;
        self.local_stats.bytes_written += write_len as u64;

        let write_out = FuseWriteOut {
            size: write_len as u32,
            padding: 0,
        };
        let mut out = Vec::with_capacity(FuseWriteOut::SIZE);
        write_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_statfs() -> Vec<u8> {
        let statfs = FuseStatfsOut {
            st: FuseKstatfs {
                blocks: 1_048_576,
                bfree: 524_288,
                bavail: 524_288,
                files: 1_048_576,
                ffree: 524_288,
                bsize: 4096,
                namelen: 255,
                frsize: 4096,
                padding: 0,
                spare: [0; 6],
            },
        };
        let mut out = Vec::with_capacity(FuseStatfsOut::SIZE);
        statfs.write_to(&mut out);
        out
    }

    fn handle_release(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseReleaseIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let _closed = self.file_handles.remove(&req.fh);
        Ok(Vec::new())
    }

    fn handle_flush(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseFlushIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        if let Some(handle) = self.file_handles.get_mut(&req.fh) {
            let _nodeid = handle.nodeid;
            handle.file.flush().map_err(|e| map_io_error(&e))?;
        }
        Ok(Vec::new())
    }

    fn handle_fsync(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseFsyncIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        if let Some(handle) = self.file_handles.get(&req.fh) {
            let res = if (req.fsync_flags & 1) != 0 {
                handle.file.sync_data()
            } else {
                handle.file.sync_all()
            };
            res.map_err(|e| map_io_error(&e))?;
        }
        Ok(Vec::new())
    }

    fn handle_opendir(&mut self, nodeid: u64) -> Result<Vec<u8>, i32> {
        if let Some(roots) = self.multi_roots.as_ref() {
            if nodeid == FUSE_ROOT_ID {
                let mut entries = vec![
                    DirEntrySnapshot {
                        ino: FUSE_ROOT_ID,
                        typ: DT_DIR,
                        name: b".".to_vec(),
                    },
                    DirEntrySnapshot {
                        ino: FUSE_ROOT_ID,
                        typ: DT_DIR,
                        name: b"..".to_vec(),
                    },
                ];
                let mut synthetic_ino = 0x1000_0000u64;
                for name in roots.keys() {
                    let child_rel = PathBuf::from(name);
                    let ino = self
                        .path_to_nodeid
                        .get(&child_rel)
                        .copied()
                        .unwrap_or_else(|| {
                            synthetic_ino += 1;
                            synthetic_ino
                        });
                    entries.push(DirEntrySnapshot {
                        ino,
                        typ: DT_DIR,
                        name: name.as_bytes().to_vec(),
                    });
                }
                let fh = self.alloc_fh();
                self.dir_handles.insert(fh, DirHandle { entries });
                let open_out = FuseOpenOut {
                    fh,
                    open_flags: self.cache_mode.dir_open_flags(),
                    backing_id: 0,
                };
                let mut out = Vec::with_capacity(FuseOpenOut::SIZE);
                open_out.write_to(&mut out);
                return Ok(out);
            }
        }
        let (dir_host, meta, _) = self.resolve_inode_path(nodeid)?;
        if !meta.is_dir() {
            return Err(ERRNO_ENOTDIR);
        }
        let dir_rel = self
            .inodes
            .get(&nodeid)
            .map(|e| e.rel_path.clone())
            .ok_or(ERRNO_ENOENT)?;
        let parent_ino = dir_rel
            .parent()
            .and_then(|p| self.path_to_nodeid.get(p).copied())
            .unwrap_or(FUSE_ROOT_ID);
        let root_for_dir = self.split_multi_rel(&dir_rel)?.0.to_path_buf();

        let mut entries = vec![
            DirEntrySnapshot {
                ino: nodeid,
                typ: DT_DIR,
                name: b".".to_vec(),
            },
            DirEntrySnapshot {
                ino: parent_ino,
                typ: DT_DIR,
                name: b"..".to_vec(),
            },
        ];

        let read_dir = fs::read_dir(&dir_host).map_err(|e| map_io_error(&e))?;
        let mut synthetic_ino = 0x1000_0000u64;
        for item in read_dir {
            let Ok(de) = item else {
                continue;
            };
            let Some(name_str) = de.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if validate_component(&name_str).is_err() {
                continue;
            }
            let child_host = de.path();
            let Ok((_, child_meta)) = verify_confined_existing(&root_for_dir, &child_host) else {
                continue;
            };
            let typ = if child_meta.is_dir() {
                DT_DIR
            } else if child_meta.is_file() {
                DT_REG
            } else {
                DT_UNKNOWN
            };
            let child_rel = dir_rel.join(&name_str);
            let ino = self
                .path_to_nodeid
                .get(&child_rel)
                .copied()
                .unwrap_or_else(|| {
                    synthetic_ino += 1;
                    synthetic_ino
                });
            entries.push(DirEntrySnapshot {
                ino,
                typ,
                name: name_str.into_bytes(),
            });
        }

        let fh = self.alloc_fh();
        self.dir_handles.insert(fh, DirHandle { entries });
        let open_out = FuseOpenOut {
            fh,
            open_flags: self.cache_mode.dir_open_flags(),
            backing_id: 0,
        };
        let mut out = Vec::with_capacity(FuseOpenOut::SIZE);
        open_out.write_to(&mut out);
        Ok(out)
    }

    fn handle_readdir(&self, body: &[u8], max_payload: usize) -> Result<Vec<u8>, i32> {
        let req = FuseReadIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let dh = self.dir_handles.get(&req.fh).ok_or(ERRNO_EBADF)?;
        let cap = (req.size as usize).min(max_payload);
        let start = usize::try_from(req.offset).unwrap_or(dh.entries.len());

        let mut out = Vec::new();
        for (idx, entry) in dh.entries.iter().enumerate().skip(start) {
            let rec_len = FuseDirentHeader::aligned_record_len(entry.name.len());
            if out.len() + rec_len > cap {
                break;
            }
            let hdr = FuseDirentHeader {
                ino: entry.ino,
                off: (idx + 1) as u64,
                namelen: entry.name.len() as u32,
                typ: entry.typ,
            };
            hdr.write_entry_to(&entry.name, &mut out);
        }
        Ok(out)
    }

    fn handle_releasedir(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseReleaseIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let _closed = self.dir_handles.remove(&req.fh);
        Ok(Vec::new())
    }

    fn handle_access(&self, nodeid: u64) -> Result<Vec<u8>, i32> {
        if self.is_virtual_root(nodeid) {
            return Ok(Vec::new());
        }
        let _ = self.resolve_inode_path(nodeid)?;
        Ok(Vec::new())
    }

    fn handle_destroy(&mut self) -> Result<Vec<u8>, i32> {
        self.file_handles.clear();
        self.dir_handles.clear();
        self.sync_stats();
        Ok(Vec::new())
    }

    fn alloc_fh(&mut self) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.wrapping_add(1).max(1);
        fh
    }

    fn get_or_insert_inode(
        &mut self,
        rel_path: &Path,
        mode_bits: Option<u32>,
    ) -> (u64, u64, Option<u32>) {
        if let Some(&existing) = self.path_to_nodeid.get(rel_path) {
            if let Some(entry) = self.inodes.get_mut(&existing) {
                entry.nlookup = entry.nlookup.saturating_add(1);
                if mode_bits.is_some() {
                    entry.mode_override = mode_bits;
                }
                return (existing, entry.generation, entry.mode_override);
            }
        }
        let nid = self.next_nodeid;
        self.next_nodeid += 1;
        let gen = self.next_generation;
        self.next_generation += 1;
        self.inodes.insert(
            nid,
            InodeEntry {
                rel_path: rel_path.to_path_buf(),
                generation: gen,
                nlookup: 1,
                mode_override: mode_bits,
            },
        );
        self.path_to_nodeid.insert(rel_path.to_path_buf(), nid);
        (nid, gen, mode_bits)
    }

    fn build_entry_out(
        &self,
        nodeid: u64,
        generation: u64,
        meta: &Metadata,
        mode_override: Option<u32>,
    ) -> FuseEntryOut {
        FuseEntryOut {
            nodeid,
            generation,
            entry_valid: self.cache_mode.entry_valid_sec(),
            attr_valid: self.cache_mode.attr_valid_sec(),
            entry_valid_nsec: 0,
            attr_valid_nsec: 0,
            attr: build_fuse_attr(nodeid, meta, mode_override),
        }
    }

    fn resolve_inode_path(&self, nodeid: u64) -> Result<(PathBuf, Metadata, Option<u32>), i32> {
        if self.is_virtual_root(nodeid) {
            return Err(ERRNO_EISDIR);
        }
        let entry = self.inodes.get(&nodeid).ok_or(ERRNO_ENOENT)?;
        let (root_canon, sub_rel) = self.split_multi_rel(&entry.rel_path)?;
        let candidate = if sub_rel.as_os_str().is_empty() {
            root_canon.to_path_buf()
        } else {
            root_canon.join(&sub_rel)
        };
        let (path, meta) = verify_confined_existing(root_canon, &candidate)?;
        Ok((path, meta, entry.mode_override))
    }

    fn resolve_existing_child(
        &self,
        parent: u64,
        name: &str,
    ) -> Result<(PathBuf, PathBuf, Metadata), i32> {
        validate_component(name)?;
        if let Some(roots) = self.multi_roots.as_ref() {
            if parent == FUSE_ROOT_ID {
                let target_root = roots.get(name).ok_or(ERRNO_ENOENT)?;
                let meta = fs::metadata(target_root).map_err(|e| map_io_error(&e))?;
                return Ok((PathBuf::from(name), target_root.clone(), meta));
            }
        }
        let parent_entry = self.inodes.get(&parent).ok_or(ERRNO_ENOENT)?;
        let (root_canon, parent_sub) = self.split_multi_rel(&parent_entry.rel_path)?;
        let parent_path = if parent_sub.as_os_str().is_empty() {
            root_canon.to_path_buf()
        } else {
            root_canon.join(&parent_sub)
        };
        let child_host = parent_path.join(name);
        let (resolved, meta) = verify_confined_existing(root_canon, &child_host)?;
        let child_rel = parent_entry.rel_path.join(name);
        Ok((child_rel, resolved, meta))
    }

    fn resolve_new_child(&self, parent: u64, name: &str) -> Result<(PathBuf, PathBuf), i32> {
        validate_component(name)?;
        if self.is_virtual_root(parent) {
            return Err(ERRNO_EROFS);
        }
        let parent_entry = self.inodes.get(&parent).ok_or(ERRNO_ENOENT)?;
        let (root_canon, parent_sub) = self.split_multi_rel(&parent_entry.rel_path)?;
        let parent_path = if parent_sub.as_os_str().is_empty() {
            root_canon.to_path_buf()
        } else {
            root_canon.join(&parent_sub)
        };
        let (parent_safe, _) = verify_confined_existing(root_canon, &parent_path)?;
        let child_host = parent_safe.join(name);
        if let Ok(sm) = fs::symlink_metadata(&child_host) {
            if sm.file_type().is_symlink() {
                let target = fs::canonicalize(&child_host).map_err(|_| ERRNO_EACCES)?;
                if !target.starts_with(root_canon) {
                    return Err(ERRNO_EACCES);
                }
            }
        }
        let child_rel = parent_entry.rel_path.join(name);
        Ok((child_rel, child_host))
    }
}

impl Drop for VirtioFs {
    fn drop(&mut self) {
        self.sync_stats();
    }
}

impl MmioDevice for VirtioFs {
    fn name(&self) -> &'static str {
        "virtio-fs"
    }

    fn mmio_read(
        &mut self,
        offset: u32,
        size: usize,
        data: &mut [u8; 8],
        _ram: &mut PageBuffer,
    ) -> IrqAction {
        if offset >= 0x100 {
            self.transport.total_reads += 1;
            let cfg = self.config_space();
            read_config_bytes(&cfg, (offset - 0x100) as usize, size, data);
        } else {
            let val = self.transport.read_common_u32(offset);
            write_le_u32_to_slice(val, size, data);
        }
        IrqAction::None
    }

    fn mmio_write(
        &mut self,
        offset: u32,
        size: usize,
        data: &[u8; 8],
        ram: &mut PageBuffer,
    ) -> IrqAction {
        if offset >= 0x100 {
            self.transport.total_writes += 1;
            return IrqAction::None;
        }
        let val = read_le_u32_from_slice(data, size);
        let (notify_q, irq) = self.transport.write_common_u32(offset, val);
        if let Some(q_idx) = notify_q {
            return self.process_queue(q_idx, ram);
        }
        if offset == 0x070 {
            self.sync_stats();
        }
        irq
    }
}

/// Validates a single FUSE path component, rejecting `..`, `.`, slashes, NUL, drive letters, and ADS.
pub fn validate_component(name: &str) -> Result<(), i32> {
    if name.is_empty() {
        return Err(ERRNO_EINVAL);
    }
    if name == "." || name == ".." {
        return Err(ERRNO_EACCES);
    }
    if name.bytes().any(|b| matches!(b, 0 | b'/' | b'\\' | b':')) {
        return Err(ERRNO_EACCES);
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(ERRNO_EACCES),
    }
}

fn verify_confined_existing(
    root_canon: &Path,
    candidate: &Path,
) -> Result<(PathBuf, Metadata), i32> {
    if !candidate.starts_with(root_canon) {
        return Err(ERRNO_EACCES);
    }
    let sm = fs::symlink_metadata(candidate).map_err(|e| map_io_error(&e))?;
    if sm.file_type().is_symlink() {
        let target = fs::canonicalize(candidate).map_err(|_| ERRNO_EACCES)?;
        if !target.starts_with(root_canon) {
            return Err(ERRNO_EACCES);
        }
        let target_meta = fs::metadata(&target).map_err(|e| map_io_error(&e))?;
        return Ok((target, target_meta));
    }
    Ok((candidate.to_path_buf(), sm))
}

fn extract_cstr_name(buf: &[u8]) -> Result<&str, i32> {
    let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = std::str::from_utf8(&buf[..nul_pos]).map_err(|_| ERRNO_EINVAL)?;
    validate_component(name)?;
    Ok(name)
}

fn extract_two_cstr_names(buf: &[u8]) -> Result<(&str, &str), i32> {
    let first_nul = buf.iter().position(|&b| b == 0).ok_or(ERRNO_EINVAL)?;
    let first = std::str::from_utf8(&buf[..first_nul]).map_err(|_| ERRNO_EINVAL)?;
    let rest = buf.get(first_nul + 1..).ok_or(ERRNO_EINVAL)?;
    let second_nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let second = std::str::from_utf8(&rest[..second_nul]).map_err(|_| ERRNO_EINVAL)?;
    validate_component(first)?;
    validate_component(second)?;
    Ok((first, second))
}

fn open_host_file(
    path: &Path,
    linux_flags: u32,
    create: bool,
    excl: bool,
    trunc: bool,
    force_read_for_writeback: bool,
) -> Result<File, i32> {
    let acc = linux_flags & LINUX_O_ACCMODE;
    let want_write = acc == LINUX_O_WRONLY || acc == LINUX_O_RDWR || create;
    let want_read = acc == LINUX_O_RDONLY
        || acc == LINUX_O_RDWR
        || create
        || (force_read_for_writeback && want_write);

    let mut opts = OpenOptions::new();
    opts.read(want_read).write(want_write);
    if excl {
        opts.create_new(true);
    } else if create {
        opts.create(true);
    }
    if trunc && want_write {
        opts.truncate(true);
    }
    #[cfg(windows)]
    {
        opts.share_mode(FILE_SHARE_ALL);
    }
    opts.open(path).map_err(|e| map_io_error(&e))
}

fn system_time_to_unix(st: Result<std::time::SystemTime, std::io::Error>) -> (u64, u32) {
    match st.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
        Some(d) => (d.as_secs(), d.subsec_nanos()),
        None => (0, 0),
    }
}

fn build_fuse_attr(nodeid: u64, meta: &Metadata, mode_override: Option<u32>) -> FuseAttr {
    let (atime, atimensec) = system_time_to_unix(meta.accessed());
    let (mtime, mtimensec) = system_time_to_unix(meta.modified());
    let (ctime, ctimensec) = system_time_to_unix(meta.created());

    let (file_type, default_perm, nlink, size) = if meta.is_dir() {
        (S_IFDIR, 0o755, 2, 4096)
    } else {
        let perm = if meta.permissions().readonly() {
            0o555
        } else {
            0o755
        };
        (S_IFREG, perm, 1, meta.len())
    };
    let perm = mode_override.unwrap_or(default_perm) & 0o7777;
    FuseAttr {
        ino: nodeid,
        size,
        blocks: size.div_ceil(512),
        atime,
        mtime,
        ctime,
        atimensec,
        mtimensec,
        ctimensec,
        mode: file_type | perm,
        nlink,
        uid: 0,
        gid: 0,
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn encode_fuse_reply(unique: u64, result: Result<Vec<u8>, i32>) -> Vec<u8> {
    match result {
        Ok(payload) => {
            let total_len = (FuseOutHeader::SIZE + payload.len()) as u32;
            let mut out = Vec::with_capacity(total_len as usize);
            FuseOutHeader {
                len: total_len,
                error: 0,
                unique,
            }
            .write_to(&mut out);
            out.extend_from_slice(&payload);
            out
        }
        Err(errno) => {
            let mut out = Vec::with_capacity(FuseOutHeader::SIZE);
            FuseOutHeader {
                len: FuseOutHeader::SIZE as u32,
                error: errno,
                unique,
            }
            .write_to(&mut out);
            out
        }
    }
}

fn map_io_error(err: &std::io::Error) -> i32 {
    if let Some(raw) = err.raw_os_error() {
        match raw {
            2 | 3 => return ERRNO_ENOENT,
            5 => return ERRNO_EACCES,
            80 | 183 => return ERRNO_EEXIST,
            112 => return ERRNO_ENOSPC,
            145 => return ERRNO_ENOTEMPTY,
            267 => return ERRNO_ENOTDIR,
            _ => {}
        }
    }
    match err.kind() {
        ErrorKind::NotFound => ERRNO_ENOENT,
        ErrorKind::PermissionDenied => ERRNO_EACCES,
        ErrorKind::AlreadyExists => ERRNO_EEXIST,
        ErrorKind::InvalidInput => ERRNO_EINVAL,
        _ => ERRNO_EIO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("tinbox_vfs_{label}_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_req(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(FuseInHeader::SIZE + body.len());
        FuseInHeader {
            len: (FuseInHeader::SIZE + body.len()) as u32,
            opcode,
            unique,
            nodeid,
            uid: 0,
            gid: 0,
            pid: 1,
            total_extlen: 0,
            padding: 0,
        }
        .write_to(&mut out);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn rejects_path_traversal_and_escape_components() {
        assert_eq!(validate_component(""), Err(ERRNO_EINVAL));
        assert_eq!(validate_component("."), Err(ERRNO_EACCES));
        assert_eq!(validate_component(".."), Err(ERRNO_EACCES));
        assert_eq!(validate_component("../secret"), Err(ERRNO_EACCES));
        assert_eq!(validate_component("a/b"), Err(ERRNO_EACCES));
        assert_eq!(validate_component(r"a\b"), Err(ERRNO_EACCES));
        assert_eq!(validate_component("C:foo"), Err(ERRNO_EACCES));
        assert_eq!(validate_component("file:ads"), Err(ERRNO_EACCES));
        assert_eq!(validate_component("bad\0name"), Err(ERRNO_EACCES));
        assert_eq!(validate_component("valid_file-01.txt"), Ok(()));

        let root = make_temp_dir("escape");
        let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::None).unwrap();

        for bad in [&b"..\0"[..], &b"../etc/passwd\0"[..], &b"C:\\Windows\0"[..]] {
            let req = build_req(FUSE_LOOKUP, 10, FUSE_ROOT_ID, bad);
            let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
            let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
            assert_eq!(hdr.error, ERRNO_EACCES);
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fuse_init_negotiates_protocol_and_disables_readdirplus() {
        let root = make_temp_dir("init");
        let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::Always).unwrap();

        let mut init_body = Vec::new();
        init_body.extend_from_slice(&7u32.to_le_bytes()); // major
        init_body.extend_from_slice(&40u32.to_le_bytes()); // minor
        init_body.extend_from_slice(&262_144u32.to_le_bytes()); // max_readahead
        let offered = FUSE_ASYNC_READ
            | FUSE_ATOMIC_O_TRUNC
            | FUSE_BIG_WRITES
            | FUSE_DO_READDIRPLUS
            | FUSE_MAX_PAGES
            | FUSE_INIT_EXT;
        init_body.extend_from_slice(&offered.to_le_bytes());
        init_body.extend_from_slice(&0u32.to_le_bytes()); // flags2

        let req = build_req(FUSE_INIT, 1, 0, &init_body);
        let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, 0);
        assert_eq!(hdr.len as usize, FuseOutHeader::SIZE + FuseInitOut::SIZE);

        let payload = &rep[FuseOutHeader::SIZE..];
        let major = u32::from_le_bytes(payload[0..4].try_into().unwrap());
        let minor = u32::from_le_bytes(payload[4..8].try_into().unwrap());
        let flags = u32::from_le_bytes(payload[12..16].try_into().unwrap());
        assert_eq!(major, 7);
        assert!(minor >= 31);
        assert_ne!(flags & FUSE_ATOMIC_O_TRUNC, 0);
        assert_ne!(flags & FUSE_MAX_PAGES, 0);
        assert_eq!(flags & FUSE_DO_READDIRPLUS, 0);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fuse_create_write_read_lookup_readdir_and_unlink_roundtrip() {
        let root = make_temp_dir("crud");
        fs::write(root.join("host_in.txt"), b"from-windows").unwrap();
        let (mut vfs, stats) = VirtioFs::new(&root, "hostshare", FsCacheMode::Auto).unwrap();

        // 1. LOOKUP existing host_in.txt
        let req = build_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"host_in.txt\0");
        let rep = vfs.dispatch_fuse_bytes(&req, 4096).unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, 0);
        assert_eq!(hdr.len as usize, FuseOutHeader::SIZE + FuseEntryOut::SIZE);

        // 2. CREATE guest_out.txt
        let mut create_body = Vec::new();
        create_body
            .extend_from_slice(&(LINUX_O_WRONLY | LINUX_O_CREAT | LINUX_O_TRUNC).to_le_bytes());
        create_body.extend_from_slice(&0o644u32.to_le_bytes());
        create_body.extend_from_slice(&0o022u32.to_le_bytes());
        create_body.extend_from_slice(&0u32.to_le_bytes());
        create_body.extend_from_slice(b"guest_out.txt\0");
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_CREATE, 2, FUSE_ROOT_ID, &create_body), 4096)
            .unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, 0);
        assert_eq!(
            hdr.len as usize,
            FuseOutHeader::SIZE + FuseEntryOut::SIZE + FuseOpenOut::SIZE
        );
        let nodeid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let fh = u64::from_le_bytes(
            rep[FuseOutHeader::SIZE + FuseEntryOut::SIZE
                ..FuseOutHeader::SIZE + FuseEntryOut::SIZE + 8]
                .try_into()
                .unwrap(),
        );

        // 3. WRITE payload
        let payload = b"hello-from-guest-fuse";
        let mut wr_body = Vec::new();
        wr_body.extend_from_slice(&fh.to_le_bytes());
        wr_body.extend_from_slice(&0u64.to_le_bytes()); // offset
        wr_body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        wr_body.extend_from_slice(&[0u8; 20]);
        wr_body.extend_from_slice(payload);
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_WRITE, 3, nodeid, &wr_body), 4096)
            .unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, 0);
        let written = u32::from_le_bytes(rep[16..20].try_into().unwrap());
        assert_eq!(written as usize, payload.len());

        // 4. READ payload back via same fh
        let mut rd_body = Vec::new();
        rd_body.extend_from_slice(&fh.to_le_bytes());
        rd_body.extend_from_slice(&0u64.to_le_bytes());
        rd_body.extend_from_slice(&64u32.to_le_bytes());
        rd_body.extend_from_slice(&[0u8; 20]);
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_READ, 4, nodeid, &rd_body), 4096)
            .unwrap();
        let hdr = FuseOutHeader::from_bytes(&rep).unwrap();
        assert_eq!(hdr.error, 0);
        assert_eq!(&rep[FuseOutHeader::SIZE..], payload);

        // 5. RELEASE
        let mut rel_body = Vec::new();
        rel_body.extend_from_slice(&fh.to_le_bytes());
        rel_body.extend_from_slice(&[0u8; 16]);
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_RELEASE, 5, nodeid, &rel_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        assert_eq!(fs::read(root.join("guest_out.txt")).unwrap(), payload);

        // 6. OPENDIR + READDIR + RELEASEDIR
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_OPENDIR, 6, FUSE_ROOT_ID, &[0u8; 8]), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        let dir_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let mut readdir_body = Vec::new();
        readdir_body.extend_from_slice(&dir_fh.to_le_bytes());
        readdir_body.extend_from_slice(&0u64.to_le_bytes()); // offset 0
        readdir_body.extend_from_slice(&4096u32.to_le_bytes());
        readdir_body.extend_from_slice(&[0u8; 20]);
        let rep = vfs
            .dispatch_fuse_bytes(
                &build_req(FUSE_READDIR, 7, FUSE_ROOT_ID, &readdir_body),
                4096,
            )
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        let dir_bytes = &rep[FuseOutHeader::SIZE..];
        let mut names = Vec::new();
        let mut pos = 0usize;
        while pos + FuseDirentHeader::SIZE <= dir_bytes.len() {
            let namelen =
                u32::from_le_bytes(dir_bytes[pos + 16..pos + 20].try_into().unwrap()) as usize;
            let name = std::str::from_utf8(&dir_bytes[pos + 24..pos + 24 + namelen]).unwrap();
            names.push(name.to_owned());
            pos += FuseDirentHeader::aligned_record_len(namelen);
        }
        assert!(names.contains(&".".to_owned()));
        assert!(names.contains(&"..".to_owned()));
        assert!(names.contains(&"host_in.txt".to_owned()));
        assert!(names.contains(&"guest_out.txt".to_owned()));

        let mut reldir_body = Vec::new();
        reldir_body.extend_from_slice(&dir_fh.to_le_bytes());
        reldir_body.extend_from_slice(&[0u8; 16]);
        let rep = vfs
            .dispatch_fuse_bytes(
                &build_req(FUSE_RELEASEDIR, 8, FUSE_ROOT_ID, &reldir_body),
                4096,
            )
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

        // 7. UNLINK guest_out.txt
        let rep = vfs
            .dispatch_fuse_bytes(
                &build_req(FUSE_UNLINK, 9, FUSE_ROOT_ID, b"guest_out.txt\0"),
                4096,
            )
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        assert!(!root.join("guest_out.txt").exists());

        vfs.sync_stats();
        let st = stats.lock().unwrap();
        assert_eq!(st.bytes_written as usize, payload.len());
        assert_eq!(st.bytes_read as usize, payload.len());

        drop(st);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn fuse_mkdir_rename_setattr_forget_and_rmdir() {
        let root = make_temp_dir("ops");
        let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::None).unwrap();

        // MKDIR sub
        let mut mk_body = Vec::new();
        mk_body.extend_from_slice(&0o755u32.to_le_bytes());
        mk_body.extend_from_slice(&0o022u32.to_le_bytes());
        mk_body.extend_from_slice(b"sub\0");
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_MKDIR, 1, FUSE_ROOT_ID, &mk_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        let dir_nid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert!(root.join("sub").is_dir());

        // CREATE sub/a.txt and write 10 bytes, then truncate to 4 bytes via SETATTR
        let mut cr_body = Vec::new();
        cr_body.extend_from_slice(&(LINUX_O_RDWR | LINUX_O_CREAT).to_le_bytes());
        cr_body.extend_from_slice(&0o644u32.to_le_bytes());
        cr_body.extend_from_slice(&0u32.to_le_bytes());
        cr_body.extend_from_slice(&0u32.to_le_bytes());
        cr_body.extend_from_slice(b"a.txt\0");
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_CREATE, 2, dir_nid, &cr_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        let file_nid = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let fh = u64::from_le_bytes(
            rep[FuseOutHeader::SIZE + FuseEntryOut::SIZE
                ..FuseOutHeader::SIZE + FuseEntryOut::SIZE + 8]
                .try_into()
                .unwrap(),
        );

        let mut wr_body = Vec::new();
        wr_body.extend_from_slice(&fh.to_le_bytes());
        wr_body.extend_from_slice(&0u64.to_le_bytes());
        wr_body.extend_from_slice(&10u32.to_le_bytes());
        wr_body.extend_from_slice(&[0u8; 20]);
        wr_body.extend_from_slice(b"0123456789");
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_WRITE, 3, file_nid, &wr_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

        // SETATTR truncate size = 4
        let mut sa_body = vec![0u8; FuseSetattrIn::SIZE];
        sa_body[0..4].copy_from_slice(&(FATTR_SIZE | FATTR_FH).to_le_bytes());
        sa_body[8..16].copy_from_slice(&fh.to_le_bytes());
        sa_body[16..24].copy_from_slice(&4u64.to_le_bytes());
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_SETATTR, 4, file_nid, &sa_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

        let mut rel_body = vec![0u8; FuseReleaseIn::SIZE];
        rel_body[0..8].copy_from_slice(&fh.to_le_bytes());
        let _ = vfs.dispatch_fuse_bytes(&build_req(FUSE_RELEASE, 5, file_nid, &rel_body), 4096);
        assert_eq!(fs::read(root.join("sub").join("a.txt")).unwrap(), b"0123");

        // RENAME2 sub/a.txt -> b.txt at root
        let mut ren_body = Vec::new();
        ren_body.extend_from_slice(&FUSE_ROOT_ID.to_le_bytes());
        ren_body.extend_from_slice(&0u32.to_le_bytes());
        ren_body.extend_from_slice(&0u32.to_le_bytes());
        ren_body.extend_from_slice(b"a.txt\0b.txt\0");
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_RENAME2, 6, dir_nid, &ren_body), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        assert!(root.join("b.txt").is_file());

        // RMDIR sub
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_RMDIR, 7, FUSE_ROOT_ID, b"sub\0"), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);
        assert!(!root.join("sub").exists());

        // FORGET dir_nid (one-way, returns None)
        let forget_rep =
            vfs.dispatch_fuse_bytes(&build_req(FUSE_FORGET, 8, dir_nid, &1u64.to_le_bytes()), 0);
        assert!(forget_rep.is_none());
        assert!(!vfs.inodes.contains_key(&dir_nid));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn virtio_fs_config_space_exposes_tag_and_one_request_queue() {
        let root = make_temp_dir("cfg");
        let (mut vfs, _) = VirtioFs::new(&root, "hostshare", FsCacheMode::Auto).unwrap();
        let mut ram = PageBuffer::allocate(4096).unwrap();

        let mut tag = Vec::new();
        for off in 0..9u32 {
            let mut data = [0u8; 8];
            vfs.mmio_read(0x100 + off, 1, &mut data, &mut ram);
            tag.push(data[0]);
        }
        assert_eq!(&tag, b"hostshare");

        let mut qnum = [0u8; 8];
        vfs.mmio_read(0x100 + 36, 4, &mut qnum, &mut ram);
        assert_eq!(u32::from_le_bytes(qnum[0..4].try_into().unwrap()), 1);

        let mut dev_id = [0u8; 8];
        vfs.mmio_read(0x008, 4, &mut dev_id, &mut ram);
        assert_eq!(
            u32::from_le_bytes(dev_id[0..4].try_into().unwrap()),
            VIRTIO_DEVICE_ID_FS
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn virtio_fs_multi_root_exposes_isolated_top_level_mounts() {
        let dir0 = make_temp_dir("multi0");
        let dir1 = make_temp_dir("multi1");
        fs::write(dir0.join("alpha.txt"), b"from-m0").unwrap();
        fs::write(dir1.join("beta.txt"), b"from-m1").unwrap();

        let (mut vfs, _) = VirtioFs::new_multi(
            vec![
                ("m0".to_owned(), dir0.clone()),
                ("m1".to_owned(), dir1.clone()),
            ],
            "hostshare",
            FsCacheMode::Auto,
        )
        .unwrap();

        // Virtual root GETATTR succeeds as read-only dir
        let rep = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_GETATTR, 1, FUSE_ROOT_ID, &[]), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep).unwrap().error, 0);

        // Lookup m0 and m1
        let rep0 = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 2, FUSE_ROOT_ID, b"m0\0"), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep0).unwrap().error, 0);
        let m0_nid = u64::from_le_bytes(rep0[16..24].try_into().unwrap());

        let rep1 = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 3, FUSE_ROOT_ID, b"m1\0"), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&rep1).unwrap().error, 0);
        let m1_nid = u64::from_le_bytes(rep1[16..24].try_into().unwrap());

        // Lookup files inside each mount
        let r_a = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 4, m0_nid, b"alpha.txt\0"), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&r_a).unwrap().error, 0);

        let r_b = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_LOOKUP, 5, m1_nid, b"beta.txt\0"), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&r_b).unwrap().error, 0);

        // Virtual root forbids mkdir directly at root
        let mut mk = Vec::new();
        mk.extend_from_slice(&0o755u32.to_le_bytes());
        mk.extend_from_slice(&0u32.to_le_bytes());
        mk.extend_from_slice(b"nope\0");
        let r_mk = vfs
            .dispatch_fuse_bytes(&build_req(FUSE_MKDIR, 6, FUSE_ROOT_ID, &mk), 4096)
            .unwrap();
        assert_eq!(FuseOutHeader::from_bytes(&r_mk).unwrap().error, ERRNO_EROFS);

        fs::remove_dir_all(&dir0).unwrap();
        fs::remove_dir_all(&dir1).unwrap();
    }
}
