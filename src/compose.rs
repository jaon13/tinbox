//! Pure-Rust Docker Compose parser & stack orchestrator (zero external YAML crate).
//!
//! Parses standard `compose.yaml` (`services:`, `image:`, `command:`, `ports:`, `volumes:`,
//! `environment:`, `working_dir:`, `cpus:`, `mem_limit:`, `x-backend:`/`backend:`), launches
//! services via [`ContainerStore`] / [`start_detached_container`], and persists stack state
//! under `.cache/stacks/<project>.json` so CLI, TUI, and GUI share exact stack definitions.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::container::{
    remove_container, start_detached_container, stop_container, stream_container_logs,
    ContainerMeta, ContainerStore, DetachedLaunchSpec, StoredPortForward,
};
use crate::kernel::resolve_kernel_path;
use crate::mesh::{MeshHostMapping, MeshTcpRoute};
use crate::oci::store::ImageStore;
use crate::restart::RestartPolicy;
use crate::virtio::fs::FsCacheMode;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::vmm::runner::FsMountConfig;
use crate::vmm::VmmBackend;
use crate::volume::{BlockVolumeMount, VolumeStore};

/// Parsed service definition from a `compose.yaml` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeService {
    pub name: String,
    pub image: String,
    pub command: Vec<String>,
    pub ports: Vec<PortForwardRule>,
    pub expose: Vec<u16>,
    pub depends_on: Vec<String>,
    pub volumes: Vec<(PathBuf, String)>,
    pub environment: Vec<String>,
    pub working_dir: Option<String>,
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    pub backend: Option<VmmBackend>,
    pub enable_net: bool,
    pub restart: String,
}

impl Default for ComposeService {
    fn default() -> Self {
        Self {
            name: String::new(),
            image: String::new(),
            command: Vec::new(),
            ports: Vec::new(),
            expose: Vec::new(),
            depends_on: Vec::new(),
            volumes: Vec::new(),
            environment: Vec::new(),
            working_dir: None,
            cpus: None,
            memory_mib: None,
            backend: None,
            enable_net: false,
            restart: "no".to_owned(),
        }
    }
}

/// Parsed `compose.yaml` document.
#[derive(Debug, Clone, Default)]
pub struct ComposeFile {
    pub services: BTreeMap<String, ComposeService>,
}

/// Persisted service entry inside `.cache/stacks/<project>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackServiceState {
    pub service: String,
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub backend: String,
    pub ports: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose: Vec<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_ports: Vec<StoredPortForward>,
}

/// Persisted stack metadata written to `.cache/stacks/<project>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackState {
    pub project: String,
    pub compose_file: String,
    pub created_at_unix_ms: u64,
    pub services: Vec<StackServiceState>,
}

/// Reconciled status entry returned by `tinbox compose ps`.
#[derive(Debug, Clone, Serialize)]
pub struct ComposePsEntry {
    pub project: String,
    pub service: String,
    pub container_id: String,
    pub container_name: String,
    pub image: String,
    pub backend: String,
    pub status: String,
    pub pid: Option<u32>,
    pub ports: Vec<StoredPortForward>,
}

/// Manages `.cache/stacks/<project>.json`.
#[derive(Debug, Clone)]
pub struct StackStore {
    root: PathBuf,
}

impl StackStore {
    /// Creates a store rooted at `<engine_root>/.cache/stacks`.
    #[must_use]
    pub fn from_engine_root(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(".cache").join("stacks"),
        }
    }

    /// Creates a store at an explicit directory.
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Path to `<root>/<project>.json`.
    #[must_use]
    pub fn stack_path(&self, project: &str) -> PathBuf {
        self.root.join(format!("{project}.json"))
    }

    /// Persists a [`StackState`].
    pub fn save(&self, state: &StackState) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("Failed creating stacks dir '{}': {e}", self.root.display()))?;
        let text = serde_json::to_string_pretty(state)
            .map_err(|e| format!("Failed serializing stack state: {e}"))?;
        let path = self.stack_path(&state.project);
        fs::write(&path, text)
            .map_err(|e| format!("Failed writing stack file '{}': {e}", path.display()))
    }

    /// Loads a [`StackState`] by project name.
    pub fn load(&self, project: &str) -> Result<StackState, String> {
        let path = self.stack_path(project);
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Stack '{}' not found ('{}'): {e}", project, path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed parsing stack '{}': {e}", path.display()))
    }

    /// Deletes a stack state file if present.
    pub fn delete(&self, project: &str) -> Result<(), String> {
        let path = self.stack_path(project);
        if path.exists() {
            fs::remove_file(&path)
                .map_err(|e| format!("Failed removing stack '{}': {e}", path.display()))?;
        }
        Ok(())
    }

    /// Lists all persisted stacks.
    pub fn list(&self) -> Result<Vec<StackState>, String> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.root)
            .map_err(|e| format!("Failed reading stacks dir '{}': {e}", self.root.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(st) = serde_json::from_str::<StackState>(&text) {
                    out.push(st);
                }
            }
        }
        out.sort_by(|a, b| a.project.cmp(&b.project));
        Ok(out)
    }
}

