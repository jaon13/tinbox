//! Helper steps for `compose_up_with_options`: profile filtering, top-level volume creation,
//! image building (`build:`), and env resolution (`env_file:` + `environment:`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::build::{build_image, BuildOptions};
use crate::container::{
    remove_container, start_detached_container, ContainerStore, DetachedLaunchSpec,
    StoredPortForward,
};
use crate::kernel::resolve_kernel_path;
use crate::oci::store::{ImageStore, LocalImageRecord};
use crate::virtio::fs::FsCacheMode;
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::vmm::runner::FsMountConfig;
use crate::vmm::VmmBackend;
use crate::volume::{BlockVolumeMount, VolumeStore, DEFAULT_VOLUME_SIZE_MIB};

use super::compose_shared;
use super::env_file::resolve_service_env;
use super::health::{wait_for_service_healthy, HealthTarget, HealthcheckConfig};
use super::mesh::{build_service_mesh_view, wait_for_dependency_ready, ServiceMeshPlan};
use super::types::{sanitize_project_name, ComposeService, StackServiceState};

/// Returns `true` when `svc` should start under `active_profiles`.
///
/// Services without any `profiles:` declaration are always active.
#[must_use]
pub fn service_matches_profiles(svc: &ComposeService, active_profiles: &[String]) -> bool {
    if svc.profiles.is_empty() {
        return true;
    }
    svc.profiles
        .iter()
        .any(|p| active_profiles.iter().any(|ap| ap == p))
}

