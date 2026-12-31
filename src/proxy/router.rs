//! Route table builder mapping `<container>.<suffix>` and `<service>.<project>.<suffix>`
//! to published localhost host ports without ever cold-starting idle VMs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use tinbox_proto::{GuestContainerInfo, PortSpec};

use crate::compose::{sanitize_project_name, StackState, StackStore};
use crate::container::{ContainerMeta, ContainerStore, StoredPortForward};
use crate::gpu::cli_ops::list_gpu_containers;
use crate::shared_vm::client::SharedVmClient;

const PREFERRED_HTTP_PORTS: &[u16] = &[80, 8080, 3000, 5000, 8000, 8443, 443];

/// Single virtual-host route entry pointing to a loopback host port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteEntry {
    pub host: String,
    pub upstream_host: String,
    pub upstream_port: u16,
    pub guest_port: u16,
    pub source: String,
    pub container_id: String,
    pub container_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
}

/// Snapshot of active virtual-host routes for a domain suffix.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTable {
    pub suffix: String,
    pub routes: Vec<RouteEntry>,
}

impl RouteTable {
    /// Looks up a route matching a raw HTTP `Host` header value.
    #[must_use]
    pub fn lookup(&self, host_header: &str) -> Option<&RouteEntry> {
        let normalized = normalize_host(host_header);
        if normalized.is_empty() {
            return None;
        }
        self.routes.iter().find(|r| r.host == normalized)
    }

    /// Returns a sorted, deduplicated list of hostnames for `hosts` file sync.
    #[must_use]
    pub fn unique_hosts(&self) -> Vec<String> {
        let set: BTreeSet<&str> = self.routes.iter().map(|r| r.host.as_str()).collect();
        set.into_iter().map(str::to_owned).collect()
    }
}

/// Normalizes a domain suffix (lowercase, no leading/trailing dots).
#[must_use]
pub fn normalize_suffix(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() {
        "tinbox.local".to_owned()
    } else {
        trimmed
    }
}

/// Normalizes an HTTP `Host:` header: strips optional `:port`, strips trailing `.`, lowercases.
#[must_use]
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split_once(']').map_or(trimmed, |(ipv6, _)| ipv6)
    } else if let Some((host, port)) = trimmed.rsplit_once(':') {
        if !host.contains(':') && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            host
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Converts a container/service/project name into a DNS-safe lowercase label (`[a-z0-9-]`).
#[must_use]
pub fn sanitize_dns_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(63));
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_ascii_alphanumeric() {
            prev_dash = false;
            ch.to_ascii_lowercase()
        } else if !prev_dash && !out.is_empty() {
            prev_dash = true;
            '-'
        } else {
            continue;
        };
        if out.len() >= 63 {
            break;
        }
        out.push(mapped);
    }
    out.trim_matches('-').to_owned()
}

fn pick_preferred_stored_port(ports: &[StoredPortForward]) -> Option<&StoredPortForward> {
    if ports.is_empty() {
        return None;
    }
    for pref in PREFERRED_HTTP_PORTS {
        if let Some(found) = ports.iter().find(|p| p.guest_port == *pref) {
            return Some(found);
        }
    }
    ports.first()
}

fn pick_preferred_guest_port(ports: &[PortSpec]) -> Option<&PortSpec> {
    let tcp_ports: Vec<&PortSpec> = ports
        .iter()
        .filter(|p| p.protocol.is_empty() || p.protocol.eq_ignore_ascii_case("tcp"))
        .collect();
    if tcp_ports.is_empty() {
        return None;
    }
    for pref in PREFERRED_HTTP_PORTS {
        if let Some(found) = tcp_ports.iter().find(|p| p.container_port == *pref) {
            return Some(*found);
        }
    }
    tcp_ports.first().copied()
}

fn insert_route(map: &mut BTreeMap<String, RouteEntry>, entry: RouteEntry) {
    map.entry(entry.host.clone()).or_insert(entry);
}

