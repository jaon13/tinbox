//! Shared OpenVMM VM orchestration helpers for `crate::compose`.

mod gpu;

pub use self::gpu::{
    active_gpu_runtime_id, launch_gpu_service, list_gpu_containers, stop_and_remove_gpu_service,
    write_gpu_service_logs, GPU_BACKEND_NAME,
};

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tinbox_proto::{BindMountSpec, ContainerSpec, GuestContainerInfo, PortSpec, VolumeMountSpec};

use crate::compose::{sanitize_project_name, ComposeService, StackServiceState};
use crate::container::StoredPortForward;
use crate::oci::store::LocalImageRecord;
use crate::settings::SharedVmConfig;
use crate::shared_vm::client::SharedVmClient;
use crate::shared_vm::{rel_path_from_cache, windows_path_to_guest_bind};
use crate::vmm::VmmBackend;
use crate::volume::VolumeStore;

/// Persisted `backend` label stored in `.cache/stacks/<project>.json` for Shared VM services.
pub const SHARED_BACKEND_NAME: &str = "shared";

static SHARED_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Resolved execution target for a single compose service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeBackend {
    /// Run inside the persistent shared OpenVMM VM on `br0`.
    Shared,
    /// Run inside the persistent HCS GPU-PV UtilityVM.
    Gpu,
    /// Run inside a dedicated isolated MicroVM (`whpx` or `openvmm`).
    Isolated(VmmBackend),
}

/// Selects whether a compose service runs in the GPU VM, shared VM, or an isolated MicroVM.
#[must_use]
pub fn resolve_service_backend(
    shared_vm_cfg: &SharedVmConfig,
    svc: &ComposeService,
) -> ComposeBackend {
    if svc.gpu {
        return ComposeBackend::Gpu;
    }
    if svc.shared_explicit {
        return ComposeBackend::Shared;
    }
    if let Some(backend) = svc.backend {
        return ComposeBackend::Isolated(backend);
    }
    if shared_vm_cfg.enabled {
        return ComposeBackend::Shared;
    }
    let cpus = svc.cpus.unwrap_or(1);
    let memory_mib = svc.memory_mib.unwrap_or(256);
    if cpus > 1 || memory_mib != 256 {
        ComposeBackend::Isolated(VmmBackend::OpenVmm)
    } else {
        ComposeBackend::Isolated(VmmBackend::Whpx)
    }
}

/// Generates deterministic DNS aliases for a compose service inside the shared VM bridge (`br0`).
#[must_use]
pub fn build_dns_aliases(project: &str, service_name: &str) -> Vec<String> {
    let fqdn = format!("{service_name}.{project}.local");
    let full = format!("{project}-{service_name}");
    let sanitized = sanitize_project_name(&full);
    let mut aliases = Vec::with_capacity(4);
    for candidate in [service_name.to_owned(), fqdn, full, sanitized] {
        if !candidate.is_empty() && !aliases.contains(&candidate) {
            aliases.push(candidate);
        }
    }
    aliases
}

/// Generates a unique hex container ID for a shared VM service.
#[must_use]
pub fn generate_shared_container_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SHARED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let low = (nanos as u32).wrapping_add(seq as u32);
    format!("{low:08x}{:04x}", std::process::id() as u16)
}

