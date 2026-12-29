//! FUSE file and directory I/O opcode handlers for [`VirtioFs`].

use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

use crate::virtio::fuse_abi::*;

use super::device::{DirEntrySnapshot, DirHandle, FileHandle, VirtioFs};
use super::path::{
    extract_cstr_name, map_io_error, open_host_file, validate_component, verify_confined_existing,
};
use super::FsCacheMode;

impl VirtioFs {
    pub(super) fn handle_open(&mut self, nodeid: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_create(&mut self, parent: u64, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_read(&mut self, body: &[u8], max_payload: usize) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_write(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_release(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseReleaseIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let _closed = self.file_handles.remove(&req.fh);
        Ok(Vec::new())
    }

    pub(super) fn handle_flush(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseFlushIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        if let Some(handle) = self.file_handles.get_mut(&req.fh) {
            let _nodeid = handle.nodeid;
            handle.file.flush().map_err(|e| map_io_error(&e))?;
        }
        Ok(Vec::new())
    }

    pub(super) fn handle_fsync(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_opendir(&mut self, nodeid: u64) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_readdir(&self, body: &[u8], max_payload: usize) -> Result<Vec<u8>, i32> {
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

    pub(super) fn handle_releasedir(&mut self, body: &[u8]) -> Result<Vec<u8>, i32> {
        let req = FuseReleaseIn::from_bytes(body).ok_or(ERRNO_EINVAL)?;
        let _closed = self.dir_handles.remove(&req.fh);
        Ok(Vec::new())
    }
}
