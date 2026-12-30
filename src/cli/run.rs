use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tinbox::container::{start_detached_container, ContainerStore, DetachedLaunchSpec};
use tinbox::kernel::resolve_kernel_path;
use tinbox::oci::ensure::ensure_image_erofs;
use tinbox::oci::store::ImageStore;
use tinbox::tty::query_console_size;
use tinbox::vmm::openvmm_backend::{resolve_openvmm_bin, run_openvmm, OpenVmmConfig};
use tinbox::vmm::runner::{run_microvm, VmConfig};
use tinbox::vmm::VmmBackend;
use tinbox::volume::VolumeStore;

use super::run_args::{parse_run_args, ParsedRunArgs};
use super::spec_parse::{
    build_extra_cmdline_tokens, print_json, resolve_volume_mounts, PullPolicy, DEFAULT_MEMORY_MIB,
};

fn run_with_whpx_backend(
    parsed: ParsedRunArgs,
    engine_root: &Path,
    kernel_path: PathBuf,
    erofs_path: PathBuf,
) -> ExitCode {
    if parsed.cpus != 1 {
        eprintln!(
            "Error: --backend whpx supports 1 vCPU only (got --cpus {}). Use --backend openvmm for SMP.",
            parsed.cpus
        );
        return ExitCode::FAILURE;
    }
    if parsed.memory_mib != DEFAULT_MEMORY_MIB {
        eprintln!(
            "Error: --backend whpx uses fixed {DEFAULT_MEMORY_MIB} MiB RAM (got --memory {}). Use --backend openvmm for custom memory.",
            parsed.memory_mib
        );
        return ExitCode::FAILURE;
    }
    if parsed.restore_snapshot.is_some() {
        eprintln!("Error: --restore-snapshot requires --backend openvmm.");
        return ExitCode::FAILURE;
    }

    let vol_store = VolumeStore::from_engine_root(engine_root);
    let (fs_mounts, block_volumes) =
        match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("tinbox run failed: {err}");
                return ExitCode::FAILURE;
            }
        };

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let mut cfg = VmConfig::new(kernel_path, erofs_path);
    cfg.net_tuning = tinbox::settings::load_settings(&ImageStore::default_engine_root())
        .net_tuning
        .with_env_overrides();
    cfg.timeout_ms = parsed.timeout_ms;
    cfg.stream_console = !parsed.json_mode;
    cfg.interactive = parsed.interactive;
    cfg.tty = parsed.tty;
    cfg.cols = parsed.cols.unwrap_or(auto_cols);
    cfg.rows = parsed.rows.unwrap_or(auto_rows);
    cfg.extra_cmdline_tokens = build_extra_cmdline_tokens(
        &parsed.env,
        parsed.workdir.as_deref(),
        parsed.user.as_deref(),
        &parsed.guest_cmd,
    );
    cfg.port_forwards = parsed.port_forwards;
    cfg.enable_net = parsed.enable_net;
    cfg.fs_mounts = fs_mounts;
    cfg.block_volumes = block_volumes;

    let report = match run_microvm(&cfg, Vec::new()) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox run failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        if print_json(&report) == ExitCode::FAILURE {
            return ExitCode::FAILURE;
        }
    } else if !report.succeeded {
        eprintln!(
            "Container exited abnormally (stop_reason={}, guest_exit_code={:?}, error={:?})",
            report.stop_reason, report.guest_exit_code, report.error
        );
    }

    match report.guest_exit_code {
        Some(0) if report.succeeded => ExitCode::SUCCESS,
        Some(code) => ExitCode::from((code.clamp(1, 255)) as u8),
        None => ExitCode::FAILURE,
    }
}