/// Converts compose volume declarations into guestd bind mounts and named block volume mounts.
pub fn convert_shared_mounts(
    engine_root: &Path,
    base_dir: &Path,
    vol_store: &VolumeStore,
    volumes: &[(PathBuf, String)],
) -> Result<(Vec<BindMountSpec>, Vec<VolumeMountSpec>), String> {
    let mut bind_mounts = Vec::new();
    let mut volume_mounts = Vec::new();
    for (host_part, guest_dir) in volumes {
        let host_str = host_part.to_string_lossy();
        if VolumeStore::is_named_volume_token(&host_str) {
            if let Some(vol) = vol_store.find(&host_str)? {
                let img_rel = rel_path_from_cache(engine_root, Path::new(&vol.path))?;
                volume_mounts.push(VolumeMountSpec {
                    img_rel_path: img_rel,
                    container_path: guest_dir.clone(),
                    readonly: false,
                });
                continue;
            }
        }
        let abs_host = if host_part.is_absolute() {
            host_part.clone()
        } else {
            let joined = base_dir.join(host_part);
            if joined.is_absolute() {
                joined
            } else {
                std::env::current_dir()
                    .map_err(|e| format!("Failed resolving current dir for bind mount: {e}"))?
                    .join(joined)
            }
        };
        let host_guest_path = windows_path_to_guest_bind(&abs_host)?;
        bind_mounts.push(BindMountSpec {
            host_guest_path,
            container_path: guest_dir.clone(),
            readonly: false,
        });
    }
    Ok((bind_mounts, volume_mounts))
}

/// Builds a [`ContainerSpec`] for a compose service targeting the shared OpenVMM VM.
#[allow(clippy::too_many_arguments)]
pub fn build_shared_container_spec(
    id: String,
    container_name: String,
    project: &str,
    svc: &ComposeService,
    rec: &LocalImageRecord,
    erofs_rel_path: String,
    bind_mounts: Vec<BindMountSpec>,
    volume_mounts: Vec<VolumeMountSpec>,
) -> Result<ContainerSpec, String> {
    let ports: Vec<PortSpec> = svc
        .ports
        .iter()
        .map(|p| PortSpec {
            host_port: p.host_port,
            container_port: p.guest_port,
            protocol: "tcp".to_owned(),
        })
        .collect();
    let mut env = rec.default_env.clone();
    env.extend(svc.environment.iter().cloned());
    let entrypoint = (!rec.default_entrypoint.is_empty()).then(|| rec.default_entrypoint.clone());
    let cmd = if !svc.command.is_empty() {
        Some(svc.command.clone())
    } else if !rec.default_cmd.is_empty() {
        Some(rec.default_cmd.clone())
    } else {
        None
    };
    let workdir = svc
        .working_dir
        .clone()
        .or_else(|| (!rec.working_dir.is_empty()).then(|| rec.working_dir.clone()));
    let dns_aliases = build_dns_aliases(project, &svc.name);

    // Build via serde_json so concurrent `image` field additions in tinbox-proto stay compatible.
    let spec_json = serde_json::json!({
        "id": id,
        "name": container_name,
        "image": svc.image,
        "erofs_rel_path": erofs_rel_path,
        "entrypoint": entrypoint,
        "cmd": cmd,
        "env": env,
        "workdir": workdir,
        "user": serde_json::Value::Null,
        "hostname": svc.name,
        "bind_mounts": bind_mounts,
        "volume_mounts": volume_mounts,
        "ports": ports,
        "cpus": svc.cpus.map(f64::from),
        "memory_mib": svc.memory_mib,
        "pids_limit": serde_json::Value::Null,
        "cap_add": Vec::<String>::new(),
        "cap_drop": Vec::<String>::new(),
        "rlimits": Vec::<serde_json::Value>::new(),
        "dns_aliases": dns_aliases,
        "tty": false,
        "cols": 80u16,
        "rows": 24u16,
        "detached": true,
    });
    serde_json::from_value(spec_json).map_err(|e| {
        format!(
            "Failed constructing shared ContainerSpec for '{}': {e}",
            svc.name
        )
    })
}

