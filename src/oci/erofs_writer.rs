//! Pure-Rust uncompressed 4 KiB-block Linux `EROFS` image builder (zero WSL dependency).
//!
//! Applies OCI `.tar.gz` layers in order (files, directories, symlinks, hardlinks, device nodes,
//! permissions/uid/gid, `.wh.<name>` and `.wh..wh..opq` whiteouts), injects `/sbin/whpx-ctr-init`
//! and `/etc/whpx-ctr/{config.json,cmd.txt}`, and writes a Linux kernel-spec EROFS filesystem
//! (`magic = 0xE0F5E1E2`, `blkszbits = 12`, extended 64-byte inodes, `EROFS_INODE_FLAT_PLAIN`,
//! globally sorted per-block dirents).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use flate2::bufread::GzDecoder;
use sha2::{Digest, Sha256};
use tar::{Archive, EntryType};

pub const EROFS_SUPER_MAGIC: u32 = 0xE0F5_E1E2;
pub const EROFS_SUPER_OFFSET: usize = 1024;
pub const EROFS_BLOCK_SIZE: usize = 4096;
pub const EROFS_BLKSZBITS: u8 = 12;
pub const EROFS_ISLOT_SIZE: usize = 32;
pub const EROFS_INODE_EXTENDED_SIZE: usize = 64;
pub const EROFS_META_BLKADDR: u32 = 1;
pub const EROFS_ROOT_NID: u16 = 1;

// `i_format` bits: version=1 (extended 64B inode), datalayout=0 (EROFS_INODE_FLAT_PLAIN)
const EROFS_IFORMAT_EXTENDED_PLAIN: u16 = 1;

// POSIX mode type masks
const S_IFMT: u16 = 0o170000;
const S_IFIFO: u16 = 0o010000;
const S_IFCHR: u16 = 0o020000;
const S_IFDIR: u16 = 0o040000;
const S_IFBLK: u16 = 0o060000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;
const S_IFSOCK: u16 = 0o140000;

// EROFS dirent file types
const EROFS_FT_REG_FILE: u8 = 1;
const EROFS_FT_DIR: u8 = 2;
const EROFS_FT_CHRDEV: u8 = 3;
const EROFS_FT_BLKDEV: u8 = 4;
const EROFS_FT_FIFO: u8 = 5;
const EROFS_FT_SOCK: u8 = 6;
const EROFS_FT_SYMLINK: u8 = 7;

const WHITEOUT_PREFIX: &str = ".wh.";
const WHITEOUT_OPAQUE: &str = ".wh..wh..opq";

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
struct DirEntryRef {
    inode_id: usize,
    layer_idx: usize,
}

#[derive(Debug, Clone)]
enum NodeKind {
    Dir(BTreeMap<String, DirEntryRef>),
    File(Vec<u8>),
    Symlink(Vec<u8>),
    Device { rdev: u32 },
    Special,
}

#[derive(Debug, Clone)]
struct VfsNode {
    mode: u16,
    uid: u32,
    gid: u32,
    mtime: u64,
    kind: NodeKind,
}

impl VfsNode {
    fn dir(perm: u16, uid: u32, gid: u32, mtime: u64) -> Self {
        Self {
            mode: S_IFDIR | (perm & 0o7777),
            uid,
            gid,
            mtime,
            kind: NodeKind::Dir(BTreeMap::new()),
        }
    }

    fn file(perm: u16, uid: u32, gid: u32, mtime: u64, data: Vec<u8>) -> Self {
        Self {
            mode: S_IFREG | (perm & 0o7777),
            uid,
            gid,
            mtime,
            kind: NodeKind::File(data),
        }
    }

    fn symlink(uid: u32, gid: u32, mtime: u64, target: Vec<u8>) -> Self {
        Self {
            mode: S_IFLNK | 0o777,
            uid,
            gid,
            mtime,
            kind: NodeKind::Symlink(target),
        }
    }

    fn erofs_file_type(&self) -> u8 {
        match self.mode & S_IFMT {
            S_IFREG => EROFS_FT_REG_FILE,
            S_IFDIR => EROFS_FT_DIR,
            S_IFCHR => EROFS_FT_CHRDEV,
            S_IFBLK => EROFS_FT_BLKDEV,
            S_IFIFO => EROFS_FT_FIFO,
            S_IFSOCK => EROFS_FT_SOCK,
            S_IFLNK => EROFS_FT_SYMLINK,
            _ => EROFS_FT_REG_FILE,
        }
    }
}

const EROFS_WRITE_BUF_BYTES: usize = 4 * 1024 * 1024;
const TAR_READ_BUF_BYTES: usize = 256 * 1024;

/// [`Write`] sink that computes a streaming [`Sha256`] digest in RAM without touching disk.
struct Sha256Sink {
    hasher: Sha256,
}

impl Sha256Sink {
    fn new() -> Self {
        Self {
            hasher: Sha256::new(),
        }
    }

    fn finalize_hex(self) -> String {
        format!("{:x}", self.hasher.finalize())
    }
}

impl Write for Sha256Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum ParsedEntryKind {
    Directory,
    Regular(Vec<u8>),
    Symlink(Vec<u8>),
    Hardlink(Vec<u8>),
    Char { major: u32, minor: u32 },
    Block { major: u32, minor: u32 },
    Fifo,
    OpaqueWhiteout,
    Whiteout(String),
}

struct ParsedTarEntry {
    components: Vec<String>,
    mode: u16,
    uid: u32,
    gid: u32,
    mtime: u64,
    kind: ParsedEntryKind,
}

struct ParsedLayer {
    entries: Vec<ParsedTarEntry>,
}

fn parse_tar_reader<R: Read>(reader: R) -> Result<ParsedLayer, String> {
    let mut archive = Archive::new(reader);
    let entries_iter = archive
        .entries()
        .map_err(|e| format!("Failed to iterate tar entries: {e}"))?;
    let mut entries = Vec::new();

    for entry_res in entries_iter {
        let mut entry = entry_res.map_err(|e| format!("Failed to read tar entry: {e}"))?;
        let etype = entry.header().entry_type();
        if matches!(
            etype,
            EntryType::XHeader
                | EntryType::XGlobalHeader
                | EntryType::GNULongName
                | EntryType::GNULongLink
        ) {
            continue;
        }

        let raw_path = entry.path_bytes();
        let components = normalize_posix_path(&raw_path);
        let mode = entry.header().mode().unwrap_or(0o644) as u16;
        let uid = entry.header().uid().unwrap_or(0) as u32;
        let gid = entry.header().gid().unwrap_or(0) as u32;
        let mtime = entry.header().mtime().unwrap_or(0);

        if components.is_empty() {
            if etype == EntryType::Directory {
                entries.push(ParsedTarEntry {
                    components,
                    mode,
                    uid,
                    gid,
                    mtime,
                    kind: ParsedEntryKind::Directory,
                });
            }
            continue;
        }

        let leaf_name = &components[components.len() - 1];
        if leaf_name == WHITEOUT_OPAQUE {
            entries.push(ParsedTarEntry {
                components,
                mode,
                uid,
                gid,
                mtime,
                kind: ParsedEntryKind::OpaqueWhiteout,
            });
            continue;
        }
        if let Some(target_name) = leaf_name.strip_prefix(WHITEOUT_PREFIX) {
            let target_owned = target_name.to_owned();
            entries.push(ParsedTarEntry {
                components,
                mode,
                uid,
                gid,
                mtime,
                kind: ParsedEntryKind::Whiteout(target_owned),
            });
            continue;
        }

        let kind = match etype {
            EntryType::Directory => ParsedEntryKind::Directory,
            EntryType::Regular | EntryType::Continuous => {
                let size_hint = usize::try_from(entry.size()).unwrap_or(0);
                let data = if size_hint == 0 {
                    Vec::new()
                } else {
                    let mut buf = vec![0u8; size_hint];
                    entry
                        .read_exact(&mut buf)
                        .map_err(|e| format!("Failed reading regular file '{leaf_name}': {e}"))?;
                    buf
                };
                ParsedEntryKind::Regular(data)
            }
            EntryType::Symlink => {
                let target = entry
                    .link_name_bytes()
                    .ok_or_else(|| format!("Symlink '{leaf_name}' missing link target"))?
                    .into_owned();
                ParsedEntryKind::Symlink(target)
            }
            EntryType::Link => {
                let target = entry
                    .link_name_bytes()
                    .ok_or_else(|| format!("Hardlink '{leaf_name}' missing target"))?
                    .into_owned();
                ParsedEntryKind::Hardlink(target)
            }
            EntryType::Char => ParsedEntryKind::Char {
                major: entry.header().device_major().ok().flatten().unwrap_or(0),
                minor: entry.header().device_minor().ok().flatten().unwrap_or(0),
            },
            EntryType::Block => ParsedEntryKind::Block {
                major: entry.header().device_major().ok().flatten().unwrap_or(0),
                minor: entry.header().device_minor().ok().flatten().unwrap_or(0),
            },
            EntryType::Fifo => ParsedEntryKind::Fifo,
            _ => continue,
        };

        entries.push(ParsedTarEntry {
            components,
            mode,
            uid,
            gid,
            mtime,
            kind,
        });
    }

    Ok(ParsedLayer { entries })
}

