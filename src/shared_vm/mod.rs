//! Persistent Shared OpenVMM VM host integration (`tinbox-guestd` over hybrid `AF_UNIX` vsock).

pub mod cli;
pub mod cli_ops;
pub mod client;
pub mod daemon;
pub mod daemon_rpc;
pub mod port_mgr;
pub mod rootfs;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tinbox_proto::{GuestRequest, GuestResponse};

pub use crate::vsock_fwd::connect_vsock_port as vsock_connect;

/// Named pipe used by CLI, GUI, and Docker API to talk to the shared VM host daemon.
pub const SHARED_VM_PIPE: &str = r"\\.\pipe\tinbox_shared_vm";

/// Default kernel image filename preferred for the shared OpenVMM VM.
pub const SHARED_VM_KERNEL_FILENAME: &str = "vmlinux-openvmm-v2.elf";

/// Guest daemon binary filename bundled inside the shared VM rootfs EROFS.
pub const SHARED_VM_GUESTD_FILENAME: &str = "tinbox-guestd";

/// Drive type constant returned by Win32 `GetDriveTypeW` for fixed local disks.
const DRIVE_FIXED: u32 = 3;

#[link(name = "kernel32")]
extern "system" {
    fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
}

/// Live status snapshot of the shared OpenVMM VM daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedVmStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub openvmm_pid: Option<u32>,
    pub cpus: u32,
    pub memory_mib: u64,
    pub memory_used_mb: u64,
    pub uptime_secs: u64,
    pub container_count: usize,
    pub running_count: usize,
    pub idle_secs: u64,
    pub idle_shutdown_secs: u64,
    pub kernel_release: String,
    pub vsock_path: String,
    pub pipe_name: String,
}

/// Active dynamic port forward entry owned by [`port_mgr::DynamicPortManager`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePortForward {
    pub container_id: String,
    pub host_port: u16,
    pub container_ip: String,
    pub container_port: u16,
    pub protocol: String,
}

/// Control request sent from clients to the host VM daemon over [`SHARED_VM_PIPE`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum DaemonRequest {
    Status,
    StopVm,
    ListPorts,
    Guest(GuestRequest),
}

/// Control response returned by the host VM daemon over [`SHARED_VM_PIPE`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum DaemonResponse {
    Status(SharedVmStatus),
    Guest(GuestResponse),
    Ports(Vec<ActivePortForward>),
    Ok,
    Error(String),
}

/// Returns the deterministic hybrid `AF_UNIX` vsock base path in the system temp dir.
#[must_use]
pub fn shared_vm_vsock_path() -> PathBuf {
    std::env::temp_dir().join("tinbox_svm_vsock")
}

/// Returns the console log path used by the shared OpenVMM VM process.
#[must_use]
pub fn shared_vm_console_log_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("shared_vm_console.log")
}

/// Returns the VMM diagnostic log path used by the shared OpenVMM VM process.
#[must_use]
pub fn shared_vm_vmm_log_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("shared_vm_vmm.log")
}

/// Resolves `artifacts/vmlinux-openvmm-v2.elf` for the shared OpenVMM VM, falling back to
/// the configured OpenVMM kernel resolved by [`crate::kernel::resolve_kernel_path`].
pub fn resolve_shared_vm_kernel(engine_root: &Path) -> Result<PathBuf, String> {
    let v2 = engine_root
        .join("artifacts")
        .join(SHARED_VM_KERNEL_FILENAME);
    if v2.is_file() {
        return Ok(v2);
    }
    crate::kernel::resolve_kernel_path(engine_root, crate::vmm::VmmBackend::OpenVmm, None)
        .map(|resolved| resolved.path)
        .map_err(|err| {
            format!(
                "Shared VM kernel '{}' not found ({err}). Place {} in artifacts/ or run `tinbox kernel fetch --profile openvmm`.",
                v2.display(),
                SHARED_VM_KERNEL_FILENAME
            )
        })
}

