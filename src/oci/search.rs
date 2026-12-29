//! User-initiated OCI registry search (`docker.io`, `quay.io`) and OCI v2 tag listing.

use std::cmp::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::oci::auth::lookup_credential;
use crate::oci::pull::{
    authed_get_with_cred, build_http_agent_with_timeouts, AuthGetError, ImageRef,
};

const SEARCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SEARCH_READ_TIMEOUT: Duration = Duration::from_secs(20);

/// A single repository hit returned by an OCI registry search API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistrySearchHit {
    pub registry: String,
    pub name: String,
    pub description: String,
    pub star_count: u64,
    pub is_official: bool,
    pub is_automated: bool,
}

/// Tag list returned by standard OCI Distribution v2 `/v2/<repo>/tags/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryTagList {
    pub registry: String,
    pub repository: String,
    pub tags: Vec<String>,
}

/// Curated quick-start OCI image preset for UI and onboarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuickImagePreset {
    pub reference: &'static str,
    pub label: &'static str,
    pub category: &'static str,
}

/// Built-in quick-start container image presets.
pub const QUICK_IMAGE_PRESETS: &[QuickImagePreset] = &[
    QuickImagePreset {
        reference: "alpine:latest",
        label: "Alpine Linux",
        category: "Base",
    },
    QuickImagePreset {
        reference: "nginx:alpine",
        label: "Nginx",
        category: "Web",
    },
    QuickImagePreset {
        reference: "redis:7-alpine",
        label: "Redis 7",
        category: "Cache",
    },
    QuickImagePreset {
        reference: "postgres:16-alpine",
        label: "PostgreSQL 16",
        category: "Database",
    },
    QuickImagePreset {
        reference: "python:3.12-slim",
        label: "Python 3.12",
        category: "Runtime",
    },
    QuickImagePreset {
        reference: "node:22-alpine",
        label: "Node.js 22",
        category: "Runtime",
    },
    QuickImagePreset {
        reference: "caddy:2-alpine",
        label: "Caddy 2",
        category: "Web",
    },
    QuickImagePreset {
        reference: "busybox:latest",
        label: "BusyBox",
        category: "Base",
    },
];

#[derive(Debug, Deserialize)]
struct DockerHubSearchResponse {
    #[serde(default)]
    results: Vec<DockerHubSearchItem>,
}

#[derive(Debug, Deserialize)]
struct DockerHubSearchItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    star_count: u64,
    #[serde(default)]
    is_official: bool,
    #[serde(default)]
    is_automated: bool,
}

#[derive(Debug, Deserialize)]
struct QuaySearchResponse {
    #[serde(default)]
    results: Vec<QuaySearchItem>,
}