fn parse_tar_gz_file(path: &Path) -> Result<ParsedLayer, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed to open OCI layer '{}': {e}", path.display()))?;
    let mut magic = [0u8; 4];
    let n = file.read(&mut magic).map_err(|e| {
        format!(
            "Failed to read header of OCI layer '{}': {e}",
            path.display()
        )
    })?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Failed to rewind OCI layer '{}': {e}", path.display()))?;
    let buffered = BufReader::with_capacity(TAR_READ_BUF_BYTES, file);

    if n >= 2 && magic[0] == 0x1F && magic[1] == 0x8B {
        let decoder = GzDecoder::new(buffered);
        let tar_buffered = BufReader::with_capacity(TAR_READ_BUF_BYTES, decoder);
        parse_tar_reader(tar_buffered)
            .map_err(|e| format!("Failed to extract gzip OCI layer '{}': {e}", path.display()))
    } else if n >= 4 && magic == [0x28, 0xB5, 0x2F, 0xFD] {
        Err(format!(
            "OCI layer '{}' is zstd-compressed (magic 28 b5 2f fd), which is not supported in this build",
            path.display()
        ))
    } else {
        parse_tar_reader(buffered)
            .map_err(|e| format!("Failed to extract tar OCI layer '{}': {e}", path.display()))
    }
}

/// In-memory POSIX VFS tree that applies OCI tar layers and serializes to Linux `EROFS`.
#[derive(Debug, Clone)]
pub struct ErofsBuilder {
    nodes: Vec<VfsNode>,
    layer_counter: usize,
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

    /// Applies an OCI layer file from disk (auto-detects gzip vs uncompressed tar;
    /// reports an explicit error if zstd-compressed).
    pub fn apply_tar_gz_file(&mut self, path: &Path) -> Result<(), String> {
        let layer = parse_tar_gz_file(path)?;
        self.apply_parsed_layer(layer)
    }