fn run_with_openvmm_backend(
    parsed: ParsedRunArgs,
    engine_root: &Path,
    kernel_path: PathBuf,
    erofs_path: PathBuf,
) -> ExitCode {
    let openvmm_bin = match resolve_openvmm_bin(engine_root, parsed.openvmm_bin.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("tinbox run (--backend openvmm) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let vol_store = VolumeStore::from_engine_root(engine_root);
    let (fs_mounts, block_volumes) =
        match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("tinbox run (--backend openvmm) failed: {err}");
                return ExitCode::FAILURE;
            }
        };
    let extra_cmdline_tokens = build_extra_cmdline_tokens(
        &parsed.env,
        parsed.workdir.as_deref(),
        parsed.user.as_deref(),
        &parsed.guest_cmd,
    );

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let engine_root = ImageStore::default_engine_root();
    let net_tuning = tinbox::settings::load_settings(&engine_root)
        .net_tuning
        .with_env_overrides();
    let vsock_base_path = (net_tuning.openvmm_vsock_fwd && !parsed.port_forwards.is_empty())
        .then(|| std::env::temp_dir().join(format!("whpx_fg_{}", std::process::id())));
    let cfg = OpenVmmConfig {
        openvmm_bin,
        kernel_path,
        rootfs_erofs_path: erofs_path,
        cpus: parsed.cpus,
        memory_mib: parsed.memory_mib,
        init_path: "/sbin/whpx-ctr-init".to_owned(),
        extra_cmdline_tokens,
        fs_mounts,
        block_volumes,
        export_tar_mount: None,
        port_forwards: parsed.port_forwards,
        enable_net: parsed.enable_net,
        net_mode: net_tuning.openvmm_net_mode,
        use_vsock_port_forwards: net_tuning.openvmm_vsock_fwd,
        vsock_base_path,
        stream_console: !parsed.json_mode,
        interactive: parsed.interactive,
        tty: parsed.tty,
        cols: parsed.cols.unwrap_or(auto_cols),
        rows: parsed.rows.unwrap_or(auto_rows),
        console_log_path: None,
        stop_flag: None,
        child_pid_slot: None,
        timeout_ms: parsed.timeout_ms,
        restore_snapshot: parsed.restore_snapshot,
    };

    let report = match run_openvmm(&cfg) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox run (--backend openvmm) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        if print_json(&report) == ExitCode::FAILURE {
            return ExitCode::FAILURE;
        }
    } else if !report.succeeded {
        eprintln!(
            "OpenVMM container exited abnormally (stop_reason={}, guest_exit_code={:?}, error={:?})",
            report.stop_reason, report.guest_exit_code, report.error
        );
    }

    match report.guest_exit_code {
        Some(0) if report.succeeded => ExitCode::SUCCESS,
        Some(code) => ExitCode::from((code.clamp(1, 255)) as u8),
        None => ExitCode::FAILURE,
    }
}

fn should_use_arm64_hcs_fallback(
    is_aarch64: bool,
    isolate: bool,
    backend_override: Option<VmmBackend>,
    kernel_override: bool,
    restore_snapshot: bool,
    openvmm_available: bool,
) -> bool {
    is_aarch64
        && !isolate
        && backend_override != Some(VmmBackend::Whpx)
        && !kernel_override
        && !restore_snapshot
        && !openvmm_available
}

