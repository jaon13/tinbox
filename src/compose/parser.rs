//! Pure-Rust YAML subset parser for `compose.yaml` service definitions.

use std::path::{Path, PathBuf};

use crate::restart::RestartPolicy;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::VmmBackend;
use crate::volume::VolumeStore;

use super::types::{parse_mem_limit_mib, ComposeFile, ComposeService};

fn strip_yaml_comment(line: &str) -> &str {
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

pub(super) fn unquote_yaml_scalar(s: &str) -> String {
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

fn parse_inline_yaml_list(val: &str) -> Result<Vec<String>, String> {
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

fn parse_port_mapping(spec: &str) -> Result<PortForwardRule, String> {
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

fn parse_expose_port(spec: &str) -> Result<u16, String> {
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

fn push_unique_u16(list: &mut Vec<u16>, port: u16) {
    if !list.contains(&port) {
        list.push(port);
    }
}

fn push_unique_string(list: &mut Vec<String>, val: String) {
    if !val.is_empty() && !list.contains(&val) {
        list.push(val);
    }
}

fn parse_volume_mapping(spec: &str, base_dir: &Path) -> Result<(PathBuf, String), String> {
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

fn split_yaml_kv(trimmed: &str) -> Option<(&str, &str)> {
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

fn apply_service_field(
    svc: &mut ComposeService,
    key: &str,
    val: &str,
    base_dir: &Path,
) -> Result<(), String> {
    match key {
        "image" => svc.image = unquote_yaml_scalar(val),
        "working_dir" => svc.working_dir = Some(unquote_yaml_scalar(val)),
        "command" => {
            if val.starts_with('[') {
                svc.command = parse_inline_yaml_list(val)?;
            } else if !val.is_empty() {
                svc.command = vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    unquote_yaml_scalar(val),
                ];
            }
        }
        "ports" => {
            if val.starts_with('[') {
                for item in parse_inline_yaml_list(val)? {
                    svc.ports.push(parse_port_mapping(&item)?);
                }
            }
        }
        "expose" => {
            if val.starts_with('[') {
                for item in parse_inline_yaml_list(val)? {
                    push_unique_u16(&mut svc.expose, parse_expose_port(&item)?);
                }
            } else if !val.is_empty() {
                push_unique_u16(&mut svc.expose, parse_expose_port(val)?);
            }
        }
        "depends_on" => {
            if val.starts_with('[') {
                for item in parse_inline_yaml_list(val)? {
                    push_unique_string(&mut svc.depends_on, item);
                }
            } else if !val.is_empty() {
                push_unique_string(&mut svc.depends_on, unquote_yaml_scalar(val));
            }
        }
        "volumes" => {
            if val.starts_with('[') {
                for item in parse_inline_yaml_list(val)? {
                    svc.volumes.push(parse_volume_mapping(&item, base_dir)?);
                }
            }
        }
        "environment" => {
            if val.starts_with('[') {
                svc.environment.extend(parse_inline_yaml_list(val)?);
            }
        }
        "cpus" => {
            let cleaned = unquote_yaml_scalar(val);
            let parsed = cleaned
                .parse::<f64>()
                .map_err(|_| format!("Invalid cpus '{val}' in service '{}'", svc.name))?;
            let n = parsed.ceil().clamp(1.0, 64.0) as u32;
            svc.cpus = Some(n);
        }
        "mem_limit" => {
            svc.memory_mib = Some(parse_mem_limit_mib(val)?);
        }
        "x-backend" | "backend" => {
            let cleaned = unquote_yaml_scalar(val);
            if cleaned.trim().eq_ignore_ascii_case("shared") {
                svc.backend = None;
                svc.shared_explicit = true;
            } else {
                let b = VmmBackend::parse(&cleaned).ok_or_else(|| {
                    format!(
                        "Invalid backend '{cleaned}' in service '{}' (expected: shared | whpx | openvmm)",
                        svc.name
                    )
                })?;
                svc.backend = Some(b);
                svc.shared_explicit = false;
            }
        }
        "net" | "x-net" => {
            let cleaned = unquote_yaml_scalar(val).to_ascii_lowercase();
            svc.enable_net = matches!(cleaned.as_str(), "true" | "1" | "yes");
        }
        "restart" => {
            let cleaned = unquote_yaml_scalar(val);
            let policy = RestartPolicy::parse(&cleaned)
                .map_err(|e| format!("Invalid restart policy in service '{}': {e}", svc.name))?;
            svc.restart = policy.as_str();
        }
        _ => {}
    }
    Ok(())
}

fn apply_service_nested_item(
    svc: &mut ComposeService,
    field: &str,
    trimmed: &str,
    indent: usize,
    depends_on_map_indent: &mut Option<usize>,
    base_dir: &Path,
) -> Result<(), String> {
    if let Some(rest) = trimmed.strip_prefix('-') {
        let item = rest.trim();
        match field {
            "command" => svc.command.push(unquote_yaml_scalar(item)),
            "ports" => svc.ports.push(parse_port_mapping(item)?),
            "expose" => push_unique_u16(&mut svc.expose, parse_expose_port(item)?),
            "depends_on" => push_unique_string(&mut svc.depends_on, unquote_yaml_scalar(item)),
            "volumes" => svc.volumes.push(parse_volume_mapping(item, base_dir)?),
            "environment" => svc.environment.push(unquote_yaml_scalar(item)),
            _ => {}
        }
        return Ok(());
    }
    if field == "environment" {
        if let Some((ek, ev)) = split_yaml_kv(trimmed) {
            let k = unquote_yaml_scalar(ek);
            let v = unquote_yaml_scalar(ev);
            svc.environment.push(format!("{k}={v}"));
        }
    } else if field == "depends_on" {
        if let Some((dk, _)) = split_yaml_kv(trimmed) {
            let expected_indent = *depends_on_map_indent.get_or_insert(indent);
            if indent == expected_indent {
                push_unique_string(&mut svc.depends_on, unquote_yaml_scalar(dk));
            }
        }
    }
    Ok(())
}

/// Parses a `compose.yaml` string with relative volume paths resolved against `base_dir`.
pub fn parse_compose_yaml(text: &str, base_dir: &Path) -> Result<ComposeFile, String> {
    let mut doc = ComposeFile::default();
    let mut in_services = false;
    let mut services_indent: usize = 0;
    let mut current_service: Option<(String, usize)> = None;
    let mut current_field: Option<(String, usize)> = None;
    let mut depends_on_map_indent: Option<usize> = None;

    for (line_no, raw_line) in text.lines().enumerate() {
        let no_comment = strip_yaml_comment(raw_line);
        let trimmed = no_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = no_comment.len() - no_comment.trim_start_matches(' ').len();

        if indent == 0 {
            current_service = None;
            current_field = None;
            depends_on_map_indent = None;
            if let Some((k, _)) = split_yaml_kv(trimmed) {
                in_services = k == "services";
                services_indent = 0;
            } else {
                in_services = false;
            }
            continue;
        }
        if !in_services {
            continue;
        }

        if let Some((_, svc_indent)) = &current_service {
            if indent <= *svc_indent {
                current_service = None;
                current_field = None;
                depends_on_map_indent = None;
            }
        }

        if current_service.is_none() {
            let Some((svc_name, _)) = split_yaml_kv(trimmed) else {
                return Err(format!(
                    "compose.yaml line {}: expected service name mapping",
                    line_no + 1
                ));
            };
            let name = unquote_yaml_scalar(svc_name);
            doc.services
                .entry(name.clone())
                .or_insert_with(|| ComposeService {
                    name: name.clone(),
                    ..ComposeService::default()
                });
            current_service = Some((name, indent));
            current_field = None;
            depends_on_map_indent = None;
            let _ = services_indent;
            continue;
        }

        let Some((svc_name, _)) = current_service.as_ref() else {
            continue;
        };
        let Some(svc) = doc.services.get_mut(svc_name) else {
            continue;
        };

        if let Some((field_name, field_indent)) = current_field.clone() {
            if indent > field_indent || (indent == field_indent && trimmed.starts_with('-')) {
                apply_service_nested_item(
                    svc,
                    &field_name,
                    trimmed,
                    indent,
                    &mut depends_on_map_indent,
                    base_dir,
                )?;
                continue;
            }
            current_field = None;
            depends_on_map_indent = None;
        }

        if let Some((k, v)) = split_yaml_kv(trimmed) {
            if v.is_empty() {
                current_field = Some((k.to_owned(), indent));
                depends_on_map_indent = None;
            } else {
                apply_service_field(svc, k, v, base_dir)?;
            }
        }
    }

    if doc.services.is_empty() {
        return Err("No services defined under `services:` in compose file".to_owned());
    }
    for svc in doc.services.values() {
        if svc.image.is_empty() {
            return Err(format!(
                "Compose service '{}' is missing required `image:` field",
                svc.name
            ));
        }
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_compose_yaml_with_two_services() {
        let yaml = r#"
# Stage 10 compose test
services:
  web:
    image: alpine:latest
    x-backend: openvmm
    cpus: 2
    mem_limit: 512m
    working_dir: /tmp
    ports:
      - "18090:8080"
    volumes:
      - "./html:/srv/www"
    environment:
      APP_MODE: prod
      GREETING: "hello world"
    command: "busybox httpd -f -p 8080 -h /srv/www"
  worker:
    image: alpine:latest
    backend: whpx
    environment:
      - ROLE=worker
    command: ["/bin/sh", "-c", "sleep 60"]
"#;
        let parsed = parse_compose_yaml(yaml, Path::new(r"C:\proj")).unwrap();
        assert_eq!(parsed.services.len(), 2);

        let web = &parsed.services["web"];
        assert_eq!(web.image, "alpine:latest");
        assert_eq!(web.backend, Some(VmmBackend::OpenVmm));
        assert_eq!(web.cpus, Some(2));
        assert_eq!(web.memory_mib, Some(512));
        assert_eq!(web.working_dir.as_deref(), Some("/tmp"));
        assert_eq!(
            web.ports,
            vec![PortForwardRule {
                host_port: 18090,
                guest_port: 8080
            }]
        );
        assert_eq!(web.volumes.len(), 1);
        assert_eq!(web.volumes[0].1, "/srv/www");
        assert_eq!(
            web.environment,
            vec!["APP_MODE=prod", "GREETING=hello world"]
        );
        assert_eq!(
            web.command,
            vec!["/bin/sh", "-c", "busybox httpd -f -p 8080 -h /srv/www"]
        );

        let worker = &parsed.services["worker"];
        assert_eq!(worker.backend, Some(VmmBackend::Whpx));
        assert_eq!(worker.environment, vec!["ROLE=worker"]);
        assert_eq!(worker.command, vec!["/bin/sh", "-c", "sleep 60"]);
    }

    #[test]
    fn parses_restart_policies_and_rejects_invalid_values() {
        let yaml = r#"
services:
  web:
    image: alpine:latest
    restart: unless-stopped
  worker:
    image: alpine:latest
    restart: on-failure:3
  batch:
    image: alpine:latest
"#;
        let parsed = parse_compose_yaml(yaml, Path::new(".")).unwrap();
        assert_eq!(parsed.services["web"].restart, "unless-stopped");
        assert_eq!(parsed.services["worker"].restart, "on-failure:3");
        assert_eq!(parsed.services["batch"].restart, "no");

        let bad_yaml = r#"
services:
  web:
    image: alpine:latest
    restart: never-ever
"#;
        let err = parse_compose_yaml(bad_yaml, Path::new(".")).unwrap_err();
        assert!(err.contains("Invalid restart policy"));

        let bad_neg = r#"
services:
  web:
    image: alpine:latest
    restart: on-failure:-2
"#;
        let err2 = parse_compose_yaml(bad_neg, Path::new(".")).unwrap_err();
        assert!(err2.contains("Invalid restart policy"));
    }
}
