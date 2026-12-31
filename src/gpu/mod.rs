//! Optional-privilege CUDA GPU-PV support via Windows HCS (`computecore.dll`).
//!
//! Normal `tinbox.exe` and `tinbox-ui.exe` stay strictly unprivileged. Privileged
//! HCS UtilityVM operations execute through the optional `TinboxGpuBroker` Windows
//! service over a SID-restricted Named Pipe (`\\.\pipe\tinbox_gpu_broker`).

pub mod broker;
pub mod cli_ops;
pub mod hcn;
pub mod hcs_ffi;
pub mod hcs_schema;
pub mod hvsock;
pub mod initrd;
pub mod run;
pub mod service;
pub mod vhdx;

use std::ffi::c_void;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr;

use serde::{Deserialize, Serialize};

use crate::win_pipe::pipe_exists;

/// SDDL-secured Named Pipe served by the optional `TinboxGpuBroker` service.
pub const DEFAULT_GPU_BROKER_PIPE: &str = r"\\.\pipe\tinbox_gpu_broker";
/// Windows Service name registered via `tinbox gpu install-service`.
pub const GPU_SERVICE_NAME: &str = "TinboxGpuBroker";
/// Standard Windows inbox folder carrying NVIDIA WSL/GPU-PV `.so` libraries and `nvidia-smi`.
pub const DEFAULT_LXSS_LIB_DIR: &str = r"C:\Windows\System32\lxss\lib";
/// Standard Windows DriverStore folder mounted at `/usr/lib/wsl/drivers` for `dxgkrnl` ICD lookup.
pub const DEFAULT_DRIVERSTORE_DIR: &str = r"C:\Windows\System32\DriverStore\FileRepository";
/// Optional packaged WSL GPU-PV lib dir overlaid above `lxss\lib` (matches WSL2 `libdxcore.so`).
pub const SYSTEM_WSL_LIB_DIR: &str = r"C:\Program Files\WSL\lib";
/// Built-in Microsoft WSL kernel containing `dxgkrnl` (fallback when no signed `vmlinux-gpu.elf`).
pub const SYSTEM_WSL_KERNEL: &str = r"C:\Program Files\WSL\tools\kernel";
/// Arch-specific signed GPU-PV kernel filename published by `jaon13/tinbox-kernels`.
#[cfg(target_arch = "aarch64")]
pub const GPU_KERNEL_FILENAME: &str = "kernel-gpu-arm64.bin";
/// Arch-specific signed GPU-PV kernel filename published by `jaon13/tinbox-kernels`.
#[cfg(not(target_arch = "aarch64"))]
pub const GPU_KERNEL_FILENAME: &str = "kernel-gpu-x64.bin";
pub use crate::kernel::DEFAULT_GPU_KERNEL_MANIFEST_URL;

/// Returns the GPU-PV kernel manifest profile matching the host architecture.
#[must_use]
pub fn gpu_kernel_profile_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "gpu-arm64"
    } else {
        "gpu-x64"
    }
}

const REQUIRED_NV_LIBS: &[&str] = &["libcuda.so.1", "libnvidia-ml.so.1", "nvidia-smi"];

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(proc_h: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        tok: *mut c_void,
        cls: u32,
        info: *mut c_void,
        len: u32,
        ret: *mut u32,
    ) -> i32;
}

/// Origin of the resolved `dxgkrnl`-capable Linux guest kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuKernelSource {
    TinboxGpuElf,
    SystemWslKernel,
    Missing,
}

/// Snapshot of host readiness for HCS GPU-PV (`--gpu`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuEnvStatus {
    pub computecore_available: bool,
    pub computecore_error: Option<String>,
    pub lxss_lib_dir: String,
    pub lxss_lib_exists: bool,
    pub nvidia_lib_count: usize,
    pub missing_nvidia_libs: Vec<String>,
    pub kernel_source: GpuKernelSource,
    pub kernel_path: Option<String>,
    pub broker_pipe_live: bool,
    pub process_elevated: bool,
    pub ready_for_probe: bool,
}

/// Checks whether the current process runs with an elevated administrator token.
#[must_use]
pub fn is_process_elevated() -> bool {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ELEVATION: u32 = 20;
    let mut tok: *mut c_void = ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `tok` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) } == 0 || tok.is_null()
    {
        return false;
    }
    let mut elevation: u32 = 0;
    let mut ret_len: u32 = 0;
    // SAFETY: `elevation` is a 4-byte `TOKEN_ELEVATION` struct buffer.
    let ok = unsafe {
        GetTokenInformation(
            tok,
            TOKEN_ELEVATION,
            (&mut elevation as *mut u32).cast(),
            size_of::<u32>() as u32,
            &mut ret_len,
        )
    };
    // SAFETY: `tok` is an owned token handle returned by `OpenProcessToken`.
    let _ = unsafe { CloseHandle(tok) };
    ok != 0 && elevation != 0
}

