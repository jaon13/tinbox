//! External Linux kernel (`GPL-2.0-only`) management and separation from the MIT `tinbox` core.
//!
//! No Linux kernel binary is bundled in the `tinbox` source repository. Users configure an
//! external `vmlinux` ELF64 kernel via `--kernel <path>`, `tinbox kernel set <path>`, or
//! signed `tinbox kernel fetch --manifest <url> --profile whpx|openvmm`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ed25519::{decode_hex_exact, verify_strict};
use crate::oci::pull::sha256_hex_file;
use crate::vmm::VmmBackend;

/// Clear license boundary notice for external Linux kernel binaries.
pub const KERNEL_LICENSE_NOTICE: &str =
    "Linux vmlinux is an external GPL-2.0-only runtime dependency and is NOT bundled in the MIT OR Apache-2.0 tinbox repository.";

/// Default pinned Ed25519 release verification public key (32-byte lowercase hex) for
/// `jaon13/tinbox-kernels` official releases.
pub const DEFAULT_KERNEL_RELEASE_PUBKEY_HEX: &str =
    "ae0c25155b7d24e235d5c1586f68c478767b3e4a554095a9e034e227234b5f3e";

/// Known SHA-256 of the reference Stage 7 `vmlinux-engine.elf` (Linux 6.12.123).
pub const KNOWN_WHPX_KERNEL_SHA256: &str =
    "17d410fd51d9c9d8e4e671838de3156628f6e841521e8cee352b6230f8fc043e";

/// Known SHA-256 of the reference Stage 8 `vmlinux-openvmm.elf` (Linux 6.12.123, SMP+ACPI+PCI+Hyper-V).
pub const KNOWN_OPENVMM_KERNEL_SHA256: &str =
    "543375ab1bb5c34b9e04ed26af924acd69de667de14a04b72c615c641f2b1e5c";

/// Known SHA-256 of the Stage 11 `vmlinux-engine-v1.elf` (Linux 6.12.123 WHPX + `CONFIG_POSIX_TIMERS=y`).
pub const KNOWN_WHPX_KERNEL_V1_SHA256: &str =
    "a7ede335dd218e1ce0a14bd26fbb7d54f2d77be3412b09106ae9c0e21e57f58c";

/// Known SHA-256 of the Stage 11 `vmlinux-openvmm-v1.elf` (Linux 6.12.123 OpenVMM + `CONFIG_POSIX_TIMERS=y`).
pub const KNOWN_OPENVMM_KERNEL_V1_SHA256: &str =
    "bf6743f03bf1a572a72be34f56f530d8da2add0fcfe0afc4b180034f2260c511";

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELF_CLASS_64: u8 = 2;
const ELF_MACHINE_X86_64: u16 = 62;

/// Persisted external kernel configuration under `.cache/kernel.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whpx_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openvmm_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
}

/// Entry for a single kernel profile inside `kernels-manifest.json` (`schema_version = 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelManifestEntry {
    pub filename: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub config_sha256: Option<String>,
}

/// Signed kernel release manifest (`kernels-manifest.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelReleaseManifest {
    pub schema_version: u32,
    pub release_tag: String,
    pub created_at_utc: String,
    pub license: String,
    pub source_url: String,
    pub source_sha256: String,
    pub kernels: BTreeMap<String, KernelManifestEntry>,
}

/// Options for `tinbox kernel fetch`.
#[derive(Debug, Clone, Default)]
pub struct KernelFetchOptions {
    pub manifest_url: Option<String>,
    pub profile: Option<VmmBackend>,
    pub pubkey: Option<String>,
    pub base_url: Option<String>,
    pub direct_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub out_path: Option<PathBuf>,
    pub allow_unsigned: bool,
}

/// Validation result for an external ELF64 `vmlinux` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelInspection {
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub elf64_x86_64: bool,
    pub sha256: String,
    pub known_profile: String,
    pub sha256_verified: bool,
    pub license_notice: String,
}

/// Resolved kernel path and provenance for a given VMM backend.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedKernel {
    pub backend: VmmBackend,
    pub source: String,
    pub path: PathBuf,
}

