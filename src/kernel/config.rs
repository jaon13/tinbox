//! External kernel configuration persistence (`.cache/kernel.json`), ELF64 validation, and resolution.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::oci::pull::sha256_hex_file;
use crate::vmm::VmmBackend;

use super::{
    BackendKernelStatus, KernelConfig, KernelInspection, KernelStatusReport, ResolvedKernel,
    ELF_CLASS_64, ELF_MACHINE_AARCH64, ELF_MACHINE_X86_64, ELF_MAGIC, KERNEL_LICENSE_NOTICE,
    KNOWN_OPENVMM_KERNEL_SHA256, KNOWN_OPENVMM_KERNEL_V1_SHA256, KNOWN_WHPX_KERNEL_SHA256,
    KNOWN_WHPX_KERNEL_V1_SHA256,
};

/// Returns the `.cache/kernel.json` config file path.
#[must_use]
pub fn kernel_config_path(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("kernel.json")
}

/// Loads `.cache/kernel.json` if present, or returns an empty default config.
pub fn load_kernel_config(engine_root: &Path) -> Result<KernelConfig, String> {
    let path = kernel_config_path(engine_root);
    if !path.exists() {
        return Ok(KernelConfig::default());
    }
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read kernel config '{}': {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("Failed to parse kernel config '{}': {e}", path.display()))
}

/// Persists `.cache/kernel.json`.
pub fn save_kernel_config(engine_root: &Path, cfg: &KernelConfig) -> Result<(), String> {
    let path = kernel_config_path(engine_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("Failed to serialize kernel config: {e}"))?;
    fs::write(&path, text)
        .map_err(|e| format!("Failed to write kernel config '{}': {e}", path.display()))
}

/// Validates that `path` is a readable ELF64 x86_64 `vmlinux` binary and computes its SHA-256.
pub fn inspect_kernel_file(
    path: &Path,
    expected_sha256: Option<&str>,
) -> Result<KernelInspection, String> {
    let meta = fs::metadata(path)
        .map_err(|e| format!("Kernel file '{}' is not accessible: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Kernel path '{}' is not a file", path.display()));
    }
    if meta.len() < 64 {
        return Err(format!(
            "Kernel file '{}' is too small ({} bytes) to be an ELF64 image",
            path.display(),
            meta.len()
        ));
    }

    let mut hdr = [0u8; 64];
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open kernel '{}': {e}", path.display()))?;
    file.read_exact(&mut hdr)
        .map_err(|e| format!("Failed to read ELF header from '{}': {e}", path.display()))?;

    let is_elf64 = hdr[0..4] == ELF_MAGIC && hdr[4] == ELF_CLASS_64;
    let e_machine = u16::from_le_bytes([hdr[18], hdr[19]]);
    let elf64_x86_64 = is_elf64
        && (e_machine == ELF_MACHINE_X86_64
            || (cfg!(target_arch = "aarch64") && e_machine == ELF_MACHINE_AARCH64));
    if !elf64_x86_64 {
        return Err(format!(
            "Kernel '{}' is not a valid host ELF64 binary (magic={:02x?}, class={}, e_machine={})",
            path.display(),
            &hdr[0..4],
            hdr[4],
            e_machine
        ));
    }

    let sha256 = sha256_hex_file(path)?;
    let (known_profile, known_match) = match sha256.as_str() {
        KNOWN_WHPX_KERNEL_SHA256 => ("vmlinux-engine.elf (Linux 6.12.123 WHPX)".to_owned(), true),
        KNOWN_WHPX_KERNEL_V1_SHA256 => (
            "vmlinux-engine-v1.elf (Linux 6.12.123 WHPX + POSIX_TIMERS)".to_owned(),
            true,
        ),
        KNOWN_OPENVMM_KERNEL_SHA256 => (
            "vmlinux-openvmm.elf (Linux 6.12.123 OpenVMM SMP/Hyper-V)".to_owned(),
            true,
        ),
        KNOWN_OPENVMM_KERNEL_V1_SHA256 => (
            "vmlinux-openvmm-v1.elf (Linux 6.12.123 OpenVMM SMP/Hyper-V + POSIX_TIMERS)".to_owned(),
            true,
        ),
        _ => ("custom-external-vmlinux".to_owned(), false),
    };

    let sha256_verified = if let Some(expected) = expected_sha256 {
        let normalized = expected
            .trim()
            .strip_prefix("sha256:")
            .unwrap_or(expected.trim())
            .to_ascii_lowercase();
        if sha256 != normalized {
            return Err(format!(
                "Kernel SHA-256 mismatch for '{}': expected {}, got {}",
                path.display(),
                normalized,
                sha256
            ));
        }
        true
    } else {
        known_match
    };

    Ok(KernelInspection {
        path: path.to_string_lossy().into_owned(),
        exists: true,
        size_bytes: meta.len(),
        elf64_x86_64,
        sha256,
        known_profile,
        sha256_verified,
        license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
    })
}

