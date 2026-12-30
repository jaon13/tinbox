//! OCI manifest resolution (`linux/amd64` / `linux/arm64`), SHA-256 verified blob download, and pull orchestration.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::oci::auth::{lookup_credential, RegistryCredential};
use crate::oci::store::ImageStore;

use super::auth_http::{authed_get_with_cred, build_http_agent, AuthGetError};
use super::{ImageRef, OciRuntimeConfig, PulledImage};

const MANIFEST_ACCEPT: &str = concat!(
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.docker.distribution.manifest.list.v2+json, ",
    "application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json"
);

#[derive(Debug, Default, Clone, Deserialize)]
struct OciImageConfigDoc {
    #[serde(default)]
    config: OciRuntimeConfig,
}

#[derive(Debug, Deserialize)]
struct Descriptor {
    #[serde(rename = "mediaType", default)]
    media_type: String,
    digest: String,
    #[serde(default)]
    platform: Option<Platform>,
}

#[derive(Debug, Deserialize)]
struct Platform {
    #[serde(default)]
    architecture: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    variant: String,
}

#[derive(Debug, Deserialize)]
struct ManifestEnvelope {
    #[serde(rename = "mediaType", default)]
    media_type: String,
    #[serde(default)]
    manifests: Option<Vec<Descriptor>>,
    #[serde(default)]
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Option<Vec<Descriptor>>,
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

/// Computes lowercase hex SHA-256 of a file on disk.
pub fn sha256_hex_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed to open '{}' for SHA-256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read '{}' for SHA-256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn fetch_manifest_bytes(
    agent: &ureq::Agent,
    img: &ImageRef,
    reference: &str,
    token: &mut Option<String>,
    cred: Option<&RegistryCredential>,
) -> Result<(Vec<u8>, String), AuthGetError> {
    let url = format!(
        "https://{}/v2/{}/manifests/{reference}",
        img.registry, img.repository
    );
    let resp = authed_get_with_cred(agent, &url, Some(MANIFEST_ACCEPT), token, cred)?;
    let header_digest = resp
        .header("docker-content-digest")
        .or_else(|| resp.header("Docker-Content-Digest"))
        .map(str::to_owned);
    let mut bytes = Vec::new();
    resp.into_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| AuthGetError::Other(format!("Failed to read manifest body: {e}")))?;
    let digest = header_digest.unwrap_or_else(|| format!("sha256:{}", sha256_hex_bytes(&bytes)));
    Ok((bytes, digest))
}

/// Returns the default OCI architecture matching the compiled host (`"arm64"` or `"amd64"`).
#[must_use]
pub fn default_oci_arch() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "arm64"
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        "amd64"
    }
}

/// Parses a `--platform` string into a canonical OCI architecture (`"amd64"` or `"arm64"`).
pub fn parse_oci_platform_arch(platform: &str) -> Result<&'static str, String> {
    match platform.trim().to_ascii_lowercase().as_str() {
        "linux/amd64" | "amd64" | "x86_64" | "x64" => Ok("amd64"),
        "linux/arm64" | "linux/arm64/v8" | "arm64" | "aarch64" => Ok("arm64"),
        other => Err(format!(
            "Unsupported --platform '{other}' (expected linux/amd64 or linux/arm64)"
        )),
    }
}

fn select_linux_arch_digest(manifests: &[Descriptor], target_arch: &str) -> Result<String, String> {
    let chosen = manifests
        .iter()
        .find(|m| {
            m.platform.as_ref().is_some_and(|p| {
                p.os == "linux"
                    && p.architecture == target_arch
                    && (target_arch != "arm64" || p.variant.is_empty() || p.variant == "v8")
            })
        })
        .or_else(|| {
            manifests.iter().find(|m| {
                m.platform
                    .as_ref()
                    .is_some_and(|p| p.os == "linux" && p.architecture == target_arch)
            })
        });
    match chosen {
        Some(desc) => Ok(desc.digest.clone()),
        None => Err(format!(
            "Manifest list / OCI index contains no linux/{target_arch} entry"
        )),
    }
}

