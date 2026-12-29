//! Pure, OpenGL-free data model and live topology builder for the `Network` tab.
//!
//! Derives external Host (`127.0.0.1`) port bindings, host port conflicts,
//! internal Compose Mesh container-to-container links, and optional `exec`
//! management channels directly from [`EngineSnapshot`].

use std::collections::{HashMap, HashSet};

use tinbox::remote_docker::RemoteDockerSnapshot;

use crate::model::EngineSnapshot;
use crate::views::network_model_shared::{
    build_blades_and_br0, index_local_stacks, is_shared_backend, merge_local_containers,
};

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
    pub is_shared_vm: bool,
    pub is_isolated_vm: bool,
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
    let mut stack_idx = index_local_stacks(snapshot);
    let mut merged = merge_local_containers(snapshot, &stack_idx.stack_vip_by_cid);

    let mut active_host_port_claims: HashMap<u16, usize> = HashMap::new();
    for ctr in &merged {
        if !ctr.mesh_tcp_routes.is_empty() || !ctr.mesh_port_forwards.is_empty() {
            stack_idx.mesh_cids.insert(ctr.id.clone());
        }
        for &(hp, _) in &ctr.port_forwards {
            stack_idx
                .cid_by_host_port
                .entry(hp)
                .or_insert_with(|| ctr.id.clone());
            if is_active_status(&ctr.status) {
                *active_host_port_claims.entry(hp).or_insert(0) += 1;
            }
        }
        for &(hp, _) in &ctr.mesh_port_forwards {
            stack_idx
                .cid_by_host_port
                .entry(hp)
                .or_insert_with(|| ctr.id.clone());
        }
    }

    // Order mesh & shared VM containers first (left) and isolated standalone containers right.
    merged.sort_by_key(|c| {
        let grouped = stack_idx.mesh_cids.contains(&c.id) || is_shared_backend(&c.backend);
        (!grouped, !is_shared_backend(&c.backend), c.name.clone())
    });

    let blade_out =
        build_blades_and_br0(&merged, &stack_idx.mesh_cids, &stack_idx.stack_vip_by_cid);
    let mut blades = blade_out.blades;
    let blade_idx_by_id = blade_out.blade_idx_by_id;
    let name_by_id = blade_out.name_by_id;
    let status_by_id = blade_out.status_by_id;
    let shared_networks = blade_out.shared_networks;
    let cid_by_host_port = stack_idx.cid_by_host_port;
    let cid_by_vip = stack_idx.cid_by_vip;

    let mut host_port_slots: HashMap<u16, String> = HashMap::new();
    let mut host_ports: Vec<HostPortNode> = Vec::new();
    let mut links: Vec<PortLink> = Vec::new();
    let mut seen_internal: HashSet<(String, String, u16)> = HashSet::new();

    for ctr in &merged {
        let is_shared_vm = is_shared_backend(&ctr.backend);
        for &(hp_num, gp_num) in &ctr.port_forwards {
            let conflict = active_host_port_claims.get(&hp_num).copied().unwrap_or(0) > 1
                && is_active_status(&ctr.status);
            let link_id = format!("ext-{}-{hp_num}-{gp_num}", ctr.id);
            let slot = if let Some(existing) = host_port_slots.get(&hp_num) {
                existing.clone()
            } else {
                let s = format!("P{}", host_ports.len() + 1);
                host_port_slots.insert(hp_num, s.clone());
                host_ports.push(HostPortNode {
                    slot: s.clone(),
                    host_port: hp_num,
                    conflict,
                    primary_link_id: link_id.clone(),
                });
                s
            };
            if conflict {
                if let Some(hp) = host_ports.iter_mut().find(|h| h.host_port == hp_num) {
                    hp.conflict = true;
                }
            }
            let open_url = if is_likely_http_port(hp_num, gp_num) {
                let scheme = if gp_num == 443 { "https" } else { "http" };
                Some(format!("{scheme}://127.0.0.1:{hp_num}"))
            } else {
                None
            };
            let scope = if conflict {
                "conflict".to_owned()
            } else if is_shared_vm {
                "br0".to_owned()
            } else {
                "external".to_owned()
            };
            links.push(PortLink {
                id: link_id,
                kind: if conflict {
                    LinkKind::Conflict
                } else {
                    LinkKind::External
                },
                slot: format!("EXT-{slot}"),
                host_port: Some(hp_num),
                guest_port: gp_num,
                source_blade_id: None,
                target_blade_id: ctr.id.clone(),
                from_label: format!("127.0.0.1:{hp_num}"),
                to_label: format!("{}:{gp_num}", ctr.name),
                port_badge: format!(":{hp_num}→:{gp_num}"),
                scope,
                status: if conflict {
                    "conflict".to_owned()
                } else {
                    ctr.status.clone()
                },
                open_url,
            });
        }

        for (virtual_ip, service_port, target_host_port) in &ctr.mesh_tcp_routes {
            let target_id = cid_by_host_port
                .get(target_host_port)
                .or_else(|| cid_by_vip.get(virtual_ip))
                .cloned();
            let Some(tid) = target_id else {
                continue;
            };
            if tid == ctr.id {
                continue;
            }
            let key = (ctr.id.clone(), tid.clone(), *service_port);
            if !seen_internal.insert(key) {
                continue;
            }
            if let Some(&bidx) = blade_idx_by_id.get(&tid) {
                if !blades[bidx].int_ports.contains(service_port) {
                    blades[bidx].int_ports.push(*service_port);
                }
            }
            let target_name = name_by_id.get(&tid).cloned().unwrap_or_else(|| tid.clone());
            let target_status = status_by_id
                .get(&tid)
                .cloned()
                .unwrap_or_else(|| "stopped".to_owned());
            let port_badge = if target_status == "running" {
                format!(":{service_port}")
            } else {
                format!(":{service_port} (off)")
            };
            links.push(PortLink {
                id: format!("mesh-{}-{tid}-{service_port}", ctr.id),
                kind: LinkKind::Internal,
                slot: "MESH".to_owned(),
                host_port: None,
                guest_port: *service_port,
                source_blade_id: Some(ctr.id.clone()),
                target_blade_id: tid,
                from_label: ctr.name.clone(),
                to_label: format!("{target_name}:{service_port}"),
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
        shared_networks,
        ext_count,
        int_count,
        conflict_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::network_model_shared::{SHARED_VM_NETWORK_NAME, SHARED_VM_SUBNET};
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

    #[test]
    fn classifies_shared_br0_and_isolated_vm_blades() {
        let mut shared_from_store = make_ctr("s1", "api", "running");
        shared_from_store.backend = "shared".to_owned();

        let shared_from_vm = crate::model::SharedVmContainerView {
            id: "s2".to_owned(),
            name: "web".to_owned(),
            image: "nginx:alpine".to_owned(),
            status: "running".to_owned(),
            pid: Some(42),
            ip: "172.20.0.11".to_owned(),
            port_forwards: vec![crate::model::SharedPortForwardView {
                host_port: 18210,
                guest_port: 80,
            }],
        };

        let iso_openvmm = make_ctr("iso1", "ovm-box", "running");
        let mut iso_whpx = make_ctr("iso2", "whpx-box", "running");
        iso_whpx.backend = "whpx".to_owned();

        let snapshot = EngineSnapshot {
            containers: vec![shared_from_store, iso_openvmm, iso_whpx],
            shared_containers: vec![shared_from_vm],
            ..EngineSnapshot::default()
        };

        let topo = build_network_topology(&snapshot);
        assert_eq!(topo.shared_networks.len(), 1);
        assert_eq!(topo.shared_networks[0].name, SHARED_VM_NETWORK_NAME);
        assert_eq!(topo.shared_networks[0].member_blade_ids.len(), 2);

        let web = topo.blades.iter().find(|b| b.id == "s2").unwrap();
        assert!(web.is_shared_vm);
        assert!(!web.is_isolated_vm);
        assert_eq!(web.vip, "172.20.0.11");
        assert_eq!(web.network_label, SHARED_VM_SUBNET);

        let api = topo.blades.iter().find(|b| b.id == "s1").unwrap();
        assert!(api.is_shared_vm);
        assert!(!api.is_isolated_vm);
        assert_eq!(api.vip, SHARED_VM_SUBNET);

        let ovm = topo.blades.iter().find(|b| b.id == "iso1").unwrap();
        assert!(!ovm.is_shared_vm);
        assert!(ovm.is_isolated_vm);

        let whpx = topo.blades.iter().find(|b| b.id == "iso2").unwrap();
        assert!(!whpx.is_shared_vm);
        assert!(whpx.is_isolated_vm);

        let web_ext = topo
            .links
            .iter()
            .find(|l| l.target_blade_id == "s2" && l.kind == LinkKind::External)
            .unwrap();
        assert_eq!(web_ext.host_port, Some(18210));
        assert_eq!(web_ext.scope, "br0");
    }
}
