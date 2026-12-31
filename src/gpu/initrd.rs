//! Pure-Rust POSIX `newc` CPIO initramfs builder for the HCS GPU-PV UtilityVM.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::shared_vm::SHARED_VM_GUESTD_FILENAME;

const PASSWD_CONTENT: &[u8] =
    b"root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n";
const GROUP_CONTENT: &[u8] = b"root:x:0:\nnobody:x:65534:\n";
const HOSTS_CONTENT: &[u8] = b"127.0.0.1 localhost\n::1 localhost\n";
const RESOLV_CONTENT: &[u8] = b"nameserver 10.0.0.1\n";

const BASE_DIRS: &[(&str, u32)] = &[
    ("dev", 0o040755),
    ("proc", 0o040755),
    ("sys", 0o040755),
    ("sys/fs", 0o040755),
    ("sys/fs/cgroup", 0o040755),
    ("tmp", 0o041777),
    ("run", 0o040755),
    ("run/tinbox", 0o040755),
    ("run/tinbox/ctrs", 0o040755),
    ("run/tinbox/logs", 0o040755),
    ("etc", 0o040755),
    ("mnt", 0o040755),
    ("mnt/nvlib", 0o040755),
    ("mnt/nvlib_pkg", 0o040755),
    ("mnt/nvlib_merged", 0o040755),
    ("mnt/nvdrivers", 0o040755),
    ("mnt/tinbox-cache", 0o040755),
    ("mnt/scsi", 0o040755),
    ("mnt/host", 0o040755),
    ("root", 0o040700),
];

fn write_pad4<W: Write>(out: &mut W, len: usize) -> Result<(), String> {
    let rem = len % 4;
    if rem != 0 {
        let zeros = [0u8; 4];
        out.write_all(&zeros[..4 - rem])
            .map_err(|e| format!("Failed writing CPIO pad: {e}"))?;
    }
    Ok(())
}

fn write_cpio_entry<W: Write>(
    out: &mut W,
    ino: u32,
    name: &str,
    mode: u32,
    nlink: u32,
    data: &[u8],
) -> Result<(), String> {
    let name_bytes = name.as_bytes();
    let namesize = name_bytes.len() + 1;
    let header = format!(
        "070701{ino:08x}{mode:08x}{:08x}{:08x}{nlink:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{namesize:08x}{:08x}",
        0u32,
        0u32,
        0u32,
        data.len() as u32,
        0u32,
        0u32,
        0u32,
        0u32,
        0u32,
    );
    debug_assert_eq!(header.len(), 110);
    out.write_all(header.as_bytes())
        .map_err(|e| format!("Failed writing CPIO header for '{name}': {e}"))?;
    out.write_all(name_bytes)
        .map_err(|e| format!("Failed writing CPIO name '{name}': {e}"))?;
    out.write_all(&[0u8])
        .map_err(|e| format!("Failed writing CPIO NUL terminator for '{name}': {e}"))?;
    write_pad4(out, 110 + namesize)?;
    if !data.is_empty() {
        out.write_all(data)
            .map_err(|e| format!("Failed writing CPIO data for '{name}': {e}"))?;
        write_pad4(out, data.len())?;
    }
    Ok(())
}

/// Builds an uncompressed POSIX `newc` CPIO initramfs matching WSL2's `initrd.img` format.
pub fn build_initrd_bytes(guestd_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut buf = Vec::with_capacity(guestd_bytes.len() + 4096);
    let mut ino = 1u32;
    for &(dir, mode) in BASE_DIRS {
        write_cpio_entry(&mut buf, ino, dir, mode, 2, &[])?;
        ino += 1;
    }
    write_cpio_entry(&mut buf, ino, "init", 0o100755, 1, guestd_bytes)?;
    ino += 1;
    for (name, content) in [
        ("etc/passwd", PASSWD_CONTENT),
        ("etc/group", GROUP_CONTENT),
        ("etc/hosts", HOSTS_CONTENT),
        ("etc/resolv.conf", RESOLV_CONTENT),
    ] {
        write_cpio_entry(&mut buf, ino, name, 0o100644, 1, content)?;
        ino += 1;
    }
    write_cpio_entry(&mut buf, 0, "TRAILER!!!", 0, 1, &[])?;
    Ok(buf)
}

