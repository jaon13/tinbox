//! Native Windows OCI Registry v2 pull client (Bearer auth, manifest list / OCI index
//! `linux/amd64` resolution, config JSON fetch, SHA-256 verified `.tar.gz` layer cache).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::oci::store::ImageStore;

const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";
const PUBLIC_ECR_FALLBACK_REGISTRY: &str = "public.ecr.aws";

const MANIFEST_ACCEPT: &str = concat!(
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.docker.distribution.manifest.list.v2+json, ",
    "application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json"
);

/// Parsed OCI image reference (`<registry>/<repository>:<tag>` or `@<digest>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub original: String,
    pub registry: String,
    pub repository: String,
    pub reference: String,
}

impl ImageRef {
    /// Parses a Docker/OCI image reference (e.g. `alpine:latest`, `ghcr.io/org/app:v1`).
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("Image reference cannot be empty".to_owned());
        }
        let (name_part, reference) = if let Some((n, d)) = trimmed.split_once('@') {
            (n, d.to_owned())
        } else {
            let last_slash = trimmed.rfind('/');
            let colon_pos = trimmed.rfind(':');
            match (last_slash, colon_pos) {
                (Some(s), Some(c)) if c > s => (&trimmed[..c], trimmed[c + 1..].to_owned()),
                (None, Some(c)) => (&trimmed[..c], trimmed[c + 1..].to_owned()),
                _ => (trimmed, "latest".to_owned()),
            }
        };

        let (registry, repository) = match name_part.split_once('/') {
            Some((first, rest))
                if first.contains('.') || first.contains(':') || first == "localhost" =>
            {
                let reg = if first == "docker.io" || first == "index.docker.io" {
                    DOCKER_HUB_REGISTRY.to_owned()
                } else {
                    first.to_owned()
                };
                let repo = if reg == DOCKER_HUB_REGISTRY && !rest.contains('/') {
                    format!("library/{rest}")
                } else {
                    rest.to_owned()
                };
                (reg, repo)
            }
            Some(_) => (DOCKER_HUB_REGISTRY.to_owned(), name_part.to_owned()),
            None => (
                DOCKER_HUB_REGISTRY.to_owned(),
                format!("library/{name_part}"),
            ),
        };

        let normalized_original = if !trimmed.contains('@') && !trimmed.contains(':') {
            format!("{trimmed}:latest")
        } else {
            trimmed.to_owned()
        };

        Ok(Self {
            original: normalized_original,
            registry,
            repository,
            reference,
        })
    }

    /// Returns an AWS Public ECR mirror reference for Docker Hub official `library/*` images.
    #[must_use]
    pub fn docker_hub_ecr_fallback(&self) -> Option<Self> {
        if self.registry == DOCKER_HUB_REGISTRY && self.repository.starts_with("library/") {
            Some(Self {
                original: self.original.clone(),
                registry: PUBLIC_ECR_FALLBACK_REGISTRY.to_owned(),
                repository: format!("docker/{}", self.repository),
                reference: self.reference.clone(),
            })
        } else {
            None
        }
    }
}

/// Subset of OCI Image Config JSON needed to launch containers.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct OciRuntimeConfig {
    #[serde(rename = "Entrypoint", default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(rename = "Cmd", default)]
    pub cmd: Option<Vec<String>>,
    #[serde(rename = "Env", default)]
    pub env: Option<Vec<String>>,
    #[serde(rename = "WorkingDir", default)]
    pub working_dir: Option<String>,
    #[serde(rename = "User", default)]
    pub user: Option<String>,
}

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

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

/// Result of pulling an OCI image's manifest, config, and SHA-256 verified layers.
#[derive(Debug, Clone)]
pub struct PulledImage {
    pub image_ref: ImageRef,
    pub used_fallback: bool,
    pub manifest_digest: String,
    pub config_digest: String,
    pub config_raw_json: Vec<u8>,
    pub runtime_config: OciRuntimeConfig,
    pub layer_digests: Vec<String>,
    pub layer_paths: Vec<PathBuf>,
    pub cache_hits: usize,
    pub bytes_downloaded: u64,
}