/// Pure route table builder from pre-collected standalone, shared VM, GPU VM, and stack snapshots.
#[must_use]
pub fn build_route_table_from_sources(
    suffix: &str,
    standalone: &[ContainerMeta],
    shared_vm: &[GuestContainerInfo],
    gpu_vm: &[GuestContainerInfo],
    stacks: &[StackState],
    require_running_for_stacks: bool,
) -> RouteTable {
    let suffix = normalize_suffix(suffix);
    let mut map: BTreeMap<String, RouteEntry> = BTreeMap::new();
    let mut running_ids: BTreeSet<String> = BTreeSet::new();

    for c in standalone {
        if !c.status.eq_ignore_ascii_case("running") {
            continue;
        }
        running_ids.insert(c.id.clone());
        let Some(port) = pick_preferred_stored_port(&c.port_forwards) else {
            continue;
        };
        let label = sanitize_dns_label(&c.name);
        if label.is_empty() {
            continue;
        }
        insert_route(
            &mut map,
            RouteEntry {
                host: format!("{label}.{suffix}"),
                upstream_host: "127.0.0.1".to_owned(),
                upstream_port: port.host_port,
                guest_port: port.guest_port,
                source: "container".to_owned(),
                container_id: c.id.clone(),
                container_name: c.name.clone(),
                project: None,
                service: None,
            },
        );
    }

    for (source, list) in [("shared_vm", shared_vm), ("gpu_vm", gpu_vm)] {
        for c in list {
            if !c.status.eq_ignore_ascii_case("running") {
                continue;
            }
            running_ids.insert(c.id.clone());
            let Some(port) = pick_preferred_guest_port(&c.ports) else {
                continue;
            };
            let label = sanitize_dns_label(&c.name);
            if label.is_empty() {
                continue;
            }
            insert_route(
                &mut map,
                RouteEntry {
                    host: format!("{label}.{suffix}"),
                    upstream_host: "127.0.0.1".to_owned(),
                    upstream_port: port.host_port,
                    guest_port: port.container_port,
                    source: source.to_owned(),
                    container_id: c.id.clone(),
                    container_name: c.name.clone(),
                    project: None,
                    service: None,
                },
            );
        }
    }

    for stack in stacks {
        let project = sanitize_dns_label(&sanitize_project_name(&stack.project));
        if project.is_empty() {
            continue;
        }
        for svc in &stack.services {
            if require_running_for_stacks && !running_ids.contains(&svc.container_id) {
                continue;
            }
            let Some(port) = pick_preferred_stored_port(&svc.ports) else {
                continue;
            };
            let service = sanitize_dns_label(&svc.service);
            if service.is_empty() {
                continue;
            }
            insert_route(
                &mut map,
                RouteEntry {
                    host: format!("{service}.{project}.{suffix}"),
                    upstream_host: "127.0.0.1".to_owned(),
                    upstream_port: port.host_port,
                    guest_port: port.guest_port,
                    source: "stack".to_owned(),
                    container_id: svc.container_id.clone(),
                    container_name: svc.container_name.clone(),
                    project: Some(stack.project.clone()),
                    service: Some(svc.service.clone()),
                },
            );
        }
    }

    RouteTable {
        suffix,
        routes: map.into_values().collect(),
    }
}

