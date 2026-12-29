//! HTTP agent construction (Windows SChannel TLS) and OCI Registry Bearer/Basic auth helpers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use crate::oci::auth::{basic_auth_header, RegistryCredential};

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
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

pub(crate) fn build_http_agent_with_timeouts(
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<ureq::Agent, String> {
    let connector = native_tls::TlsConnector::new()
        .map_err(|e| format!("Failed to initialize Windows SChannel TLS connector: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(connector))
        .timeout_connect(connect_timeout)
        .timeout_read(read_timeout)
        .user_agent("tinbox/0.3")
        .build())
}

pub(crate) fn build_http_agent() -> Result<ureq::Agent, String> {
    build_http_agent_with_timeouts(Duration::from_secs(15), Duration::from_secs(120))
}

fn is_basic_challenge(header: &str) -> bool {
    let trimmed = header.trim_start();
    let scheme = trimmed
        .split_once(char::is_whitespace)
        .map_or(trimmed, |(s, _)| s);
    scheme.eq_ignore_ascii_case("basic")
}

fn fetch_bearer_token(
    agent: &ureq::Agent,
    www_auth: &str,
    cred: Option<&RegistryCredential>,
) -> Result<String, String> {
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
    if let Some(c) = cred {
        req = req.set("Authorization", &basic_auth_header(c));
    }
    let resp = req.call().map_err(|e| match e {
        ureq::Error::Status(401, _) => {
            format!("401 Unauthorized from token endpoint '{realm}'")
        }
        ureq::Error::Status(403, _) => {
            format!("403 Forbidden from token endpoint '{realm}'")
        }
        other => format!("Bearer token request to '{realm}' failed: {other}"),
    })?;
    let body = resp
        .into_string()
        .map_err(|e| format!("Failed to read Bearer token response body: {e}"))?;
    let parsed: TokenResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse Bearer token JSON: {e}"))?;
    parsed.token.or(parsed.access_token).ok_or_else(|| {
        "Registry token endpoint returned neither 'token' nor 'access_token'".to_owned()
    })
}

pub(crate) enum AuthGetError {
    RateLimited(String),
    Other(String),
}

pub(crate) fn authed_get_with_cred(
    agent: &ureq::Agent,
    url: &str,
    accept: Option<&str>,
    token: &mut Option<String>,
    cred: Option<&RegistryCredential>,
) -> Result<ureq::Response, AuthGetError> {
    let mut use_basic = false;
    for attempt in 0..2 {
        let mut req = agent.get(url);
        if let Some(acc) = accept {
            req = req.set("Accept", acc);
        }
        if let Some(tok) = token.as_deref() {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        } else if use_basic {
            if let Some(c) = cred {
                req = req.set("Authorization", &basic_auth_header(c));
            }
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
                if is_basic_challenge(&www) {
                    if cred.is_none() {
                        return Err(AuthGetError::Other(format!(
                            "401 Unauthorized (Basic auth required) for {url}"
                        )));
                    }
                    *token = None;
                    use_basic = true;
                } else {
                    let new_tok =
                        fetch_bearer_token(agent, &www, cred).map_err(AuthGetError::Other)?;
                    *token = Some(new_tok);
                }
            }
            Err(ureq::Error::Status(401, _)) => {
                return Err(AuthGetError::Other(format!("401 Unauthorized for {url}")));
            }
            Err(ureq::Error::Status(403, _)) => {
                return Err(AuthGetError::Other(format!("403 Forbidden for {url}")));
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