/// Sanitizes a compose project name to `[A-Za-z0-9_.-]`.
#[must_use]
pub fn sanitize_project_name(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while out.starts_with(|c: char| !c.is_ascii_alphanumeric()) {
        out.remove(0);
    }
    if out.is_empty() {
        "default".to_owned()
    } else {
        out.chars().take(32).collect()
    }
}

/// Resolves the default compose file (`compose.yaml`, `compose.yml`, `docker-compose.yml`).
pub fn resolve_compose_file(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("Compose file '{}' does not exist", p.display()));
    }
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
    ] {
        let p = PathBuf::from(name);
        if p.is_file() {
            return Ok(p);
        }
    }
    Err(
        "No compose.yaml / docker-compose.yml found in current directory (pass -f <file>)"
            .to_owned(),
    )
}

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

fn unquote_yaml_scalar(s: &str) -> String {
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

/// Parses a Docker `mem_limit` string (`256m`, `512M`, `1g`, `256`) into MiB.
pub fn parse_mem_limit_mib(raw: &str) -> Result<u64, String> {
    let s = unquote_yaml_scalar(raw).trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err("Empty mem_limit".to_owned());
    }
    let (num_str, unit) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix('g')) {
        (n, "g")
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix('m')) {
        (n, "m")
    } else if let Some(n) = s.strip_suffix("kb").or_else(|| s.strip_suffix('k')) {
        (n, "k")
    } else if let Some(n) = s.strip_suffix('b') {
        (n, "b")
    } else {
        (s.as_str(), "m")
    };
    let val = num_str
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("Invalid mem_limit '{raw}'"))?;
    let mib = match unit {
        "g" => val.saturating_mul(1024),
        "m" => val,
        "k" => val.div_ceil(1024).max(1),
        "b" => val.div_ceil(1024 * 1024).max(1),
        _ => val,
    };
    Ok(mib)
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
            let b = VmmBackend::parse(&cleaned).ok_or_else(|| {
                format!(
                    "Invalid backend '{cleaned}' in service '{}' (expected: whpx | openvmm)",
                    svc.name
                )
            })?;
            svc.backend = Some(b);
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

