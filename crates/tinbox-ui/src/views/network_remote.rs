//! Remote Docker SSH snapshot → [`NetworkTopology`] builder.

use std::collections::{BTreeMap, HashMap, HashSet};

use tinbox::remote_docker::{RemoteContainerInfo, RemoteDockerSnapshot};

use crate::views::network_model::{
    ContainerBladeNode, HostPortNode, LinkKind, NetworkTopology, PortLink, SharedNetworkGroup,
};

fn is_default_network(name: &str) -> bool {
    matches!(name, "bridge" | "host" | "none")
}

fn is_active_status(status: &str) -> bool {
    matches!(status, "running" | "created" | "restarting")
}

fn is_likely_http_port(host_port: u16, guest_port: u16) -> bool {
    matches!(
        guest_port,
        80 | 443 | 3000 | 5000 | 8000 | 8080 | 8081 | 8086 | 8888 | 9000
    ) || host_port >= 18_000
}

fn primary_network(ctr: &RemoteContainerInfo) -> (String, String, bool) {
    if let Some(ep) = ctr
        .networks
        .iter()
        .find(|n| !is_default_network(&n.network_name))
    {
        return (ep.network_name.clone(), ep.ip_address.clone(), true);
    }
    if let Some(ep) = ctr.networks.first() {
        return (ep.network_name.clone(), ep.ip_address.clone(), false);
    }
    ("none".to_owned(), String::new(), false)
}

fn host_label_for_url(ssh_target: &str) -> &str {
    ssh_target
        .rsplit_once('@')
        .map_or(ssh_target, |(_, host)| host)
}