#[derive(Debug, Deserialize)]
struct QuayNamespace {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct QuaySearchItem {
    #[serde(default)]
    name: String,
    #[serde(default)]
    namespace: Option<QuayNamespace>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    popularity: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct TagsListResponse {
    #[serde(default)]
    tags: Option<Vec<String>>,
}

/// RFC 3986 percent-encoding for URL query values.
#[must_use]
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn parse_docker_hub_search(body: &str, limit: usize) -> Result<Vec<RegistrySearchHit>, String> {
    let parsed: DockerHubSearchResponse = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse docker.io search JSON: {e}"))?;
    Ok(parsed
        .results
        .into_iter()
        .take(limit)
        .map(|item| RegistrySearchHit {
            registry: "docker.io".to_owned(),
            name: item.name,
            description: item.description.unwrap_or_default(),
            star_count: item.star_count,
            is_official: item.is_official,
            is_automated: item.is_automated,
        })
        .collect())
}

fn parse_quay_search(body: &str, limit: usize) -> Result<Vec<RegistrySearchHit>, String> {
    let parsed: QuaySearchResponse = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse quay.io search JSON: {e}"))?;
    Ok(parsed
        .results
        .into_iter()
        .take(limit)
        .map(|item| {
            let full_name = match item.namespace.map(|ns| ns.name).filter(|s| !s.is_empty()) {
                Some(ns) => format!("{ns}/{}", item.name),
                None => item.name,
            };
            let stars = item
                .popularity
                .unwrap_or(0.0)
                .clamp(0.0, 1_000_000_000.0)
                .round() as u64;
            RegistrySearchHit {
                registry: "quay.io".to_owned(),
                name: full_name,
                description: item.description.unwrap_or_default(),
                star_count: stars,
                is_official: false,
                is_automated: false,
            }
        })
        .collect())
}

fn sort_and_cap_tags(mut tags: Vec<String>, limit: usize) -> Vec<String> {
    tags.sort_by(|a, b| match (a == "latest", b == "latest") {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => cmp_natural_desc(a, b),
    });
    tags.truncate(limit);
    tags
}

fn cmp_natural_desc(a: &str, b: &str) -> Ordering {
    let mut ai = a.as_bytes();
    let mut bi = b.as_bytes();
    while !ai.is_empty() && !bi.is_empty() {
        let a_digit = ai[0].is_ascii_digit();
        let b_digit = bi[0].is_ascii_digit();
        if a_digit && b_digit {
            let a_len = ai.iter().take_while(|c| c.is_ascii_digit()).count();
            let b_len = bi.iter().take_while(|c| c.is_ascii_digit()).count();
            let a_num = &ai[..a_len];
            let b_num = &bi[..b_len];
            let a_trim = trim_leading_zeros(a_num);
            let b_trim = trim_leading_zeros(b_num);
            let ord = b_trim
                .len()
                .cmp(&a_trim.len())
                .then_with(|| b_trim.cmp(a_trim));
            if ord != Ordering::Equal {
                return ord;
            }
            ai = &ai[a_len..];
            bi = &bi[b_len..];
        } else {
            let ord = bi[0].cmp(&ai[0]);
            if ord != Ordering::Equal {
                return ord;
            }
            ai = &ai[1..];
            bi = &bi[1..];
        }
    }
    bi.len().cmp(&ai.len())
}

fn trim_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first_nz = bytes.iter().position(|&b| b != b'0').unwrap_or(bytes.len());
    &bytes[first_nz..]
}

fn parse_tags_json(body: &str, limit: usize) -> Result<Vec<String>, String> {
    let parsed: TagsListResponse = serde_json::from_str(body)
        .map_err(|e| format!("Failed to parse OCI tags list JSON: {e}"))?;
    Ok(sort_and_cap_tags(parsed.tags.unwrap_or_default(), limit))
}

fn fetch_search_body(agent: &ureq::Agent, registry: &str, url: &str) -> Result<String, String> {
    match agent.get(url).call() {
        Ok(resp) => resp
            .into_string()
            .map_err(|e| format!("Failed to read search response from {registry}: {e}")),
        Err(ureq::Error::Status(429, _)) => Err(format!(
            "Rate limited (HTTP 429) by {registry} search API. Wait briefly or run `tinbox pull <image>` directly."
        )),
        Err(e) => Err(format!("Registry search request to {registry} failed: {e}")),
    }
}

/// Searches `docker.io` or `quay.io` for OCI repositories (user-initiated only).
pub fn search_registry(
    registry: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<RegistrySearchHit>, String> {
    let trimmed_query = query.trim();
    if trimmed_query.is_empty() {
        return Err("Search query cannot be empty".to_owned());
    }
    let capped = limit.clamp(1, 100);
    let reg_lower = registry.trim().to_ascii_lowercase();
    let enc = percent_encode(trimmed_query);
    let agent = build_http_agent_with_timeouts(SEARCH_CONNECT_TIMEOUT, SEARCH_READ_TIMEOUT)?;

    match reg_lower.as_str() {
        "" | "docker.io" | "index.docker.io" | "registry-1.docker.io" => {
            let url = format!("https://index.docker.io/v1/search?q={enc}&n={capped}");
            let body = fetch_search_body(&agent, "docker.io", &url)?;
            parse_docker_hub_search(&body, capped)
        }
        "quay.io" => {
            let url = format!("https://quay.io/api/v1/find/repositories?query={enc}");
            let body = fetch_search_body(&agent, "quay.io", &url)?;
            parse_quay_search(&body, capped)
        }
        other => Err(format!(
            "Search API is not supported for '{other}'. Supported search registries: docker.io, quay.io. You can still pull directly with `tinbox pull {other}/<repo>:<tag>`."
        )),
    }
}

/// Lists tags for an OCI repository using standard Distribution v2 `/v2/<repo>/tags/list`.
pub fn list_registry_tags(image_ref: &str, limit: usize) -> Result<RegistryTagList, String> {
    let img = ImageRef::parse(image_ref)?;
    let capped = limit.clamp(1, 200);
    let agent = build_http_agent_with_timeouts(SEARCH_CONNECT_TIMEOUT, SEARCH_READ_TIMEOUT)?;
    let cred = lookup_credential(&img.registry);

    match fetch_tags_for_ref(&agent, &img, capped, cred.as_ref()) {
        Ok(tags) => Ok(RegistryTagList {
            registry: img.registry,
            repository: img.repository,
            tags,
        }),
        Err(AuthGetError::RateLimited(msg)) => {
            if let Some(fb) = img.docker_hub_ecr_fallback() {
                let tags = fetch_tags_for_ref(&agent, &fb, capped, None).map_err(|e| match e {
                    AuthGetError::RateLimited(m) | AuthGetError::Other(m) => m,
                })?;
                Ok(RegistryTagList {
                    registry: fb.registry,
                    repository: fb.repository,
                    tags,
                })
            } else {
                Err(msg)
            }
        }
        Err(AuthGetError::Other(msg)) => Err(msg),
    }
}

fn fetch_tags_for_ref(
    agent: &ureq::Agent,
    img: &ImageRef,
    limit: usize,
    cred: Option<&crate::oci::auth::RegistryCredential>,
) -> Result<Vec<String>, AuthGetError> {
    // Omit `?n=` so registries (e.g. Docker Hub) do not truncate lexicographically before sorting.
    let url = format!("https://{}/v2/{}/tags/list", img.registry, img.repository);
    let mut token = None;
    let resp = authed_get_with_cred(agent, &url, None, &mut token, cred)?;
    let body = resp
        .into_string()
        .map_err(|e| AuthGetError::Other(format!("Failed to read tags response body: {e}")))?;
    parse_tags_json(&body, limit).map_err(AuthGetError::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encodes_query_strings() {
        assert_eq!(percent_encode("alpine"), "alpine");
        assert_eq!(percent_encode("my org/app:1"), "my%20org%2Fapp%3A1");
        assert_eq!(percent_encode("a-b_c.d~e"), "a-b_c.d~e");
    }

    #[test]
    fn parses_docker_hub_search_json() {
        let json = r#"{
            "results": [
                {
                    "name": "nginx",
                    "description": "Official build of Nginx.",
                    "star_count": 20000,
                    "is_official": true,
                    "is_automated": false
                },
                {
                    "name": "bitnami/nginx",
                    "description": null,
                    "star_count": 120,
                    "is_official": false,
                    "is_automated": true
                }
            ]
        }"#;
        let hits = parse_docker_hub_search(json, 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].registry, "docker.io");
        assert_eq!(hits[0].name, "nginx");
        assert!(hits[0].is_official);
        assert_eq!(hits[0].star_count, 20000);
    }

    #[test]
    fn parses_quay_search_json() {
        let json = r#"{
            "results": [
                {
                    "name": "coreos-etcd",
                    "namespace": { "name": "coreos" },
                    "description": "Distributed key-value store",
                    "popularity": 42.6
                }
            ]
        }"#;
        let hits = parse_quay_search(json, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].registry, "quay.io");
        assert_eq!(hits[0].name, "coreos/coreos-etcd");
        assert_eq!(hits[0].star_count, 43);
        assert!(!hits[0].is_official);
    }

    #[test]
    fn parses_and_sorts_oci_tags() {
        let json = r#"{"name":"library/alpine","tags":["3.9","3.20","latest","3.19","edge"]}"#;
        let tags = parse_tags_json(json, 4).unwrap();
        assert_eq!(tags, vec!["latest", "edge", "3.20", "3.19"]);
    }
}