fn compute_stamp(guestd_bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(guestd_bytes);
    hasher.update(b"\ngpu_vm_initrd_v8_cpio\n");
    format!("{:x}", hasher.finalize())
}

/// Ensures `.cache/gpu_vm_initrd.img` exists and matches `artifacts/tinbox-guestd`.
pub fn ensure_gpu_vm_initrd(engine_root: &Path) -> Result<PathBuf, String> {
    let cache_dir = engine_root.join(".cache");
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("Failed creating cache dir '{}': {e}", cache_dir.display()))?;
    let guestd_path = engine_root
        .join("artifacts")
        .join(SHARED_VM_GUESTD_FILENAME);
    if !guestd_path.is_file() {
        return Err(format!(
            "Guest daemon binary '{}' not found. Build artifacts/tinbox-guestd first.",
            guestd_path.display()
        ));
    }
    let guestd_bytes = fs::read(&guestd_path)
        .map_err(|e| format!("Failed reading '{}': {e}", guestd_path.display()))?;
    let stamp = compute_stamp(&guestd_bytes);
    let initrd_path = cache_dir.join("gpu_vm_initrd.img");
    let sha_path = cache_dir.join("gpu_vm_initrd.sha256");

    if initrd_path.is_file() {
        if let Ok(existing) = fs::read_to_string(&sha_path) {
            if existing.trim() == stamp {
                return Ok(initrd_path);
            }
        }
    }

    let cpio_bytes = build_initrd_bytes(&guestd_bytes)?;
    let tmp_path = cache_dir.join(format!("gpu_vm_initrd.{}.tmp", std::process::id()));
    let mut f = File::create(&tmp_path)
        .map_err(|e| format!("Failed creating '{}': {e}", tmp_path.display()))?;
    f.write_all(&cpio_bytes)
        .map_err(|e| format!("Failed writing '{}': {e}", tmp_path.display()))?;
    f.flush()
        .map_err(|e| format!("Failed flushing '{}': {e}", tmp_path.display()))?;
    drop(f);

    if fs::rename(&tmp_path, &initrd_path).is_err() {
        if initrd_path.exists() {
            if let Err(err) = fs::remove_file(&initrd_path) {
                eprintln!(
                    "Warning: failed removing old initrd '{}': {err}",
                    initrd_path.display()
                );
            }
        }
        fs::rename(&tmp_path, &initrd_path).map_err(|e| {
            format!(
                "Failed moving '{}' to '{}': {e}",
                tmp_path.display(),
                initrd_path.display()
            )
        })?;
    }
    fs::write(&sha_path, format!("{stamp}\n"))
        .map_err(|e| format!("Failed writing '{}': {e}", sha_path.display()))?;
    Ok(initrd_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn builds_valid_raw_newc_cpio_and_caches_by_sha() {
        let raw = build_initrd_bytes(b"#!/bin/sh\necho hi\n").unwrap();
        assert!(raw.starts_with(b"070701"));
        assert!(raw.windows(4).any(|w| w == b"init"));
        assert!(raw.windows(10).any(|w| w == b"TRAILER!!!"));

        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("tinbox_initrd_test_{}_{ns}", std::process::id()));
        fs::create_dir_all(root.join("artifacts")).unwrap();
        let guestd = root.join("artifacts").join(SHARED_VM_GUESTD_FILENAME);
        fs::write(&guestd, b"guestd-v1").unwrap();

        let p1 = ensure_gpu_vm_initrd(&root).unwrap();
        let s1 = fs::read_to_string(root.join(".cache/gpu_vm_initrd.sha256")).unwrap();
        let p2 = ensure_gpu_vm_initrd(&root).unwrap();
        let s2 = fs::read_to_string(root.join(".cache/gpu_vm_initrd.sha256")).unwrap();
        assert_eq!(p1, p2);
        assert_eq!(s1, s2);

        fs::write(&guestd, b"guestd-v2").unwrap();
        let _p3 = ensure_gpu_vm_initrd(&root).unwrap();
        let s3 = fs::read_to_string(root.join(".cache/gpu_vm_initrd.sha256")).unwrap();
        assert_ne!(s1, s3);

        fs::remove_dir_all(&root).unwrap();
    }
}