/// Auto-resolves the external kernel path for the chosen backend.
pub fn resolve_kernel_path(
    engine_root: &Path,
    backend: VmmBackend,
    cli_override: Option<&Path>,
) -> Result<ResolvedKernel, String> {
    if let Some(path) = cli_override {
        return Ok(ResolvedKernel {
            backend,
            source: "cli".to_owned(),
            path: path.to_path_buf(),
        });
    }

    let cfg = load_kernel_config(engine_root)?;
    let backend_cfg = match backend {
        VmmBackend::Whpx => cfg.whpx_kernel.as_deref(),
        VmmBackend::OpenVmm => cfg.openvmm_kernel.as_deref(),
    };
    if let Some(p) = backend_cfg {
        return Ok(ResolvedKernel {
            backend,
            source: "config-backend".to_owned(),
            path: PathBuf::from(p),
        });
    }
    if let Some(p) = cfg.default_kernel.as_deref() {
        return Ok(ResolvedKernel {
            backend,
            source: "config-default".to_owned(),
            path: PathBuf::from(p),
        });
    }

    let (source, path) = match backend {
        VmmBackend::Whpx => {
            let v1 = engine_root.join("artifacts").join("vmlinux-engine-v1.elf");
            if v1.exists() {
                ("auto-whpx-v1", v1)
            } else {
                (
                    "auto-whpx",
                    engine_root.join("artifacts").join("vmlinux-engine.elf"),
                )
            }
        }
        VmmBackend::OpenVmm => {
            let v1 = engine_root.join("artifacts").join("vmlinux-openvmm-v1.elf");
            if v1.exists() {
                ("auto-openvmm-v1", v1)
            } else {
                (
                    "auto-openvmm",
                    engine_root.join("artifacts").join("vmlinux-openvmm.elf"),
                )
            }
        }
    };

    Ok(ResolvedKernel {
        backend,
        source: source.to_owned(),
        path,
    })
}

/// Builds the status report for `tinbox kernel status`.
pub fn kernel_status(engine_root: &Path) -> Result<KernelStatusReport, String> {
    let config = load_kernel_config(engine_root)?;
    let mut backends = Vec::with_capacity(2);
    for backend in [VmmBackend::Whpx, VmmBackend::OpenVmm] {
        let resolved = resolve_kernel_path(engine_root, backend, None)?;
        let exists = resolved.path.exists();
        let (inspection, error) = if exists {
            match inspect_kernel_file(&resolved.path, None) {
                Ok(info) => (Some(info), None),
                Err(err) => (None, Some(err)),
            }
        } else {
            (
                None,
                Some(format!(
                    "External kernel not found at '{}'. Run `tinbox kernel set <path>` or `tinbox kernel fetch --manifest <url> --profile {}`.",
                    resolved.path.display(),
                    backend.as_str()
                )),
            )
        };
        backends.push(BackendKernelStatus {
            backend,
            source: resolved.source,
            configured_path: resolved.path.to_string_lossy().into_owned(),
            exists,
            inspection,
            error,
        });
    }

    Ok(KernelStatusReport {
        license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
        config_path: kernel_config_path(engine_root)
            .to_string_lossy()
            .into_owned(),
        config,
        backends,
    })
}

/// Validates and persists an external kernel path in `.cache/kernel.json`.
pub fn kernel_set(
    engine_root: &Path,
    path: &Path,
    backend: Option<VmmBackend>,
    expected_sha256: Option<&str>,
) -> Result<KernelInspection, String> {
    let abs_path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let cleaned = strip_windows_verbatim_prefix(&abs_path);
    let inspection = inspect_kernel_file(&cleaned, expected_sha256)?;

    let mut cfg = load_kernel_config(engine_root)?;
    let path_str = cleaned.to_string_lossy().into_owned();
    match backend {
        Some(VmmBackend::Whpx) => cfg.whpx_kernel = Some(path_str),
        Some(VmmBackend::OpenVmm) => cfg.openvmm_kernel = Some(path_str),
        None => cfg.default_kernel = Some(path_str),
    }
    if let Some(sha) = expected_sha256 {
        cfg.expected_sha256 = Some(sha.trim().to_ascii_lowercase());
    }
    save_kernel_config(engine_root, &cfg)?;
    Ok(inspection)
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}
