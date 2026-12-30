//! Pure-Rust extractor for uncompressed flat 4 KiB-block EROFS images.
//!
//! Used automatically when running on kernels without built-in `erofs`
//! (for example Microsoft's stock WSL2 kernel where `CONFIG_EROFS_FS=m`).

use crate::sys::{hard_link, lchown_path, S_IFBLK, S_IFCHR, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::sys_fs::{chmod_path, mkdir_p, mknod_chr, symlink_force};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};

const EROFS_SUPER_OFFSET: u64 = 1024;
const EROFS_SUPER_MAGIC: u32 = 0xE0F5_E1E2;
const EROFS_ISLOT_SIZE: u64 = 32;
const EROFS_INODE_EXTENDED_SIZE: usize = 64;
const EROFS_DIRENT_SIZE: usize = 12;
const COPY_BUF_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
struct ErofsInode {
    mode: u16,
    size: u64,
    raw_blkaddr: u32,
    uid: u32,
    gid: u32,
}

#[derive(Debug, Clone, Copy)]
struct ErofsSuper {
    blk_size: u64,
    root_nid: u64,
    meta_base: u64,
}

/// Returns `true` if the running Linux kernel advertises built-in or loaded `erofs` support.
pub fn kernel_supports_erofs() -> bool {
    let Ok(text) = fs::read_to_string("/proc/filesystems") else {
        return false;
    };
    text.lines()
        .any(|line| line.trim() == "erofs" || line.ends_with("\terofs"))
}

/// Extracts an uncompressed `EROFS_INODE_FLAT_PLAIN` image created by `tinbox` into `dest_dir`.
pub fn extract_erofs_to_dir(erofs_path: &str, dest_dir: &str) -> Result<(), String> {
    mkdir_p(dest_dir, 0o755)?;
    let mut file = File::open(erofs_path).map_err(|e| format!("open EROFS '{erofs_path}': {e}"))?;
    let sb = read_superblock(&mut file)?;
    let mut visited_files: HashMap<u64, String> = HashMap::new();
    extract_node(&mut file, sb, sb.root_nid, dest_dir, &mut visited_files)
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&buf[off..off + 8]);
    u64::from_le_bytes(b)
}

fn read_superblock(file: &mut File) -> Result<ErofsSuper, String> {
    file.seek(SeekFrom::Start(EROFS_SUPER_OFFSET))
        .map_err(|e| format!("seek EROFS superblock: {e}"))?;
    let mut sb = [0u8; 128];
    file.read_exact(&mut sb)
        .map_err(|e| format!("read EROFS superblock: {e}"))?;
    let magic = read_u32_le(&sb, 0x00);
    if magic != EROFS_SUPER_MAGIC {
        return Err(format!("invalid EROFS magic 0x{magic:08x}"));
    }
    let blkszbits = sb[0x0C];
    if !(9..=20).contains(&blkszbits) {
        return Err(format!("unsupported EROFS blkszbits {blkszbits}"));
    }
    let blk_size = 1u64 << blkszbits;
    let root_nid = u64::from(read_u16_le(&sb, 0x0E));
    let meta_blkaddr = u64::from(read_u32_le(&sb, 0x28));
    Ok(ErofsSuper {
        blk_size,
        root_nid,
        meta_base: meta_blkaddr * blk_size,
    })
}

fn read_inode(file: &mut File, meta_base: u64, nid: u64) -> Result<ErofsInode, String> {
    let off = meta_base
        .checked_add(nid * EROFS_ISLOT_SIZE)
        .ok_or_else(|| format!("EROFS inode offset overflow for nid={nid}"))?;
    file.seek(SeekFrom::Start(off))
        .map_err(|e| format!("seek EROFS inode {nid}: {e}"))?;
    let mut buf = [0u8; EROFS_INODE_EXTENDED_SIZE];
    file.read_exact(&mut buf)
        .map_err(|e| format!("read EROFS inode {nid}: {e}"))?;
    let i_format = read_u16_le(&buf, 0x00);
    if (i_format & 1) == 0 {
        return Err(format!(
            "unsupported compact EROFS inode format for nid={nid}"
        ));
    }
    let datalayout = (i_format >> 1) & 0x7;
    if datalayout != 0 {
        return Err(format!(
            "unsupported EROFS datalayout {datalayout} for nid={nid}"
        ));
    }
    Ok(ErofsInode {
        mode: read_u16_le(&buf, 0x04),
        size: read_u64_le(&buf, 0x08),
        raw_blkaddr: read_u32_le(&buf, 0x10),
        uid: read_u32_le(&buf, 0x18),
        gid: read_u32_le(&buf, 0x1C),
    })
}

fn apply_meta_best_effort(path: &str, mode: u16, uid: u32, gid: u32, is_symlink: bool) {
    if !is_symlink {
        if let Err(e) = chmod_path(path, u32::from(mode & 0o7777)) {
            eprintln!("[guestd] erofs chmod {path}: {e}");
        }
    }
    if let Err(e) = lchown_path(path, uid, gid) {
        eprintln!("[guestd] erofs lchown {path}: {e}");
    }
}