pub(crate) fn cmd_run(args: &[String]) -> ExitCode {
    let parsed = match parse_run_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let engine_root = ImageStore::default_engine_root();
    let store = ImageStore::new(engine_root.join(".cache"));
    let rec = match parsed.pull_policy {
        PullPolicy::Never => match store.find_image(&parsed.image_ref) {
            Ok(Some(r)) => r,
            Ok(None) => {
                eprintln!(
                    "Image '{}' not found locally. Run `tinbox pull {}` first.",
                    parsed.image_ref, parsed.image_ref
                );
                return ExitCode::FAILURE;
            }
            Err(err) => {
                eprintln!("Error querying image store: {err}");
                return ExitCode::FAILURE;
            }
        },
        PullPolicy::Missing => {
            let cached = match store.find_image(&parsed.image_ref) {
                Ok(opt) => opt,
                Err(err) => {
                    eprintln!("Error querying image store: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match cached {
                Some(r) if Path::new(&r.erofs_path).is_file() => r,
                _ => {
                    eprintln!(
                        "Unable to find image '{}' locally; pulling from OCI registry...",
                        parsed.image_ref
                    );
                    match ensure_image_erofs(&engine_root, &parsed.image_ref, false) {
                        Ok(outcome) => outcome.record,
                        Err(err) => {
                            eprintln!("Error pulling '{}': {err}", parsed.image_ref);
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
        }
        PullPolicy::Always => {
            eprintln!(
                "Pulling image '{}' from OCI registry (--pull always)...",
                parsed.image_ref
            );
            match ensure_image_erofs(&engine_root, &parsed.image_ref, true) {
                Ok(outcome) => outcome.record,
                Err(err) => {
                    eprintln!("Error pulling '{}': {err}", parsed.image_ref);
                    return ExitCode::FAILURE;
                }
            }
        }
    };

    let settings = tinbox::settings::load_settings(&engine_root);
    let arm64_hcs_fallback = cfg!(target_arch = "aarch64")
        && should_use_arm64_hcs_fallback(
            true,
            parsed.isolate,
            parsed.backend_override,
            parsed.kernel_override.is_some(),
            parsed.restore_snapshot.is_some(),
            resolve_openvmm_bin(&engine_root, parsed.openvmm_bin.as_deref()).is_ok(),
        );
    if parsed.gpu || arm64_hcs_fallback {
        if arm64_hcs_fallback && !parsed.gpu && !parsed.json_mode {
            eprintln!("[arm64] openvmm.exe not found; routing container to HCS UtilityVM backend");
        }
        return tinbox::gpu::run::run_gpu_container(
            &engine_root,
            &rec,
            tinbox::gpu::run::GpuRunOptions {
                image_ref: parsed.image_ref,
                name: parsed.name,
                hostname: parsed.hostname,
                entrypoint: parsed.entrypoint,
                guest_cmd: parsed.guest_cmd,
                env: parsed.env,
                workdir: parsed.workdir,
                user: parsed.user,
                volumes: parsed.volumes,
                port_forwards: parsed.port_forwards,
                cap_add: parsed.cap_add,
                cap_drop: parsed.cap_drop,
                cpus_vm: parsed.cpus,
                memory_vm_mib: parsed.memory_mib,
                detach: parsed.detach,
                auto_remove: parsed.auto_remove,
                tty: parsed.tty,
                cols: parsed.cols,
                rows: parsed.rows,
                json_mode: parsed.json_mode,
                enable_gpu: parsed.gpu,
            },
        );
    }
    if !parsed.isolate
        && parsed.backend_override != Some(VmmBackend::Whpx)
        && parsed.kernel_override.is_none()
        && parsed.restore_snapshot.is_none()
        && settings.shared_vm.enabled
    {
        return tinbox::shared_vm::cli::run_via_shared_vm(
            &engine_root,
            &rec,
            tinbox::shared_vm::cli::SharedRunOptions {
                image_ref: parsed.image_ref,
                name: parsed.name,
                hostname: parsed.hostname,
                entrypoint: parsed.entrypoint,
                guest_cmd: parsed.guest_cmd,
                env: parsed.env,
                workdir: parsed.workdir,
                user: parsed.user,
                volumes: parsed.volumes,
                port_forwards: parsed.port_forwards,
                cpus: parsed.cpus_explicit.then_some(f64::from(parsed.cpus)),
                memory_mib: parsed.memory_explicit.then_some(parsed.memory_mib),
                cap_add: parsed.cap_add,
                cap_drop: parsed.cap_drop,
                detach: parsed.detach,
                auto_remove: parsed.auto_remove,
                interactive: parsed.interactive,
                tty: parsed.tty,
                cols: parsed.cols,
                rows: parsed.rows,
                json_mode: parsed.json_mode,
            },
        );
    }

    let resolved_kernel = match resolve_kernel_path(
        &engine_root,
        parsed.backend,
        parsed.kernel_override.as_deref(),
    ) {
        Ok(k) => k,
        Err(err) => {
            eprintln!("Error resolving external kernel: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.detach {
        if parsed.backend == VmmBackend::Whpx && parsed.cpus != 1 {
            eprintln!(
                "Error: --backend whpx supports 1 vCPU only (got --cpus {}). Use --backend openvmm for SMP.",
                parsed.cpus
            );
            return ExitCode::FAILURE;
        }
        if parsed.backend == VmmBackend::Whpx && parsed.memory_mib != DEFAULT_MEMORY_MIB {
            eprintln!(
                "Error: --backend whpx uses fixed {DEFAULT_MEMORY_MIB} MiB RAM (got --memory {}). Use --backend openvmm for custom memory.",
                parsed.memory_mib
            );
            return ExitCode::FAILURE;
        }
        let openvmm_bin = if parsed.backend == VmmBackend::OpenVmm {
            match resolve_openvmm_bin(&engine_root, parsed.openvmm_bin.as_deref()) {
                Ok(p) => Some(p),
                Err(err) => {
                    eprintln!("tinbox run -d (--backend openvmm) failed: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };
        let vol_store = VolumeStore::from_engine_root(&engine_root);
        let (fs_mounts, block_volumes) =
            match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("tinbox run -d failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
        let cstore = ContainerStore::from_engine_root(&engine_root);
        let spec = DetachedLaunchSpec {
            name: parsed.name,
            image: parsed.image_ref,
            backend: parsed.backend,
            cpus: parsed.cpus,
            memory_mib: parsed.memory_mib,
            port_forwards: parsed.port_forwards,
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            fs_mounts,
            block_volumes,
            env: parsed.env,
            workdir: parsed.workdir,
            user: parsed.user,
            auto_remove: parsed.auto_remove,
            restart_policy: parsed.restart_policy,
            enable_net: parsed.enable_net,
            cmd: parsed.guest_cmd,
            kernel_path: resolved_kernel.path,
            erofs_path: PathBuf::from(&rec.erofs_path),
            openvmm_bin,
            timeout_ms: parsed.timeout_ms,
        };
        let meta = match start_detached_container(&cstore, spec) {
            Ok(m) => m,
            Err(err) => {
                eprintln!("tinbox run -d failed: {err}");
                return ExitCode::FAILURE;
            }
        };
        if parsed.json_mode {
            return print_json(&meta);
        }
        println!("{}", meta.id);
        return ExitCode::SUCCESS;
    }

    match parsed.backend {
        VmmBackend::Whpx => run_with_whpx_backend(
            parsed,
            &engine_root,
            resolved_kernel.path,
            PathBuf::from(&rec.erofs_path),
        ),
        VmmBackend::OpenVmm => run_with_openvmm_backend(
            parsed,
            &engine_root,
            resolved_kernel.path,
            PathBuf::from(&rec.erofs_path),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arm64_hcs_fallback_triggers_only_when_no_openvmm_or_override() {
        assert!(should_use_arm64_hcs_fallback(
            true, false, None, false, false, false
        ));
        assert!(should_use_arm64_hcs_fallback(
            true,
            false,
            Some(VmmBackend::OpenVmm),
            false,
            false,
            false
        ));
        assert!(!should_use_arm64_hcs_fallback(
            false, false, None, false, false, false
        ));
        assert!(!should_use_arm64_hcs_fallback(
            true, false, None, false, false, true
        ));
        assert!(!should_use_arm64_hcs_fallback(
            true, true, None, false, false, false
        ));
        assert!(!should_use_arm64_hcs_fallback(
            true,
            false,
            Some(VmmBackend::Whpx),
            false,
            false,
            false
        ));
        assert!(!should_use_arm64_hcs_fallback(
            true, false, None, true, false, false
        ));
        assert!(!should_use_arm64_hcs_fallback(
            true, false, None, false, true, false
        ));
    }
}
