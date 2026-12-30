//! `tinbox gpu` CLI and hidden `TinboxGpuBroker` service entrypoints.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use tinbox::gpu::broker::{
    call_default_broker, execute_gpu_probe, GpuBrokerRequest, GpuBrokerResponse,
};
use tinbox::gpu::hcs_schema::GpuVmSpec;
use tinbox::gpu::service::{
    install_service, launch_elevated_install, launch_elevated_uninstall, run_as_windows_service,
    uninstall_service,
};
use tinbox::gpu::{detect_gpu_env, DEFAULT_GPU_BROKER_PIPE, GPU_SERVICE_NAME};
use tinbox::oci::store::ImageStore;
use tinbox::win_pipe::current_user_sid;

use super::spec_parse::print_json;

pub(crate) fn cmd_gpu(args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let sub = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("status");
    let engine_root = ImageStore::default_engine_root();

    match sub {
        "status" => cmd_gpu_status(&engine_root, json_mode),
        "probe" => cmd_gpu_probe(&engine_root, json_mode),
        "stop-vm" => cmd_gpu_stop_vm(json_mode),
        "install-service" => cmd_gpu_install_service(&engine_root),
        "uninstall-service" => cmd_gpu_uninstall_service(),
        other => {
            eprintln!("Unknown gpu subcommand: {other}");
            eprintln!(
                "Usage: tinbox gpu <status|probe|stop-vm|install-service|uninstall-service> [--json]"
            );
            ExitCode::FAILURE
        }
    }
}

fn cmd_gpu_status(engine_root: &std::path::Path, json_mode: bool) -> ExitCode {
    let st = detect_gpu_env(engine_root);
    if json_mode {
        return print_json(&st);
    }
    println!("Tinbox GPU-PV (CUDA / HCS) Status");
    println!(
        "  computecore.dll : {}",
        if st.computecore_available {
            "available"
        } else {
            "missing"
        }
    );
    if let Some(err) = &st.computecore_error {
        println!("    error         : {err}");
    }
    println!(
        "  lxss\\lib        : {} (exists={}, files={})",
        st.lxss_lib_dir, st.lxss_lib_exists, st.nvidia_lib_count
    );
    if !st.missing_nvidia_libs.is_empty() {
        println!("    missing libs  : {}", st.missing_nvidia_libs.join(", "));
    }
    println!(
        "  dxgkrnl kernel  : {:?} ({})",
        st.kernel_source,
        st.kernel_path.as_deref().unwrap_or("none")
    );
    println!(
        "  broker service  : {GPU_SERVICE_NAME} pipe={} ({DEFAULT_GPU_BROKER_PIPE})",
        if st.broker_pipe_live {
            "live"
        } else {
            "stopped"
        }
    );
    println!("  process elevated: {}", st.process_elevated);
    println!("  ready for probe : {}", st.ready_for_probe);
    if !st.broker_pipe_live && !st.process_elevated {
        println!();
        println!("Next step (1 UAC prompt, optional for --gpu only):");
        println!("  tinbox gpu install-service");
    }
    ExitCode::SUCCESS
}