    /// Decompresses and parses multiple OCI `.tar.gz` layers in parallel across CPU cores
    /// using [`std::thread::scope`], then merges them strictly in OCI order `0..N` to guarantee
    /// a 100% deterministic, bit-identical EROFS tree.
    pub fn apply_tar_gz_files_parallel(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        if paths.len() == 1 {
            return self.apply_tar_gz_file(&paths[0]);
        }

        let worker_count = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .clamp(1, paths.len());
        let next_idx = AtomicUsize::new(0);
        let results: Mutex<Vec<Option<Result<ParsedLayer, String>>>> =
            Mutex::new((0..paths.len()).map(|_| None).collect());

        thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= paths.len() {
                        break;
                    }
                    let parsed = parse_tar_gz_file(&paths[idx]);
                    if let Ok(mut guard) = results.lock() {
                        guard[idx] = Some(parsed);
                    }
                });
            }
        });

        let slots = results
            .into_inner()
            .map_err(|_| "Parallel OCI layer parser lock poisoned".to_owned())?;
        for (idx, slot) in slots.into_iter().enumerate() {
            let layer = slot.ok_or_else(|| {
                format!(
                    "Missing parsed result for OCI layer {} ('{}')",
                    idx,
                    paths[idx].display()
                )
            })??;
            self.apply_parsed_layer(layer)?;
        }
        Ok(())
    }

    fn apply_parsed_layer(&mut self, layer: ParsedLayer) -> Result<(), String> {
        self.layer_counter += 1;
        let layer_idx = self.layer_counter;
        for entry in layer.entries {
            self.apply_parsed_entry(entry, layer_idx)?;
        }
        Ok(())
    }

    fn apply_parsed_entry(
        &mut self,
        entry: ParsedTarEntry,
        layer_idx: usize,
    ) -> Result<(), String> {
        let ParsedTarEntry {
            components,
            mode,
            uid,
            gid,
            mtime,
            kind,
        } = entry;

        if components.is_empty() {
            if matches!(kind, ParsedEntryKind::Directory) {
                self.nodes[0].mode = S_IFDIR | (mode & 0o7777);
                self.nodes[0].uid = uid;
                self.nodes[0].gid = gid;
                self.nodes[0].mtime = mtime;
            }
            return Ok(());
        }

        let (parent_parts, leaf) = components.split_at(components.len() - 1);
        let leaf_name = &leaf[0];
        let parent_id = self.ensure_dir_path(parent_parts, layer_idx);

        match kind {
            ParsedEntryKind::OpaqueWhiteout => {
                if let NodeKind::Dir(children) = &mut self.nodes[parent_id].kind {
                    children.retain(|_, v| v.layer_idx >= layer_idx);
                }
            }
            ParsedEntryKind::Whiteout(target_name) => {
                if let NodeKind::Dir(children) = &mut self.nodes[parent_id].kind {
                    if let Some(existing) = children.get(&target_name) {
                        if existing.layer_idx < layer_idx {
                            children.remove(&target_name);
                        }
                    }
                }
            }
            ParsedEntryKind::Directory => {
                let existing = match &self.nodes[parent_id].kind {
                    NodeKind::Dir(map) => map.get(leaf_name).map(|e| e.inode_id),
                    _ => None,
                };
                if let Some(id) = existing {
                    if matches!(self.nodes[id].kind, NodeKind::Dir(_)) {
                        self.nodes[id].mode = S_IFDIR | (mode & 0o7777);
                        self.nodes[id].uid = uid;
                        self.nodes[id].gid = gid;
                        self.nodes[id].mtime = mtime;
                        if let NodeKind::Dir(map) = &mut self.nodes[parent_id].kind {
                            if let Some(slot) = map.get_mut(leaf_name) {
                                slot.layer_idx = layer_idx;
                            }
                        }
                        return Ok(());
                    }
                    // Preserve Debian/OCI usrmerge directory symlinks (e.g. `/sbin -> usr/sbin`)
                    // when a subsequent layer includes a directory entry for the symlink path.
                    if let Some(target_dir_id) = self.resolve_symlink_to_dir(parent_parts, id, 0) {
                        self.nodes[target_dir_id].mode = S_IFDIR | (mode & 0o7777);
                        self.nodes[target_dir_id].uid = uid;
                        self.nodes[target_dir_id].gid = gid;
                        self.nodes[target_dir_id].mtime = mtime;
                        return Ok(());
                    }
                }
                let dir_id = self.push_node(VfsNode::dir(mode, uid, gid, mtime));
                self.insert_child(parent_id, leaf_name.clone(), dir_id, layer_idx);
            }
            ParsedEntryKind::Regular(data) => {
                let file_id = self.push_node(VfsNode::file(mode, uid, gid, mtime, data));
                self.insert_child(parent_id, leaf_name.clone(), file_id, layer_idx);
            }
            ParsedEntryKind::Symlink(target) => {
                let sym_id = self.push_node(VfsNode::symlink(uid, gid, mtime, target));
                self.insert_child(parent_id, leaf_name.clone(), sym_id, layer_idx);
            }
            ParsedEntryKind::Hardlink(target_bytes) => {
                let target_parts = normalize_posix_path(&target_bytes);
                if let Some(target_id) = self.lookup_path(&target_parts) {
                    self.insert_child(parent_id, leaf_name.clone(), target_id, layer_idx);
                } else {
                    return Err(format!(
                        "Hardlink '{leaf_name}' target '{}' not found in VFS",
                        String::from_utf8_lossy(&target_bytes)
                    ));
                }
            }
            ParsedEntryKind::Char { major, minor } => {
                let dev_id = self.push_node(VfsNode {
                    mode: S_IFCHR | (mode & 0o7777),
                    uid,
                    gid,
                    mtime,
                    kind: NodeKind::Device {
                        rdev: encode_linux_rdev(major, minor),
                    },
                });
                self.insert_child(parent_id, leaf_name.clone(), dev_id, layer_idx);
            }
            ParsedEntryKind::Block { major, minor } => {
                let dev_id = self.push_node(VfsNode {
                    mode: S_IFBLK | (mode & 0o7777),
                    uid,
                    gid,
                    mtime,
                    kind: NodeKind::Device {
                        rdev: encode_linux_rdev(major, minor),
                    },
                });
                self.insert_child(parent_id, leaf_name.clone(), dev_id, layer_idx);
            }
            ParsedEntryKind::Fifo => {
                let fifo_id = self.push_node(VfsNode {
                    mode: S_IFIFO | (mode & 0o7777),
                    uid,
                    gid,
                    mtime,
                    kind: NodeKind::Special,
                });
                self.insert_child(parent_id, leaf_name.clone(), fifo_id, layer_idx);
            }
        }
        Ok(())
    }

    /// Applies an uncompressed tar stream (used both by `.tar.gz` decoder and unit tests).
    pub fn apply_tar_reader<R: Read>(&mut self, reader: R) -> Result<(), String> {
        let layer = parse_tar_reader(reader)?;
        self.apply_parsed_layer(layer)
    }

    /// Ensures a directory path exists (like `mkdir -p`) with `perm`.
    pub fn ensure_directory(&mut self, posix_path: &str, perm: u16) {
        self.layer_counter += 1;
        let layer_idx = self.layer_counter;
        let parts = normalize_posix_path(posix_path.as_bytes());
        let id = self.ensure_dir_path(&parts, layer_idx);
        if id != 0 {
            self.nodes[id].mode = S_IFDIR | (perm & 0o7777);
        }
    }

    /// Injects or overwrites a regular file at `posix_path` with `perm` (e.g. `0o755`).
    pub fn inject_file(
        &mut self,
        posix_path: &str,
        perm: u16,
        content: Vec<u8>,
    ) -> Result<(), String> {
        let parts = normalize_posix_path(posix_path.as_bytes());
        if parts.is_empty() {
            return Err("Cannot inject file at root '/'".to_owned());
        }
        self.layer_counter += 1;
        let layer_idx = self.layer_counter;
        let (parent_parts, leaf) = parts.split_at(parts.len() - 1);
        let parent_id = self.ensure_dir_path(parent_parts, layer_idx);
        let file_id = self.push_node(VfsNode::file(perm, 0, 0, 0, content));
        self.insert_child(parent_id, leaf[0].clone(), file_id, layer_idx);
        Ok(())
    }

    /// Returns `true` if `posix_path` exists in the VFS and resolves to a directory.
    #[must_use]
    pub fn is_directory(&self, posix_path: &str) -> bool {
        let parts = normalize_posix_path(posix_path.as_bytes());
        let Some(id) = self.lookup_path(&parts) else {
            return false;
        };
        if matches!(self.nodes[id].kind, NodeKind::Dir(_)) {
            return true;
        }
        if let Some((_leaf, parent_parts)) = parts.split_last() {
            return self.resolve_symlink_to_dir(parent_parts, id, 0).is_some();
        }
        false
    }

    /// Extracts a file, symlink, or directory subtree rooted at `posix_path`, preserving
    /// POSIX permission bits, `uid`, `gid`, `mtime`, and symlink targets.
    pub fn extract_subtree(&self, posix_path: &str) -> Result<Vec<ExtractedVfsEntry>, String> {
        let parts = normalize_posix_path(posix_path.as_bytes());
        let id = self
            .lookup_path(&parts)
            .ok_or_else(|| format!("Path '{posix_path}' not found in source stage VFS"))?;
        let mut out = Vec::new();
        self.collect_subtree(id, String::new(), &mut out);
        Ok(out)
    }

    fn collect_subtree(&self, node_id: usize, rel_path: String, out: &mut Vec<ExtractedVfsEntry>) {
        let node = &self.nodes[node_id];
        let perm = node.mode & 0o7777;
        match &node.kind {
            NodeKind::Dir(children) => {
                out.push(ExtractedVfsEntry {
                    rel_path: rel_path.clone(),
                    perm,
                    uid: node.uid,
                    gid: node.gid,
                    mtime: node.mtime,
                    kind: ExtractedEntryKind::Dir,
                });
                for (name, child_ref) in children {
                    let child_rel = if rel_path.is_empty() {
                        name.clone()
                    } else {
                        format!("{rel_path}/{name}")
                    };
                    self.collect_subtree(child_ref.inode_id, child_rel, out);
                }
            }
            NodeKind::File(data) => {
                out.push(ExtractedVfsEntry {
                    rel_path,
                    perm,
                    uid: node.uid,
                    gid: node.gid,
                    mtime: node.mtime,
                    kind: ExtractedEntryKind::File(data.clone()),
                });
            }
            NodeKind::Symlink(target) => {
                out.push(ExtractedVfsEntry {
                    rel_path,
                    perm,
                    uid: node.uid,
                    gid: node.gid,
                    mtime: node.mtime,
                    kind: ExtractedEntryKind::Symlink(target.clone()),
                });
            }
            NodeKind::Device { .. } | NodeKind::Special => {}
        }
    }

    /// Ensures standard Linux mountpoint directories (`/proc`, `/sys`, `/dev`, `/tmp`, `/sbin`, `/etc`) exist.
    pub fn ensure_standard_dirs(&mut self) {
        for (path, perm) in [
            ("/proc", 0o755),
            ("/sys", 0o755),
            ("/dev", 0o755),
            ("/tmp", 0o1777),
            ("/sbin", 0o755),
            ("/etc", 0o755),
        ] {
            let parts = normalize_posix_path(path.as_bytes());
            if self.lookup_path(&parts).is_none() {
                self.ensure_directory(path, perm);
            }
        }
    }

    fn push_node(&mut self, node: VfsNode) -> usize {
        let id = self.nodes.len();
        self.nodes.push(node);
        id
    }

    fn insert_child(&mut self, parent_id: usize, name: String, child_id: usize, layer_idx: usize) {
        if let NodeKind::Dir(children) = &mut self.nodes[parent_id].kind {
            children.insert(
                name,
                DirEntryRef {
                    inode_id: child_id,
                    layer_idx,
                },
            );
        }
    }

    fn resolve_symlink_target_parts(parent_path: &[String], target_raw: &[u8]) -> Vec<String> {
        let target_str = String::from_utf8_lossy(target_raw);
        let mut combined: Vec<String> = if target_str.starts_with('/') {
            Vec::new()
        } else {
            parent_path.to_vec()
        };
        for seg in target_str.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                combined.pop();
            } else {
                combined.push(seg.to_owned());
            }
        }
        combined
    }

    fn resolve_symlink_to_dir(
        &self,
        parent_path: &[String],
        node_id: usize,
        depth: usize,
    ) -> Option<usize> {
        if depth >= 16 {
            return None;
        }
        let target = match &self.nodes[node_id].kind {
            NodeKind::Symlink(t) => t.clone(),
            _ => return None,
        };
        let resolved_parts = Self::resolve_symlink_target_parts(parent_path, &target);
        let target_id = self.lookup_path_inner(&resolved_parts, depth + 1)?;
        if matches!(self.nodes[target_id].kind, NodeKind::Dir(_)) {
            Some(target_id)
        } else {
            None
        }
    }

    fn ensure_dir_path(&mut self, parts: &[String], layer_idx: usize) -> usize {
        self.ensure_dir_path_inner(parts, layer_idx, 0)
    }

    fn ensure_dir_path_inner(&mut self, parts: &[String], layer_idx: usize, depth: usize) -> usize {
        let mut cur = 0usize;
        let mut cur_path: Vec<String> = Vec::with_capacity(parts.len());
        for (idx, part) in parts.iter().enumerate() {
            let existing = match &self.nodes[cur].kind {
                NodeKind::Dir(children) => children.get(part).map(|e| e.inode_id),
                _ => None,
            };
            if let Some(id) = existing {
                match &self.nodes[id].kind {
                    NodeKind::Dir(_) => {
                        cur = id;
                        cur_path.push(part.clone());
                        continue;
                    }
                    NodeKind::Symlink(target) if depth < 16 => {
                        // Follow intermediate directory symlinks (e.g. Debian usrmerge `/sbin -> usr/sbin`).
                        let mut next_parts = Self::resolve_symlink_target_parts(&cur_path, target);
                        next_parts.extend(parts[idx + 1..].iter().cloned());
                        return self.ensure_dir_path_inner(&next_parts, layer_idx, depth + 1);
                    }
                    _ => {}
                }
            }
            let new_dir = self.push_node(VfsNode::dir(0o755, 0, 0, 0));
            self.insert_child(cur, part.clone(), new_dir, layer_idx);
            cur = new_dir;
            cur_path.push(part.clone());
        }
        cur
    }

    fn lookup_path(&self, parts: &[String]) -> Option<usize> {
        self.lookup_path_inner(parts, 0)
    }

    fn lookup_path_inner(&self, parts: &[String], depth: usize) -> Option<usize> {
        let mut cur = 0usize;
        let mut cur_path: Vec<String> = Vec::with_capacity(parts.len());
        for (idx, part) in parts.iter().enumerate() {
            let next = match &self.nodes[cur].kind {
                NodeKind::Dir(children) => children.get(part)?.inode_id,
                _ => return None,
            };
            let is_last = idx + 1 == parts.len();
            if !is_last {
                if let NodeKind::Symlink(target) = &self.nodes[next].kind {
                    if depth >= 16 {
                        return None;
                    }
                    let mut next_parts = Self::resolve_symlink_target_parts(&cur_path, target);
                    next_parts.extend(parts[idx + 1..].iter().cloned());
                    return self.lookup_path_inner(&next_parts, depth + 1);
                }
            }
            cur = next;
            cur_path.push(part.clone());
        }
        Some(cur)
    }

    /// Writes the in-memory VFS as a valid uncompressed 4 KiB-block Linux `EROFS` image.
    pub fn write_erofs_file(&self, out_path: &Path) -> Result<ErofsBuildSummary, String> {
        let plan = self.plan_erofs_layout()?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create EROFS output directory: {e}"))?;
        }
        let file = File::create(out_path)
            .map_err(|e| format!("Failed to create EROFS file '{}': {e}", out_path.display()))?;
        let mut writer = BufWriter::with_capacity(EROFS_WRITE_BUF_BYTES, file);
        let summary = self.write_erofs_planned(&plan, &mut writer)?;
        writer
            .flush()
            .map_err(|e| format!("Failed to flush EROFS file '{}': {e}", out_path.display()))?;
        Ok(summary)
    }

    /// Writes the EROFS image using a `4 MiB`-buffered writer while computing its lowercase hex
    /// SHA-256 digest concurrently on a scoped thread (zero redundant NTFS re-read, zero extra
    /// payload copies, and avoiding Windows NTFS `set_len` zero-fill overhead).
    pub fn write_erofs_file_with_sha256(
        &self,
        out_path: &Path,
    ) -> Result<(ErofsBuildSummary, String), String> {
        let plan = self.plan_erofs_layout()?;
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create EROFS output directory: {e}"))?;
        }
        let file = File::create(out_path)
            .map_err(|e| format!("Failed to create EROFS file '{}': {e}", out_path.display()))?;

        let (write_res, hash_res) = thread::scope(|scope| {
            let plan_ref = &plan;
            let hash_handle = scope.spawn(move || -> Result<String, String> {
                let mut hash_buf = BufWriter::with_capacity(256 * 1024, Sha256Sink::new());
                let _summary = self.write_erofs_planned(plan_ref, &mut hash_buf)?;
                let sink = hash_buf
                    .into_inner()
                    .map_err(|e| format!("Failed to flush EROFS SHA-256 buffer: {}", e.error()))?;
                Ok(sink.finalize_hex())
            });

            let mut writer = BufWriter::with_capacity(EROFS_WRITE_BUF_BYTES, file);
            let w_res = self
                .write_erofs_planned(plan_ref, &mut writer)
                .and_then(|s| {
                    writer.flush().map_err(|e| {
                        format!("Failed to flush EROFS file '{}': {e}", out_path.display())
                    })?;
                    Ok(s)
                });

            let h_res = match hash_handle.join() {
                Ok(r) => r,
                Err(_) => Err("EROFS SHA-256 hashing thread panicked".to_owned()),
            };
            (w_res, h_res)
        });

        let summary = write_res?;
        let sha256 = hash_res?;
        Ok((summary, sha256))
    }

    /// Serializes the EROFS image to any [`Write`] sink without duplicating file payloads in RAM.
    pub fn write_erofs_to_writer<W: Write>(
        &self,
        out: &mut W,
    ) -> Result<ErofsBuildSummary, String> {
        let plan = self.plan_erofs_layout()?;
        self.write_erofs_planned(&plan, out)
    }

    fn plan_erofs_layout(&self) -> Result<PlannedErofsLayout, String> {
        let ReachableInodes {
            reachable,
            id_to_nid,
            parent_of,
            link_counts,
        } = self.collect_reachable_inodes();
        let inode_count = reachable.len();

        // Metadata region starts at block 1 (`EROFS_META_BLKADDR = 1`), with a 32-byte leading pad
        // so root inode sits at `nid = 1` (never 0) and each 64-byte extended inode takes 2 slots.
        let meta_bytes = (EROFS_ISLOT_SIZE as u64)
            .checked_add((inode_count as u64) * (EROFS_INODE_EXTENDED_SIZE as u64))
            .ok_or_else(|| "EROFS metadata size overflow".to_owned())?;
        let meta_blocks = u32::try_from(meta_bytes.div_ceil(EROFS_BLOCK_SIZE as u64))
            .map_err(|_| "EROFS metadata block count exceeds u32".to_owned())?;
        let data_start_blk = EROFS_META_BLKADDR
            .checked_add(meta_blocks)
            .ok_or_else(|| "EROFS data_start_blk overflow".to_owned())?;

        let mut next_data_blk = data_start_blk;
        let mut layouts: Vec<NodeDiskLayout> = Vec::with_capacity(inode_count);
        let mut dir_blocks_by_idx: HashMap<usize, Vec<[u8; EROFS_BLOCK_SIZE]>> = HashMap::new();

        for (idx, &old_id) in reachable.iter().enumerate() {
            let node = &self.nodes[old_id];
            let layout = match &node.kind {
                NodeKind::Dir(children) => {
                    let self_nid = id_to_nid[&old_id];
                    let parent_nid = id_to_nid[&parent_of[&old_id]];
                    let (blocks, i_size) = build_directory_blocks(
                        self_nid,
                        parent_nid,
                        children,
                        &self.nodes,
                        &id_to_nid,
                    )?;
                    let blk_count = u32::try_from(blocks.len())
                        .map_err(|_| "Directory block count exceeds u32".to_owned())?;
                    let start_blk = next_data_blk;
                    next_data_blk = next_data_blk
                        .checked_add(blk_count)
                        .ok_or_else(|| "EROFS total block count exceeds u32".to_owned())?;
                    dir_blocks_by_idx.insert(idx, blocks);
                    NodeDiskLayout {
                        i_size,
                        i_u: start_blk,
                    }
                }
                NodeKind::File(bytes) | NodeKind::Symlink(bytes) => {
                    let blk_count = u32::try_from(bytes.len().div_ceil(EROFS_BLOCK_SIZE))
                        .map_err(|_| "File block count exceeds u32".to_owned())?;
                    let start_blk = if blk_count == 0 { 0 } else { next_data_blk };
                    next_data_blk = next_data_blk
                        .checked_add(blk_count)
                        .ok_or_else(|| "EROFS total block count exceeds u32".to_owned())?;
                    NodeDiskLayout {
                        i_size: bytes.len() as u64,
                        i_u: start_blk,
                    }
                }
                NodeKind::Device { rdev } => NodeDiskLayout {
                    i_size: 0,
                    i_u: *rdev,
                },
                NodeKind::Special => NodeDiskLayout { i_size: 0, i_u: 0 },
            };
            layouts.push(layout);
        }

        let total_blocks = next_data_blk;
        let data_blocks = total_blocks - data_start_blk;
        let image_size_bytes = u64::from(total_blocks) * (EROFS_BLOCK_SIZE as u64);

        Ok(PlannedErofsLayout {
            reachable,
            link_counts,
            layouts,
            dir_blocks_by_idx,
            meta_bytes,
            meta_blocks,
            data_blocks,
            total_blocks,
            image_size_bytes,
        })
    }

    fn write_erofs_planned<W: Write>(
        &self,
        plan: &PlannedErofsLayout,
        out: &mut W,
    ) -> Result<ErofsBuildSummary, String> {
        let inode_count = plan.reachable.len();

        // Block 0: 1024-byte pad + 128-byte superblock + zero fill to 4096 bytes
        let mut block0 = [0u8; EROFS_BLOCK_SIZE];
        let sb = build_superblock(plan.total_blocks, inode_count as u64);
        block0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + sb.len()].copy_from_slice(&sb);
        out.write_all(&block0)
            .map_err(|e| format!("Failed writing EROFS superblock block: {e}"))?;

        // Stream metadata blocks (`meta_blkaddr = 1`) with constant memory overhead.
        let lead_pad = [0u8; EROFS_ISLOT_SIZE];
        out.write_all(&lead_pad)
            .map_err(|e| format!("Failed writing EROFS metadata leading pad: {e}"))?;
        for (idx, &old_id) in plan.reachable.iter().enumerate() {
            let node = &self.nodes[old_id];
            let layout = &plan.layouts[idx];
            let nlink = plan.link_counts[&old_id];
            let ino_num =
                u32::try_from(idx + 1).map_err(|_| "EROFS inode number exceeds u32".to_owned())?;
            let inode_bytes =
                encode_extended_inode(node, layout.i_size, layout.i_u, ino_num, nlink);
            out.write_all(&inode_bytes)
                .map_err(|e| format!("Failed writing EROFS inode {ino_num}: {e}"))?;
        }
        let meta_pad_len =
            (plan.meta_blocks as usize) * EROFS_BLOCK_SIZE - (plan.meta_bytes as usize);
        if meta_pad_len > 0 {
            let zero_pad = [0u8; EROFS_BLOCK_SIZE];
            out.write_all(&zero_pad[..meta_pad_len])
                .map_err(|e| format!("Failed writing EROFS metadata tail pad: {e}"))?;
        }

        // Stream data blocks directly without cloning file buffers.
        let zero_block = [0u8; EROFS_BLOCK_SIZE];
        for (idx, &old_id) in plan.reachable.iter().enumerate() {
            match &self.nodes[old_id].kind {
                NodeKind::Dir(_) => {
                    if let Some(blocks) = plan.dir_blocks_by_idx.get(&idx) {
                        for blk in blocks {
                            out.write_all(blk)
                                .map_err(|e| format!("Failed writing EROFS dir block: {e}"))?;
                        }
                    }
                }
                NodeKind::File(bytes) | NodeKind::Symlink(bytes) => {
                    if !bytes.is_empty() {
                        out.write_all(bytes)
                            .map_err(|e| format!("Failed writing EROFS data payload: {e}"))?;
                        let rem = bytes.len() % EROFS_BLOCK_SIZE;
                        if rem != 0 {
                            out.write_all(&zero_block[..EROFS_BLOCK_SIZE - rem])
                                .map_err(|e| format!("Failed writing EROFS block pad: {e}"))?;
                        }
                    }
                }
                NodeKind::Device { .. } | NodeKind::Special => {}
            }
        }

        Ok(ErofsBuildSummary {
            image_size_bytes: plan.image_size_bytes,
            total_blocks: plan.total_blocks,
            inode_count: inode_count as u64,
            meta_blocks: plan.meta_blocks,
            data_blocks: plan.data_blocks,
        })
    }

    fn collect_reachable_inodes(&self) -> ReachableInodes {
        let mut reachable = Vec::new();
        let mut id_to_nid = HashMap::new();
        let mut parent_of = HashMap::new();
        let mut link_counts: HashMap<usize, u32> = HashMap::new();

        // BFS from root (inode 0) so root is always index 0 (`nid = 1`)
        let mut queue = std::collections::VecDeque::new();
        queue.push_back(0usize);
        id_to_nid.insert(0usize, u64::from(EROFS_ROOT_NID));
        parent_of.insert(0usize, 0usize);
        reachable.push(0usize);
        link_counts.insert(0usize, 2);

        while let Some(dir_id) = queue.pop_front() {
            if let NodeKind::Dir(children) = &self.nodes[dir_id].kind {
                let mut subdir_count = 0u32;
                for entry in children.values() {
                    let cid = entry.inode_id;
                    let is_dir = matches!(self.nodes[cid].kind, NodeKind::Dir(_));
                    if is_dir {
                        subdir_count += 1;
                    }
                    if let std::collections::hash_map::Entry::Vacant(slot) = id_to_nid.entry(cid) {
                        let nid = u64::from(EROFS_ROOT_NID) + (reachable.len() as u64) * 2;
                        slot.insert(nid);
                        reachable.push(cid);
                        if is_dir {
                            parent_of.insert(cid, dir_id);
                            queue.push_back(cid);
                        }
                    }
                    if !is_dir {
                        *link_counts.entry(cid).or_insert(0) += 1;
                    }
                }
                link_counts.insert(dir_id, 2 + subdir_count);
            }
        }

        ReachableInodes {
            reachable,
            id_to_nid,
            parent_of,
            link_counts,
        }
    }
}

