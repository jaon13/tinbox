//! Native Windows OCI Registry v2 pull client (Bearer auth, manifest list / OCI index
//! `linux/amd64` resolution, config JSON fetch, SHA-256 verified `.tar.gz` layer cache).

mod auth_http;
mod download;

pub use auth_http::parse_www_authenticate;
pub(crate) use auth_http::{
    authed_get_with_cred, build_http_agent, build_http_agent_with_timeouts, AuthGetError,
};
pub use download::{
    default_oci_arch, parse_oci_platform_arch, pull_oci_image, pull_oci_image_for_arch,
    sha256_hex_file,
};

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const DOCKER_HUB_REGISTRY: &str = "registry-1.docker.io";
const PUBLIC_ECR_FALLBACK_REGISTRY: &str = "public.ecr.aws";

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
