//! Pure, OpenGL-free data model and live topology builder for the `Network` tab.
//!
//! Derives external Host (`127.0.0.1`) port bindings, host port conflicts,
//! internal Compose Mesh container-to-container links, and optional `exec`
//! management channels directly from [`EngineSnapshot`].

use std::collections::{HashMap, HashSet};

use tinbox::remote_docker::RemoteDockerSnapshot;

use crate::model::EngineSnapshot;

/// Active host displayed in the `Network` tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActiveNetworkHost {
    #[default]
    Local,
    Remote(String),
}

/// Cached asynchronous state for one configured remote Docker host.
#[derive(Debug, Clone, Default)]
pub struct RemoteHostCacheEntry {
    pub loading: bool,
    pub snapshot: Option<RemoteDockerSnapshot>,
    pub error: Option<String>,
    pub probe_summary: Option<String>,
}

/// Shared user-defined Docker bridge network without explicit `depends_on` edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedNetworkGroup {
    pub name: String,
    pub member_blade_ids: Vec<String>,
}

/// Active connection filter in the `Network` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkFilter {
    #[default]
    All,
    External,
    Internal,
}

/// Interactive UI state owned by `WhpxGuiApp` for the `Network` tab.
#[derive(Debug, Clone, Default)]
pub struct NetworkViewState {
    pub active_host: ActiveNetworkHost,
    pub filter: NetworkFilter,
    pub show_exec: bool,
    pub selected_link_id: Option<String>,
    pub selected_blade_id: Option<String>,
    pub selected_shared_dot: Option<(String, u16)>,
    pub table_search: String,
    pub remote_cache: HashMap<String, RemoteHostCacheEntry>,
}

/// Visual and semantic category of a connection link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    External,
    Internal,
    Conflict,
    Exec,
}

/// One active `127.0.0.1:<host_port>` endpoint rendered in the top Host box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPortNode {
    pub slot: String,
    pub host_port: u16,
    pub conflict: bool,
    pub primary_link_id: String,
}

/// One container blade rendered in the middle row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerBladeNode {
    pub id: String,
    pub name: String,
    pub image: String,
    pub backend: String,
    pub vip: String,
    pub network_label: String,
    pub status: String,
    pub in_mesh: bool,
    pub internal_only: bool,
    pub ext_ports: Vec<u16>,
    pub int_ports: Vec<u16>,
}

/// One directed external, internal mesh, conflict, or exec connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortLink {
    pub id: String,
    pub kind: LinkKind,
    pub slot: String,
    pub host_port: Option<u16>,
    pub guest_port: u16,
    pub source_blade_id: Option<String>,
    pub target_blade_id: String,
    pub from_label: String,
    pub to_label: String,
    pub port_badge: String,
    pub scope: String,
    pub status: String,
    pub open_url: Option<String>,
}

/// Complete port topology snapshot derived from local or remote engine state.
#[derive(Debug, Clone, Default)]
pub struct NetworkTopology {
    pub host_title: String,
    pub is_remote: bool,
    pub host_ports: Vec<HostPortNode>,
    pub blades: Vec<ContainerBladeNode>,
    pub links: Vec<PortLink>,
    pub shared_networks: Vec<SharedNetworkGroup>,
    pub ext_count: usize,
    pub int_count: usize,
    pub conflict_count: usize,
}

impl NetworkTopology {
    /// Returns `true` if `link` should be displayed under the current filter flags.
    #[must_use]
    pub fn link_visible(&self, link: &PortLink, filter: NetworkFilter, show_exec: bool) -> bool {
        match link.kind {
            LinkKind::Exec => show_exec,
            LinkKind::External | LinkKind::Conflict => filter != NetworkFilter::Internal,
            LinkKind::Internal => filter != NetworkFilter::External,
        }
    }

    /// Returns `true` if `link` originates from or terminates at `blade_id`.
    #[must_use]
    pub fn link_hits_blade(link: &PortLink, blade_id: &str) -> bool {
        link.target_blade_id == blade_id || link.source_blade_id.as_deref() == Some(blade_id)
    }
}

fn is_likely_http_port(host_port: u16, guest_port: u16) -> bool {
    matches!(
        guest_port,
        80 | 443 | 3000 | 5000 | 8000 | 8080 | 8081 | 8086 | 8888 | 9000
    ) || host_port >= 18_000
}