struct ReachableInodes {
    reachable: Vec<usize>,
    id_to_nid: HashMap<usize, u64>,
    parent_of: HashMap<usize, usize>,
    link_counts: HashMap<usize, u32>,
}

struct NodeDiskLayout {
    i_size: u64,
    i_u: u32,
}

struct PlannedErofsLayout {
    reachable: Vec<usize>,
    link_counts: HashMap<usize, u32>,
    layouts: Vec<NodeDiskLayout>,
    dir_blocks_by_idx: HashMap<usize, Vec<[u8; EROFS_BLOCK_SIZE]>>,
    meta_bytes: u64,
    meta_blocks: u32,
    data_blocks: u32,
    total_blocks: u32,
    image_size_bytes: u64,
}

fn normalize_posix_path(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut parts = Vec::new();
    for seg in text.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
            continue;
        }
        parts.push(seg.to_owned());
    }
    parts
}

fn encode_linux_rdev(major: u32, minor: u32) -> u32 {
    (minor & 0xFF) | (major << 8) | ((minor & !0xFF) << 12)
}

fn build_directory_blocks(
    self_nid: u64,
    parent_nid: u64,
    children: &BTreeMap<String, DirEntryRef>,
    nodes: &[VfsNode],
    id_to_nid: &HashMap<usize, u64>,
) -> Result<(Vec<[u8; EROFS_BLOCK_SIZE]>, u64), String> {
    let mut entries: Vec<(&[u8], u64, u8)> = Vec::with_capacity(children.len() + 2);
    entries.push((b".", self_nid, EROFS_FT_DIR));
    entries.push((b"..", parent_nid, EROFS_FT_DIR));
    for (name, cref) in children {
        let nid = id_to_nid[&cref.inode_id];
        let ftype = nodes[cref.inode_id].erofs_file_type();
        entries.push((name.as_bytes(), nid, ftype));
    }
    entries.sort_by(|a, b| a.0.cmp(b.0));

    let mut blocks = Vec::new();
    let mut idx = 0usize;
    let mut last_block_used = 0usize;

    while idx < entries.len() {
        let start = idx;
        let mut used = 0usize;
        while idx < entries.len() {
            let needed = 12 + entries[idx].0.len();
            if needed > EROFS_BLOCK_SIZE {
                return Err(format!(
                    "Directory entry name length {} exceeds EROFS 4 KiB block capacity",
                    entries[idx].0.len()
                ));
            }
            if used + needed > EROFS_BLOCK_SIZE {
                break;
            }
            used += needed;
            idx += 1;
        }
        let batch = &entries[start..idx];
        let mut blk = [0u8; EROFS_BLOCK_SIZE];
        let mut name_off = (batch.len() * 12) as u16;
        for (i, &(name_bytes, nid, ftype)) in batch.iter().enumerate() {
            let d_off = i * 12;
            blk[d_off..d_off + 8].copy_from_slice(&nid.to_le_bytes());
            blk[d_off + 8..d_off + 10].copy_from_slice(&name_off.to_le_bytes());
            blk[d_off + 10] = ftype;
            blk[d_off + 11] = 0;

            let n_start = usize::from(name_off);
            let n_end = n_start + name_bytes.len();
            blk[n_start..n_end].copy_from_slice(name_bytes);
            name_off = n_end as u16;
        }
        last_block_used = usize::from(name_off);
        blocks.push(blk);
    }

    let i_size = ((blocks.len() - 1) as u64) * (EROFS_BLOCK_SIZE as u64) + (last_block_used as u64);
    Ok((blocks, i_size))
}