/// Builds a [`NetworkTopology`] from a read-only remote Docker snapshot.
#[must_use]
pub fn build_remote_network_topology(snapshot: &RemoteDockerSnapshot) -> NetworkTopology {
    let mut sorted: Vec<&RemoteContainerInfo> = snapshot.containers.iter().collect();
    sorted.sort_by_key(|c| (!primary_network(c).2, c.name.as_str()));

    let mut active_claims: HashMap<u16, usize> = HashMap::new();
    for ctr in &sorted {
        if is_active_status(&ctr.status) {
            let mut seen_on_ctr = HashSet::new();
            for pb in &ctr.port_bindings {
                if seen_on_ctr.insert(pb.host_port) {
                    *active_claims.entry(pb.host_port).or_insert(0) += 1;
                }
            }
        }
    }

    let mut blades = Vec::with_capacity(sorted.len());
    let mut ctr_by_service: HashMap<(Option<String>, String), &RemoteContainerInfo> =
        HashMap::new();
    let mut net_members: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for ctr in &sorted {
        let (net_name, ip, has_user_net) = primary_network(ctr);
        if let Some(svc) = &ctr.compose_service {
            ctr_by_service.insert((ctr.compose_project.clone(), svc.clone()), *ctr);
        }
        for ep in &ctr.networks {
            if !is_default_network(&ep.network_name) {
                net_members
                    .entry(ep.network_name.clone())
                    .or_default()
                    .push(ctr.id.clone());
            }
        }
        let mut ext_ports: Vec<u16> = ctr.port_bindings.iter().map(|p| p.host_port).collect();
        ext_ports.sort_unstable();
        ext_ports.dedup();
        blades.push(ContainerBladeNode {
            id: ctr.id.clone(),
            name: ctr.name.clone(),
            image: ctr.image.clone(),
            backend: "docker".to_owned(),
            vip: if ip.is_empty() { net_name.clone() } else { ip },
            network_label: net_name,
            status: ctr.status.clone(),
            in_mesh: has_user_net,
            internal_only: ext_ports.is_empty(),
            is_shared_vm: false,
            is_isolated_vm: false,
            ext_ports,
            int_ports: ctr.exposed_ports.clone(),
        });
    }

    let host_addr = host_label_for_url(&snapshot.ssh_target);
    let mut host_ports: Vec<HostPortNode> = Vec::new();
    let mut host_slot_map: HashMap<u16, String> = HashMap::new();
    let mut links: Vec<PortLink> = Vec::new();
    let mut seen_internal: HashSet<(String, String, u16)> = HashSet::new();
    let mut internal_pairs: HashSet<(String, String)> = HashSet::new();

    for ctr in &sorted {
        let mut seen_binding: HashSet<(u16, u16)> = HashSet::new();
        for pb in &ctr.port_bindings {
            if !seen_binding.insert((pb.host_port, pb.container_port)) {
                continue;
            }
            let conflict = is_active_status(&ctr.status)
                && active_claims.get(&pb.host_port).copied().unwrap_or(0) > 1;
            let link_id = format!("rext-{}-{}-{}", ctr.id, pb.host_port, pb.container_port);
            let slot = if let Some(existing) = host_slot_map.get(&pb.host_port) {
                existing.clone()
            } else {
                let s = format!("P{}", host_ports.len() + 1);
                host_slot_map.insert(pb.host_port, s.clone());
                host_ports.push(HostPortNode {
                    slot: s.clone(),
                    host_port: pb.host_port,
                    conflict,
                    primary_link_id: link_id.clone(),
                });
                s
            };
            if conflict {
                if let Some(hp) = host_ports.iter_mut().find(|h| h.host_port == pb.host_port) {
                    hp.conflict = true;
                }
            }
            let open_url = if is_likely_http_port(pb.host_port, pb.container_port) {
                let scheme = if pb.container_port == 443 {
                    "https"
                } else {
                    "http"
                };
                Some(format!("{scheme}://{host_addr}:{}", pb.host_port))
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
                host_port: Some(pb.host_port),
                guest_port: pb.container_port,
                source_blade_id: None,
                target_blade_id: ctr.id.clone(),
                from_label: format!("{host_addr}:{}", pb.host_port),
                to_label: format!("{}:{}", ctr.name, pb.container_port),
                port_badge: format!(":{}→:{}", pb.host_port, pb.container_port),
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

        for dep in &ctr.depends_on {
            let Some(target) = ctr_by_service.get(&(ctr.compose_project.clone(), dep.clone()))
            else {
                continue;
            };
            if target.id == ctr.id {
                continue;
            }
            let target_ports: Vec<u16> = if target.exposed_ports.is_empty() {
                vec![0]
            } else {
                target.exposed_ports.clone()
            };
            for port in target_ports {
                if !seen_internal.insert((ctr.id.clone(), target.id.clone(), port)) {
                    continue;
                }
                internal_pairs.insert((ctr.id.clone(), target.id.clone()));
                let (to_label, port_badge) = if port == 0 {
                    (target.name.clone(), "mesh".to_owned())
                } else {
                    (format!("{}:{port}", target.name), format!(":{port}"))
                };
                links.push(PortLink {
                    id: format!("rdep-{}-{}-{port}", ctr.id, target.id),
                    kind: LinkKind::Internal,
                    slot: "DEP".to_owned(),
                    host_port: None,
                    guest_port: port,
                    source_blade_id: Some(ctr.id.clone()),
                    target_blade_id: target.id.clone(),
                    from_label: ctr.name.clone(),
                    to_label,
                    port_badge,
                    scope: "internal".to_owned(),
                    status: target.status.clone(),
                    open_url: None,
                });
            }
        }
    }

    let mut shared_networks = Vec::new();
    for (name, members) in net_members {
        if members.len() < 2 {
            continue;
        }
        let member_set: HashSet<&str> = members.iter().map(String::as_str).collect();
        let has_directed_edge = internal_pairs
            .iter()
            .any(|(a, b)| member_set.contains(a.as_str()) && member_set.contains(b.as_str()));
        if !has_directed_edge {
            shared_networks.push(SharedNetworkGroup {
                name,
                member_blade_ids: members,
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
        host_title: format!("{} ({})", snapshot.host_name, snapshot.ssh_target),
        is_remote: true,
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
    use tinbox::remote_docker::{RemoteNetEndpoint, RemotePortBinding};

    fn ctr(
        id: &str,
        name: &str,
        net: &str,
        ip: &str,
        depends_on: Vec<&str>,
        exposed_ports: Vec<u16>,
        port_bindings: Vec<(u16, u16)>,
    ) -> RemoteContainerInfo {
        RemoteContainerInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "img:1".to_owned(),
            status: "running".to_owned(),
            compose_project: Some("proj".to_owned()),
            compose_service: Some(name.to_owned()),
            depends_on: depends_on.into_iter().map(ToOwned::to_owned).collect(),
            port_bindings: port_bindings
                .into_iter()
                .map(|(hp, cp)| RemotePortBinding {
                    host_ip: "0.0.0.0".to_owned(),
                    host_port: hp,
                    container_port: cp,
                    protocol: "tcp".to_owned(),
                })
                .collect(),
            exposed_ports,
            networks: vec![RemoteNetEndpoint {
                network_name: net.to_owned(),
                ip_address: ip.to_owned(),
            }],
        }
    }

    #[test]
    fn emits_one_link_per_exposed_port_for_depends_on() {
        let snap = RemoteDockerSnapshot {
            host_name: "lab".to_owned(),
            ssh_target: "ops@10.0.0.2".to_owned(),
            containers: vec![
                ctr(
                    "c1",
                    "caddy",
                    "caddy_net",
                    "172.18.0.2",
                    vec!["kellnr", "postgres"],
                    vec![80, 443],
                    vec![(80, 80), (443, 443)],
                ),
                ctr(
                    "c2",
                    "kellnr",
                    "caddy_net",
                    "172.18.0.3",
                    vec![],
                    vec![8000, 9090, 50051],
                    vec![],
                ),
                ctr(
                    "c3",
                    "postgres",
                    "caddy_net",
                    "172.18.0.4",
                    vec![],
                    vec![5432, 9187],
                    vec![],
                ),
            ],
        };
        let topo = build_remote_network_topology(&snap);
        assert!(topo.is_remote);
        assert_eq!(topo.ext_count, 2);
        assert_eq!(topo.int_count, 5);
        assert!(topo.shared_networks.is_empty());
        let kellnr = topo.blades.iter().find(|b| b.id == "c2").unwrap();
        assert_eq!(kellnr.int_ports, vec![8000, 9090, 50051]);
        assert!(kellnr.internal_only);
    }

    #[test]
    fn builds_shared_network_group_when_no_depends_on_exists() {
        let snap = RemoteDockerSnapshot {
            host_name: "lab".to_owned(),
            ssh_target: "lab-alias".to_owned(),
            containers: vec![
                ctr(
                    "a",
                    "caddy",
                    "caddy_net",
                    "172.18.0.2",
                    vec![],
                    vec![],
                    vec![(80, 80)],
                ),
                ctr(
                    "b",
                    "kellnr",
                    "caddy_net",
                    "172.18.0.3",
                    vec![],
                    vec![8000, 9090, 50051],
                    vec![],
                ),
                ctr(
                    "c",
                    "redis",
                    "bridge",
                    "172.17.0.2",
                    vec![],
                    vec![],
                    vec![(6379, 6379)],
                ),
            ],
        };
        let topo = build_remote_network_topology(&snap);
        assert_eq!(topo.int_count, 0);
        assert_eq!(topo.shared_networks.len(), 1);
        assert_eq!(topo.shared_networks[0].name, "caddy_net");
        assert_eq!(topo.shared_networks[0].member_blade_ids, vec!["a", "b"]);
        assert!(topo.blades[2].network_label == "bridge");
    }

    #[test]
    fn detects_host_port_conflicts_on_remote_host() {
        let snap = RemoteDockerSnapshot {
            host_name: "lab".to_owned(),
            ssh_target: "lab-alias".to_owned(),
            containers: vec![
                ctr(
                    "a",
                    "web-a",
                    "bridge",
                    "172.17.0.2",
                    vec![],
                    vec![],
                    vec![(8080, 80)],
                ),
                ctr(
                    "b",
                    "web-b",
                    "bridge",
                    "172.17.0.3",
                    vec![],
                    vec![],
                    vec![(8080, 8080)],
                ),
            ],
        };
        let topo = build_remote_network_topology(&snap);
        assert_eq!(topo.conflict_count, 1);
        assert!(topo.links.iter().all(|l| l.kind == LinkKind::Conflict));
    }
}
