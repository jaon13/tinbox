//! Low-level YAML scalar/list/mapping and port/volume token parsers for `compose.yaml`.

use std::path::{Path, PathBuf};

use crate::virtio::vsock::PortForwardRule;
use crate::volume::VolumeStore;

pub(super) fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single && (i == 0 || bytes[i - 1] != b'\\') {
            in_double = !in_double;
        } else if b == b'#'
            && !in_single
            && !in_double
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            return &line[..i];
        }
    }
    line
}

pub(in crate::compose) fn unquote_yaml_scalar(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        t[1..t.len() - 1].replace("''", "'")
    } else {
        t.to_owned()
    }
}

pub(in crate::compose::parser) fn parse_inline_yaml_list(val: &str) -> Result<Vec<String>, String> {
    let trimmed = val.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(format!("Expected inline YAML list, got '{trimmed}'"));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_bs = false;
    for ch in inner.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == '"' && !in_single && !prev_bs {
            in_double = !in_double;
            cur.push(ch);
        } else if ch == ',' && !in_single && !in_double {
            items.push(unquote_yaml_scalar(&cur));
            cur.clear();
        } else {
            cur.push(ch);
        }
        prev_bs = ch == '\\' && in_double && !prev_bs;
    }
    if !cur.trim().is_empty() {
        items.push(unquote_yaml_scalar(&cur));
    }
    Ok(items)
}

pub(super) fn parse_port_mapping(spec: &str) -> Result<PortForwardRule, String> {
    let cleaned = unquote_yaml_scalar(spec);
    let cleaned = cleaned.split('/').next().unwrap_or(&cleaned);
    let parts: Vec<&str> = cleaned.split(':').collect();
    let (host_str, guest_str) = match parts.as_slice() {
        [h, g] => (*h, *g),
        [_, h, g] => (*h, *g),
        _ => {
            return Err(format!(
                "Invalid compose port mapping '{spec}': expected '<host>:<guest>'"
            ));
        }
    };
    let host_port = host_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid compose host port '{host_str}' in '{spec}'"))?;
    let guest_port = guest_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid compose guest port '{guest_str}' in '{spec}'"))?;
    if host_port == 0 || guest_port == 0 {
        return Err(format!(
            "Compose port mapping '{spec}' must use ports 1..=65535"
        ));
    }
    Ok(PortForwardRule {
        host_port,
        guest_port,
    })
}

pub(super) fn parse_expose_port(spec: &str) -> Result<u16, String> {
    let cleaned = unquote_yaml_scalar(spec);
    let cleaned = cleaned.split('/').next().unwrap_or(&cleaned).trim();
    let port = cleaned
        .parse::<u16>()
        .map_err(|_| format!("Invalid compose expose port '{spec}': expected 1..=65535"))?;
    if port == 0 {
        return Err(format!("Compose expose port '{spec}' must be 1..=65535"));
    }
    Ok(port)
}

pub(super) fn push_unique_u16(list: &mut Vec<u16>, port: u16) {
    if !list.contains(&port) {
        list.push(port);
    }
}

pub(in crate::compose::parser) fn push_unique_string(list: &mut Vec<String>, val: String) {
    if !val.is_empty() && !list.contains(&val) {
        list.push(val);
    }
}

pub(super) fn parse_volume_mapping(
    spec: &str,
    base_dir: &Path,
) -> Result<(PathBuf, String), String> {
    let cleaned = unquote_yaml_scalar(spec);
    let trimmed = cleaned
        .strip_suffix(":ro")
        .or_else(|| cleaned.strip_suffix(":rw"))
        .unwrap_or(&cleaned);
    let (host, guest) = trimmed.rsplit_once(':').ok_or_else(|| {
        format!("Invalid compose volume '{spec}': expected '<host_dir>:<guest_dir>'")
    })?;
    if host.is_empty() || !guest.starts_with('/') || guest == "/" {
        return Err(format!("Invalid compose volume '{spec}'"));
    }
    let host_path = PathBuf::from(host);
    let resolved = if VolumeStore::is_named_volume_token(host) || host_path.is_absolute() {
        host_path
    } else {
        base_dir.join(host_path)
    };
    Ok((resolved, guest.to_owned()))
}

pub(in crate::compose::parser) fn split_yaml_kv(trimmed: &str) -> Option<(&str, &str)> {
    let bytes = trimmed.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b':' && !in_single && !in_double {
            let next_ok = i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace();
            if next_ok {
                return Some((trimmed[..i].trim(), trimmed[i + 1..].trim()));
            }
        }
    }
    None
}