fn build_superblock(total_blocks: u32, inode_count: u64) -> [u8; 128] {
    let mut sb = [0u8; 128];
    sb[0x00..0x04].copy_from_slice(&EROFS_SUPER_MAGIC.to_le_bytes());
    // checksum = 0, feature_compat = 0 (no SB_CHKSUM bit set)
    sb[0x0C] = EROFS_BLKSZBITS;
    sb[0x0D] = 0; // sb_extslots
    sb[0x0E..0x10].copy_from_slice(&EROFS_ROOT_NID.to_le_bytes());
    sb[0x10..0x18].copy_from_slice(&inode_count.to_le_bytes());
    sb[0x24..0x28].copy_from_slice(&total_blocks.to_le_bytes());
    sb[0x28..0x2C].copy_from_slice(&EROFS_META_BLKADDR.to_le_bytes());
    sb[0x40..0x48].copy_from_slice(b"whpx-ctr");
    sb
}

fn encode_extended_inode(node: &VfsNode, i_size: u64, i_u: u32, ino: u32, nlink: u32) -> [u8; 64] {
    let mut buf = [0u8; 64];
    buf[0x00..0x02].copy_from_slice(&EROFS_IFORMAT_EXTENDED_PLAIN.to_le_bytes());
    buf[0x02..0x04].copy_from_slice(&0u16.to_le_bytes()); // i_xattr_icount
    buf[0x04..0x06].copy_from_slice(&node.mode.to_le_bytes());
    buf[0x06..0x08].copy_from_slice(&0u16.to_le_bytes());
    buf[0x08..0x10].copy_from_slice(&i_size.to_le_bytes());
    buf[0x10..0x14].copy_from_slice(&i_u.to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&ino.to_le_bytes());
    buf[0x18..0x1C].copy_from_slice(&node.uid.to_le_bytes());
    buf[0x1C..0x20].copy_from_slice(&node.gid.to_le_bytes());
    buf[0x20..0x28].copy_from_slice(&node.mtime.to_le_bytes());
    buf[0x28..0x2C].copy_from_slice(&0u32.to_le_bytes());
    buf[0x2C..0x30].copy_from_slice(&nlink.to_le_bytes());
    buf
}

