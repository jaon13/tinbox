//! OCI `.tar` / `.tar.gz` layer decoding, parallel decompression, and whiteout merging.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;

use flate2::bufread::GzDecoder;
use tar::{Archive, EntryType};

use super::vfs::{encode_linux_rdev, normalize_posix_path};
use super::{
    ErofsBuilder, NodeKind, VfsNode, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, WHITEOUT_OPAQUE,
    WHITEOUT_PREFIX,
};

const TAR_READ_BUF_BYTES: usize = 256 * 1024;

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

impl ErofsBuilder {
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
}
