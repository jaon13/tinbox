//! In-memory POSIX VFS node helpers, path normalization, and subtree extraction for `ErofsBuilder`.

use std::collections::BTreeMap;

use super::{
    DirEntryRef, ErofsBuilder, ExtractedEntryKind, ExtractedVfsEntry, NodeKind, VfsNode,
    EROFS_FT_BLKDEV, EROFS_FT_CHRDEV, EROFS_FT_DIR, EROFS_FT_FIFO, EROFS_FT_REG_FILE,
    EROFS_FT_SOCK, EROFS_FT_SYMLINK, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG,
    S_IFSOCK,
};

impl VfsNode {
    pub(super) fn dir(perm: u16, uid: u32, gid: u32, mtime: u64) -> Self {
        Self {
            mode: S_IFDIR | (perm & 0o7777),
            uid,
            gid,
            mtime,
            kind: NodeKind::Dir(BTreeMap::new()),
        }
    }

    pub(super) fn file(perm: u16, uid: u32, gid: u32, mtime: u64, data: Vec<u8>) -> Self {
        Self {
            mode: S_IFREG | (perm & 0o7777),
            uid,
            gid,
            mtime,
            kind: NodeKind::File(data),
        }
    }

    pub(super) fn symlink(uid: u32, gid: u32, mtime: u64, target: Vec<u8>) -> Self {
        Self {
            mode: S_IFLNK | 0o777,
            uid,
            gid,
            mtime,
            kind: NodeKind::Symlink(target),
        }
    }

    pub(super) fn erofs_file_type(&self) -> u8 {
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

impl ErofsBuilder {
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

    pub(super) fn push_node(&mut self, node: VfsNode) -> usize {
        let id = self.nodes.len();
        self.nodes.push(node);
        id
    }

    pub(super) fn insert_child(
        &mut self,
        parent_id: usize,
        name: String,
        child_id: usize,
        layer_idx: usize,
    ) {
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

    pub(super) fn resolve_symlink_to_dir(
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

    pub(super) fn ensure_dir_path(&mut self, parts: &[String], layer_idx: usize) -> usize {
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

    pub(super) fn lookup_path(&self, parts: &[String]) -> Option<usize> {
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
}

pub(super) fn normalize_posix_path(raw: &[u8]) -> Vec<String> {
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

pub(super) fn encode_linux_rdev(major: u32, minor: u32) -> u32 {
    (minor & 0xFF) | (major << 8) | ((minor & !0xFF) << 12)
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