/// Launches a compose service inside the shared OpenVMM VM and returns its stack state + DNS rows.
pub fn launch_shared_service(
    engine_root: &Path,
    base_dir: &Path,
    vol_store: &VolumeStore,
    project: &str,
    svc: &ComposeService,
    rec: &LocalImageRecord,
) -> Result<(StackServiceState, Vec<(String, String)>), String> {
    let container_name = sanitize_project_name(&format!("{project}-{}", svc.name));
    let erofs_rel = rel_path_from_cache(engine_root, Path::new(&rec.erofs_path))?;
    let (bind_mounts, volume_mounts) =
        convert_shared_mounts(engine_root, base_dir, vol_store, &svc.volumes)?;
    let id = generate_shared_container_id();
    let spec = build_shared_container_spec(
        id,
        container_name,
        project,
        svc,
        rec,
        erofs_rel,
        bind_mounts,
        volume_mounts,
    )?;
    let dns_aliases = spec.dns_aliases.clone();
    let info = SharedVmClient::run_container(spec).map_err(|e| {
        format!(
            "Failed starting compose service '{}' in shared VM: {e}",
            svc.name
        )
    })?;

    let ports: Vec<StoredPortForward> = info
        .ports
        .iter()
        .map(|p| StoredPortForward {
            host_port: p.host_port,
            guest_port: p.container_port,
        })
        .collect();
    let dns_entries: Vec<(String, String)> = dns_aliases
        .into_iter()
        .map(|alias| (alias, info.ip.clone()))
        .collect();
    let state = StackServiceState {
        service: svc.name.clone(),
        container_id: info.id,
        container_name: info.name,
        image: svc.image.clone(),
        backend: SHARED_BACKEND_NAME.to_owned(),
        ports: ports.clone(),
        expose: svc.expose.clone(),
        depends_on: svc.depends_on.clone(),
        virtual_ip: Some(info.ip),
        mesh_ports: ports,
    };
    Ok((state, dns_entries))
}