/// Encodes OCI `ENTRYPOINT` + `CMD` argv as NUL-delimited bytes for `/etc/whpx-ctr/cmd.txt`.
///
/// NUL delimiting matches `load_cmd_file` in guest init and safely preserves multi-line shell
/// scripts inside individual argv entries. Defaults to `["/bin/sh"]` when both slices are empty.
#[must_use]
pub fn encode_cmd_txt(entrypoint: &[String], cmd: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut wrote_any = false;
    for item in entrypoint.iter().chain(cmd.iter()) {
        out.extend_from_slice(item.as_bytes());
        out.push(0);
        wrote_any = true;
    }
    if !wrote_any {
        out.extend_from_slice(b"/bin/sh\0");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tar::{Builder, Header};

    fn tar_add_file(tb: &mut Builder<Vec<u8>>, path: &str, mode: u32, data: &[u8]) {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Regular);
        hdr.set_mode(mode);
        hdr.set_size(data.len() as u64);
        hdr.set_cksum();
        tb.append_data(&mut hdr, path, data).unwrap();
    }

    fn tar_add_dir(tb: &mut Builder<Vec<u8>>, path: &str, mode: u32) {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Directory);
        hdr.set_mode(mode);
        hdr.set_size(0);
        hdr.set_cksum();
        tb.append_data(&mut hdr, path, &[][..]).unwrap();
    }

    fn tar_add_symlink(tb: &mut Builder<Vec<u8>>, path: &str, target: &str) {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Symlink);
        hdr.set_mode(0o777);
        hdr.set_size(0);
        tb.append_link(&mut hdr, path, target).unwrap();
    }

    fn tar_add_hardlink(tb: &mut Builder<Vec<u8>>, path: &str, target: &str) {
        let mut hdr = Header::new_gnu();
        hdr.set_entry_type(EntryType::Link);
        hdr.set_mode(0o755);
        hdr.set_size(0);
        tb.append_link(&mut hdr, path, target).unwrap();
    }

    fn read_dir_entries_from_erofs(img: &[u8], nid: u64) -> Vec<(String, u64, u8)> {
        let inode_off = (EROFS_META_BLKADDR as usize) * EROFS_BLOCK_SIZE + (nid as usize) * 32;
        let i_size = u64::from_le_bytes(img[inode_off + 8..inode_off + 16].try_into().unwrap());
        let raw_blk = u32::from_le_bytes(img[inode_off + 16..inode_off + 20].try_into().unwrap());
        let num_blocks = (i_size as usize).div_ceil(EROFS_BLOCK_SIZE);

        let mut out = Vec::new();
        for b in 0..num_blocks {
            let blk_off = (raw_blk as usize + b) * EROFS_BLOCK_SIZE;
            let blk = &img[blk_off..blk_off + EROFS_BLOCK_SIZE];
            let first_nameoff = u16::from_le_bytes([blk[8], blk[9]]) as usize;
            let count = first_nameoff / 12;
            let max_end = if b + 1 == num_blocks {
                let rem = (i_size as usize) % EROFS_BLOCK_SIZE;
                if rem == 0 {
                    EROFS_BLOCK_SIZE
                } else {
                    rem
                }
            } else {
                EROFS_BLOCK_SIZE
            };
            for i in 0..count {
                let d_off = i * 12;
                let e_nid = u64::from_le_bytes(blk[d_off..d_off + 8].try_into().unwrap());
                let name_start = u16::from_le_bytes([blk[d_off + 8], blk[d_off + 9]]) as usize;
                let ftype = blk[d_off + 10];
                let name_end = if i + 1 < count {
                    u16::from_le_bytes([blk[(i + 1) * 12 + 8], blk[(i + 1) * 12 + 9]]) as usize
                } else {
                    let tail = &blk[name_start..max_end];
                    name_start + tail.iter().position(|&c| c == 0).unwrap_or(tail.len())
                };
                let name = String::from_utf8(blk[name_start..name_end].to_vec()).unwrap();
                out.push((name, e_nid, ftype));
            }
        }
        out
    }

    #[test]
    fn applies_oci_whiteouts_opaque_dirs_symlinks_and_hardlinks() {
        // Layer 1: base files, directory, hardlink, symlink
        let mut l1 = Builder::new(Vec::new());
        tar_add_dir(&mut l1, "etc/", 0o755);
        tar_add_file(&mut l1, "etc/keep.txt", 0o644, b"keep-me");
        tar_add_file(&mut l1, "etc/delete.txt", 0o644, b"remove-me");
        tar_add_dir(&mut l1, "app/", 0o755);
        tar_add_file(&mut l1, "app/old1.txt", 0o644, b"old1");
        tar_add_file(&mut l1, "app/old2.txt", 0o644, b"old2");
        tar_add_file(&mut l1, "bin/busybox", 0o755, b"ELF-BUSYBOX");
        tar_add_hardlink(&mut l1, "bin/sh", "bin/busybox");
        tar_add_symlink(&mut l1, "bin/ash", "busybox");
        let l1_bytes = l1.into_inner().unwrap();

        // Layer 2: delete etc/delete.txt via `.wh.delete.txt`, opaque app/ via `.wh..wh..opq` + new file
        let mut l2 = Builder::new(Vec::new());
        tar_add_file(&mut l2, "etc/.wh.delete.txt", 0o644, &[]);
        tar_add_file(&mut l2, "app/.wh..wh..opq", 0o644, &[]);
        tar_add_file(&mut l2, "app/fresh.txt", 0o644, b"fresh");
        let l2_bytes = l2.into_inner().unwrap();

        let mut builder = ErofsBuilder::new();
        builder.apply_tar_reader(&l1_bytes[..]).unwrap();
        builder.apply_tar_reader(&l2_bytes[..]).unwrap();
        builder
            .inject_file("/sbin/whpx-ctr-init", 0o755, b"INITBIN".to_vec())
            .unwrap();

        let mut img = Vec::new();
        let summary = builder.write_erofs_to_writer(&mut img).unwrap();

        // Verify superblock
        assert_eq!(img.len(), summary.image_size_bytes as usize);
        assert_eq!(img.len() % EROFS_BLOCK_SIZE, 0);
        let magic = u32::from_le_bytes(img[1024..1028].try_into().unwrap());
        assert_eq!(magic, EROFS_SUPER_MAGIC);
        assert_eq!(img[1024 + 0x0C], EROFS_BLKSZBITS);
        let root_nid = u16::from_le_bytes([img[1024 + 0x0E], img[1024 + 0x0F]]);
        assert_eq!(root_nid, EROFS_ROOT_NID);

        // Inspect root entries (strictly sorted)
        let root_entries = read_dir_entries_from_erofs(&img, u64::from(root_nid));
        let root_names: Vec<&str> = root_entries.iter().map(|e| e.0.as_str()).collect();
        assert_eq!(root_names, vec![".", "..", "app", "bin", "etc", "sbin"]);

        // Verify whiteout removed etc/delete.txt while preserving etc/keep.txt
        let etc_nid = root_entries.iter().find(|e| e.0 == "etc").unwrap().1;
        let etc_names: Vec<String> = read_dir_entries_from_erofs(&img, etc_nid)
            .into_iter()
            .map(|e| e.0)
            .collect();
        assert_eq!(etc_names, vec![".", "..", "keep.txt"]);

        // Verify opaque whiteout cleared app/old1 & old2 while keeping app/fresh.txt
        let app_nid = root_entries.iter().find(|e| e.0 == "app").unwrap().1;
        let app_names: Vec<String> = read_dir_entries_from_erofs(&img, app_nid)
            .into_iter()
            .map(|e| e.0)
            .collect();
        assert_eq!(app_names, vec![".", "..", "fresh.txt"]);

        // Verify hardlink shares exact same nid & nlink=2, symlink has FT_SYMLINK and target bytes
        let bin_nid = root_entries.iter().find(|e| e.0 == "bin").unwrap().1;
        let bin_entries = read_dir_entries_from_erofs(&img, bin_nid);
        let bb = bin_entries.iter().find(|e| e.0 == "busybox").unwrap();
        let sh = bin_entries.iter().find(|e| e.0 == "sh").unwrap();
        let ash = bin_entries.iter().find(|e| e.0 == "ash").unwrap();
        assert_eq!(bb.1, sh.1);
        assert_eq!(ash.2, EROFS_FT_SYMLINK);

        let bb_off = EROFS_BLOCK_SIZE + (bb.1 as usize) * 32;
        let bb_nlink = u32::from_le_bytes(img[bb_off + 0x2C..bb_off + 0x30].try_into().unwrap());
        assert_eq!(bb_nlink, 2);

        let ash_off = EROFS_BLOCK_SIZE + (ash.1 as usize) * 32;
        let ash_size = u64::from_le_bytes(img[ash_off + 8..ash_off + 16].try_into().unwrap());
        let ash_blk = u32::from_le_bytes(img[ash_off + 16..ash_off + 20].try_into().unwrap());
        assert_eq!(ash_size, 7);
        assert_eq!(
            &img[(ash_blk as usize) * EROFS_BLOCK_SIZE..(ash_blk as usize) * EROFS_BLOCK_SIZE + 7],
            b"busybox"
        );
    }

    #[test]
    fn multi_block_directory_stays_sorted_and_decodes_cleanly() {
        let mut builder = ErofsBuilder::new();
        for i in 0..250 {
            let path = format!("/many/file_{i:03}_with_a_longer_filename_for_split.txt");
            builder.inject_file(&path, 0o644, b"x".to_vec()).unwrap();
        }
        let mut img = Vec::new();
        builder.write_erofs_to_writer(&mut img).unwrap();
        let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
        let many_nid = root_entries.iter().find(|e| e.0 == "many").unwrap().1;
        let many_entries = read_dir_entries_from_erofs(&img, many_nid);
        assert_eq!(many_entries.len(), 252); // 250 files + "." + ".."
        let mut sorted = many_entries.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
        sorted.sort();
        let actual = many_entries.iter().map(|e| e.0.clone()).collect::<Vec<_>>();
        assert_eq!(actual, sorted);
    }

    #[test]
    fn preserves_usrmerge_directory_symlinks_and_special_mode_bits() {
        let mut l1 = Builder::new(Vec::new());
        tar_add_dir(&mut l1, "usr/", 0o755);
        tar_add_dir(&mut l1, "usr/sbin/", 0o755);
        tar_add_file(&mut l1, "usr/sbin/ldconfig", 0o4755, b"LDCONFIG");
        tar_add_symlink(&mut l1, "sbin", "usr/sbin");
        let long_target =
            "/usr/lib/x86_64-linux-gnu/".to_owned() + &"nested/".repeat(20) + "libfoo.so";
        tar_add_symlink(&mut l1, "usr/libfoo.so", &long_target);
        let l1_bytes = l1.into_inner().unwrap();

        let mut builder = ErofsBuilder::new();
        builder.apply_tar_reader(&l1_bytes[..]).unwrap();
        builder.ensure_standard_dirs();
        builder
            .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
            .unwrap();

        let mut img = Vec::new();
        builder.write_erofs_to_writer(&mut img).unwrap();

        let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
        let sbin = root_entries.iter().find(|e| e.0 == "sbin").unwrap();
        assert_eq!(sbin.2, EROFS_FT_SYMLINK, "/sbin symlink must be preserved");

        let usr_nid = root_entries.iter().find(|e| e.0 == "usr").unwrap().1;
        let usr_entries = read_dir_entries_from_erofs(&img, usr_nid);
        let usr_sbin_nid = usr_entries.iter().find(|e| e.0 == "sbin").unwrap().1;
        let usr_sbin_entries = read_dir_entries_from_erofs(&img, usr_sbin_nid);
        assert!(usr_sbin_entries.iter().any(|e| e.0 == "ldconfig"));
        assert!(usr_sbin_entries.iter().any(|e| e.0 == "whpx-ctr-init"));

        // Verify setuid bit preserved on ldconfig
        let ld = usr_sbin_entries.iter().find(|e| e.0 == "ldconfig").unwrap();
        let ld_off = EROFS_BLOCK_SIZE + (ld.1 as usize) * 32;
        let ld_mode = u16::from_le_bytes([img[ld_off + 4], img[ld_off + 5]]);
        assert_eq!(ld_mode, S_IFREG | 0o4755);
    }

    #[test]
    fn handles_over_33000_inodes_without_u16_nid_overflow() {
        let mut builder = ErofsBuilder::new();
        // 33,000 empty files => 33,002 inodes => max nid = 1 + 33,001 * 2 = 66,003 > u16::MAX (65535)
        for d in 0..33 {
            for f in 0..1000 {
                let path = format!("/d{d:02}/f{f:03}");
                builder.inject_file(&path, 0o644, Vec::new()).unwrap();
            }
        }
        let mut img = Vec::new();
        let summary = builder.write_erofs_to_writer(&mut img).unwrap();
        assert!(summary.inode_count > 33_000);
        assert_eq!(img.len(), summary.image_size_bytes as usize);

        let root_entries = read_dir_entries_from_erofs(&img, u64::from(EROFS_ROOT_NID));
        let d32_nid = root_entries.iter().find(|e| e.0 == "d32").unwrap().1;
        let d32_entries = read_dir_entries_from_erofs(&img, d32_nid);
        let last = d32_entries.iter().find(|e| e.0 == "f999").unwrap();
        assert!(last.1 > u64::from(u16::MAX));
        let last_off = EROFS_BLOCK_SIZE + (last.1 as usize) * 32;
        let last_mode = u16::from_le_bytes([img[last_off + 4], img[last_off + 5]]);
        assert_eq!(last_mode, S_IFREG | 0o644);
    }

    #[test]
    fn extracts_subtree_preserving_mode_uid_gid_and_symlinks() {
        let mut tar_in = Builder::new(Vec::new());
        {
            let mut hdr = Header::new_gnu();
            hdr.set_entry_type(EntryType::Directory);
            hdr.set_mode(0o750);
            hdr.set_uid(1000);
            hdr.set_gid(1001);
            hdr.set_size(0);
            hdr.set_cksum();
            tar_in.append_data(&mut hdr, "out/", &[][..]).unwrap();
        }
        {
            let mut hdr = Header::new_gnu();
            hdr.set_entry_type(EntryType::Regular);
            hdr.set_mode(0o4755);
            hdr.set_uid(65534);
            hdr.set_gid(65534);
            hdr.set_size(9);
            hdr.set_cksum();
            tar_in
                .append_data(&mut hdr, "out/app.bin", &b"ELF-HELLO"[..])
                .unwrap();
        }
        {
            let mut hdr = Header::new_gnu();
            hdr.set_entry_type(EntryType::Symlink);
            hdr.set_mode(0o777);
            hdr.set_uid(1000);
            hdr.set_gid(1001);
            hdr.set_size(0);
            tar_in
                .append_link(&mut hdr, "out/current", "app.bin")
                .unwrap();
        }
        let bytes = tar_in.into_inner().unwrap();

        let mut src = ErofsBuilder::new();
        src.apply_tar_reader(&bytes[..]).unwrap();
        assert!(src.is_directory("/out"));
        assert!(!src.is_directory("/out/app.bin"));

        let extracted = src.extract_subtree("/out").unwrap();
        assert_eq!(extracted.len(), 3);
        assert_eq!(extracted[0].rel_path, "");
        assert_eq!(extracted[0].perm, 0o750);
        assert_eq!(extracted[0].uid, 1000);
        assert_eq!(extracted[0].gid, 1001);
        assert_eq!(extracted[0].kind, ExtractedEntryKind::Dir);

        assert_eq!(extracted[1].rel_path, "app.bin");
        assert_eq!(extracted[1].perm, 0o4755);
        assert_eq!(extracted[1].uid, 65534);
        assert_eq!(extracted[1].gid, 65534);
        assert_eq!(
            extracted[1].kind,
            ExtractedEntryKind::File(b"ELF-HELLO".to_vec())
        );

        assert_eq!(extracted[2].rel_path, "current");
        assert_eq!(extracted[2].uid, 1000);
        assert_eq!(extracted[2].gid, 1001);
        assert_eq!(
            extracted[2].kind,
            ExtractedEntryKind::Symlink(b"app.bin".to_vec())
        );

        let single = src.extract_subtree("/out/app.bin").unwrap();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].rel_path, "");
        assert_eq!(single[0].uid, 65534);
    }

    #[test]
    fn parallel_tar_gz_matches_serial_erofs_sha256_bit_for_bit() {
        use flate2::write::GzEncoder;
        use flate2::Compression;

        let dir =
            std::env::temp_dir().join(format!("whpx_erofs_parallel_parity_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let write_gz_layer = |name: &str, tar_bytes: &[u8]| -> PathBuf {
            let p = dir.join(name);
            let mut enc = GzEncoder::new(File::create(&p).unwrap(), Compression::fast());
            enc.write_all(tar_bytes).unwrap();
            enc.finish().unwrap();
            p
        };

        // Layer 1: base files, usrmerge symlink, hardlink, and a 128 KiB payload
        let mut l1 = Builder::new(Vec::new());
        tar_add_dir(&mut l1, "usr/", 0o755);
        tar_add_dir(&mut l1, "usr/bin/", 0o755);
        tar_add_symlink(&mut l1, "bin", "usr/bin");
        let big_payload = vec![0xA5u8; 128 * 1024 + 137];
        tar_add_file(&mut l1, "usr/bin/app", 0o755, &big_payload);
        tar_add_hardlink(&mut l1, "usr/bin/app-link", "usr/bin/app");
        tar_add_dir(&mut l1, "etc/", 0o755);
        tar_add_file(&mut l1, "etc/old.conf", 0o644, b"old-config");
        tar_add_file(&mut l1, "etc/keep.conf", 0o644, b"keep-config");
        tar_add_dir(&mut l1, "var/", 0o755);
        tar_add_file(&mut l1, "var/stale.txt", 0o644, b"stale");
        let p1 = write_gz_layer("layer1.tar.gz", &l1.into_inner().unwrap());

        // Layer 2: whiteout + overwrite + new file
        let mut l2 = Builder::new(Vec::new());
        tar_add_file(&mut l2, "etc/.wh.old.conf", 0o644, &[]);
        tar_add_file(&mut l2, "etc/keep.conf", 0o640, b"updated-keep-config");
        tar_add_file(&mut l2, "bin/helper", 0o755, b"HELPER-BIN");
        let p2 = write_gz_layer("layer2.tar.gz", &l2.into_inner().unwrap());

        // Layer 3: opaque whiteout on /var + fresh file
        let mut l3 = Builder::new(Vec::new());
        tar_add_file(&mut l3, "var/.wh..wh..opq", 0o644, &[]);
        tar_add_file(&mut l3, "var/fresh.txt", 0o644, b"fresh-var");
        let p3 = write_gz_layer("layer3.tar.gz", &l3.into_inner().unwrap());

        let layer_paths = vec![p1, p2, p3];

        // Serial build
        let mut serial = ErofsBuilder::new();
        for p in &layer_paths {
            serial.apply_tar_gz_file(p).unwrap();
        }
        serial.ensure_standard_dirs();
        serial
            .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
            .unwrap();
        let serial_out = dir.join("serial.erofs");
        let (serial_summary, serial_sha) =
            serial.write_erofs_file_with_sha256(&serial_out).unwrap();

        // Parallel build
        let mut parallel = ErofsBuilder::new();
        parallel.apply_tar_gz_files_parallel(&layer_paths).unwrap();
        parallel.ensure_standard_dirs();
        parallel
            .inject_file("/sbin/whpx-ctr-init", 0o755, b"INIT".to_vec())
            .unwrap();
        let parallel_out = dir.join("parallel.erofs");
        let (parallel_summary, parallel_sha) = parallel
            .write_erofs_file_with_sha256(&parallel_out)
            .unwrap();

        assert_eq!(serial_summary, parallel_summary);
        assert_eq!(serial_sha, parallel_sha);
        let serial_bytes = fs::read(&serial_out).unwrap();
        let parallel_bytes = fs::read(&parallel_out).unwrap();
        assert_eq!(serial_bytes, parallel_bytes);
        let independent_sha = format!("{:x}", Sha256::digest(&parallel_bytes));
        assert_eq!(parallel_sha, independent_sha);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn encodes_cmd_txt_with_nul_delimiters_preserving_newlines() {
        let ep = vec!["/bin/sh".to_owned(), "-c".to_owned()];
        let cmd = vec!["echo line1\necho line2".to_owned()];
        let encoded = encode_cmd_txt(&ep, &cmd);
        assert_eq!(encoded, b"/bin/sh\0-c\0echo line1\necho line2\0");

        assert_eq!(encode_cmd_txt(&[], &[]), b"/bin/sh\0");
    }
}
