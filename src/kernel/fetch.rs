//! Signed manifest verification (Ed25519) and HTTPS download for external `vmlinux` kernels.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::ed25519::{decode_hex_exact, verify_strict};
use crate::vmm::VmmBackend;

use super::config::{inspect_kernel_file, kernel_set};
use super::{
    KernelFetchOptions, KernelFetchReport, KernelReleaseManifest,
    DEFAULT_KERNEL_RELEASE_PUBKEY_HEX, KERNEL_LICENSE_NOTICE,
};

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

pub(super) fn fetch_and_verify_manifest(
    manifest_url: &str,
    pubkey: Option<&str>,
    allow_unsigned: bool,
) -> Result<(bool, Option<String>, KernelReleaseManifest), String> {
    let manifest_bytes = download_bytes(manifest_url, 1024 * 1024)?;

    if allow_unsigned {
        let parsed: KernelReleaseManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| format!("Failed to parse kernels-manifest.json: {e}"))?;
        if parsed.schema_version != 1 {
            return Err(format!(
                "Unsupported kernels-manifest.json schema_version {} (expected 1)",
                parsed.schema_version
            ));
        }
        Ok((false, None, parsed))
    } else {
        let (pubkey_bytes, pubkey_hex) = resolve_pubkey(pubkey)?;
        let sig_url = format!("{manifest_url}.sig");
        let sig_bytes = download_bytes(&sig_url, 4096)?;
        let sig_text = String::from_utf8(sig_bytes)
            .map_err(|e| format!("Signature file '{sig_url}' is not valid UTF-8: {e}"))?;
        let parsed = verify_and_parse_manifest(&manifest_bytes, &sig_text, &pubkey_bytes)?;
        Ok((true, Some(pubkey_hex), parsed))
    }
}

fn fetch_from_signed_manifest(
    engine_root: &Path,
    manifest_url: &str,
    opts: &KernelFetchOptions,
) -> Result<KernelFetchReport, String> {
    validate_http_url(manifest_url)?;

    let profile = opts.profile.unwrap_or(VmmBackend::Whpx);
    let (ed25519_verified, pubkey_hex, manifest) =
        fetch_and_verify_manifest(manifest_url, opts.pubkey.as_deref(), opts.allow_unsigned)?;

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

pub(super) fn validate_https_url(raw_url: &str) -> Result<(), String> {
    if !raw_url.starts_with("https://") {
        return Err(format!(
            "Unsupported kernel URL '{raw_url}': expected https://"
        ));
    }
    Ok(())
}

pub(super) fn cleanup_tmp(path: &Path) {
    if path.exists() {
        if let Err(rm_err) = fs::remove_file(path) {
            eprintln!(
                "Warning: failed to remove invalid temp kernel '{}': {rm_err}",
                path.display()
            );
        }
    }
}

pub(super) fn build_http_agent(read_timeout_secs: u64) -> Result<ureq::Agent, String> {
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

pub(super) fn download_to_file(url: &str, dest: &Path) -> Result<(), String> {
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
