//! Signed GPU-PV Linux kernel (`bzImage`/`Image` or `ELF64`) manifest fetch and verification.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use crate::oci::pull::sha256_hex_file;

use super::fetch::{cleanup_tmp, download_to_file, fetch_and_verify_manifest, validate_https_url};
use super::{
    KernelFetchReport, KernelInspection, DEFAULT_GPU_KERNEL_MANIFEST_URL, ELF_CLASS_64,
    ELF_MACHINE_X86_64, ELF_MAGIC, KERNEL_LICENSE_NOTICE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuKernelHeader {
    MzImage,
    Elf64 { x86_64: bool },
}

fn resolve_gpu_profile(profile_override: Option<&str>) -> Result<&'static str, String> {
    let host_default = if cfg!(target_arch = "aarch64") {
        "gpu-arm64"
    } else {
        "gpu-x64"
    };
    let normalized = profile_override
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match normalized.as_str() {
        "" | "gpu" => Ok(host_default),
        "gpu-x64" => Ok("gpu-x64"),
        "gpu-arm64" => Ok("gpu-arm64"),
        other => Err(format!(
            "Unsupported GPU kernel profile '{other}': expected gpu, gpu-x64, or gpu-arm64"
        )),
    }
}

fn validate_gpu_kernel_header(hdr: &[u8]) -> Result<GpuKernelHeader, String> {
    if hdr.starts_with(b"MZ") {
        return Ok(GpuKernelHeader::MzImage);
    }
    if hdr.len() >= 5 && hdr[0..4] == ELF_MAGIC && hdr[4] == ELF_CLASS_64 {
        let x86_64 =
            hdr.len() >= 20 && u16::from_le_bytes([hdr[18], hdr[19]]) == ELF_MACHINE_X86_64;
        return Ok(GpuKernelHeader::Elf64 { x86_64 });
    }
    let prefix_len = hdr.len().min(4);
    Err(format!(
        "Downloaded GPU kernel does not have a valid MZ (bzImage/ARM64 Image) or ELF64 header (prefix={:02x?})",
        &hdr[..prefix_len]
    ))
}

fn validate_artifact_filename(filename: &str) -> Result<(), String> {
    let p = Path::new(filename);
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || p.file_name() != Some(OsStr::new(filename))
    {
        return Err(format!(
            "Invalid kernel filename '{filename}' in manifest (must be a plain basename)"
        ));
    }
    Ok(())
}