fn extract_node(
    file: &mut File,
    sb: ErofsSuper,
    nid: u64,
    dest_path: &str,
    visited_files: &mut HashMap<u64, String>,
) -> Result<(), String> {
    let inode = read_inode(file, sb.meta_base, nid)?;
    let ftype = u32::from(inode.mode) & S_IFMT;
    match ftype {
        S_IFDIR => extract_dir(file, sb, inode, dest_path, visited_files),
        S_IFREG => extract_file(file, sb, nid, inode, dest_path, visited_files),
        S_IFLNK => extract_symlink(file, sb, inode, dest_path),
        S_IFCHR => {
            let rdev = u64::from(inode.raw_blkaddr);
            let major = ((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff);
            let minor = (rdev & 0xff) | ((rdev >> 12) & !0xff);
            if let Err(e) = mknod_chr(dest_path, u32::from(inode.mode & 0o7777), major, minor) {
                eprintln!("[guestd] erofs mknod chr {dest_path}: {e}");
            }
            Ok(())
        }
        S_IFBLK => Ok(()),
        _ => Ok(()),
    }
}

fn extract_dir(
    file: &mut File,
    sb: ErofsSuper,
    inode: ErofsInode,
    dest_dir: &str,
    visited_files: &mut HashMap<u64, String>,
) -> Result<(), String> {
    mkdir_p(dest_dir, 0o755)?;
    let blk_size = sb.blk_size as usize;
    let total_size = inode.size as usize;
    let mut dir_bytes = vec![0u8; total_size];
    if total_size > 0 {
        let base_off = u64::from(inode.raw_blkaddr) * sb.blk_size;
        file.seek(SeekFrom::Start(base_off))
            .map_err(|e| format!("seek EROFS dir {dest_dir}: {e}"))?;
        file.read_exact(&mut dir_bytes)
            .map_err(|e| format!("read EROFS dir {dest_dir}: {e}"))?;
    }

    let mut children: Vec<(u64, String)> = Vec::new();
    let mut blk_off = 0usize;
    while blk_off < total_size {
        let valid_len = (total_size - blk_off).min(blk_size);
        if valid_len < EROFS_DIRENT_SIZE {
            break;
        }
        let blk = &dir_bytes[blk_off..blk_off + valid_len];
        let first_nameoff = usize::from(read_u16_le(blk, 8));
        if first_nameoff < EROFS_DIRENT_SIZE || first_nameoff > valid_len {
            break;
        }
        let count = first_nameoff / EROFS_DIRENT_SIZE;
        for i in 0..count {
            let d_off = i * EROFS_DIRENT_SIZE;
            let child_nid = read_u64_le(blk, d_off);
            let name_start = usize::from(read_u16_le(blk, d_off + 8));
            let name_end = if i + 1 < count {
                usize::from(read_u16_le(blk, (i + 1) * EROFS_DIRENT_SIZE + 8))
            } else {
                valid_len
            };
            if name_start > name_end || name_end > valid_len {
                continue;
            }
            let raw_name = &blk[name_start..name_end];
            let trimmed = match raw_name.iter().position(|&b| b == 0) {
                Some(pos) => &raw_name[..pos],
                None => raw_name,
            };
            let name = String::from_utf8_lossy(trimmed);
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            children.push((child_nid, name.into_owned()));
        }
        blk_off += blk_size;
    }

    for (child_nid, name) in children {
        let child_path = if dest_dir == "/" {
            format!("/{name}")
        } else {
            format!("{dest_dir}/{name}")
        };
        extract_node(file, sb, child_nid, &child_path, visited_files)?;
    }
    apply_meta_best_effort(dest_dir, inode.mode, inode.uid, inode.gid, false);
    Ok(())
}

fn extract_file(
    file: &mut File,
    sb: ErofsSuper,
    nid: u64,
    inode: ErofsInode,
    dest_path: &str,
    visited_files: &mut HashMap<u64, String>,
) -> Result<(), String> {
    if let Some(prev) = visited_files.get(&nid) {
        if hard_link(prev, dest_path).is_ok() {
            return Ok(());
        }
    }
    let mut out =
        File::create(dest_path).map_err(|e| format!("create extracted file '{dest_path}': {e}"))?;
    let mut remaining = inode.size;
    if remaining > 0 {
        let data_off = u64::from(inode.raw_blkaddr) * sb.blk_size;
        file.seek(SeekFrom::Start(data_off))
            .map_err(|e| format!("seek EROFS file '{dest_path}': {e}"))?;
        let mut buf = [0u8; COPY_BUF_SIZE];
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            let n = file
                .read(&mut buf[..to_read])
                .map_err(|e| format!("read EROFS file '{dest_path}': {e}"))?;
            if n == 0 {
                return Err(format!(
                    "unexpected EOF extracting EROFS file '{dest_path}'"
                ));
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("write extracted file '{dest_path}': {e}"))?;
            remaining -= n as u64;
        }
    }
    drop(out);
    apply_meta_best_effort(dest_path, inode.mode, inode.uid, inode.gid, false);
    visited_files.insert(nid, dest_path.to_owned());
    Ok(())
}

fn extract_symlink(
    file: &mut File,
    sb: ErofsSuper,
    inode: ErofsInode,
    dest_path: &str,
) -> Result<(), String> {
    let mut target_bytes = vec![0u8; inode.size as usize];
    if !target_bytes.is_empty() {
        let data_off = u64::from(inode.raw_blkaddr) * sb.blk_size;
        file.seek(SeekFrom::Start(data_off))
            .map_err(|e| format!("seek EROFS symlink '{dest_path}': {e}"))?;
        file.read_exact(&mut target_bytes)
            .map_err(|e| format!("read EROFS symlink '{dest_path}': {e}"))?;
    }
    let target = String::from_utf8_lossy(&target_bytes);
    if let Err(e) = fs::remove_file(dest_path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("[guestd] erofs unlink before symlink {dest_path}: {e}");
        }
    }
    symlink_force(&target, dest_path)?;
    apply_meta_best_effort(dest_path, inode.mode, inode.uid, inode.gid, true);
    Ok(())
}
