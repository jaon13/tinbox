//! Shared OpenVMM VM (`br0`) and local container merge helpers for `network_model`.

use std::collections::{HashMap, HashSet};

use crate::model::EngineSnapshot;
use crate::views::network_model::{ContainerBladeNode, SharedNetworkGroup};

/// Network label used for containers running on the Shared OpenVMM VM bridge.
pub const SHARED_VM_NETWORK_NAME: &str = "br0 (172.20.0.0/16)";

/// Subnet CIDR for the Shared OpenVMM VM bridge network (`br0`).
pub const SHARED_VM_SUBNET: &str = "172.20.0.0/16";

pub(crate) fn is_shared_backend(backend: &str) -> bool {
    backend.eq_ignore_ascii_case("shared")
}

pub(crate) fn is_isolated_local_backend(backend: &str) -> bool {
    backend.eq_ignore_ascii_case("openvmm") || backend.eq_ignore_ascii_case("whpx")
}

pub(crate) struct MergedLocalCtr {
    pub id: String,
    pub name: String,
    pub image: String,
    pub backend: String,
    pub status: String,
    pub ip: Option<String>,
    pub port_forwards: Vec<(u16, u16)>,
    pub mesh_port_forwards: Vec<(u16, u16)>,
    pub mesh_tcp_routes: Vec<(String, u16, u16)>,
    pub exec_host_port: Option<u16>,
    pub exec_guest_port: Option<u16>,
}

pub(crate) struct LocalStackIndex {
    pub stack_vip_by_cid: HashMap<String, String>,
    pub mesh_cids: HashSet<String>,
    pub cid_by_vip: HashMap<String, String>,
    pub cid_by_host_port: HashMap<u16, String>,
}

pub(crate) fn index_local_stacks(snapshot: &EngineSnapshot) -> LocalStackIndex {
    let mut stack_vip_by_cid: HashMap<String, String> = HashMap::new();
    let mut mesh_cids: HashSet<String> = HashSet::new();
    let mut cid_by_vip: HashMap<String, String> = HashMap::new();
    let mut cid_by_host_port: HashMap<u16, String> = HashMap::new();

    for stack in &snapshot.stacks {
        for svc in &stack.services {
            if !is_shared_backend(&svc.backend) {
                mesh_cids.insert(svc.container_id.clone());
            }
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

    LocalStackIndex {
        stack_vip_by_cid,
        mesh_cids,
        cid_by_vip,
        cid_by_host_port,
    }
}

pub(crate) fn merge_local_containers(
    snapshot: &EngineSnapshot,
    stack_vip_by_cid: &HashMap<String, String>,
) -> Vec<MergedLocalCtr> {
    let mut shared_ip_by_id: HashMap<&str, &str> = HashMap::new();
    for sc in &snapshot.shared_containers {
        if !sc.ip.is_empty() {
            shared_ip_by_id.insert(sc.id.as_str(), sc.ip.as_str());
        }
    }

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut merged: Vec<MergedLocalCtr> =
        Vec::with_capacity(snapshot.containers.len() + snapshot.shared_containers.len());

    for ctr in &snapshot.containers {
        seen_ids.insert(ctr.id.clone());
        let ip = shared_ip_by_id
            .get(ctr.id.as_str())
            .map(|s| (*s).to_owned())
            .or_else(|| stack_vip_by_cid.get(&ctr.id).cloned());
        merged.push(MergedLocalCtr {
            id: ctr.id.clone(),
            name: ctr.name.clone(),
            image: ctr.image.clone(),
            backend: ctr.backend.clone(),
            status: ctr.status.clone(),
            ip,
            port_forwards: ctr
                .port_forwards
                .iter()
                .map(|p| (p.host_port, p.guest_port))
                .collect(),
            mesh_port_forwards: ctr
                .mesh_port_forwards
                .iter()
                .map(|p| (p.host_port, p.guest_port))
                .collect(),
            mesh_tcp_routes: ctr
                .mesh_tcp_routes
                .iter()
                .map(|r| (r.virtual_ip.clone(), r.service_port, r.target_host_port))
                .collect(),
            exec_host_port: ctr.exec_host_port,
            exec_guest_port: ctr.exec_guest_port,
        });
    }

    for sc in &snapshot.shared_containers {
        if !seen_ids.insert(sc.id.clone()) {
            continue;
        }
        let ip = if !sc.ip.is_empty() {
            Some(sc.ip.clone())
        } else {
            stack_vip_by_cid.get(&sc.id).cloned()
        };
        merged.push(MergedLocalCtr {
            id: sc.id.clone(),
            name: sc.name.clone(),
            image: if sc.image.is_empty() {
                "-".to_owned()
            } else {
                sc.image.clone()
            },
            backend: "shared".to_owned(),
            status: sc.status.clone(),
            ip,
            port_forwards: sc
                .port_forwards
                .iter()
                .map(|p| (p.host_port, p.guest_port))
                .collect(),
            mesh_port_forwards: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            exec_host_port: None,
            exec_guest_port: None,
        });
    }

    merged
}

pub(crate) struct BladeBuildOutput {
    pub blades: Vec<ContainerBladeNode>,
    pub blade_idx_by_id: HashMap<String, usize>,
    pub name_by_id: HashMap<String, String>,
    pub status_by_id: HashMap<String, String>,
    pub shared_networks: Vec<SharedNetworkGroup>,
}

pub(crate) fn build_blades_and_br0(
    merged: &[MergedLocalCtr],
    mesh_cids: &HashSet<String>,
    stack_vip_by_cid: &HashMap<String, String>,
) -> BladeBuildOutput {
    let mut blades: Vec<ContainerBladeNode> = Vec::with_capacity(merged.len());
    let mut blade_idx_by_id: HashMap<String, usize> = HashMap::new();
    let mut name_by_id: HashMap<String, String> = HashMap::new();
    let mut status_by_id: HashMap<String, String> = HashMap::new();
    let mut br0_members: Vec<String> = Vec::new();

    for ctr in merged {
        let is_shared_vm = is_shared_backend(&ctr.backend);
        let is_isolated_vm = is_isolated_local_backend(&ctr.backend);
        let in_mesh = mesh_cids.contains(&ctr.id);
        let network_label = if is_shared_vm {
            SHARED_VM_SUBNET
        } else if in_mesh {
            "mesh"
        } else {
            "standalone"
        }
        .to_owned();
        let vip = ctr
            .ip
            .clone()
            .or_else(|| stack_vip_by_cid.get(&ctr.id).cloned())
            .unwrap_or_else(|| {
                if is_shared_vm {
                    SHARED_VM_SUBNET.to_owned()
                } else {
                    network_label.clone()
                }
            });
        let ext_ports: Vec<u16> = ctr.port_forwards.iter().map(|&(_, gp)| gp).collect();
        let idx = blades.len();
        blade_idx_by_id.insert(ctr.id.clone(), idx);
        name_by_id.insert(ctr.id.clone(), ctr.name.clone());
        status_by_id.insert(ctr.id.clone(), ctr.status.clone());
        if is_shared_vm {
            br0_members.push(ctr.id.clone());
        }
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
            is_shared_vm,
            is_isolated_vm,
            ext_ports,
            int_ports: Vec::new(),
        });
    }

    let mut shared_networks = Vec::new();
    if br0_members.len() >= 2 {
        shared_networks.push(SharedNetworkGroup {
            name: SHARED_VM_NETWORK_NAME.to_owned(),
            member_blade_ids: br0_members,
        });
    }

    BladeBuildOutput {
        blades,
        blade_idx_by_id,
        name_by_id,
        status_by_id,
        shared_networks,
    }
}