fn is_active_status(status: &str) -> bool {
    matches!(status, "running" | "created")
}

/// Builds a live [`NetworkTopology`] from the current [`EngineSnapshot`].
#[must_use]
pub fn build_network_topology(snapshot: &EngineSnapshot) -> NetworkTopology {
    let mut stack_vip_by_cid: HashMap<String, String> = HashMap::new();
    let mut mesh_cids: HashSet<String> = HashSet::new();
    let mut cid_by_vip: HashMap<String, String> = HashMap::new();
    let mut cid_by_host_port: HashMap<u16, String> = HashMap::new();

    for stack in &snapshot.stacks {
        for svc in &stack.services {
            mesh_cids.insert(svc.container_id.clone());
            if let Some(vip) = &svc.virtual_ip {
                if !vip.is_empty() {
                    stack_vip_by_cid.insert(svc.container_id.clone(), vip.clone());
                    cid_by_vip.insert(vip.clone(), svc.container_id.clone());
                }
            }
            for mp in &svc.mesh_ports {
                cid_by_host_port
                    .entry(mp.host_port)
                    .or_insert_with(|| svc.container_id.clone());
            }
        }
    }

    let mut active_host_port_claims: HashMap<u16, usize> = HashMap::new();
    for ctr in &snapshot.containers {
        if !ctr.mesh_tcp_routes.is_empty() || !ctr.mesh_port_forwards.is_empty() {
            mesh_cids.insert(ctr.id.clone());
        }
        for pf in &ctr.port_forwards {
            cid_by_host_port
                .entry(pf.host_port)
                .or_insert_with(|| ctr.id.clone());
            if is_active_status(&ctr.status) {
                *active_host_port_claims.entry(pf.host_port).or_insert(0) += 1;
            }
        }
        for mp in &ctr.mesh_port_forwards {
            cid_by_host_port
                .entry(mp.host_port)
                .or_insert_with(|| ctr.id.clone());
        }
    }

    // Order mesh containers first (left) and standalone containers right.
    let mut sorted_ctrs: Vec<_> = snapshot.containers.iter().collect();
    sorted_ctrs.sort_by_key(|c| (!mesh_cids.contains(&c.id), c.name.as_str()));

    let mut blades: Vec<ContainerBladeNode> = Vec::with_capacity(sorted_ctrs.len());
    let mut blade_idx_by_id: HashMap<String, usize> = HashMap::new();
    let mut name_by_id: HashMap<String, String> = HashMap::new();
    let mut status_by_id: HashMap<String, String> = HashMap::new();

    for ctr in &sorted_ctrs {
        let in_mesh = mesh_cids.contains(&ctr.id);
        let network_label = if in_mesh { "mesh" } else { "standalone" }.to_owned();
        let vip = stack_vip_by_cid
            .get(&ctr.id)
            .cloned()
            .unwrap_or_else(|| network_label.clone());
        let ext_ports: Vec<u16> = ctr.port_forwards.iter().map(|p| p.guest_port).collect();
        let idx = blades.len();
        blade_idx_by_id.insert(ctr.id.clone(), idx);
        name_by_id.insert(ctr.id.clone(), ctr.name.clone());
        status_by_id.insert(ctr.id.clone(), ctr.status.clone());
        blades.push(ContainerBladeNode {
            id: ctr.id.clone(),
            name: ctr.name.clone(),
            image: ctr.image.clone(),
            backend: ctr.backend.clone(),
            vip,
            network_label,
            status: ctr.status.clone(),
            in_mesh,
            internal_only: ext_ports.is_empty(),
            ext_ports,
            int_ports: Vec::new(),
        });
    }

    let mut host_port_slots: HashMap<u16, String> = HashMap::new();
    let mut host_ports: Vec<HostPortNode> = Vec::new();
    let mut links: Vec<PortLink> = Vec::new();
    let mut seen_internal: HashSet<(String, String, u16)> = HashSet::new();

    for ctr in &sorted_ctrs {
        for pf in &ctr.port_forwards {
            let conflict = active_host_port_claims
                .get(&pf.host_port)
                .copied()
                .unwrap_or(0)
                > 1
                && is_active_status(&ctr.status);
            let link_id = format!("ext-{}-{}-{}", ctr.id, pf.host_port, pf.guest_port);
            let slot = if let Some(existing) = host_port_slots.get(&pf.host_port) {
                existing.clone()
            } else {
                let s = format!("P{}", host_ports.len() + 1);
                host_port_slots.insert(pf.host_port, s.clone());
                host_ports.push(HostPortNode {
                    slot: s.clone(),
                    host_port: pf.host_port,
                    conflict,
                    primary_link_id: link_id.clone(),
                });
                s
            };
            if conflict {
                if let Some(hp) = host_ports.iter_mut().find(|h| h.host_port == pf.host_port) {
                    hp.conflict = true;
                }
            }
            let open_url = if is_likely_http_port(pf.host_port, pf.guest_port) {
                let scheme = if pf.guest_port == 443 {
                    "https"
                } else {
                    "http"
                };
                Some(format!("{scheme}://127.0.0.1:{}", pf.host_port))
            } else {
                None
            };
            links.push(PortLink {
                id: link_id,
                kind: if conflict {
                    LinkKind::Conflict
                } else {
                    LinkKind::External
                },
                slot: format!("EXT-{slot}"),
                host_port: Some(pf.host_port),
                guest_port: pf.guest_port,
                source_blade_id: None,
                target_blade_id: ctr.id.clone(),
                from_label: format!("127.0.0.1:{}", pf.host_port),
                to_label: format!("{}:{}", ctr.name, pf.guest_port),
                port_badge: format!(":{}→:{}", pf.host_port, pf.guest_port),
                scope: if conflict {
                    "conflict".to_owned()
                } else {
                    "external".to_owned()
                },
                status: if conflict {
                    "conflict".to_owned()
                } else {
                    ctr.status.clone()
                },
                open_url,
            });
        }

        for route in &ctr.mesh_tcp_routes {
            let target_id = cid_by_host_port
                .get(&route.target_host_port)
                .or_else(|| cid_by_vip.get(&route.virtual_ip))
                .cloned();
            let Some(tid) = target_id else {
                continue;
            };
            if tid == ctr.id {
                continue;
            }
            let key = (ctr.id.clone(), tid.clone(), route.service_port);
            if !seen_internal.insert(key) {
                continue;
            }
            if let Some(&bidx) = blade_idx_by_id.get(&tid) {
                if !blades[bidx].int_ports.contains(&route.service_port) {
                    blades[bidx].int_ports.push(route.service_port);
                }
            }
            let target_name = name_by_id.get(&tid).cloned().unwrap_or_else(|| tid.clone());
            let target_status = status_by_id
                .get(&tid)
                .cloned()
                .unwrap_or_else(|| "stopped".to_owned());
            let port_badge = if target_status == "running" {
                format!(":{}", route.service_port)
            } else {
                format!(":{} (off)", route.service_port)
            };
            links.push(PortLink {
                id: format!("mesh-{}-{}-{}", ctr.id, tid, route.service_port),
                kind: LinkKind::Internal,
                slot: "MESH".to_owned(),
                host_port: None,
                guest_port: route.service_port,
                source_blade_id: Some(ctr.id.clone()),
                target_blade_id: tid,
                from_label: ctr.name.clone(),
                to_label: format!("{target_name}:{}", route.service_port),
                port_badge,
                scope: "internal".to_owned(),
                status: target_status,
                open_url: None,
            });
        }

        if let Some(ehp) = ctr.exec_host_port {
            let egp = ctr.exec_guest_port.unwrap_or(19_001);
            links.push(PortLink {
                id: format!("exec-{}-{ehp}", ctr.id),
                kind: LinkKind::Exec,
                slot: "CON".to_owned(),
                host_port: Some(ehp),
                guest_port: egp,
                source_blade_id: None,
                target_blade_id: ctr.id.clone(),
                from_label: format!("127.0.0.1:{ehp}"),
                to_label: format!("{}:{egp}", ctr.name),
                port_badge: format!(":{egp}"),
                scope: "Exec".to_owned(),
                status: ctr.status.clone(),
                open_url: None,
            });
        }
    }

    let ext_count = host_ports.len();
    let int_count = links
        .iter()
        .filter(|l| l.kind == LinkKind::Internal)
        .count();
    let conflict_count = host_ports.iter().filter(|h| h.conflict).count();

    NetworkTopology {
        host_title: "Host (127.0.0.1)".to_owned(),
        is_remote: false,
        host_ports,
        blades,
        links,
        shared_networks: Vec::new(),
        ext_count,
        int_count,
        conflict_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinbox::compose::{StackServiceState, StackState};
    use tinbox::container::{ContainerMeta, StoredPortForward};
    use tinbox::mesh::MeshTcpRoute;

    fn make_ctr(id: &str, name: &str, status: &str) -> ContainerMeta {
        ContainerMeta {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "alpine:latest".to_owned(),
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
            port_forwards: Vec::new(),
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
            exec_host_port: Some(51_400),
            exec_guest_port: Some(19_001),
            exec_token: None,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: String::new(),
            erofs_path: String::new(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
        }
    }

    #[test]
    fn builds_mesh_and_standalone_topology_with_conflicts() {
        let mut caddy = make_ctr("c1", "caddy", "running");
        caddy.port_forwards.push(StoredPortForward {
            host_port: 18080,
            guest_port: 80,
        });
        caddy.mesh_tcp_routes.push(MeshTcpRoute {
            virtual_ip: "127.0.10.11".to_owned(),
            service_port: 5432,
            target_host_port: 55432,
        });

        let mut pg = make_ctr("c2", "postgres", "running");
        pg.mesh_port_forwards.push(StoredPortForward {
            host_port: 55432,
            guest_port: 5432,
        });

        let mut shadow = make_ctr("c3", "shadow", "running");
        shadow.port_forwards.push(StoredPortForward {
            host_port: 18080,
            guest_port: 8080,
        });

        let snapshot = EngineSnapshot {
            containers: vec![shadow, pg, caddy],
            stacks: vec![StackState {
                project: "mini".to_owned(),
                compose_file: "compose.yaml".to_owned(),
                created_at_unix_ms: 0,
                services: vec![
                    StackServiceState {
                        service: "caddy".to_owned(),
                        container_id: "c1".to_owned(),
                        container_name: "caddy".to_owned(),
                        image: "caddy".to_owned(),
                        backend: "openvmm".to_owned(),
                        ports: Vec::new(),
                        expose: Vec::new(),
                        depends_on: Vec::new(),
                        virtual_ip: Some("127.0.10.10".to_owned()),
                        mesh_ports: Vec::new(),
                    },
                    StackServiceState {
                        service: "postgres".to_owned(),
                        container_id: "c2".to_owned(),
                        container_name: "postgres".to_owned(),
                        image: "postgres".to_owned(),
                        backend: "openvmm".to_owned(),
                        ports: Vec::new(),
                        expose: vec![5432],
                        depends_on: Vec::new(),
                        virtual_ip: Some("127.0.10.11".to_owned()),
                        mesh_ports: vec![StoredPortForward {
                            host_port: 55432,
                            guest_port: 5432,
                        }],
                    },
                ],
            }],
            ..EngineSnapshot::default()
        };

        let topo = build_network_topology(&snapshot);
        assert_eq!(topo.conflict_count, 1);
        assert_eq!(topo.int_count, 1);
        assert_eq!(topo.ext_count, 1);
        assert!(topo.blades[0].in_mesh);
        assert!(topo.blades[1].in_mesh);
        assert!(!topo.blades[2].in_mesh);

        let pg_blade = topo.blades.iter().find(|b| b.id == "c2").unwrap();
        assert!(pg_blade.internal_only);
        assert_eq!(pg_blade.int_ports, vec![5432]);

        let mesh_link = topo
            .links
            .iter()
            .find(|l| l.kind == LinkKind::Internal)
            .unwrap();
        assert_eq!(mesh_link.port_badge, ":5432");
        assert!(topo.link_visible(mesh_link, NetworkFilter::Internal, false));
        assert!(!topo.link_visible(mesh_link, NetworkFilter::External, false));

        let exec_link = topo
            .links
            .iter()
            .find(|l| l.kind == LinkKind::Exec)
            .unwrap();
        assert!(!topo.link_visible(exec_link, NetworkFilter::All, false));
        assert!(topo.link_visible(exec_link, NetworkFilter::All, true));
    }
}
