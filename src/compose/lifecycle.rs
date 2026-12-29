//! Compose stack lifecycle operations (`up`, `down`, `ps`, `logs`).

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::container::{
    remove_container, start_detached_container, stop_container, stream_container_logs,
    ContainerMeta, ContainerStore, DetachedLaunchSpec, StoredPortForward,
};
use crate::kernel::resolve_kernel_path;
use crate::oci::store::ImageStore;
use crate::settings::load_settings;
use crate::shared_vm::client::SharedVmClient;
use crate::virtio::fs::FsCacheMode;
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::vmm::runner::FsMountConfig;
use crate::vmm::VmmBackend;
use crate::volume::{BlockVolumeMount, VolumeStore};

use super::compose_shared;
use super::mesh::{
    build_service_mesh_view, build_stack_mesh_plan, topo_sort_services, wait_for_dependency_ready,
};
use super::parser::parse_compose_yaml;
use super::types::{
    sanitize_project_name, ComposePsEntry, StackServiceState, StackState, StackStore,
};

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
    let settings = load_settings(engine_root);
    let multi_service = ordered_names.len() > 1;

    let resolved_backends: Vec<compose_shared::ComposeBackend> = ordered_names
        .iter()
        .map(|name| {
            compose_shared::resolve_service_backend(&settings.shared_vm, &parsed.services[name])
        })
        .collect();
    if resolved_backends.contains(&compose_shared::ComposeBackend::Shared) {
        SharedVmClient::ensure_running(engine_root)?;
    }

    let mut launched: Vec<StackServiceState> = Vec::new();
    let mut shared_dns_entries: Vec<(String, String)> = Vec::new();
    for (idx, svc_name) in ordered_names.iter().enumerate() {
        let svc = &parsed.services[svc_name];
        let plan = &mesh_plans[idx];
        let rec = match img_store.find_image(&svc.image)? {
            Some(r) if Path::new(&r.erofs_path).is_file() => r,
            _ => {
                eprintln!(
                    "Unable to find image '{}' for service '{svc_name}' locally; pulling from OCI registry...",
                    svc.image
                );
                crate::oci::ensure::ensure_image_erofs(engine_root, &svc.image, false)?.record
            }
        };

        let backend = match resolved_backends[idx] {
            compose_shared::ComposeBackend::Shared => {
                match compose_shared::launch_shared_service(
                    engine_root,
                    base_dir,
                    &vol_store,
                    project,
                    svc,
                    &rec,
                ) {
                    Ok((svc_state, dns_rows)) => {
                        if depended_upon.contains(svc_name.as_str()) {
                            compose_shared::wait_for_shared_dep_ready(
                                &svc_state.container_id,
                                &svc_state.ports,
                            );
                        }
                        shared_dns_entries.extend(dns_rows);
                        launched.push(svc_state);
                        continue;
                    }
                    Err(err) => {
                        for prev in launched.iter().rev() {
                            if prev.backend == compose_shared::SHARED_BACKEND_NAME {
                                compose_shared::stop_and_remove_shared_service(prev);
                            } else if let Err(rm_err) =
                                remove_container(&ctr_store, &prev.container_id, true)
                            {
                                eprintln!(
                                    "Warning: compose rollback failed for {}: {rm_err}",
                                    prev.container_id
                                );
                            }
                        }
                        return Err(err);
                    }
                }
            }
            compose_shared::ComposeBackend::Isolated(b) => b,
        };

        let cpus = svc.cpus.unwrap_or(1);
        let memory_mib = svc.memory_mib.unwrap_or(256);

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
                    if prev.backend == compose_shared::SHARED_BACKEND_NAME {
                        compose_shared::stop_and_remove_shared_service(prev);
                    } else if let Err(rm_err) =
                        remove_container(&ctr_store, &prev.container_id, true)
                    {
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

    if !shared_dns_entries.is_empty() {
        if let Err(err) = SharedVmClient::update_dns(shared_dns_entries) {
            eprintln!("Warning: compose shared VM DNS update failed: {err}");
        }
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
        if svc.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::stop_and_remove_shared_service(svc);
            continue;
        }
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
    let needs_shared = state
        .services
        .iter()
        .any(|s| s.backend == compose_shared::SHARED_BACKEND_NAME);
    let shared_list = if needs_shared && SharedVmClient::is_running() {
        SharedVmClient::list_containers().ok()
    } else {
        None
    };

    let mut entries = Vec::with_capacity(state.services.len());
    for svc in &state.services {
        let (status, pid) = if svc.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::ps_shared_status(shared_list.as_deref(), &svc.container_id)
        } else {
            let found = all.iter().find(|m| m.id == svc.container_id);
            match found {
                Some(m) => (m.status.clone(), m.pid),
                None => ("removed".to_owned(), None),
            }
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
        if targets[0].backend == compose_shared::SHARED_BACKEND_NAME {
            return compose_shared::write_shared_service_logs(targets[0], tail, true, out);
        }
        return stream_container_logs(&ctr_store, &targets[0].container_id, tail, true, out);
    }

    for svc in targets {
        if svc.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::write_shared_service_logs(svc, tail, false, out)?;
            continue;
        }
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