/// Detects fixed Windows drive letters (`C`, `D`, ...) via `GetDriveTypeW`.
/// Falls back to `['C', 'D']` if detection finds none.
#[must_use]
pub fn fixed_host_drives() -> Vec<char> {
    let mut drives = Vec::new();
    for letter in b'A'..=b'Z' {
        let ch = letter as char;
        let root: [u16; 4] = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `root` is a valid NUL-terminated UTF-16 drive root string (`X:\`).
        let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
        if kind == DRIVE_FIXED {
            drives.push(ch);
        }
    }
    if drives.is_empty() {
        vec!['C', 'D']
    } else {
        drives
    }
}

/// Converts a Windows host path (e.g. `D:\work\app` or `\\?\D:\work\app`) into
/// its virtio-fs guest path (`/mnt/host/d/work/app`).
pub fn windows_path_to_guest_bind(path: &Path) -> Result<String, String> {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let bytes = stripped.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return Err(format!(
            "Cannot map non-drive Windows path '{raw}' into /mnt/host/<drive>/..."
        ));
    }
    let drive = (bytes[0] as char).to_ascii_lowercase();
    let rest = stripped[2..].replace('\\', "/");
    let trimmed = rest.trim_matches('/');
    if trimmed.is_empty() {
        Ok(format!("/mnt/host/{drive}"))
    } else {
        Ok(format!("/mnt/host/{drive}/{trimmed}"))
    }
}

/// Computes a slash-separated path relative to `<engine_root>/.cache` for guestd mounts.
pub fn rel_path_from_cache(engine_root: &Path, target: &Path) -> Result<String, String> {
    let cache_dir = engine_root.join(".cache");
    let cache_canon = std::fs::canonicalize(&cache_dir).unwrap_or_else(|_| cache_dir.clone());
    let target_canon = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    let cache_str = cache_canon
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let target_str = target_canon
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let cache_norm = cache_str.trim_end_matches('/');
    let prefix_len = cache_norm.len();
    if target_str.len() > prefix_len
        && target_str[..prefix_len].eq_ignore_ascii_case(cache_norm)
        && target_str.as_bytes()[prefix_len] == b'/'
    {
        Ok(target_str[prefix_len + 1..].to_owned())
    } else {
        Err(format!(
            "Path '{}' is outside Tinbox cache directory '{}'",
            target.display(),
            cache_dir.display()
        ))
    }
}

/// Removes stale OpenVMM hybrid vsock socket files for `base_path` (best effort).
pub fn cleanup_vsock_files(base_path: &Path) {
    let mut candidates = vec![base_path.to_path_buf()];
    if let (Some(parent), Some(stem)) = (base_path.parent(), base_path.file_name()) {
        let prefix = stem.to_string_lossy();
        if let Ok(rd) = std::fs::read_dir(parent) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with(&format!("{prefix}_")) {
                    candidates.push(entry.path());
                }
            }
        }
    }
    for path in candidates {
        if path.exists() {
            if let Err(err) = std::fs::remove_file(&path) {
                eprintln!(
                    "Warning: failed removing stale vsock file '{}': {err}",
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_windows_paths_to_guest_bind_paths() {
        assert_eq!(
            windows_path_to_guest_bind(Path::new(r"D:\work\app")).unwrap(),
            "/mnt/host/d/work/app"
        );
        assert_eq!(
            windows_path_to_guest_bind(Path::new(r"\\?\C:\Users\me\data\")).unwrap(),
            "/mnt/host/c/Users/me/data"
        );
        assert_eq!(
            windows_path_to_guest_bind(Path::new(r"C:\")).unwrap(),
            "/mnt/host/c"
        );
        assert!(windows_path_to_guest_bind(Path::new("relative/path")).is_err());
    }

    #[test]
    fn detects_at_least_one_fixed_drive() {
        let drives = fixed_host_drives();
        assert!(!drives.is_empty());
        assert!(drives.iter().all(|c| c.is_ascii_uppercase()));
    }

    #[test]
    fn computes_cache_relative_paths() {
        let root = Path::new(r"D:\Johnny\rust_new\tinbox");
        let img = root.join(".cache").join("images").join("alpine.erofs");
        assert_eq!(
            rel_path_from_cache(root, &img).unwrap(),
            "images/alpine.erofs"
        );
        assert!(rel_path_from_cache(root, Path::new(r"C:\outside\x.erofs")).is_err());
    }
}