fn cmd_gpu_probe(engine_root: &std::path::Path, json_mode: bool) -> ExitCode {
    let st = detect_gpu_env(engine_root);
    if !st.computecore_available || !st.lxss_lib_exists || !st.missing_nvidia_libs.is_empty() {
        eprintln!("Host is missing HCS GPU-PV prerequisites. Run `tinbox gpu status` for details.");
        return ExitCode::FAILURE;
    }
    let Some(kernel_path) = st.kernel_path.clone() else {
        eprintln!(
            "No dxgkrnl-capable Linux kernel found (artifacts\\vmlinux-gpu.elf or WSL system kernel)."
        );
        return ExitCode::FAILURE;
    };

    if st.broker_pipe_live {
        let req = GpuBrokerRequest::ProbeGpu {
            kernel_path,
            lxss_lib_dir: st.lxss_lib_dir,
            cpus: 2,
            memory_mib: 1024,
        };
        return match call_default_broker(&req) {
            Ok(GpuBrokerResponse::Probe(report)) => {
                if json_mode {
                    return print_json(&report);
                }
                println!("GPU-PV Probe (via {GPU_SERVICE_NAME}): {}", report.detail);
                println!(
                    "  vm_id={} created={} started={} gpu_attached={} plan9_attached={}",
                    report.vm_id,
                    report.created,
                    report.started,
                    report.gpu_attached,
                    report.plan9_attached
                );
                if let Some(p) = report.properties_json {
                    println!("  properties={p}");
                }
                if report.started && report.gpu_attached {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Ok(GpuBrokerResponse::Error { message }) => {
                eprintln!("GPU-PV probe failed via broker: {message}");
                ExitCode::FAILURE
            }
            Ok(other) => {
                eprintln!("Unexpected broker response: {other:?}");
                ExitCode::FAILURE
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }

    if !st.process_elevated {
        eprintln!(
            "GPU-PV probe requires privilege: run `tinbox gpu install-service` once (1 UAC prompt) or re-run elevated."
        );
        return ExitCode::FAILURE;
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let spec = GpuVmSpec::for_probe(
        format!("tinbox-gpu-probe-{ts}"),
        PathBuf::from(kernel_path),
        PathBuf::from(st.lxss_lib_dir),
        Some(engine_root.join(".cache")),
        2,
        1024,
    );
    match execute_gpu_probe(&spec) {
        Ok(report) => {
            if json_mode {
                return print_json(&report);
            }
            println!("GPU-PV Probe (direct elevated HCS): {}", report.detail);
            println!(
                "  vm_id={} created={} started={} gpu_attached={} plan9_attached={}",
                report.vm_id,
                report.created,
                report.started,
                report.gpu_attached,
                report.plan9_attached
            );
            if let Some(p) = report.properties_json {
                println!("  properties={p}");
            }
            if report.started && report.gpu_attached {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("GPU-PV probe failed: {e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_gpu_stop_vm(json_mode: bool) -> ExitCode {
    match call_default_broker(&GpuBrokerRequest::StopVm) {
        Ok(GpuBrokerResponse::Ack) => {
            if json_mode {
                println!(r#"{{"stopped":true}}"#);
            } else {
                println!("GPU-PV UtilityVM stopped");
            }
            ExitCode::SUCCESS
        }
        Ok(GpuBrokerResponse::Error { message }) => {
            eprintln!("Failed stopping GPU-PV UtilityVM: {message}");
            ExitCode::FAILURE
        }
        Ok(other) => {
            eprintln!("Unexpected broker response: {other:?}");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_gpu_install_service(engine_root: &std::path::Path) -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed locating current executable: {e}");
            return ExitCode::FAILURE;
        }
    };
    let sid = match current_user_sid() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Failed reading current user SID: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = launch_elevated_install(&exe, &sid, engine_root) {
        eprintln!("Failed installing {GPU_SERVICE_NAME}: {e}");
        return ExitCode::FAILURE;
    }
    println!("Requested installation of optional {GPU_SERVICE_NAME}. Check `tinbox gpu status`.");
    ExitCode::SUCCESS
}

fn cmd_gpu_uninstall_service() -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed locating current executable: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = launch_elevated_uninstall(&exe) {
        eprintln!("Failed uninstalling {GPU_SERVICE_NAME}: {e}");
        return ExitCode::FAILURE;
    }
    println!("Requested removal of {GPU_SERVICE_NAME}.");
    ExitCode::SUCCESS
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].clone());
        }
        i += 1;
    }
    None
}

pub(crate) fn cmd_gpu_service(args: &[String]) -> ExitCode {
    let Some(sid) = parse_flag_value(args, "--user-sid") else {
        eprintln!("Missing --user-sid <SID>");
        return ExitCode::FAILURE;
    };
    let root = parse_flag_value(args, "--engine-root")
        .map(PathBuf::from)
        .unwrap_or_else(ImageStore::default_engine_root);
    match run_as_windows_service(&root, &sid) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{GPU_SERVICE_NAME} error: {e}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn cmd_gpu_service_install(args: &[String]) -> ExitCode {
    let Some(sid) = parse_flag_value(args, "--user-sid") else {
        eprintln!("Missing --user-sid <SID>");
        return ExitCode::FAILURE;
    };
    let root = parse_flag_value(args, "--engine-root")
        .map(PathBuf::from)
        .unwrap_or_else(ImageStore::default_engine_root);
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed locating current executable: {e}");
            return ExitCode::FAILURE;
        }
    };
    match install_service(&exe, &sid, &root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("install_service failed: {e}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn cmd_gpu_service_uninstall() -> ExitCode {
    match uninstall_service() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("uninstall_service failed: {e}");
            ExitCode::FAILURE
        }
    }
}
