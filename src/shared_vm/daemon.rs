//! Persistent host daemon lifecycle managing the single shared OpenVMM VM process.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::{GuestRequest, GuestResponse};

use crate::settings::load_settings;
use crate::shared_vm::client::SharedVmClient;
use crate::shared_vm::daemon_rpc::{
    build_shared_vm_args, handle_pipe_client, poke_pipe_to_unblock, rpc_guest_call,
    wait_for_guest_ready, OpenVmmLaunchPaths, SharedState,
};
use crate::shared_vm::port_mgr::DynamicPortManager;
use crate::shared_vm::rootfs::ensure_shared_vm_rootfs_with_drives;
use crate::shared_vm::{
    cleanup_vsock_files, fixed_host_drives, resolve_shared_vm_kernel, shared_vm_console_log_path,
    shared_vm_vmm_log_path, shared_vm_vsock_path, SHARED_VM_PIPE,
};
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::win_pipe::{current_user_sddl, NamedPipeServer, SingleInstanceGuard};

const SHARED_VM_MUTEX_NAME: &str = "Local\\TinboxSharedVmDaemonSingleInstance";

/// Runs the persistent host shared VM daemon until stopped or idle timeout expires.
pub fn run_vm_daemon(engine_root: &Path) -> Result<(), String> {
    let Some(_singleton) = SingleInstanceGuard::try_acquire(SHARED_VM_MUTEX_NAME) else {
        return Ok(());
    };
    if SharedVmClient::is_running() {
        return Ok(());
    }
    let settings = load_settings(engine_root);
    let vm_cfg = settings.shared_vm;
    let cpus = vm_cfg.resolved_cpus();
    let memory_mib = vm_cfg.memory_mib.clamp(256, 65_536);

    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let kernel_path = resolve_shared_vm_kernel(engine_root)?;
    let drives = fixed_host_drives();
    let rootfs_path = ensure_shared_vm_rootfs_with_drives(engine_root, &drives)?;
    let cache_dir = engine_root.join(".cache");
    fs::create_dir_all(&cache_dir).map_err(|e| format!("Failed creating cache dir: {e}"))?;

    let vsock_path = shared_vm_vsock_path();
    cleanup_vsock_files(&vsock_path);
    let console_log = shared_vm_console_log_path(engine_root);
    let vmm_log = shared_vm_vmm_log_path(engine_root);
    if let Err(err) = File::create(&console_log) {
        eprintln!(
            "Warning: could not truncate console log '{}': {err}",
            console_log.display()
        );
    }

    let paths = OpenVmmLaunchPaths {
        kernel_path: &kernel_path,
        rootfs_path: &rootfs_path,
        cache_dir: &cache_dir,
        vsock_path: &vsock_path,
        console_log: &console_log,
        vmm_log: &vmm_log,
    };
    let args = build_shared_vm_args(&vm_cfg, &paths, &drives);

    let mut cmd = Command::new(&openvmm_bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .args(&args)
        .env("OPENVMM_LOG", "error")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed spawning OpenVMM '{}': {e}", openvmm_bin.display()))?;
    let stdin_keepalive = Arc::new(Mutex::new(child.stdin.take()));
    let openvmm_pid = child.id();

    if let Err(err) = wait_for_guest_ready(
        &vsock_path,
        &mut child,
        &console_log,
        Duration::from_secs(15),
    ) {
        if let Ok(mut k) = stdin_keepalive.lock() {
            drop(k.take());
        }
        if let Err(kerr) = child.kill() {
            eprintln!("Warning: failed killing openvmm after boot failure: {kerr}");
        }
        if let Err(werr) = child.wait() {
            eprintln!("Warning: failed waiting on openvmm after boot failure: {werr}");
        }
        cleanup_vsock_files(&vsock_path);
        return Err(err);
    }

    let state = Arc::new(Mutex::new(SharedState {
        cpus,
        memory_mib,
        idle_shutdown_secs: vm_cfg.idle_shutdown_secs,
        openvmm_pid,
        vsock_path: vsock_path.clone(),
        started_at: Instant::now(),
        idle_since: Some(Instant::now()),
        last_info: None,
        stdin_keepalive: Arc::clone(&stdin_keepalive),
    }));
    if let Ok(GuestResponse::Info(info)) =
        rpc_guest_call(&vsock_path, &GuestRequest::Info, Duration::from_secs(3))
    {
        if let Ok(mut g) = state.lock() {
            g.update_info(info);
        }
    }

    let port_mgr = Arc::new(DynamicPortManager::new(vsock_path.clone()));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let child_arc = Arc::new(Mutex::new(child));
    let sddl = current_user_sddl()?;

    let watchdog = spawn_watchdog(
        Arc::clone(&child_arc),
        Arc::clone(&state),
        Arc::clone(&shutting_down),
        vsock_path.clone(),
        vm_cfg.idle_shutdown_secs,
    );

    serve_pipe_loop(&sddl, &state, &port_mgr, &shutting_down);

    port_mgr.stop_all();
    if let Ok(mut k) = stdin_keepalive.lock() {
        drop(k.take());
    }
    reap_openvmm(&child_arc);
    shutting_down.store(true, Ordering::SeqCst);
    if watchdog.join().is_err() {
        eprintln!("Warning: shared_vm watchdog thread panicked");
    }
    cleanup_vsock_files(&vsock_path);
    Ok(())
}

fn serve_pipe_loop(
    sddl: &str,
    state: &Arc<Mutex<SharedState>>,
    port_mgr: &Arc<DynamicPortManager>,
    shutting_down: &Arc<AtomicBool>,
) {
    while !shutting_down.load(Ordering::Relaxed) {
        let mut server = match NamedPipeServer::create_instance(SHARED_VM_PIPE, sddl) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("shared_vm NamedPipeServer error: {err}");
                break;
            }
        };
        let stream = match server.accept_one() {
            Ok(s) => s,
            Err(err) => {
                eprintln!("shared_vm accept_one error: {err}");
                if shutting_down.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        if shutting_down.load(Ordering::Relaxed) {
            break;
        }
        let st_c = Arc::clone(state);
        let pm_c = Arc::clone(port_mgr);
        let sd_c = Arc::clone(shutting_down);
        thread::spawn(move || handle_pipe_client(stream, &st_c, &pm_c, &sd_c));
    }
}

fn reap_openvmm(child_arc: &Arc<Mutex<Child>>) {
    if let Ok(mut c) = child_arc.lock() {
        let wait_deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < wait_deadline {
            if matches!(c.try_wait(), Ok(Some(_))) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if matches!(c.try_wait(), Ok(None)) {
            if let Err(err) = c.kill() {
                eprintln!("Warning: failed force-killing openvmm.exe: {err}");
            }
            if let Err(err) = c.wait() {
                eprintln!("Warning: failed reaping openvmm.exe: {err}");
            }
        }
    }
}

fn spawn_watchdog(
    child_arc: Arc<Mutex<Child>>,
    state: Arc<Mutex<SharedState>>,
    shutting_down: Arc<AtomicBool>,
    vsock_path: PathBuf,
    idle_shutdown_secs: u64,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut last_poll = Instant::now();
        while !shutting_down.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
            if shutting_down.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(mut c) = child_arc.lock() {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    shutting_down.store(true, Ordering::SeqCst);
                    poke_pipe_to_unblock();
                    break;
                }
            }
            if last_poll.elapsed() >= Duration::from_secs(2) {
                last_poll = Instant::now();
                if let Ok(GuestResponse::Info(info)) =
                    rpc_guest_call(&vsock_path, &GuestRequest::Info, Duration::from_secs(2))
                {
                    let should_idle_exit = if let Ok(mut g) = state.lock() {
                        g.update_info(info);
                        idle_shutdown_secs > 0
                            && g.idle_since
                                .is_some_and(|t| t.elapsed().as_secs() >= idle_shutdown_secs)
                    } else {
                        false
                    };
                    if should_idle_exit {
                        if let Err(err) = rpc_guest_call(
                            &vsock_path,
                            &GuestRequest::Shutdown,
                            Duration::from_secs(2),
                        ) {
                            eprintln!("Warning: idle guest shutdown RPC failed: {err}");
                        }
                        if let Ok(g) = state.lock() {
                            g.drop_stdin_keepalive();
                        }
                        shutting_down.store(true, Ordering::SeqCst);
                        poke_pipe_to_unblock();
                        break;
                    }
                }
            }
        }
    })
}