/// Parses a `WWW-Authenticate: Bearer realm="...",service="...",scope="..."` header.
#[must_use]
pub fn parse_www_authenticate(header: &str) -> Option<BTreeMap<String, String>> {
    let rest = header
        .strip_prefix("Bearer ")
        .or_else(|| header.strip_prefix("bearer "))?;
    let mut map = BTreeMap::new();
    let mut cur = rest.trim();
    while !cur.is_empty() {
        let eq = cur.find('=')?;
        let key = cur[..eq].trim().to_ascii_lowercase();
        cur = cur[eq + 1..].trim_start();
        let value = if let Some(after_q) = cur.strip_prefix('"') {
            let end_q = after_q.find('"')?;
            let v = after_q[..end_q].to_owned();
            cur = after_q[end_q + 1..].trim_start();
            if let Some(after_comma) = cur.strip_prefix(',') {
                cur = after_comma.trim_start();
            }
            v
        } else if let Some(comma) = cur.find(',') {
            let v = cur[..comma].trim().to_owned();
            cur = cur[comma + 1..].trim_start();
            v
        } else {
            let v = cur.trim().to_owned();
            cur = "";
            v
        };
        map.insert(key, value);
    }
    Some(map)
}

fn build_http_agent() -> Result<ureq::Agent, String> {
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("Failed to initialize Windows SChannel TLS connector: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(120))
        .user_agent("tinbox/0.1")
        .build())
}

fn fetch_bearer_token(agent: &ureq::Agent, www_auth: &str) -> Result<String, String> {
    let params = parse_www_authenticate(www_auth)
        .ok_or_else(|| format!("Unsupported WWW-Authenticate header: '{www_auth}'"))?;
    let realm = params
        .get("realm")
        .ok_or_else(|| format!("WWW-Authenticate missing realm: '{www_auth}'"))?;

    let mut req = agent.get(realm);
    if let Some(service) = params.get("service") {
        req = req.query("service", service);
    }
    if let Some(scope) = params.get("scope") {
        req = req.query("scope", scope);
    }
    let resp = req
        .call()
        .map_err(|e| format!("Bearer token request to '{realm}' failed: {e}"))?;
    let body = resp
        .into_string()
        .map_err(|e| format!("Failed to read Bearer token response body: {e}"))?;
    let parsed: TokenResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse Bearer token JSON: {e}"))?;
    parsed.token.or(parsed.access_token).ok_or_else(|| {
        "Registry token endpoint returned neither 'token' nor 'access_token'".to_owned()
    })
}

enum AuthGetError {
    RateLimited(String),
    Other(String),
}