/// Computes a deterministic topological startup order honoring `depends_on:`.
pub fn topo_sort_services(
    services: &BTreeMap<String, ComposeService>,
) -> Result<Vec<String>, String> {
    let mut indegree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (name, svc) in services {
        indegree.entry(name.clone()).or_insert(0);
        for dep in &svc.depends_on {
            if !services.contains_key(dep) {
                return Err(format!(
                    "Compose service '{name}' depends_on unknown service '{dep}'"
                ));
            }
            if dep == name {
                return Err(format!("Compose service '{name}' cannot depend on itself"));
            }
            *indegree.entry(name.clone()).or_insert(0) += 1;
            dependents
                .entry(dep.clone())
                .or_default()
                .push(name.clone());
        }
    }

    let mut ready: BTreeSet<String> = indegree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut ordered = Vec::with_capacity(services.len());

    while let Some(next) = ready.pop_first() {
        ordered.push(next.clone());
        if let Some(children) = dependents.get(&next) {
            for child in children {
                if let Some(deg) = indegree.get_mut(child) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    if ordered.len() != services.len() {
        return Err("Circular `depends_on` detected in compose services".to_owned());
    }
    Ok(ordered)
}

fn allocate_mesh_loopback_port(used: &mut HashSet<u16>) -> Result<u16, String> {
    for _ in 0..64 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to allocate ephemeral mesh loopback port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read ephemeral mesh loopback port: {e}"))?
            .port();
        drop(listener);
        if used.insert(port) {
            return Ok(port);
        }
    }
    Err("Failed to allocate unique ephemeral loopback port for compose mesh".to_owned())
}

struct ServiceMeshPlan {
    service_name: String,
    whpx_vip: Ipv4Addr,
    openvmm_vip: Ipv4Addr,
    mesh_port_forwards: Vec<PortForwardRule>,
    all_service_ports: Vec<(u16, u16)>, // (guest_service_port, host_loopback_port)
}

fn build_stack_mesh_plan(
    ordered_names: &[String],
    services: &BTreeMap<String, ComposeService>,
) -> Result<Vec<ServiceMeshPlan>, String> {
    let mut used_host_ports: HashSet<u16> = HashSet::new();
    for svc in services.values() {
        for p in &svc.ports {
            used_host_ports.insert(p.host_port);
        }
    }

    let mut plans = Vec::with_capacity(ordered_names.len());
    for (idx, name) in ordered_names.iter().enumerate() {
        let svc = &services[name];
        let host_octet = u8::try_from(10 + idx)
            .map_err(|_| "Too many services in compose stack (max 240)".to_owned())?;
        let whpx_vip = Ipv4Addr::new(10, 89, 0, host_octet);
        let openvmm_vip = Ipv4Addr::new(127, 0, 10, host_octet);

        let mut published_by_guest: HashMap<u16, u16> = HashMap::new();
        let mut all_service_ports: Vec<(u16, u16)> = Vec::new();
        for p in &svc.ports {
            published_by_guest
                .entry(p.guest_port)
                .or_insert(p.host_port);
            if !all_service_ports.iter().any(|(g, _)| *g == p.guest_port) {
                all_service_ports.push((p.guest_port, p.host_port));
            }
        }

        let mut mesh_port_forwards = Vec::new();
        for &exp_port in &svc.expose {
            if published_by_guest.contains_key(&exp_port) {
                continue;
            }
            let mesh_host_port = allocate_mesh_loopback_port(&mut used_host_ports)?;
            mesh_port_forwards.push(PortForwardRule {
                host_port: mesh_host_port,
                guest_port: exp_port,
            });
            all_service_ports.push((exp_port, mesh_host_port));
        }

        plans.push(ServiceMeshPlan {
            service_name: name.clone(),
            whpx_vip,
            openvmm_vip,
            mesh_port_forwards,
            all_service_ports,
        });
    }
    Ok(plans)
}

fn build_service_mesh_view(
    project: &str,
    self_idx: usize,
    backend: VmmBackend,
    plans: &[ServiceMeshPlan],
) -> (Vec<MeshHostMapping>, Vec<MeshTcpRoute>) {
    let mut hosts = Vec::with_capacity(plans.len());
    let mut routes = Vec::new();

    for (peer_idx, peer) in plans.iter().enumerate() {
        let fqdn = format!("{}.{project}.local", peer.service_name);
        let names = vec![peer.service_name.clone(), fqdn];
        match backend {
            VmmBackend::Whpx => {
                let ip_str = peer.whpx_vip.to_string();
                hosts.push(MeshHostMapping {
                    ip: ip_str.clone(),
                    names,
                });
                for &(svc_port, host_port) in &peer.all_service_ports {
                    routes.push(MeshTcpRoute {
                        virtual_ip: ip_str.clone(),
                        service_port: svc_port,
                        target_host_port: host_port,
                    });
                }
            }
            VmmBackend::OpenVmm => {
                if peer_idx == self_idx {
                    hosts.push(MeshHostMapping {
                        ip: "127.0.0.1".to_owned(),
                        names,
                    });
                } else {
                    let ip_str = peer.openvmm_vip.to_string();
                    hosts.push(MeshHostMapping {
                        ip: ip_str.clone(),
                        names,
                    });
                    for &(svc_port, host_port) in &peer.all_service_ports {
                        routes.push(MeshTcpRoute {
                            virtual_ip: ip_str.clone(),
                            service_port: svc_port,
                            target_host_port: host_port,
                        });
                    }
                }
            }
        }
    }
    (hosts, routes)
}

enum GuestPortProbe {
    Ready,
    NotReady,
    Unsupported,
}

fn probe_guest_port_via_exec(exec_host_port: u16, token: &str, guest_port: u16) -> GuestPortProbe {
    let addr = SocketAddr::from(([127, 0, 0, 1], exec_host_port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(100)) else {
        return GuestPortProbe::NotReady;
    };
    if let Err(err) = stream.set_nodelay(true) {
        eprintln!("Warning: compose readiness TCP_NODELAY failed: {err}");
    }
    if stream
        .set_read_timeout(Some(Duration::from_millis(200)))
        .is_err()
        || stream
            .set_write_timeout(Some(Duration::from_millis(200)))
            .is_err()
    {
        return GuestPortProbe::NotReady;
    }
    let req = format!("CHECK_PORT {token} {guest_port}\n");
    if stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.flush())
        .is_err()
    {
        return GuestPortProbe::NotReady;
    }
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => GuestPortProbe::NotReady,
        Ok(_) => match line.trim() {
            "OK" => GuestPortProbe::Ready,
            "WAIT" => GuestPortProbe::NotReady,
            "ERR bad_request" => GuestPortProbe::Unsupported,
            _ => GuestPortProbe::NotReady,
        },
    }
}

fn host_port_accepts_tcp(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
}

fn wait_for_dependency_ready(
    ctr_store: &ContainerStore,
    meta: &ContainerMeta,
    service_ports: &[(u16, u16)],
) {
    let log_path = ctr_store.log_path(&meta.id);
    let deadline = Instant::now() + Duration::from_secs(5);
    let poll_interval = Duration::from_millis(15);

    // Phase 1: wait for guest init to finish boot & launch the exec agent / service.
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&log_path) {
            if text.contains("exec agent listening") {
                break;
            }
        }
        thread::sleep(poll_interval);
    }

    // Phase 2: wait until exposed service ports and exec_host_port are actively accepting.
    let mut use_exec_port_probe =
        meta.exec_host_port.is_some() && meta.exec_token.is_some() && !service_ports.is_empty();

    while Instant::now() < deadline {
        if use_exec_port_probe {
            if let (Some(ehp), Some(token)) = (meta.exec_host_port, meta.exec_token.as_deref()) {
                let mut all_ready = true;
                let mut unsupported = false;
                for &(guest_port, _host_port) in service_ports {
                    match probe_guest_port_via_exec(ehp, token, guest_port) {
                        GuestPortProbe::Ready => {}
                        GuestPortProbe::NotReady => {
                            all_ready = false;
                            break;
                        }
                        GuestPortProbe::Unsupported => {
                            unsupported = true;
                            break;
                        }
                    }
                }
                if unsupported {
                    use_exec_port_probe = false;
                } else if all_ready {
                    return;
                }
            }
        } else {
            let ports_ready = if !service_ports.is_empty() {
                service_ports
                    .iter()
                    .all(|&(_, host_port)| host_port_accepts_tcp(host_port))
            } else if let Some(ehp) = meta.exec_host_port {
                host_port_accepts_tcp(ehp)
            } else {
                true
            };
            if ports_ready {
                return;
            }
        }
        thread::sleep(poll_interval);
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Launches all services defined in `compose_file` in topological `depends_on:` order
/// with automatic private mesh networking + service-name DNS, and saves stack state.
pub fn compose_up(
    engine_root: &Path,
    compose_file: &Path,
    project: &str,
) -> Result<StackState, String> {
    let text = fs::read_to_string(compose_file)
        .map_err(|e| format!("Failed reading '{}': {e}", compose_file.display()))?;
    let base_dir = compose_file.parent().unwrap_or_else(|| Path::new("."));
    let parsed = parse_compose_yaml(&text, base_dir)?;
    let ordered_names = topo_sort_services(&parsed.services)?;
    let mesh_plans = build_stack_mesh_plan(&ordered_names, &parsed.services)?;

    let depended_upon: HashSet<&str> = parsed
        .services
        .values()
        .flat_map(|s| s.depends_on.iter().map(String::as_str))
        .collect();

    let img_store = ImageStore::new(engine_root.join(".cache"));
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let vol_store = VolumeStore::from_engine_root(engine_root);
    let multi_service = ordered_names.len() > 1;

    let mut launched: Vec<StackServiceState> = Vec::new();
    for (idx, svc_name) in ordered_names.iter().enumerate() {
        let svc = &parsed.services[svc_name];
        let plan = &mesh_plans[idx];
        let rec = img_store.find_image(&svc.image)?.ok_or_else(|| {
            format!(
                "Image '{}' for service '{svc_name}' not found locally. Run `tinbox pull {}` first.",
                svc.image, svc.image
            )
        })?;

        let cpus = svc.cpus.unwrap_or(1);
        let memory_mib = svc.memory_mib.unwrap_or(256);
        let backend = svc.backend.unwrap_or({
            if cpus > 1 || memory_mib != 256 {
                VmmBackend::OpenVmm
            } else {
                VmmBackend::Whpx
            }
        });

        let kernel = resolve_kernel_path(engine_root, backend, None)?;
        let openvmm_bin = if backend == VmmBackend::OpenVmm {
            Some(resolve_openvmm_bin(engine_root, None)?)
        } else {
            None
        };

        let container_name = sanitize_project_name(&format!("{project}-{svc_name}"));
        let mut fs_mounts: Vec<FsMountConfig> = Vec::new();
        let mut block_volumes: Vec<BlockVolumeMount> = Vec::new();
        for (h, g) in &svc.volumes {
            let h_str = h.to_string_lossy();
            if VolumeStore::is_named_volume_token(&h_str) {
                if let Some(vol) = vol_store.find(&h_str)? {
                    block_volumes.push(BlockVolumeMount {
                        volume_name: vol.name,
                        image_path: PathBuf::from(vol.path),
                        guest_dir: g.clone(),
                    });
                    continue;
                }
            }
            let host_dir = if h.is_absolute() {
                h.clone()
            } else {
                base_dir.join(h)
            };
            fs_mounts.push(FsMountConfig {
                host_dir,
                guest_dir: g.clone(),
                tag: "hostshare".to_owned(),
                cache_mode: FsCacheMode::Auto,
            });
        }

        let (mesh_hosts, mesh_tcp_routes) = if multi_service || !plan.all_service_ports.is_empty() {
            build_service_mesh_view(project, idx, backend, &mesh_plans)
        } else {
            (Vec::new(), Vec::new())
        };
        let enable_net = svc.enable_net
            || (backend == VmmBackend::Whpx && !mesh_tcp_routes.is_empty())
            || (backend == VmmBackend::OpenVmm
                && (!svc.ports.is_empty() || !plan.mesh_port_forwards.is_empty()));

        let spec = DetachedLaunchSpec {
            name: Some(container_name.clone()),
            image: svc.image.clone(),
            backend,
            cpus,
            memory_mib,
            port_forwards: svc.ports.clone(),
            mesh_port_forwards: plan.mesh_port_forwards.clone(),
            mesh_hosts,
            mesh_tcp_routes,
            fs_mounts,
            block_volumes,
            env: svc.environment.clone(),
            workdir: svc.working_dir.clone(),
            user: None,
            auto_remove: false,
            enable_net,
            cmd: svc.command.clone(),
            kernel_path: kernel.path,
            erofs_path: PathBuf::from(&rec.erofs_path),
            openvmm_bin,
            timeout_ms: 0,
            restart_policy: svc.restart.clone(),
        };

        let meta = match start_detached_container(&ctr_store, spec) {
            Ok(m) => m,
            Err(err) => {
                // Roll back already-started services in reverse launch order on failure.
                for prev in launched.iter().rev() {
                    if let Err(rm_err) = remove_container(&ctr_store, &prev.container_id, true) {
                        eprintln!(
                            "Warning: compose rollback failed for {}: {rm_err}",
                            prev.container_id
                        );
                    }
                }
                return Err(format!(
                    "Failed starting compose service '{svc_name}': {err}"
                ));
            }
        };

        if depended_upon.contains(svc_name.as_str()) {
            wait_for_dependency_ready(&ctr_store, &meta, &plan.all_service_ports);
        }

        let virtual_ip = match backend {
            VmmBackend::Whpx => plan.whpx_vip.to_string(),
            VmmBackend::OpenVmm => plan.openvmm_vip.to_string(),
        };
        let mesh_ports = plan
            .all_service_ports
            .iter()
            .map(|&(guest_port, host_port)| StoredPortForward {
                host_port,
                guest_port,
            })
            .collect();

        launched.push(StackServiceState {
            service: svc_name.clone(),
            container_id: meta.id,
            container_name: meta.name,
            image: meta.image,
            backend: meta.backend,
            ports: meta.port_forwards,
            expose: svc.expose.clone(),
            depends_on: svc.depends_on.clone(),
            virtual_ip: Some(virtual_ip),
            mesh_ports,
        });
    }

    let state = StackState {
        project: project.to_owned(),
        compose_file: compose_file.to_string_lossy().into_owned(),
        created_at_unix_ms: now_unix_ms(),
        services: launched,
    };
    stack_store.save(&state)?;
    Ok(state)
}

/// Stops and removes all containers belonging to `project` (in reverse dependency order),
/// then deletes its stack file.
pub fn compose_down(engine_root: &Path, project: &str) -> Result<StackState, String> {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let state = stack_store.load(project)?;

    for svc in state.services.iter().rev() {
        if ctr_store.resolve(&svc.container_id).is_ok() {
            if let Err(err) = stop_container(&ctr_store, &svc.container_id, 5) {
                eprintln!(
                    "Warning: compose down stop failed for {}: {err}",
                    svc.container_name
                );
            }
            if let Err(err) = remove_container(&ctr_store, &svc.container_id, true) {
                eprintln!(
                    "Warning: compose down rm failed for {}: {err}",
                    svc.container_name
                );
            }
        }
    }
    stack_store.delete(project)?;
    Ok(state)
}

/// Reconciles and lists status of all services in `project`.
pub fn compose_ps(engine_root: &Path, project: &str) -> Result<Vec<ComposePsEntry>, String> {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let state = stack_store.load(project)?;
    let all: Vec<ContainerMeta> = ctr_store.list_reconciled()?;

    let mut entries = Vec::with_capacity(state.services.len());
    for svc in &state.services {
        let found = all.iter().find(|m| m.id == svc.container_id);
        let (status, pid) = match found {
            Some(m) => (m.status.clone(), m.pid),
            None => ("removed".to_owned(), None),
        };
        entries.push(ComposePsEntry {
            project: state.project.clone(),
            service: svc.service.clone(),
            container_id: svc.container_id.clone(),
            container_name: svc.container_name.clone(),
            image: svc.image.clone(),
            backend: svc.backend.clone(),
            status,
            pid,
            ports: svc.ports.clone(),
        });
    }
    Ok(entries)
}

/// Streams logs for one service or all services in a compose stack.
pub fn compose_logs<W: Write>(
    engine_root: &Path,
    project: &str,
    service_filter: Option<&str>,
    tail: Option<usize>,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let state = stack_store.load(project)?;

    let targets: Vec<&StackServiceState> = match service_filter {
        Some(name) => {
            let m: Vec<&StackServiceState> = state
                .services
                .iter()
                .filter(|s| s.service == name)
                .collect();
            if m.is_empty() {
                return Err(format!("Service '{name}' not found in stack '{project}'"));
            }
            m
        }
        None => state.services.iter().collect(),
    };

    if targets.len() == 1 && follow {
        return stream_container_logs(&ctr_store, &targets[0].container_id, tail, true, out);
    }

    for svc in targets {
        let mut buf = Vec::new();
        if let Err(err) =
            stream_container_logs(&ctr_store, &svc.container_id, tail, false, &mut buf)
        {
            writeln!(out, "{} | [log error: {err}]", svc.service)
                .map_err(|e| format!("Compose log write error: {e}"))?;
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        for line in text.lines() {
            writeln!(out, "{} | {line}", svc.service)
                .map_err(|e| format!("Compose log write error: {e}"))?;
        }
    }
    out.flush()
        .map_err(|e| format!("Compose log flush error: {e}"))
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
    fn stack_store_roundtrips_json() {
        let dir = std::env::temp_dir().join(format!("tinbox_stack_test_{}", std::process::id()));
        let store = StackStore::new(dir.clone());
        let st = StackState {
            project: "demo".to_owned(),
            compose_file: "compose.yaml".to_owned(),
            created_at_unix_ms: 12345,
            services: vec![StackServiceState {
                service: "web".to_owned(),
                container_id: "aabbcc112233".to_owned(),
                container_name: "demo-web".to_owned(),
                image: "alpine:latest".to_owned(),
                backend: "whpx".to_owned(),
                ports: vec![StoredPortForward {
                    host_port: 18080,
                    guest_port: 8080,
                }],
                expose: vec![8080],
                depends_on: Vec::new(),
                virtual_ip: Some("10.89.0.10".to_owned()),
                mesh_ports: vec![StoredPortForward {
                    host_port: 18080,
                    guest_port: 8080,
                }],
            }],
        };
        store.save(&st).unwrap();
        let loaded = store.load("demo").unwrap();
        assert_eq!(loaded.services.len(), 1);
        assert_eq!(store.list().unwrap().len(), 1);
        store.delete("demo").unwrap();
        assert!(store.list().unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_expose_and_depends_on_list_and_map_with_topological_sort() {
        let yaml = r#"
services:
  frontend:
    image: alpine:latest
    backend: whpx
    depends_on:
      - api
  api:
    image: alpine:latest
    backend: openvmm
    expose:
      - "8080"
      - 8443/tcp
    depends_on:
      db:
        condition: service_started
  db:
    image: alpine:latest
    backend: openvmm
    expose: ["5432"]
"#;
        let parsed = parse_compose_yaml(yaml, Path::new(".")).unwrap();
        assert_eq!(parsed.services["db"].expose, vec![5432]);
        assert_eq!(parsed.services["api"].expose, vec![8080, 8443]);
        assert_eq!(parsed.services["api"].depends_on, vec!["db"]);
        assert_eq!(parsed.services["frontend"].depends_on, vec!["api"]);

        let order = topo_sort_services(&parsed.services).unwrap();
        assert_eq!(order, vec!["db", "api", "frontend"]);

        let plans = build_stack_mesh_plan(&order, &parsed.services).unwrap();
        assert_eq!(plans[0].whpx_vip, Ipv4Addr::new(10, 89, 0, 10));
        assert_eq!(plans[1].whpx_vip, Ipv4Addr::new(10, 89, 0, 11));
        assert_eq!(plans[2].whpx_vip, Ipv4Addr::new(10, 89, 0, 12));

        let (whpx_hosts, whpx_routes) =
            build_service_mesh_view("proj", 2, VmmBackend::Whpx, &plans);
        assert_eq!(whpx_hosts.len(), 3);
        assert!(whpx_routes
            .iter()
            .any(|r| r.virtual_ip == "10.89.0.10" && r.service_port == 5432));
        assert!(whpx_routes
            .iter()
            .any(|r| r.virtual_ip == "10.89.0.11" && r.service_port == 8080));

        let (ovmm_hosts, ovmm_routes) =
            build_service_mesh_view("proj", 1, VmmBackend::OpenVmm, &plans);
        assert!(ovmm_hosts
            .iter()
            .any(|h| h.ip == "127.0.10.10" && h.names.contains(&"db".to_owned())));
        assert!(ovmm_routes
            .iter()
            .any(|r| r.virtual_ip == "127.0.10.10" && r.service_port == 5432));
        assert!(!ovmm_routes.iter().any(|r| r.virtual_ip == "127.0.10.11"));
    }

    #[test]
    fn topo_sort_rejects_cycles_and_unknown_dependencies() {
        let cycle_yaml = r#"
services:
  a:
    image: alpine:latest
    depends_on: [b]
  b:
    image: alpine:latest
    depends_on: [a]
"#;
        let parsed = parse_compose_yaml(cycle_yaml, Path::new(".")).unwrap();
        let err = topo_sort_services(&parsed.services).unwrap_err();
        assert!(err.contains("Circular"));

        let missing_yaml = r#"
services:
  a:
    image: alpine:latest
    depends_on: [ghost]
"#;
        let parsed2 = parse_compose_yaml(missing_yaml, Path::new(".")).unwrap();
        let err2 = topo_sort_services(&parsed2.services).unwrap_err();
        assert!(err2.contains("unknown service"));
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