fn download_verified_blob(
    agent: &ureq::Agent,
    img: &ImageRef,
    digest: &str,
    dest: &Path,
    token: &mut Option<String>,
    cred: Option<&RegistryCredential>,
) -> Result<(bool, u64), AuthGetError> {
    let expected_hex = digest
        .strip_prefix("sha256:")
        .ok_or_else(|| AuthGetError::Other(format!("Unsupported blob digest '{digest}'")))?;

    if dest.exists() {
        if let Ok(existing_hex) = sha256_hex_file(dest) {
            if existing_hex == expected_hex {
                return Ok((true, 0));
            }
        }
    }

    let url = format!(
        "https://{}/v2/{}/blobs/{digest}",
        img.registry, img.repository
    );
    let resp = authed_get_with_cred(agent, &url, None, token, cred)?;
    let tmp_path = dest.with_extension("part");
    let mut out = File::create(&tmp_path).map_err(|e| {
        AuthGetError::Other(format!(
            "Failed to create temp blob '{}': {e}",
            tmp_path.display()
        ))
    })?;
    let mut reader = resp.into_reader();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut total: u64 = 0;
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| AuthGetError::Other(format!("Failed reading blob {digest}: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])
            .map_err(|e| AuthGetError::Other(format!("Failed writing blob {digest}: {e}")))?;
        total += n as u64;
    }
    drop(out);

    let actual_hex = format!("{:x}", hasher.finalize());
    if actual_hex != expected_hex {
        if let Err(err) = fs::remove_file(&tmp_path) {
            eprintln!("Failed to remove corrupt temp blob: {err}");
        }
        return Err(AuthGetError::Other(format!(
            "SHA-256 mismatch for blob {digest}: expected {expected_hex}, got {actual_hex}"
        )));
    }
    if dest.exists() {
        fs::remove_file(dest).map_err(|e| {
            AuthGetError::Other(format!(
                "Failed to replace stale blob '{}': {e}",
                dest.display()
            ))
        })?;
    }
    fs::rename(&tmp_path, dest).map_err(|e| {
        AuthGetError::Other(format!(
            "Failed to move verified blob to '{}': {e}",
            dest.display()
        ))
    })?;
    Ok((false, total))
}

fn pull_from_registry(
    agent: &ureq::Agent,
    img: &ImageRef,
    store: &ImageStore,
    used_fallback: bool,
    target_arch: &str,
) -> Result<PulledImage, AuthGetError> {
    store.ensure_dirs().map_err(AuthGetError::Other)?;
    let cred = lookup_credential(&img.registry);
    let mut token: Option<String> = None;

    let (mut manifest_bytes, mut manifest_digest) =
        fetch_manifest_bytes(agent, img, &img.reference, &mut token, cred.as_ref())?;
    let mut env: ManifestEnvelope = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        AuthGetError::Other(format!("Failed to parse top-level manifest JSON: {e}"))
    })?;

    if let Some(list) = env.manifests {
        let child_digest =
            select_linux_arch_digest(&list, target_arch).map_err(AuthGetError::Other)?;
        let (child_bytes, child_hdr_digest) =
            fetch_manifest_bytes(agent, img, &child_digest, &mut token, cred.as_ref())?;
        manifest_bytes = child_bytes;
        manifest_digest = child_hdr_digest;
        env = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            AuthGetError::Other(format!(
                "Failed to parse linux/{target_arch} manifest JSON ({}): {e}",
                env.media_type
            ))
        })?;
    }

    let config_desc = env.config.ok_or_else(|| {
        AuthGetError::Other("Resolved OCI manifest missing 'config' descriptor".to_owned())
    })?;
    let layers = env.layers.ok_or_else(|| {
        AuthGetError::Other("Resolved OCI manifest missing 'layers' array".to_owned())
    })?;
    if layers.is_empty() {
        return Err(AuthGetError::Other(
            "Resolved OCI manifest has zero layers".to_owned(),
        ));
    }

    let mut cache_hits = 0usize;
    let mut bytes_downloaded = 0u64;

    let cfg_path = store
        .blob_path(&config_desc.digest)
        .map_err(AuthGetError::Other)?;
    let (cfg_hit, cfg_bytes) = download_verified_blob(
        agent,
        img,
        &config_desc.digest,
        &cfg_path,
        &mut token,
        cred.as_ref(),
    )?;
    if cfg_hit {
        cache_hits += 1;
    }
    bytes_downloaded += cfg_bytes;

    let config_raw_json = fs::read(&cfg_path)
        .map_err(|e| AuthGetError::Other(format!("Failed to read cached config blob: {e}")))?;
    let cfg_doc: OciImageConfigDoc = serde_json::from_slice(&config_raw_json)
        .map_err(|e| AuthGetError::Other(format!("Failed to parse OCI config JSON: {e}")))?;

    let mut layer_digests = Vec::with_capacity(layers.len());
    let mut layer_paths = Vec::with_capacity(layers.len());
    for layer in &layers {
        if !layer.media_type.is_empty()
            && !layer.media_type.contains("gzip")
            && !layer.media_type.contains("tar")
        {
            return Err(AuthGetError::Other(format!(
                "Unsupported layer mediaType '{}' for {}",
                layer.media_type, layer.digest
            )));
        }
        let path = store
            .blob_path(&layer.digest)
            .map_err(AuthGetError::Other)?;
        let (hit, dl) =
            download_verified_blob(agent, img, &layer.digest, &path, &mut token, cred.as_ref())?;
        if hit {
            cache_hits += 1;
        }
        bytes_downloaded += dl;
        layer_digests.push(layer.digest.clone());
        layer_paths.push(path);
    }

    Ok(PulledImage {
        image_ref: img.clone(),
        used_fallback,
        manifest_digest,
        config_digest: config_desc.digest,
        config_raw_json,
        runtime_config: cfg_doc.config,
        layer_digests,
        layer_paths,
        cache_hits,
        bytes_downloaded,
    })
}

