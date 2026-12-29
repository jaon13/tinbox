//! Minimal EROFS rootfs builder for the persistent shared OpenVMM VM.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::oci::erofs_writer::ErofsBuilder;
use crate::shared_vm::{fixed_host_drives, SHARED_VM_GUESTD_FILENAME};

const PASSWD_CONTENT: &str =
    "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/:/bin/false\n";
const GROUP_CONTENT: &str = "root:x:0:\nnobody:x:65534:\n";
const HOSTS_CONTENT: &str = "127.0.0.1 localhost\n::1 localhost\n";
const RESOLV_CONTENT: &str = "nameserver 10.0.0.1\n";

/// Computes a deterministic SHA-256 stamp covering `tinbox-guestd` bytes and host drive list.
fn compute_stamp(guestd_bytes: &[u8], drives: &[char]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(guestd_bytes);
    hasher.update(b"\nshared_vm_rootfs_v1\n");
    for d in drives {
        hasher.update([(*d).to_ascii_lowercase() as u8]);
    }
    format!("{:x}", hasher.finalize())
}

/// Ensures `.cache/shared_vm_rootfs.erofs` exists and matches the current `artifacts/tinbox-guestd`
/// binary SHA-256 and fixed Windows drive list.
pub fn ensure_shared_vm_rootfs(engine_root: &Path) -> Result<PathBuf, String> {
    let drives = fixed_host_drives();
    ensure_shared_vm_rootfs_with_drives(engine_root, &drives)
}

/// Builds or reuses `.cache/shared_vm_rootfs.erofs` for an explicit list of host drive letters.
pub fn ensure_shared_vm_rootfs_with_drives(
    engine_root: &Path,
    drives: &[char],
) -> Result<PathBuf, String> {
    let cache_dir = engine_root.join(".cache");
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("Failed to create cache dir '{}': {e}", cache_dir.display()))?;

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
    let mut sorted_drives = drives.to_vec();
    sorted_drives.sort_unstable();
    sorted_drives.dedup();
    let stamp = compute_stamp(&guestd_bytes, &sorted_drives);

    let erofs_path = cache_dir.join("shared_vm_rootfs.erofs");
    let sha_path = cache_dir.join("shared_vm_rootfs.sha256");

    if erofs_path.is_file() {
        if let Ok(existing_stamp) = fs::read_to_string(&sha_path) {
            if existing_stamp.trim() == stamp {
                return Ok(erofs_path);
            }
        }
    }

    let mut builder = ErofsBuilder::new();
    builder.ensure_standard_dirs();
    for (dir, perm) in [
        ("/root", 0o700),
        ("/run", 0o755),
        ("/run/tinbox", 0o755),
        ("/run/tinbox/ctrs", 0o755),
        ("/run/tinbox/logs", 0o755),
        ("/mnt", 0o755),
        ("/mnt/tinbox-cache", 0o755),
        ("/mnt/host", 0o755),
        ("/sys/fs", 0o755),
        ("/sys/fs/cgroup", 0o755),
    ] {
        builder.ensure_directory(dir, perm);
    }
    for letter in &sorted_drives {
        if letter.is_ascii_alphabetic() {
            builder.ensure_directory(&format!("/mnt/host/{}", letter.to_ascii_lowercase()), 0o755);
        }
    }

    builder.inject_file("/sbin/tinbox-guestd", 0o755, guestd_bytes)?;
    builder.inject_file("/etc/passwd", 0o644, PASSWD_CONTENT.as_bytes().to_vec())?;
    builder.inject_file("/etc/group", 0o644, GROUP_CONTENT.as_bytes().to_vec())?;
    builder.inject_file("/etc/hosts", 0o644, HOSTS_CONTENT.as_bytes().to_vec())?;
    builder.inject_file(
        "/etc/resolv.conf",
        0o644,
        RESOLV_CONTENT.as_bytes().to_vec(),
    )?;

    let tmp_path = cache_dir.join(format!("shared_vm_rootfs.{}.tmp", std::process::id()));
    builder.write_erofs_file_with_sha256(&tmp_path)?;

    if fs::rename(&tmp_path, &erofs_path).is_err() {
        if erofs_path.exists() {
            if let Err(err) = fs::remove_file(&erofs_path) {
                eprintln!(
                    "Warning: failed removing old rootfs '{}': {err}",
                    erofs_path.display()
                );
            }
        }
        fs::rename(&tmp_path, &erofs_path).map_err(|e| {
            format!(
                "Failed moving '{}' to '{}': {e}",
                tmp_path.display(),
                erofs_path.display()
            )
        })?;
    }
    fs::write(&sha_path, format!("{stamp}\n"))
        .map_err(|e| format!("Failed writing '{}': {e}", sha_path.display()))?;

    Ok(erofs_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn builds_caches_and_rebuilds_on_guestd_change() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("tinbox_svm_rootfs_{}_{nanos}", std::process::id()));
        let artifacts = root.join("artifacts");
        fs::create_dir_all(&artifacts).unwrap();
        let guestd = artifacts.join(SHARED_VM_GUESTD_FILENAME);
        fs::write(&guestd, b"fake-guestd-v1").unwrap();

        let p1 = ensure_shared_vm_rootfs_with_drives(&root, &['C', 'D']).unwrap();
        assert!(p1.is_file());
        let sha1 = fs::read_to_string(root.join(".cache/shared_vm_rootfs.sha256")).unwrap();

        // Same binary + drives -> cache hit (stamp unchanged)
        let p2 = ensure_shared_vm_rootfs_with_drives(&root, &['D', 'C']).unwrap();
        assert_eq!(p1, p2);
        let sha2 = fs::read_to_string(root.join(".cache/shared_vm_rootfs.sha256")).unwrap();
        assert_eq!(sha1, sha2);

        // Updated binary -> rebuild (stamp changed)
        fs::write(&guestd, b"fake-guestd-v2").unwrap();
        let _p3 = ensure_shared_vm_rootfs_with_drives(&root, &['C', 'D']).unwrap();
        let sha3 = fs::read_to_string(root.join(".cache/shared_vm_rootfs.sha256")).unwrap();
        assert_ne!(sha1, sha3);

        fs::remove_dir_all(&root).unwrap();
    }
}
