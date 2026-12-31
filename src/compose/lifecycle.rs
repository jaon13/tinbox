//! Compose stack lifecycle operations (`up`, `down`, `ps`, `logs`).

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::container::{
    remove_container, stop_container, stream_container_logs, ContainerMeta, ContainerStore,
};
use crate::oci::store::ImageStore;
use crate::settings::load_settings;
use crate::shared_vm::client::SharedVmClient;
use crate::vmm::VmmBackend;
use crate::volume::VolumeStore;

use super::compose_shared;
use super::health::{wait_for_service_healthy, DependsOnCondition, HealthTarget, HealthcheckTest};
use super::mesh::{build_stack_mesh_plan, topo_sort_services};
use super::parser::parse_compose_yaml;
use super::types::{ComposePsEntry, ComposeUpOptions, StackServiceState, StackState, StackStore};
use super::up_helpers::{
    ensure_compose_volumes, filter_services_by_profiles, launch_isolated_service,
    prepare_service_for_up, rollback_launched,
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
    compose_up_with_options(
        engine_root,
        compose_file,
        project,
        &ComposeUpOptions::default(),
    )
}

/// Launches services defined in `compose_file` honoring profile filters, top-level volumes,
/// `build:`, `env_file:`, and `healthcheck:` + `depends_on.condition: service_healthy`.
pub fn compose_up_with_options(
    engine_root: &Path,
    compose_file: &Path,
    project: &str,
    opts: &ComposeUpOptions,
) -> Result<StackState, String> {
    let text = fs::read_to_string(compose_file)
        .map_err(|e| format!("Failed reading '{}': {e}", compose_file.display()))?;
    let base_dir = compose_file.parent().unwrap_or_else(|| Path::new("."));
    let parsed = parse_compose_yaml(&text, base_dir)?;
    let selected_services = filter_services_by_profiles(&parsed.services, &opts.profiles);
    if selected_services.is_empty() {
        return Err(format!(
            "No services in '{}' matched active profile(s): {}",
            compose_file.display(),
            opts.profiles.join(", ")
        ));
    }
    let ordered_names = topo_sort_services(&selected_services)?;
    let mesh_plans = build_stack_mesh_plan(&ordered_names, &selected_services)?;

    let depended_upon: HashSet<&str> = selected_services
        .values()
        .flat_map(|s| s.depends_on.iter().map(String::as_str))
        .collect();
    let healthy_deps: HashSet<&str> = selected_services
        .values()
        .flat_map(|s| {
            s.depends_on.iter().filter_map(|dep| {
                (s.depends_on_condition(dep) == DependsOnCondition::ServiceHealthy)
                    .then_some(dep.as_str())
            })
        })
        .collect();

    let img_store = ImageStore::new(engine_root.join(".cache"));
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let vol_store = VolumeStore::from_engine_root(engine_root);
    let settings = load_settings(engine_root);
    let multi_service = ordered_names.len() > 1;

    ensure_compose_volumes(&vol_store, &parsed.volumes)?;

    let resolved_backends: Vec<compose_shared::ComposeBackend> = ordered_names
        .iter()
        .map(|name| {
            compose_shared::resolve_service_backend(&settings.shared_vm, &selected_services[name])
        })
        .collect();
    if resolved_backends.contains(&compose_shared::ComposeBackend::Shared) {
        SharedVmClient::ensure_running(engine_root)?;
    }

    let mut launched: Vec<StackServiceState> = Vec::new();
    let mut shared_dns_entries: Vec<(String, String)> = Vec::new();
    for (idx, svc_name) in ordered_names.iter().enumerate() {
        let raw_svc = &selected_services[svc_name];
        let build_backend = match resolved_backends[idx] {
            compose_shared::ComposeBackend::Isolated(b) => b,
            _ => VmmBackend::Whpx,
        };
        let (svc, rec) = match prepare_service_for_up(
            engine_root,
            &img_store,
            project,
            raw_svc,
            build_backend,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                rollback_launched(&launched, &ctr_store);
                return Err(err);
            }
        };
        let active_hc = raw_svc.healthcheck.as_ref().filter(|hc| {
            hc.test != HealthcheckTest::None && healthy_deps.contains(svc_name.as_str())
        });

        let svc_state = match resolved_backends[idx] {
            compose_shared::ComposeBackend::Shared => {
                match compose_shared::launch_shared_service(
                    engine_root,
                    base_dir,
                    &vol_store,
                    project,
                    &svc,
                    &rec,
                ) {
                    Ok((state, dns_rows)) => {
                        if let Some(hc) = active_hc {
                            let target = HealthTarget::Shared {
                                container_id: &state.container_id,
                            };
                            if let Err(err) = wait_for_service_healthy(svc_name, target, hc) {
                                launched.push(state);
                                rollback_launched(&launched, &ctr_store);
                                return Err(err);
                            }
                        } else if depended_upon.contains(svc_name.as_str()) {
                            compose_shared::wait_for_shared_dep_ready(
                                &state.container_id,
                                &state.ports,
                            );
                        }
                        shared_dns_entries.extend(dns_rows);
                        state
                    }
                    Err(err) => {
                        rollback_launched(&launched, &ctr_store);
                        return Err(err);
                    }
                }
            }
            compose_shared::ComposeBackend::Gpu => {
                match compose_shared::launch_gpu_service(engine_root, base_dir, project, &svc) {
                    Ok(state) => {
                        if let Some(hc) = active_hc {
                            let target = HealthTarget::Gpu {
                                container_id: &state.container_id,
                            };
                            if let Err(err) = wait_for_service_healthy(svc_name, target, hc) {
                                launched.push(state);
                                rollback_launched(&launched, &ctr_store);
                                return Err(err);
                            }
                        }
                        state
                    }
                    Err(err) => {
                        rollback_launched(&launched, &ctr_store);
                        return Err(err);
                    }
                }
            }
            compose_shared::ComposeBackend::Isolated(backend) => match launch_isolated_service(
                engine_root,
                base_dir,
                &ctr_store,
                &vol_store,
                project,
                idx,
                svc_name,
                &svc,
                &rec,
                backend,
                &mesh_plans,
                multi_service,
                depended_upon.contains(svc_name.as_str()),
                active_hc,
            ) {
                Ok(state) => state,
                Err(err) => {
                    rollback_launched(&launched, &ctr_store);
                    return Err(err);
                }
            },
        };
        launched.push(svc_state);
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
        if svc.backend == compose_shared::GPU_BACKEND_NAME {
            compose_shared::stop_and_remove_gpu_service(svc);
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
    let needs_gpu = state
        .services
        .iter()
        .any(|s| s.backend == compose_shared::GPU_BACKEND_NAME);
    let gpu_list = if needs_gpu {
        compose_shared::list_gpu_containers()
    } else {
        None
    };

    let mut entries = Vec::with_capacity(state.services.len());
    for svc in &state.services {
        let (status, pid) = if svc.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::ps_shared_status(shared_list.as_deref(), &svc.container_id)
        } else if svc.backend == compose_shared::GPU_BACKEND_NAME {
            compose_shared::ps_shared_status(gpu_list.as_deref(), &svc.container_id)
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
        if targets[0].backend == compose_shared::GPU_BACKEND_NAME {
            return compose_shared::write_gpu_service_logs(targets[0], tail, true, out);
        }
        return stream_container_logs(&ctr_store, &targets[0].container_id, tail, true, out);
    }

    for svc in targets {
        if svc.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::write_shared_service_logs(svc, tail, false, out)?;
            continue;
        }
        if svc.backend == compose_shared::GPU_BACKEND_NAME {
            compose_shared::write_gpu_service_logs(svc, tail, false, out)?;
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