fn verify_downloaded_gpu_kernel(
    tmp_path: &Path,
    filename: &str,
    expected_size: u64,
    expected_sha_raw: &str,
) -> Result<(u64, String, GpuKernelHeader), String> {
    let meta = fs::metadata(tmp_path)
        .map_err(|e| format!("Failed to stat '{}': {e}", tmp_path.display()))?;
    let size_bytes = meta.len();
    if expected_size > 0 && size_bytes != expected_size {
        return Err(format!(
            "Downloaded GPU kernel size mismatch: expected {expected_size} B, got {size_bytes} B"
        ));
    }

    let expected_sha = expected_sha_raw
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or(expected_sha_raw.trim())
        .to_ascii_lowercase();
    let actual_sha = sha256_hex_file(tmp_path)?;
    if actual_sha != expected_sha {
        return Err(format!(
            "GPU kernel SHA-256 mismatch for '{filename}': expected {expected_sha}, got {actual_sha}"
        ));
    }

    let mut file = File::open(tmp_path)
        .map_err(|e| format!("Failed to open '{}': {e}", tmp_path.display()))?;
    let mut hdr_buf = [0u8; 64];
    let mut filled = 0usize;
    while filled < hdr_buf.len() {
        let n = file
            .read(&mut hdr_buf[filled..])
            .map_err(|e| format!("Failed to read header from '{}': {e}", tmp_path.display()))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    let header = validate_gpu_kernel_header(&hdr_buf[..filled])?;
    Ok((size_bytes, actual_sha, header))
}

/// Downloads a signed GPU-PV Linux kernel (`bzImage`/`Image` or `ELF64`) into
/// `engine_root/artifacts/<entry.filename>`, verifying Ed25519 manifest signature
/// (unless `allow_unsigned == true`), exact SHA-256, and kernel image header.
pub fn fetch_gpu_kernel(
    engine_root: &Path,
    manifest_url: Option<&str>,
    profile_override: Option<&str>,
    pubkey: Option<&str>,
    allow_unsigned: bool,
) -> Result<KernelFetchReport, String> {
    let manifest_url = manifest_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GPU_KERNEL_MANIFEST_URL);
    validate_https_url(manifest_url)?;

    let profile = resolve_gpu_profile(profile_override)?;
    let (ed25519_verified, pubkey_hex, manifest) =
        fetch_and_verify_manifest(manifest_url, pubkey, allow_unsigned)?;

    let entry = manifest.kernels.get(profile).ok_or_else(|| {
        format!(
            "Profile '{profile}' not found in kernels-manifest.json (available: {})",
            manifest
                .kernels
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;

    validate_https_url(&entry.download_url)?;
    validate_artifact_filename(&entry.filename)?;

    let artifacts_dir = engine_root.join("artifacts");
    fs::create_dir_all(&artifacts_dir)
        .map_err(|e| format!("Failed to create '{}': {e}", artifacts_dir.display()))?;

    let dest = artifacts_dir.join(&entry.filename);
    let tmp_path = artifacts_dir.join(format!("{}.tmp", entry.filename));
    if let Err(err) = download_to_file(&entry.download_url, &tmp_path) {
        cleanup_tmp(&tmp_path);
        return Err(err);
    }

    let (size_bytes, sha256, header) = match verify_downloaded_gpu_kernel(
        &tmp_path,
        &entry.filename,
        entry.size_bytes,
        &entry.sha256,
    ) {
        Ok(vals) => vals,
        Err(err) => {
            cleanup_tmp(&tmp_path);
            return Err(err);
        }
    };

    if dest.exists() {
        fs::remove_file(&dest).map_err(|e| {
            cleanup_tmp(&tmp_path);
            format!("Failed to replace '{}': {e}", dest.display())
        })?;
    }
    fs::rename(&tmp_path, &dest).map_err(|e| {
        cleanup_tmp(&tmp_path);
        format!(
            "Failed to move '{}' to '{}': {e}",
            tmp_path.display(),
            dest.display()
        )
    })?;

    let elf64_x86_64 = matches!(header, GpuKernelHeader::Elf64 { x86_64: true });
    let inspection = KernelInspection {
        path: dest.to_string_lossy().into_owned(),
        exists: true,
        size_bytes,
        elf64_x86_64,
        sha256,
        known_profile: format!("{profile} ({})", manifest.release_tag),
        sha256_verified: true,
        license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
    };

    Ok(KernelFetchReport {
        fetched: true,
        ed25519_verified,
        sha256_verified: true,
        elf64_x86_64,
        license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
        manifest_url: Some(manifest_url.to_owned()),
        release_tag: Some(manifest.release_tag),
        profile: Some(profile.to_owned()),
        pubkey_hex,
        url: Some(entry.download_url.clone()),
        inspection: Some(inspection),
        guidance: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_kernel_header_accepts_mz_and_elf64_and_rejects_invalid() {
        assert_eq!(
            validate_gpu_kernel_header(b"MZ\x90\x00\x03\x00"),
            Ok(GpuKernelHeader::MzImage)
        );
        assert_eq!(
            validate_gpu_kernel_header(b"MZ"),
            Ok(GpuKernelHeader::MzImage)
        );

        let mut elf64_x64 = vec![0u8; 64];
        elf64_x64[0..4].copy_from_slice(&ELF_MAGIC);
        elf64_x64[4] = ELF_CLASS_64;
        elf64_x64[18..20].copy_from_slice(&ELF_MACHINE_X86_64.to_le_bytes());
        assert_eq!(
            validate_gpu_kernel_header(&elf64_x64),
            Ok(GpuKernelHeader::Elf64 { x86_64: true })
        );

        let mut elf64_arm64 = vec![0u8; 64];
        elf64_arm64[0..4].copy_from_slice(&ELF_MAGIC);
        elf64_arm64[4] = ELF_CLASS_64;
        elf64_arm64[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(
            validate_gpu_kernel_header(&elf64_arm64),
            Ok(GpuKernelHeader::Elf64 { x86_64: false })
        );

        assert!(validate_gpu_kernel_header(&[0x7F, b'E', b'L', b'F', 1]).is_err());
        assert!(validate_gpu_kernel_header(b"").is_err());
        assert!(validate_gpu_kernel_header(b"NOTAKERNEL").is_err());
        assert!(validate_gpu_kernel_header(&[0xDE, 0xAD, 0xBE, 0xEF]).is_err());
    }

    #[test]
    fn gpu_profile_alias_resolves_to_host_default() {
        let expected_default = if cfg!(target_arch = "aarch64") {
            "gpu-arm64"
        } else {
            "gpu-x64"
        };
        assert_eq!(resolve_gpu_profile(None), Ok(expected_default));
        assert_eq!(resolve_gpu_profile(Some("")), Ok(expected_default));
        assert_eq!(resolve_gpu_profile(Some("gpu")), Ok(expected_default));
        assert_eq!(resolve_gpu_profile(Some("GPU")), Ok(expected_default));
        assert_eq!(resolve_gpu_profile(Some("gpu-x64")), Ok("gpu-x64"));
        assert_eq!(resolve_gpu_profile(Some("gpu-arm64")), Ok("gpu-arm64"));
        assert!(resolve_gpu_profile(Some("whpx")).is_err());
        assert!(resolve_gpu_profile(Some("gpu-riscv")).is_err());
    }
}
