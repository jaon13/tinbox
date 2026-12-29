//! VirtIO-FS host path confinement, inode table management, and FUSE encoding helpers.

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use crate::virtio::fuse_abi::*;

use super::device::{InodeEntry, VirtioFs};
use super::FILE_SHARE_ALL;

impl VirtioFs {
    pub(super) fn is_virtual_root(&self, nodeid: u64) -> bool {
        self.multi_roots.is_some() && nodeid == FUSE_ROOT_ID
    }

    pub(super) fn virtual_root_attr(&self) -> FuseAttr {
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

    pub(super) fn split_multi_rel<'a>(
        &'a self,
        rel_path: &Path,
    ) -> Result<(&'a Path, PathBuf), i32> {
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

    pub(super) fn forget_inode(&mut self, nodeid: u64, nlookup: u64) {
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

    pub(super) fn remap_renamed_paths(&mut self, old_rel: &Path, new_rel: &Path) {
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

    pub(super) fn alloc_fh(&mut self) -> u64 {
        let fh = self.next_fh;
        self.next_fh = self.next_fh.wrapping_add(1).max(1);
        fh
    }

    pub(super) fn get_or_insert_inode(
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

    pub(super) fn build_entry_out(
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

    pub(super) fn resolve_inode_path(
        &self,
        nodeid: u64,
    ) -> Result<(PathBuf, Metadata, Option<u32>), i32> {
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

    pub(super) fn resolve_existing_child(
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

    pub(super) fn resolve_new_child(
        &self,
        parent: u64,
        name: &str,
    ) -> Result<(PathBuf, PathBuf), i32> {
        validate_component(name)?;
        if self.is_virtual_root(parent) {
            return Err(super::ERRNO_EROFS);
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

pub(super) fn verify_confined_existing(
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

pub(super) fn extract_cstr_name(buf: &[u8]) -> Result<&str, i32> {
    let nul_pos = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = std::str::from_utf8(&buf[..nul_pos]).map_err(|_| ERRNO_EINVAL)?;
    validate_component(name)?;
    Ok(name)
}

pub(super) fn extract_two_cstr_names(buf: &[u8]) -> Result<(&str, &str), i32> {
    let first_nul = buf.iter().position(|&b| b == 0).ok_or(ERRNO_EINVAL)?;
    let first = std::str::from_utf8(&buf[..first_nul]).map_err(|_| ERRNO_EINVAL)?;
    let rest = buf.get(first_nul + 1..).ok_or(ERRNO_EINVAL)?;
    let second_nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    let second = std::str::from_utf8(&rest[..second_nul]).map_err(|_| ERRNO_EINVAL)?;
    validate_component(first)?;
    validate_component(second)?;
    Ok((first, second))
}

pub(super) fn open_host_file(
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

pub(super) fn build_fuse_attr(
    nodeid: u64,
    meta: &Metadata,
    mode_override: Option<u32>,
) -> FuseAttr {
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

pub(super) fn encode_fuse_reply(unique: u64, result: Result<Vec<u8>, i32>) -> Vec<u8> {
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

pub(super) fn map_io_error(err: &std::io::Error) -> i32 {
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