/// Waits briefly for a depended-upon shared VM service to report running and accept published ports.
pub fn wait_for_shared_dep_ready(container_id: &str, published_ports: &[StoredPortForward]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match SharedVmClient::inspect_container(container_id) {
            Ok(info) if info.status == "running" => {
                if published_ports.is_empty() {
                    return;
                }
                let all_open = published_ports.iter().all(|p| {
                    let addr = SocketAddr::from(([127, 0, 0, 1], p.host_port));
                    TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
                });
                if all_open {
                    return;
                }
            }
            Ok(_) | Err(_) => return,
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Stops and removes a shared VM stack service without waking a stopped VM daemon.
pub fn stop_and_remove_shared_service(svc: &StackServiceState) {
    if !SharedVmClient::is_running() {
        return;
    }
    if SharedVmClient::inspect_container(&svc.container_id).is_err() {
        return;
    }
    if let Err(err) = SharedVmClient::stop_container(&svc.container_id, 5) {
        eprintln!(
            "Warning: compose down stop failed for shared service {}: {err}",
            svc.container_name
        );
    }
    if let Err(err) = SharedVmClient::remove_container(&svc.container_id, true) {
        eprintln!(
            "Warning: compose down rm failed for shared service {}: {err}",
            svc.container_name
        );
    }
}

/// Resolves `(status, pid)` for a shared VM stack service from an optional live container list.
#[must_use]
pub fn ps_shared_status(
    shared_list: Option<&[GuestContainerInfo]>,
    container_id: &str,
) -> (String, Option<u32>) {
    match shared_list {
        Some(list) => match list.iter().find(|c| c.id == container_id) {
            Some(info) => (info.status.clone(), info.pid),
            None => ("removed".to_owned(), None),
        },
        None => ("stopped".to_owned(), None),
    }
}

/// Writes logs for a shared VM stack service to `out`.
pub fn write_shared_service_logs<W: Write>(
    svc: &StackServiceState,
    tail: Option<usize>,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    if !SharedVmClient::is_running() {
        return write_stopped_vm_logs(svc, "shared", follow, out);
    }
    if follow {
        let mut printed_len = 0usize;
        loop {
            let (_, data) = SharedVmClient::get_logs(&svc.container_id, 0)?;
            if data.len() > printed_len {
                write!(out, "{}", &data[printed_len..])
                    .and_then(|()| out.flush())
                    .map_err(|e| format!("Compose log write error: {e}"))?;
                printed_len = data.len();
            }
            match SharedVmClient::inspect_container(&svc.container_id) {
                Ok(info) if info.status != "running" => return Ok(()),
                Ok(_) => thread::sleep(Duration::from_millis(120)),
                Err(_) => return Ok(()),
            }
        }
    }
    write_static_service_logs(
        svc,
        SharedVmClient::get_logs(&svc.container_id, tail.unwrap_or(0)).map(|(_, d)| d),
        out,
    )
}

pub(super) fn write_stopped_vm_logs<W: Write>(
    svc: &StackServiceState,
    label: &str,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    if follow {
        return Err(format!(
            "Cannot follow logs for '{}': {label} VM is not running",
            svc.service
        ));
    }
    writeln!(out, "{} | [{label} VM stopped]", svc.service)
        .map_err(|e| format!("Compose log write error: {e}"))
}

pub(super) fn write_static_service_logs<W: Write>(
    svc: &StackServiceState,
    res: Result<String, String>,
    out: &mut W,
) -> Result<(), String> {
    match res {
        Ok(data) => {
            for line in data.lines() {
                writeln!(out, "{} | {line}", svc.service)
                    .map_err(|e| format!("Compose log write error: {e}"))?;
            }
        }
        Err(err) => {
            writeln!(out, "{} | [log error: {err}]", svc.service)
                .map_err(|e| format!("Compose log write error: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::{parse_compose_yaml, StackState, StackStore};
    use std::fs;

    #[test]
    fn routes_services_between_shared_and_isolated_backends() {
        let enabled = SharedVmConfig {
            enabled: true,
            ..SharedVmConfig::default()
        };
        let disabled = SharedVmConfig {
            enabled: false,
            ..SharedVmConfig::default()
        };

        let default_svc = ComposeService {
            name: "api".to_owned(),
            image: "alpine:latest".to_owned(),
            ..ComposeService::default()
        };
        assert_eq!(
            resolve_service_backend(&enabled, &default_svc),
            ComposeBackend::Shared
        );
        assert_eq!(
            resolve_service_backend(&disabled, &default_svc),
            ComposeBackend::Isolated(VmmBackend::Whpx)
        );

        let big_svc = ComposeService {
            cpus: Some(2),
            ..default_svc.clone()
        };
        assert_eq!(
            resolve_service_backend(&enabled, &big_svc),
            ComposeBackend::Shared
        );
        assert_eq!(
            resolve_service_backend(&disabled, &big_svc),
            ComposeBackend::Isolated(VmmBackend::OpenVmm)
        );

        let explicit_whpx = ComposeService {
            backend: Some(VmmBackend::Whpx),
            ..default_svc.clone()
        };
        assert_eq!(
            resolve_service_backend(&enabled, &explicit_whpx),
            ComposeBackend::Isolated(VmmBackend::Whpx)
        );

        let explicit_ovmm = ComposeService {
            backend: Some(VmmBackend::OpenVmm),
            ..default_svc.clone()
        };
        assert_eq!(
            resolve_service_backend(&enabled, &explicit_ovmm),
            ComposeBackend::Isolated(VmmBackend::OpenVmm)
        );

        let explicit_shared = ComposeService {
            shared_explicit: true,
            ..default_svc.clone()
        };
        assert_eq!(
            resolve_service_backend(&disabled, &explicit_shared),
            ComposeBackend::Shared
        );

        let gpu_svc = ComposeService {
            gpu: true,
            ..default_svc
        };
        assert_eq!(
            resolve_service_backend(&enabled, &gpu_svc),
            ComposeBackend::Gpu
        );
        assert_eq!(
            resolve_service_backend(&disabled, &gpu_svc),
            ComposeBackend::Gpu
        );
    }

    #[test]
    fn generates_expected_dns_aliases() {
        let aliases = build_dns_aliases("demo", "api");
        assert_eq!(aliases, vec!["api", "api.demo.local", "demo-api"]);

        let upper = build_dns_aliases("MyApp", "Web");
        assert!(upper.contains(&"Web".to_owned()));
        assert!(upper.contains(&"Web.MyApp.local".to_owned()));
        assert!(upper.contains(&"MyApp-Web".to_owned()));
        assert!(upper.contains(&"myapp-web".to_owned()));
    }

    #[test]
    fn parses_x_backend_shared_in_compose_yaml() {
        let yaml = r#"
services:
  api:
    image: alpine:latest
    x-backend: shared
    ports:
      - "18230:8080"
  legacy:
    image: alpine:latest
    x-backend: whpx
  isolated:
    image: alpine:latest
    backend: openvmm
"#;
        let parsed = parse_compose_yaml(yaml, Path::new(r"D:\proj")).unwrap();
        assert!(parsed.services["api"].shared_explicit);
        assert_eq!(parsed.services["api"].backend, None);
        assert!(!parsed.services["legacy"].shared_explicit);
        assert_eq!(parsed.services["legacy"].backend, Some(VmmBackend::Whpx));
        assert_eq!(
            parsed.services["isolated"].backend,
            Some(VmmBackend::OpenVmm)
        );
    }

    #[test]
    fn converts_shared_bind_mounts_with_base_dir() {
        let root = std::env::temp_dir().join(format!("tinbox_cs_vol_{}", std::process::id()));
        let vol_store = VolumeStore::from_engine_root(&root);
        let volumes = vec![
            (PathBuf::from(r"D:\work\app"), "/app".to_owned()),
            (PathBuf::from("static"), "/srv/static".to_owned()),
        ];
        let (binds, named) =
            convert_shared_mounts(&root, Path::new(r"D:\proj"), &vol_store, &volumes).unwrap();
        assert!(named.is_empty());
        assert_eq!(binds.len(), 2);
        assert_eq!(binds[0].host_guest_path, "/mnt/host/d/work/app");
        assert_eq!(binds[0].container_path, "/app");
        assert_eq!(binds[1].host_guest_path, "/mnt/host/d/proj/static");
        assert_eq!(binds[1].container_path, "/srv/static");
    }

    #[test]
    fn roundtrips_shared_stack_state_json() {
        let dir = std::env::temp_dir().join(format!("tinbox_shared_stack_{}", std::process::id()));
        let store = StackStore::new(dir.clone());
        let st = StackState {
            project: "shared-demo".to_owned(),
            compose_file: "compose.yaml".to_owned(),
            created_at_unix_ms: 99999,
            services: vec![StackServiceState {
                service: "api".to_owned(),
                container_id: "deadbeef0001".to_owned(),
                container_name: "shared-demo-api".to_owned(),
                image: "alpine:latest".to_owned(),
                backend: SHARED_BACKEND_NAME.to_owned(),
                ports: vec![StoredPortForward {
                    host_port: 18230,
                    guest_port: 8080,
                }],
                expose: vec![8080],
                depends_on: Vec::new(),
                virtual_ip: Some("172.20.0.10".to_owned()),
                mesh_ports: vec![StoredPortForward {
                    host_port: 18230,
                    guest_port: 8080,
                }],
            }],
        };
        store.save(&st).unwrap();
        let loaded = store.load("shared-demo").unwrap();
        assert_eq!(loaded.services.len(), 1);
        assert_eq!(loaded.services[0].backend, "shared");
        assert_eq!(
            loaded.services[0].virtual_ip.as_deref(),
            Some("172.20.0.10")
        );
        store.delete("shared-demo").unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn maps_shared_ps_status_without_waking_vm() {
        assert_eq!(ps_shared_status(None, "abc"), ("stopped".to_owned(), None));
        let raw = serde_json::json!([{
            "id": "abc",
            "name": "demo-api",
            "ip": "172.20.0.10",
            "status": "running",
            "exit_code": null,
            "pid": 42,
            "ports": [],
            "dns_aliases": ["api"],
            "started_at_ms": 1,
            "finished_at_ms": null
        }]);
        let list: Vec<GuestContainerInfo> = serde_json::from_value(raw).unwrap();
        assert_eq!(
            ps_shared_status(Some(&list), "abc"),
            ("running".to_owned(), Some(42))
        );
        assert_eq!(
            ps_shared_status(Some(&list), "missing"),
            ("removed".to_owned(), None)
        );
    }
}
