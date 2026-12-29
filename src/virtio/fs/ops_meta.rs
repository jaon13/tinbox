//! FUSE session, metadata, and namespace opcode handlers for [`VirtioFs`].

use std::fs;
use std::io::ErrorKind;

use crate::virtio::fuse_abi::*;

use super::device::VirtioFs;
use super::path::{
    build_fuse_attr, extract_cstr_name, extract_two_cstr_names, map_io_error, open_host_file,
};
use super::{
    FsCacheMode, DEFAULT_MAX_PAGES, DEFAULT_MAX_READAHEAD, DEFAULT_MAX_WRITE, ERRNO_EROFS,
    ERRNO_EXDEV,
};

impl VirtioFs {
    pub(super) fn handle_init(&self, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_forget(&mut self, nodeid: u64, body: &[u8]) {
        if let Some(req) = FuseForgetIn::from_bytes(body) {
            self.forget_inode(nodeid, req.nlookup);
        }
    }

    pub(super) fn handle_batch_forget(&mut self, body: &[u8]) {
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

    pub(super) fn handle_lookup(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, _child_host, meta) = self.resolve_existing_child(parent, name)?;
        let (nodeid, generation, mode_override) = self.get_or_insert_inode(&child_rel, None);
        let entry = self.build_entry_out(nodeid, generation, &meta, mode_override);
        let mut out = Vec::with_capacity(FuseEntryOut::SIZE);
        entry.write_to(&mut out);
        Ok(out)
    }

    pub(super) fn handle_getattr(&self, nodeid: u64, _body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_setattr(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_mkdir(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_unlink(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, child_host, meta) = self.resolve_existing_child(parent, name)?;
        if meta.is_dir() {
            return Err(ERRNO_EISDIR);
        }
        fs::remove_file(&child_host).map_err(|e| map_io_error(&e))?;
        self.path_to_nodeid.remove(&child_rel);
        Ok(Vec::new())
    }

    pub(super) fn handle_rmdir(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
        let name = extract_cstr_name(body)?;
        let (child_rel, child_host, meta) = self.resolve_existing_child(parent, name)?;
        if !meta.is_dir() {
            return Err(ERRNO_ENOTDIR);
        }
        fs::remove_dir(&child_host).map_err(|e| map_io_error(&e))?;
        self.path_to_nodeid.remove(&child_rel);
        Ok(Vec::new())
    }

    pub(super) fn handle_rename(
        &mut self,
        old_parent: u64,
        body: &[u8],
        is_v2: bool,
    ) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_statfs() -> Vec<u8> {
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

    pub(super) fn handle_access(&self, nodeid: u64) -> Result<Vec<u8>, i32> {
        if self.is_virtual_root(nodeid) {
            return Ok(Vec::new());
        }
        let _ = self.resolve_inode_path(nodeid)?;
        Ok(Vec::new())
    }

    pub(super) fn handle_destroy(&mut self) -> Result<Vec<u8>, i32> {
        self.file_handles.clear();
        self.dir_handles.clear();
        self.sync_stats();
        Ok(Vec::new())
    }
}