/// Resolves a `dxgkrnl`-capable Linux kernel (`artifacts/<GPU_KERNEL_FILENAME>` →
/// `artifacts/vmlinux-gpu.elf` → system WSL kernel).
#[must_use]
pub fn resolve_gpu_kernel(
    engine_root: &Path,
    wsl_kernel: &Path,
) -> (GpuKernelSource, Option<PathBuf>) {
    let arch_kernel = engine_root.join("artifacts").join(GPU_KERNEL_FILENAME);
    if arch_kernel.is_file() {
        return (GpuKernelSource::TinboxGpuElf, Some(arch_kernel));
    }
    let custom = engine_root.join("artifacts").join("vmlinux-gpu.elf");
    if custom.is_file() {
        return (GpuKernelSource::TinboxGpuElf, Some(custom));
    }
    if wsl_kernel.is_file() {
        return (
            GpuKernelSource::SystemWslKernel,
            Some(wsl_kernel.to_path_buf()),
        );
    }
    (GpuKernelSource::Missing, None)
}

/// Inspects `lxss\lib` for core NVIDIA GPU-PV user-space libraries.
#[must_use]
pub fn inspect_lxss_libs(lxss_dir: &Path) -> (bool, usize, Vec<String>) {
    if !lxss_dir.is_dir() {
        return (
            false,
            0,
            REQUIRED_NV_LIBS.iter().map(|s| (*s).to_owned()).collect(),
        );
    }
    let count = fs::read_dir(lxss_dir)
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0);
    let missing = REQUIRED_NV_LIBS
        .iter()
        .filter(|name| !lxss_dir.join(name).is_file())
        .map(|s| (*s).to_owned())
        .collect();
    (true, count, missing)
}

/// Detects host readiness for optional-privilege HCS GPU-PV (`tinbox gpu status`).
#[must_use]
pub fn detect_gpu_env(engine_root: &Path) -> GpuEnvStatus {
    let (computecore_available, computecore_error) = match hcs_ffi::HcsApi::load() {
        Ok(_) => (true, None),
        Err(e) => (false, Some(e)),
    };
    let lxss_path = Path::new(DEFAULT_LXSS_LIB_DIR);
    let (lxss_lib_exists, nvidia_lib_count, missing_nvidia_libs) = inspect_lxss_libs(lxss_path);
    let (kernel_source, kernel_path) =
        resolve_gpu_kernel(engine_root, Path::new(SYSTEM_WSL_KERNEL));
    let broker_pipe_live = pipe_exists(DEFAULT_GPU_BROKER_PIPE);
    let process_elevated = is_process_elevated();
    let ready_for_probe = computecore_available
        && lxss_lib_exists
        && missing_nvidia_libs.is_empty()
        && kernel_path.is_some()
        && (broker_pipe_live || process_elevated);

    GpuEnvStatus {
        computecore_available,
        computecore_error,
        lxss_lib_dir: DEFAULT_LXSS_LIB_DIR.to_owned(),
        lxss_lib_exists,
        nvidia_lib_count,
        missing_nvidia_libs,
        kernel_source,
        kernel_path: kernel_path.map(|p| p.display().to_string()),
        broker_pipe_live,
        process_elevated,
        ready_for_probe,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp(tag: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("tinbox_gpu_{tag}_{}_{ns}", std::process::id()))
    }

    #[test]
    fn resolve_gpu_kernel_prefers_tinbox_elf_then_wsl_fallback() {
        let root = unique_temp("kres");
        let wsl = root.join("wsl-kernel");
        fs::create_dir_all(root.join("artifacts")).unwrap();

        assert_eq!(
            resolve_gpu_kernel(&root, &wsl),
            (GpuKernelSource::Missing, None)
        );

        fs::write(&wsl, b"wsl").ok();
        assert_eq!(
            resolve_gpu_kernel(&root, &wsl),
            (GpuKernelSource::SystemWslKernel, Some(wsl.clone()))
        );

        let custom = root.join("artifacts").join("vmlinux-gpu.elf");
        fs::write(&custom, b"elf").ok();
        assert_eq!(
            resolve_gpu_kernel(&root, &wsl),
            (GpuKernelSource::TinboxGpuElf, Some(custom))
        );

        let arch_bin = root.join("artifacts").join(GPU_KERNEL_FILENAME);
        fs::write(&arch_bin, b"mz").ok();
        assert_eq!(
            resolve_gpu_kernel(&root, &wsl),
            (GpuKernelSource::TinboxGpuElf, Some(arch_bin))
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn inspect_lxss_libs_reports_missing_and_present_files() {
        let dir = unique_temp("lxss");
        let (exists, count, missing) = inspect_lxss_libs(&dir);
        assert!(!exists);
        assert_eq!(count, 0);
        assert_eq!(missing.len(), 3);

        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("libcuda.so.1"), b"x").ok();
        fs::write(dir.join("nvidia-smi"), b"x").ok();
        let (exists, count, missing) = inspect_lxss_libs(&dir);
        assert!(exists);
        assert_eq!(count, 2);
        assert_eq!(missing, vec!["libnvidia-ml.so.1".to_owned()]);

        fs::remove_dir_all(&dir).unwrap();
    }
}