/// Detailed status entry for one backend's resolved kernel.
#[derive(Debug, Clone, Serialize)]
pub struct BackendKernelStatus {
    pub backend: VmmBackend,
    pub source: String,
    pub configured_path: String,
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<KernelInspection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Output of `tinbox kernel status`.
#[derive(Debug, Clone, Serialize)]
pub struct KernelStatusReport {
    pub license_notice: String,
    pub config_path: String,
    pub config: KernelConfig,
    pub backends: Vec<BackendKernelStatus>,
}

/// Output of `tinbox kernel fetch`.
#[derive(Debug, Clone, Serialize)]
pub struct KernelFetchReport {
    pub fetched: bool,
    pub ed25519_verified: bool,
    pub sha256_verified: bool,
    pub elf64_x86_64: bool,
    pub license_notice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pubkey_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<KernelInspection>,
    pub guidance: Vec<String>,
}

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
    let elf64_x86_64 = is_elf64 && e_machine == ELF_MACHINE_X86_64;
    if !elf64_x86_64 {
        return Err(format!(
            "Kernel '{}' is not a valid ELF64 x86_64 binary (magic={:02x?}, class={}, e_machine={})",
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

/// Resolves `--pubkey <hex|path>` into `(raw_32_bytes, lowercase_64_hex)`.
pub fn resolve_pubkey(spec: Option<&str>) -> Result<([u8; 32], String), String> {
    let raw_text = match spec {
        None => DEFAULT_KERNEL_RELEASE_PUBKEY_HEX.to_owned(),
        Some(s) => {
            let p = Path::new(s);
            if p.is_file() {
                fs::read_to_string(p)
                    .map_err(|e| format!("Failed to read pubkey file '{}': {e}", p.display()))?
            } else {
                s.to_owned()
            }
        }
    };
    let clean = raw_text.trim().to_ascii_lowercase();
    let bytes =
        decode_hex_exact::<32>(&clean).map_err(|e| format!("Invalid Ed25519 public key: {e}"))?;
    Ok((bytes, clean))
}

/// Verifies a signed manifest (`raw_manifest_bytes`, `sig_hex_text`, `pubkey_bytes`) strictly
/// and parses `KernelReleaseManifest`.
pub fn verify_and_parse_manifest(
    raw_manifest_bytes: &[u8],
    sig_hex_text: &str,
    pubkey: &[u8; 32],
) -> Result<KernelReleaseManifest, String> {
    let sig_bytes = decode_hex_exact::<64>(sig_hex_text)
        .map_err(|e| format!("Invalid kernels-manifest.json.sig format: {e}"))?;
    verify_strict(pubkey, raw_manifest_bytes, &sig_bytes)?;

    let manifest: KernelReleaseManifest = serde_json::from_slice(raw_manifest_bytes)
        .map_err(|e| format!("Failed to parse verified kernels-manifest.json: {e}"))?;
    if manifest.schema_version != 1 {
        return Err(format!(
            "Unsupported kernels-manifest.json schema_version {} (expected 1)",
            manifest.schema_version
        ));
    }
    Ok(manifest)
}

/// Downloads an external `vmlinux` kernel either from a signed `--manifest <url>` (preferred,
/// enforcing Ed25519 signature verification BEFORE downloading any ELF, then SHA-256 + ELF64
/// validation + atomic rename) or a direct `--url <url>`.
pub fn kernel_fetch(
    engine_root: &Path,
    opts: &KernelFetchOptions,
) -> Result<KernelFetchReport, String> {
    if let Some(manifest_url) = opts.manifest_url.as_deref() {
        return fetch_from_signed_manifest(engine_root, manifest_url, opts);
    }

    let Some(raw_url) = opts.direct_url.as_deref() else {
        return Ok(KernelFetchReport {
            fetched: false,
            ed25519_verified: false,
            sha256_verified: false,
            elf64_x86_64: false,
            license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
            manifest_url: None,
            release_tag: None,
            profile: opts.profile.map(|b| b.as_str().to_owned()),
            pubkey_hex: None,
            url: None,
            inspection: None,
            guidance: vec![
                "No --manifest or --url specified. tinbox does not bundle GPL-2.0-only Linux kernel binaries."
                    .to_owned(),
                "Recommended (Ed25519 signed): tinbox kernel fetch --manifest <https://.../kernels-manifest.json> --profile whpx|openvmm"
                    .to_owned(),
                "Direct URL (opt-in): tinbox kernel fetch --url <https://.../vmlinux.elf> --sha256 <hex> [--allow-unsigned]"
                    .to_owned(),
                "Or point to a locally built kernel: tinbox kernel set <path/to/vmlinux.elf> [--backend whpx|openvmm]"
                    .to_owned(),
            ],
        });
    };

    if opts.expected_sha256.is_none() && !opts.allow_unsigned {
        return Err(
            "Direct --url fetch requires --sha256 <hex> or explicit --allow-unsigned (recommended: use --manifest <url> with Ed25519 verification)"
                .to_owned(),
        );
    }

    fetch_direct_url(
        engine_root,
        raw_url,
        opts.expected_sha256.as_deref(),
        None,
        opts.out_path.as_deref(),
        opts.profile,
        false,
        None,
        None,
        None,
    )
}

fn fetch_from_signed_manifest(
    engine_root: &Path,
    manifest_url: &str,
    opts: &KernelFetchOptions,
) -> Result<KernelFetchReport, String> {
    validate_http_url(manifest_url)?;

    let profile = opts.profile.unwrap_or(VmmBackend::Whpx);
    let manifest_bytes = download_bytes(manifest_url, 1024 * 1024)?;

    let (ed25519_verified, pubkey_hex, manifest) = if opts.allow_unsigned {
        let parsed: KernelReleaseManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| format!("Failed to parse kernels-manifest.json: {e}"))?;
        if parsed.schema_version != 1 {
            return Err(format!(
                "Unsupported kernels-manifest.json schema_version {} (expected 1)",
                parsed.schema_version
            ));
        }
        (false, None, parsed)
    } else {
        let (pubkey_bytes, pubkey_hex) = resolve_pubkey(opts.pubkey.as_deref())?;
        let sig_url = format!("{manifest_url}.sig");
        let sig_bytes = download_bytes(&sig_url, 4096)?;
        let sig_text = String::from_utf8(sig_bytes)
            .map_err(|e| format!("Signature file '{sig_url}' is not valid UTF-8: {e}"))?;
        let parsed = verify_and_parse_manifest(&manifest_bytes, &sig_text, &pubkey_bytes)?;
        (true, Some(pubkey_hex), parsed)
    };

    let entry = manifest.kernels.get(profile.as_str()).ok_or_else(|| {
        format!(
            "Profile '{}' not found in kernels-manifest.json (available: {})",
            profile.as_str(),
            manifest
                .kernels
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;

    if let Some(cli_sha) = opts.expected_sha256.as_deref() {
        let norm = cli_sha
            .trim()
            .strip_prefix("sha256:")
            .unwrap_or(cli_sha.trim())
            .to_ascii_lowercase();
        if norm != entry.sha256.to_ascii_lowercase() {
            return Err(format!(
                "--sha256 ({norm}) conflicts with verified manifest entry sha256 ({})",
                entry.sha256
            ));
        }
    }

    let elf_url = match opts.base_url.as_deref() {
        Some(base) => format!("{}/{}", base.trim_end_matches('/'), entry.filename),
        None => entry.download_url.clone(),
    };

    let dest = match opts.out_path.as_deref() {
        Some(p) => Some(p.to_path_buf()),
        None => Some(
            engine_root
                .join(".cache")
                .join("kernels")
                .join(&entry.filename),
        ),
    };

    fetch_direct_url(
        engine_root,
        &elf_url,
        Some(&entry.sha256),
        Some(entry.size_bytes),
        dest.as_deref(),
        Some(profile),
        ed25519_verified,
        Some(manifest_url.to_owned()),
        Some(manifest.release_tag),
        pubkey_hex,
    )
}

#[allow(clippy::too_many_arguments)]
fn fetch_direct_url(
    engine_root: &Path,
    raw_url: &str,
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
    out_path: Option<&Path>,
    profile: Option<VmmBackend>,
    ed25519_verified: bool,
    manifest_url: Option<String>,
    release_tag: Option<String>,
    pubkey_hex: Option<String>,
) -> Result<KernelFetchReport, String> {
    validate_http_url(raw_url)?;

    let dest = match out_path {
        Some(p) => p.to_path_buf(),
        None => {
            let file_name = raw_url
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty() && !s.contains('?'))
                .unwrap_or("vmlinux-external.elf");
            engine_root.join(".cache").join("kernels").join(file_name)
        }
    };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }

    let tmp_path = dest.with_extension("elf.tmp");
    if let Err(err) = download_to_file(raw_url, &tmp_path) {
        cleanup_tmp(&tmp_path);
        return Err(err);
    }

    let check_res = inspect_kernel_file(&tmp_path, expected_sha256).and_then(|info| {
        if let Some(exp_sz) = expected_size {
            if info.size_bytes != exp_sz {
                return Err(format!(
                    "Downloaded kernel size mismatch: expected {exp_sz} B, got {} B",
                    info.size_bytes
                ));
            }
        }
        Ok(info)
    });

    if let Err(err) = check_res {
        cleanup_tmp(&tmp_path);
        return Err(err);
    }

    if dest.exists() {
        fs::remove_file(&dest)
            .map_err(|e| format!("Failed to replace '{}': {e}", dest.display()))?;
    }
    fs::rename(&tmp_path, &dest).map_err(|e| {
        cleanup_tmp(&tmp_path);
        format!(
            "Failed to move '{}' to '{}': {e}",
            tmp_path.display(),
            dest.display()
        )
    })?;

    let final_info = kernel_set(engine_root, &dest, profile, expected_sha256)?;
    let sha_ok = final_info.sha256_verified;
    let elf_ok = final_info.elf64_x86_64;

    Ok(KernelFetchReport {
        fetched: true,
        ed25519_verified,
        sha256_verified: sha_ok,
        elf64_x86_64: elf_ok,
        license_notice: KERNEL_LICENSE_NOTICE.to_owned(),
        manifest_url,
        release_tag,
        profile: profile.map(|b| b.as_str().to_owned()),
        pubkey_hex,
        url: Some(raw_url.to_owned()),
        inspection: Some(final_info),
        guidance: Vec::new(),
    })
}

fn validate_http_url(raw_url: &str) -> Result<(), String> {
    if !(raw_url.starts_with("https://") || raw_url.starts_with("http://")) {
        return Err(format!(
            "Unsupported kernel URL '{raw_url}': expected http:// or https://"
        ));
    }
    Ok(())
}

fn cleanup_tmp(path: &Path) {
    if path.exists() {
        if let Err(rm_err) = fs::remove_file(path) {
            eprintln!(
                "Warning: failed to remove invalid temp kernel '{}': {rm_err}",
                path.display()
            );
        }
    }
}

fn build_http_agent(read_timeout_secs: u64) -> Result<ureq::Agent, String> {
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("Failed initializing native TLS connector: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(read_timeout_secs))
        .user_agent("tinbox/0.1")
        .build())
}

fn download_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let agent = build_http_agent(60)?;
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("Failed to fetch '{url}': {e}"))?;
    let mut reader = resp.into_reader();
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Error reading response from '{url}': {e}"))?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > max_bytes {
            return Err(format!(
                "Response from '{url}' exceeded safety limit of {max_bytes} bytes"
            ));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn download_to_file(url: &str, dest: &Path) -> Result<(), String> {
    let agent = build_http_agent(120)?;
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("Failed to fetch kernel from '{url}': {e}"))?;
    let mut reader = resp.into_reader();
    let mut out =
        File::create(dest).map_err(|e| format!("Failed to create '{}': {e}", dest.display()))?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Error reading kernel response body: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Error writing kernel file '{}': {e}", dest.display()))?;
    }
    out.flush()
        .map_err(|e| format!("Error flushing kernel file '{}': {e}", dest.display()))
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_fake_elf64_x86_64(path: &Path) {
        let mut bytes = vec![0u8; 128];
        bytes[0..4].copy_from_slice(&ELF_MAGIC);
        bytes[4] = ELF_CLASS_64;
        bytes[18..20].copy_from_slice(&ELF_MACHINE_X86_64.to_le_bytes());
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn kernel_config_set_and_resolve_roundtrip() {
        let root = std::env::temp_dir().join(format!("tinbox_kern_test_{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();

        let fake_elf = root.join("vmlinux-test.elf");
        make_fake_elf64_x86_64(&fake_elf);

        let info = kernel_set(&root, &fake_elf, Some(VmmBackend::OpenVmm), None).unwrap();
        assert!(info.elf64_x86_64);
        assert_eq!(info.size_bytes, 128);
        assert!(info.license_notice.contains("GPL-2.0-only"));

        let resolved = resolve_kernel_path(&root, VmmBackend::OpenVmm, None).unwrap();
        assert_eq!(resolved.source, "config-backend");
        assert!(resolved.path.ends_with("vmlinux-test.elf"));

        // CLI override wins over config
        let cli_path = PathBuf::from("C:/override/vmlinux.elf");
        let cli_res = resolve_kernel_path(&root, VmmBackend::OpenVmm, Some(&cli_path)).unwrap();
        assert_eq!(cli_res.source, "cli");
        assert_eq!(cli_res.path, cli_path);

        // Fetch without URL explains GPLv2 separation cleanly
        let fetch_rep = kernel_fetch(&root, &KernelFetchOptions::default()).unwrap();
        assert!(!fetch_rep.fetched);
        assert!(!fetch_rep.guidance.is_empty());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_non_elf_file_and_bad_sha256() {
        let root = std::env::temp_dir().join(format!("tinbox_kern_bad_{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();

        let bad = root.join("not_elf.bin");
        fs::write(&bad, vec![0xAAu8; 128]).unwrap();
        assert!(inspect_kernel_file(&bad, None).is_err());

        let good = root.join("good.elf");
        make_fake_elf64_x86_64(&good);
        assert!(inspect_kernel_file(&good, Some("0000000000000000")).is_err());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn verifies_wave1_sample_release_manifest_signature_and_rejects_tamper() {
        let sample_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("09-v1-readiness")
            .join("kernel-release")
            .join("sample-release");
        let manifest_path = sample_dir.join("kernels-manifest.json");
        let sig_path = sample_dir.join("kernels-manifest.json.sig");
        let pub_path = sample_dir.join("release-public-key.hex");
        if !manifest_path.is_file() || !sig_path.is_file() || !pub_path.is_file() {
            return;
        }

        let manifest_bytes = fs::read(&manifest_path).unwrap();
        let sig_text = fs::read_to_string(&sig_path).unwrap();
        let (pubkey_default, hex_default) = resolve_pubkey(None).unwrap();
        let (pubkey_file, hex_file) = resolve_pubkey(pub_path.to_str()).unwrap();
        assert_eq!(pubkey_default, pubkey_file);
        assert_eq!(hex_default, hex_file);

        let parsed =
            verify_and_parse_manifest(&manifest_bytes, &sig_text, &pubkey_default).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(parsed.kernels.contains_key("whpx"));
        assert!(parsed.kernels.contains_key("openvmm"));

        // Tamper manifest byte -> must fail
        let mut tampered_manifest = manifest_bytes.clone();
        tampered_manifest[10] ^= 0x01;
        assert!(verify_and_parse_manifest(&tampered_manifest, &sig_text, &pubkey_default).is_err());

        // Tamper signature hex -> must fail
        let mut tampered_sig = sig_text.trim().as_bytes().to_vec();
        tampered_sig[0] = if tampered_sig[0] == b'0' { b'1' } else { b'0' };
        let tampered_sig_str = String::from_utf8(tampered_sig).unwrap();
        assert!(
            verify_and_parse_manifest(&manifest_bytes, &tampered_sig_str, &pubkey_default).is_err()
        );
    }

    #[test]
    fn builds_https_capable_http_agent() {
        assert!(build_http_agent(15).is_ok());
    }
}