fn authed_get(
    agent: &ureq::Agent,
    url: &str,
    accept: Option<&str>,
    token: &mut Option<String>,
) -> Result<ureq::Response, AuthGetError> {
    for attempt in 0..2 {
        let mut req = agent.get(url);
        if let Some(acc) = accept {
            req = req.set("Accept", acc);
        }
        if let Some(tok) = token.as_deref() {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        match req.call() {
            Ok(resp) => return Ok(resp),
            Err(ureq::Error::Status(401, resp)) if attempt == 0 => {
                let www = resp
                    .header("www-authenticate")
                    .or_else(|| resp.header("WWW-Authenticate"))
                    .ok_or_else(|| {
                        AuthGetError::Other(format!(
                            "401 Unauthorized without WWW-Authenticate for {url}"
                        ))
                    })?
                    .to_owned();
                let new_tok = fetch_bearer_token(agent, &www).map_err(AuthGetError::Other)?;
                *token = Some(new_tok);
            }
            Err(ureq::Error::Status(429, _)) => {
                return Err(AuthGetError::RateLimited(format!(
                    "HTTP 429 rate-limited by registry on {url}"
                )));
            }
            Err(e) => {
                return Err(AuthGetError::Other(format!("HTTP GET {url} failed: {e}")));
            }
        }
    }
    Err(AuthGetError::Other(format!(
        "Authentication failed after retry for {url}"
    )))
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
) -> Result<(Vec<u8>, String), AuthGetError> {
    let url = format!(
        "https://{}/v2/{}/manifests/{reference}",
        img.registry, img.repository
    );
    let resp = authed_get(agent, &url, Some(MANIFEST_ACCEPT), token)?;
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

fn select_linux_amd64_digest(manifests: &[Descriptor]) -> Result<String, String> {
    let chosen = manifests.iter().find(|m| {
        m.platform
            .as_ref()
            .is_some_and(|p| p.os == "linux" && p.architecture == "amd64")
    });
    match chosen {
        Some(desc) => Ok(desc.digest.clone()),
        None => Err("Manifest list / OCI index contains no linux/amd64 entry".to_owned()),
    }
}

fn download_verified_blob(
    agent: &ureq::Agent,
    img: &ImageRef,
    digest: &str,
    dest: &Path,
    token: &mut Option<String>,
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
    let resp = authed_get(agent, &url, None, token)?;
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
) -> Result<PulledImage, AuthGetError> {
    store.ensure_dirs().map_err(AuthGetError::Other)?;
    let mut token: Option<String> = None;

    let (mut manifest_bytes, mut manifest_digest) =
        fetch_manifest_bytes(agent, img, &img.reference, &mut token)?;
    let mut env: ManifestEnvelope = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        AuthGetError::Other(format!("Failed to parse top-level manifest JSON: {e}"))
    })?;

    if let Some(list) = env.manifests {
        let child_digest = select_linux_amd64_digest(&list).map_err(AuthGetError::Other)?;
        let (child_bytes, child_hdr_digest) =
            fetch_manifest_bytes(agent, img, &child_digest, &mut token)?;
        manifest_bytes = child_bytes;
        manifest_digest = child_hdr_digest;
        env = serde_json::from_slice(&manifest_bytes).map_err(|e| {
            AuthGetError::Other(format!(
                "Failed to parse linux/amd64 manifest JSON ({}): {e}",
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
    let (cfg_hit, cfg_bytes) =
        download_verified_blob(agent, img, &config_desc.digest, &cfg_path, &mut token)?;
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
        let (hit, dl) = download_verified_blob(agent, img, &layer.digest, &path, &mut token)?;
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

/// Pulls an OCI image (`linux/amd64`) directly on Windows using OCI Registry v2.
///
/// Falls back to `public.ecr.aws/docker/library/<name>:<tag>` ONLY if Docker Hub returns HTTP 429.
pub fn pull_oci_image(reference: &str, store: &ImageStore) -> Result<PulledImage, String> {
    let parsed = ImageRef::parse(reference)?;
    let agent = build_http_agent()?;
    match pull_from_registry(&agent, &parsed, store, false) {
        Ok(pulled) => Ok(pulled),
        Err(AuthGetError::RateLimited(msg)) => {
            if let Some(fallback) = parsed.docker_hub_ecr_fallback() {
                eprintln!(
                    "Warning: {msg}; falling back to {}/{}:{}",
                    fallback.registry, fallback.repository, fallback.reference
                );
                pull_from_registry(&agent, &fallback, store, true).map_err(|e| match e {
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
    fn parses_docker_hub_and_custom_image_references() {
        let alpine = ImageRef::parse("alpine:latest").unwrap();
        assert_eq!(alpine.registry, "registry-1.docker.io");
        assert_eq!(alpine.repository, "library/alpine");
        assert_eq!(alpine.reference, "latest");

        let bare = ImageRef::parse("alpine").unwrap();
        assert_eq!(bare.original, "alpine:latest");
        assert_eq!(bare.repository, "library/alpine");

        let ghcr = ImageRef::parse("ghcr.io/org/tool:v1.2").unwrap();
        assert_eq!(ghcr.registry, "ghcr.io");
        assert_eq!(ghcr.repository, "org/tool");
        assert_eq!(ghcr.reference, "v1.2");

        let ecr = alpine.docker_hub_ecr_fallback().unwrap();
        assert_eq!(ecr.registry, "public.ecr.aws");
        assert_eq!(ecr.repository, "docker/library/alpine");
    }

    #[test]
    fn parses_bearer_www_authenticate_header() {
        let hdr = r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/alpine:pull""#;
        let parsed = parse_www_authenticate(hdr).unwrap();
        assert_eq!(
            parsed.get("realm").map(String::as_str),
            Some("https://auth.docker.io/token")
        );
        assert_eq!(
            parsed.get("service").map(String::as_str),
            Some("registry.docker.io")
        );
        assert_eq!(
            parsed.get("scope").map(String::as_str),
            Some("repository:library/alpine:pull")
        );
    }
}
