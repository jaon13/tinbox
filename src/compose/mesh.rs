//! Topological startup ordering, private mesh planning, and dependency readiness probes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use crate::container::{ContainerMeta, ContainerStore};
use crate::mesh::{MeshHostMapping, MeshTcpRoute};
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::VmmBackend;

use super::types::ComposeService;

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

pub(super) struct ServiceMeshPlan {
    pub(super) service_name: String,
    pub(super) whpx_vip: Ipv4Addr,
    pub(super) openvmm_vip: Ipv4Addr,
    pub(super) mesh_port_forwards: Vec<PortForwardRule>,
    pub(super) all_service_ports: Vec<(u16, u16)>, // (guest_service_port, host_loopback_port)
}

pub(super) fn build_stack_mesh_plan(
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

pub(super) fn build_service_mesh_view(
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

pub(super) fn wait_for_dependency_ready(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::parser::parse_compose_yaml;
    use std::path::Path;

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
}