/// Filters a compose service map to entries enabled by `active_profiles`.
#[must_use]
pub fn filter_services_by_profiles(
    services: &BTreeMap<String, ComposeService>,
    active_profiles: &[String],
) -> BTreeMap<String, ComposeService> {
    services
        .iter()
        .filter(|(_, svc)| service_matches_profiles(svc, active_profiles))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Ensures every top-level named volume declared in `compose.yaml` exists in `vol_store`.
pub fn ensure_compose_volumes(
    vol_store: &VolumeStore,
    volume_names: &[String],
) -> Result<(), String> {
    for name in volume_names {
        if vol_store.find(name)?.is_none() {
            vol_store.create(name, DEFAULT_VOLUME_SIZE_MIB)?;
        }
    }
    Ok(())
}

/// Resolves the image tag for a service (`svc.image` or `<project>-<service>:latest`).
#[must_use]
pub fn effective_service_image_tag(project: &str, svc: &ComposeService) -> String {
    if !svc.image.is_empty() {
        svc.image.clone()
    } else {
        format!(
            "{}:latest",
            sanitize_project_name(&format!("{project}-{}", svc.name))
        )
    }
}

/// Prepares a service clone with its resolved image tag (running `build_image` when `build:` is
/// configured) and merged environment (`env_file:` beneath explicit `environment:`).
pub(super) fn prepare_service_for_up(
    engine_root: &Path,
    img_store: &ImageStore,
    project: &str,
    svc: &ComposeService,
    build_backend: VmmBackend,
) -> Result<(ComposeService, LocalImageRecord), String> {
    let mut resolved = svc.clone();
    resolved.environment = resolve_service_env(svc)?;
    resolved.image = effective_service_image_tag(project, svc);

    if let Some(build_cfg) = &svc.build {
        let openvmm_bin = if build_backend == VmmBackend::OpenVmm {
            Some(resolve_openvmm_bin(engine_root, None)?)
        } else {
            None
        };
        let opts = BuildOptions {
            tag: resolved.image.clone(),
            dockerfile: build_cfg.dockerfile.clone(),
            context_dir: build_cfg.context.clone(),
            backend: build_backend,
            cpus: svc.cpus.unwrap_or(1),
            memory_mib: svc.memory_mib.unwrap_or(256),
            kernel_override: None,
            openvmm_bin,
            timeout_ms: 0,
            enable_net: svc.enable_net,
            quiet: false,
            build_args: build_cfg.args.clone(),
            no_cache: false,
        };
        build_image(engine_root, &opts)
            .map_err(|e| format!("Failed building compose service '{}': {e}", svc.name))?;
    }

    let rec = match img_store.find_image(&resolved.image)? {
        Some(r) if Path::new(&r.erofs_path).is_file() => r,
        _ => {
            eprintln!(
                "Unable to find image '{}' for service '{}' locally; pulling from OCI registry...",
                resolved.image, svc.name
            );
            crate::oci::ensure::ensure_image_erofs(engine_root, &resolved.image, false)?.record
        }
    };
    Ok((resolved, rec))
}

/// Rolls back already-launched services in reverse order after a startup/healthcheck error.
pub(super) fn rollback_launched(launched: &[StackServiceState], ctr_store: &ContainerStore) {
    for prev in launched.iter().rev() {
        if prev.backend == compose_shared::SHARED_BACKEND_NAME {
            compose_shared::stop_and_remove_shared_service(prev);
        } else if prev.backend == compose_shared::GPU_BACKEND_NAME {
            compose_shared::stop_and_remove_gpu_service(prev);
        } else if let Err(rm_err) = remove_container(ctr_store, &prev.container_id, true) {
            eprintln!(
                "Warning: compose rollback failed for {}: {rm_err}",
                prev.container_id
            );
        }
    }
}

/// Launches an isolated MicroVM compose service and waits for readiness / healthcheck if needed.
#[allow(clippy::too_many_arguments)]
pub(super) fn launch_isolated_service(
    engine_root: &Path,
    base_dir: &Path,
    ctr_store: &ContainerStore,
    vol_store: &VolumeStore,
    project: &str,
    idx: usize,
    svc_name: &str,
    svc: &ComposeService,
    rec: &LocalImageRecord,
    backend: VmmBackend,
    mesh_plans: &[ServiceMeshPlan],
    multi_service: bool,
    wait_dep_ready: bool,
    active_hc: Option<&HealthcheckConfig>,
) -> Result<StackServiceState, String> {
    let plan = &mesh_plans[idx];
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
        build_service_mesh_view(project, idx, backend, mesh_plans)
    } else {
        (Vec::new(), Vec::new())
    };
    let enable_net = svc.enable_net
        || (backend == VmmBackend::Whpx && !mesh_tcp_routes.is_empty())
        || (backend == VmmBackend::OpenVmm
            && (!svc.ports.is_empty() || !plan.mesh_port_forwards.is_empty()));

    let spec = DetachedLaunchSpec {
        name: Some(container_name),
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

    let meta = start_detached_container(ctr_store, spec)
        .map_err(|err| format!("Failed starting compose service '{svc_name}': {err}"))?;
    if wait_dep_ready {
        wait_for_dependency_ready(ctr_store, &meta, &plan.all_service_ports);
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
    let svc_state = StackServiceState {
        service: svc_name.to_owned(),
        container_id: meta.id,
        container_name: meta.name,
        image: meta.image,
        backend: meta.backend,
        ports: meta.port_forwards,
        expose: svc.expose.clone(),
        depends_on: svc.depends_on.clone(),
        virtual_ip: Some(virtual_ip),
        mesh_ports,
    };
    if let Some(hc) = active_hc {
        let hc_res = match (meta.exec_host_port, meta.exec_token.as_deref()) {
            (Some(host_port), Some(token)) => {
                wait_for_service_healthy(svc_name, HealthTarget::Isolated { host_port, token }, hc)
            }
            _ => Err(format!(
                "Service '{svc_name}' requires healthcheck but has no exec endpoint"
            )),
        };
        if let Err(err) = hc_res {
            if let Err(rm_err) = remove_container(ctr_store, &svc_state.container_id, true) {
                eprintln!(
                    "Warning: compose healthcheck rollback failed for {}: {rm_err}",
                    svc_state.container_id
                );
            }
            return Err(err);
        }
    }
    Ok(svc_state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_services_by_active_profiles() {
        let mut services = BTreeMap::new();
        services.insert(
            "api".to_owned(),
            ComposeService {
                name: "api".to_owned(),
                ..ComposeService::default()
            },
        );
        services.insert(
            "devtool".to_owned(),
            ComposeService {
                name: "devtool".to_owned(),
                profiles: vec!["dev".to_owned(), "debug".to_owned()],
                ..ComposeService::default()
            },
        );
        services.insert(
            "metrics".to_owned(),
            ComposeService {
                name: "metrics".to_owned(),
                profiles: vec!["obs".to_owned()],
                ..ComposeService::default()
            },
        );

        let none = filter_services_by_profiles(&services, &[]);
        assert_eq!(none.keys().cloned().collect::<Vec<_>>(), vec!["api"]);

        let dev = filter_services_by_profiles(&services, &["dev".to_owned()]);
        assert_eq!(
            dev.keys().cloned().collect::<Vec<_>>(),
            vec!["api", "devtool"]
        );

        let multi = filter_services_by_profiles(&services, &["debug".to_owned(), "obs".to_owned()]);
        assert_eq!(
            multi.keys().cloned().collect::<Vec<_>>(),
            vec!["api", "devtool", "metrics"]
        );
    }

    #[test]
    fn resolves_default_build_tag_and_preserves_explicit_image() {
        let built_only = ComposeService {
            name: "web".to_owned(),
            ..ComposeService::default()
        };
        assert_eq!(
            effective_service_image_tag("MyApp", &built_only),
            "myapp-web:latest"
        );

        let explicit = ComposeService {
            name: "web".to_owned(),
            image: "custom/web:1.0".to_owned(),
            ..ComposeService::default()
        };
        assert_eq!(
            effective_service_image_tag("MyApp", &explicit),
            "custom/web:1.0"
        );
    }

    #[test]
    fn ensure_compose_volumes_creates_missing_and_skips_existing() {
        let dir =
            std::env::temp_dir().join(format!("tinbox_compose_vol_test_{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        let store = VolumeStore::new(dir.clone());
        let names = vec!["db_data".to_owned(), "cache_data".to_owned()];
        ensure_compose_volumes(&store, &names).unwrap();
        assert!(store.find("db_data").unwrap().is_some());
        assert!(store.find("cache_data").unwrap().is_some());
        // Re-running must be idempotent and not fail with "already exists".
        ensure_compose_volumes(&store, &names).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