/// Collects the active route table strictly read-only without cold-starting GPU or Shared VMs.
#[must_use]
pub fn collect_route_table(engine_root: &Path, suffix: &str) -> RouteTable {
    let standalone = ContainerStore::from_engine_root(engine_root)
        .list_reconciled()
        .unwrap_or_default();

    let shared_vm = if SharedVmClient::is_running() {
        SharedVmClient::list_containers().unwrap_or_default()
    } else {
        Vec::new()
    };

    // `list_gpu_containers` checks `active_gpu_runtime_id()` first and never wakes an idle VM.
    let gpu_vm = list_gpu_containers(false);

    let stacks = StackStore::from_engine_root(engine_root)
        .list()
        .unwrap_or_default();

    build_route_table_from_sources(suffix, &standalone, &shared_vm, &gpu_vm, &stacks, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::StackServiceState;

    fn sample_meta(
        id: &str,
        name: &str,
        status: &str,
        ports: Vec<StoredPortForward>,
    ) -> ContainerMeta {
        ContainerMeta {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "nginx:alpine".to_owned(),
            backend: "openvmm".to_owned(),
            cpus: 1,
            memory_mib: 256,
            status: status.to_owned(),
            pid: None,
            child_pid: None,
            created_at_unix_ms: 0,
            started_at_unix_ms: None,
            finished_at_unix_ms: None,
            exit_code: None,
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
            port_forwards: ports,
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            exec_host_port: None,
            exec_guest_port: None,
            exec_token: None,
            enable_net: true,
            cmd: Vec::new(),
            kernel_path: String::new(),
            erofs_path: String::new(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
        }
    }

    fn sample_guest(
        id: &str,
        name: &str,
        status: &str,
        ports: Vec<PortSpec>,
    ) -> GuestContainerInfo {
        GuestContainerInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "app:latest".to_owned(),
            ip: "172.20.0.2".to_owned(),
            status: status.to_owned(),
            exit_code: None,
            pid: None,
            ports,
            dns_aliases: Vec::new(),
            started_at_ms: 0,
            finished_at_ms: None,
        }
    }

    #[test]
    fn normalizes_host_headers_and_suffixes() {
        assert_eq!(normalize_host("Web.Tinbox.Local:8080"), "web.tinbox.local");
        assert_eq!(
            normalize_host("api.demo.tinbox.local."),
            "api.demo.tinbox.local"
        );
        assert_eq!(
            normalize_host("  API.TINBOX.LOCAL.:443  "),
            "api.tinbox.local"
        );
        assert_eq!(normalize_host("[::1]:8080"), "::1");
        assert_eq!(normalize_host(""), "");
        assert_eq!(normalize_suffix(".Dev.Local."), "dev.local");
        assert_eq!(normalize_suffix("  "), "tinbox.local");
    }

    #[test]
    fn sanitizes_dns_labels() {
        assert_eq!(sanitize_dns_label("My_App.01"), "my-app-01");
        assert_eq!(sanitize_dns_label("--bad--name--"), "bad-name");
        assert_eq!(sanitize_dns_label("a".repeat(80).as_str()).len(), 63);
    }

    #[test]
    fn builds_routes_from_all_sources_and_skips_stopped() {
        let standalone = vec![
            sample_meta(
                "c1",
                "web",
                "running",
                vec![
                    StoredPortForward {
                        host_port: 19000,
                        guest_port: 9090,
                    },
                    StoredPortForward {
                        host_port: 18080,
                        guest_port: 80,
                    },
                ],
            ),
            sample_meta(
                "c2",
                "dead",
                "stopped",
                vec![StoredPortForward {
                    host_port: 18081,
                    guest_port: 80,
                }],
            ),
        ];
        let shared = vec![sample_guest(
            "s1",
            "api",
            "running",
            vec![
                PortSpec {
                    host_port: 15353,
                    container_port: 53,
                    protocol: "udp".to_owned(),
                },
                PortSpec {
                    host_port: 13000,
                    container_port: 3000,
                    protocol: "tcp".to_owned(),
                },
            ],
        )];
        let gpu = vec![sample_guest(
            "g1",
            "vllm",
            "running",
            vec![PortSpec {
                host_port: 18000,
                container_port: 8000,
                protocol: "tcp".to_owned(),
            }],
        )];
        let stacks = vec![StackState {
            project: "Demo".to_owned(),
            compose_file: "compose.yaml".to_owned(),
            created_at_unix_ms: 0,
            services: vec![
                StackServiceState {
                    service: "backend".to_owned(),
                    container_id: "s1".to_owned(),
                    container_name: "api".to_owned(),
                    image: "app:latest".to_owned(),
                    backend: "shared".to_owned(),
                    ports: vec![StoredPortForward {
                        host_port: 13000,
                        guest_port: 3000,
                    }],
                    expose: Vec::new(),
                    depends_on: Vec::new(),
                    virtual_ip: None,
                    mesh_ports: Vec::new(),
                },
                StackServiceState {
                    service: "old".to_owned(),
                    container_id: "c2".to_owned(),
                    container_name: "dead".to_owned(),
                    image: "old:latest".to_owned(),
                    backend: "openvmm".to_owned(),
                    ports: vec![StoredPortForward {
                        host_port: 18081,
                        guest_port: 80,
                    }],
                    expose: Vec::new(),
                    depends_on: Vec::new(),
                    virtual_ip: None,
                    mesh_ports: Vec::new(),
                },
            ],
        }];

        let table = build_route_table_from_sources(
            "tinbox.local",
            &standalone,
            &shared,
            &gpu,
            &stacks,
            true,
        );
        assert_eq!(table.routes.len(), 4);
        assert_eq!(
            table
                .lookup("WEB.TINBOX.LOCAL.:8080")
                .unwrap()
                .upstream_port,
            18080
        );
        assert_eq!(
            table.lookup("api.tinbox.local").unwrap().upstream_port,
            13000
        );
        assert_eq!(
            table.lookup("vllm.tinbox.local").unwrap().upstream_port,
            18000
        );
        assert_eq!(
            table
                .lookup("backend.demo.tinbox.local")
                .unwrap()
                .upstream_port,
            13000
        );
        assert!(table.lookup("dead.tinbox.local").is_none());
        assert!(table.lookup("old.demo.tinbox.local").is_none());
    }
}