/// Pulls an OCI image for the compiled host architecture (`linux/amd64` or `linux/arm64`).
///
/// Falls back to `public.ecr.aws/docker/library/<name>:<tag>` ONLY if Docker Hub returns HTTP 429.
pub fn pull_oci_image(reference: &str, store: &ImageStore) -> Result<PulledImage, String> {
    pull_oci_image_for_arch(reference, store, default_oci_arch())
}

/// Pulls an OCI image for an explicit target architecture (`"amd64"` or `"arm64"`).
pub fn pull_oci_image_for_arch(
    reference: &str,
    store: &ImageStore,
    target_arch: &str,
) -> Result<PulledImage, String> {
    let parsed = ImageRef::parse(reference)?;
    let agent = build_http_agent()?;
    match pull_from_registry(&agent, &parsed, store, false, target_arch) {
        Ok(pulled) => Ok(pulled),
        Err(AuthGetError::RateLimited(msg)) => {
            if let Some(fallback) = parsed.docker_hub_ecr_fallback() {
                eprintln!(
                    "Warning: {msg}; falling back to {}/{}:{}",
                    fallback.registry, fallback.repository, fallback.reference
                );
                pull_from_registry(&agent, &fallback, store, true, target_arch)
                    .map_err(|e| match e {
                        AuthGetError::RateLimited(m) | AuthGetError::Other(m) => m,
                    })
            } else {
                Err(msg)
            }
        }
        Err(AuthGetError::Other(msg)) => Err(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_platform_and_selects_linux_arch_digest() {
        assert_eq!(parse_oci_platform_arch("linux/amd64").unwrap(), "amd64");
        assert_eq!(parse_oci_platform_arch("aarch64").unwrap(), "arm64");
        assert_eq!(parse_oci_platform_arch("linux/arm64/v8").unwrap(), "arm64");
        assert!(parse_oci_platform_arch("windows/amd64").is_err());

        let manifests = vec![
            Descriptor {
                media_type: String::new(),
                digest: "sha256:amd64".to_owned(),
                platform: Some(Platform {
                    os: "linux".to_owned(),
                    architecture: "amd64".to_owned(),
                    variant: String::new(),
                }),
            },
            Descriptor {
                media_type: String::new(),
                digest: "sha256:arm64v8".to_owned(),
                platform: Some(Platform {
                    os: "linux".to_owned(),
                    architecture: "arm64".to_owned(),
                    variant: "v8".to_owned(),
                }),
            },
        ];
        assert_eq!(
            select_linux_arch_digest(&manifests, "amd64").unwrap(),
            "sha256:amd64"
        );
        assert_eq!(
            select_linux_arch_digest(&manifests, "arm64").unwrap(),
            "sha256:arm64v8"
        );
        assert!(select_linux_arch_digest(&manifests, "riscv64").is_err());
    }
}
