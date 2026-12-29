//! OpenVMM process lifecycle execution, graceful teardown, and report assembly.

use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::command::{build_openvmm_args, build_openvmm_cmdline, validate_config};
use super::console_bridge::{
    remove_temp_file, reserve_ephemeral_loopback_port, setup_tcp_console_bridge, unique_temp_files,
};
use super::{OpenVmmConfig, OpenVmmRunReport, OpenVmmTimingsMs};
use crate::vmm::runner::parse_guest_exit_code;
use crate::vsock_fwd::OpenVmmVsockForwarder;

/// Runs a container using `openvmm.exe` on Windows WHP with bounded timeout (or unlimited when 0),
/// interactive TCP console bridging when `-i`/`-t` or live log streaming is enabled, and clean teardown.
pub fn run_openvmm(cfg: &OpenVmmConfig) -> Result<OpenVmmRunReport, String> {
    let t_wall = Instant::now();
    validate_config(cfg)?;

    let mut vsock_forwarder: Option<OpenVmmVsockForwarder> = None;
    if cfg.use_vsock_port_forwards && !cfg.port_forwards.is_empty() {
        if let Some(vsock_base) = &cfg.vsock_base_path {
            vsock_forwarder = Some(OpenVmmVsockForwarder::start(
                vsock_base,
                &cfg.port_forwards,
            )?);
        }
    }

    let (console_file, log_file) = unique_temp_files();
    let interactive_enabled = cfg.interactive || cfg.tty;
    let use_tcp_console = interactive_enabled || cfg.console_log_path.is_some();
    let tcp_port = if use_tcp_console {
        Some(reserve_ephemeral_loopback_port()?)
    } else {
        None
    };

    let console_spec = match tcp_port {
        Some(port) => format!("listen=tcp:127.0.0.1:{port}"),
        None => format!("file={}", console_file.to_string_lossy()),
    };

    let cmdline = build_openvmm_cmdline(cfg);
    let openvmm_args = build_openvmm_args(cfg, &cmdline, &console_spec, &log_file);

    let t_spawn = Instant::now();
    let mut cmd = Command::new(&cfg.openvmm_bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .args(&openvmm_args)
        .env("OPENVMM_LOG", "error")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            remove_temp_file(&console_file);
            remove_temp_file(&log_file);
            format!(
                "Failed to spawn OpenVMM '{}': {e}",
                cfg.openvmm_bin.display()
            )
        })?;
    if let Some(slot) = &cfg.child_pid_slot {
        slot.store(child.id(), Ordering::SeqCst);
    }
    // Keep OpenVMM's REPL stdin pipe open so it does not exit immediately on EOF;
    // dropping it later triggers clean vm_controller partition teardown (exit 0).
    let mut stdin_keepalive = child.stdin.take();
    let spawn_ms = t_spawn.elapsed().as_secs_f64() * 1000.0;

    let captured_tcp_output = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let mut tcp_bridge = match tcp_port {
        Some(port) => Some(setup_tcp_console_bridge(
            cfg,
            port,
            &mut child,
            &console_file,
            &log_file,
            interactive_enabled,
            &captured_tcp_output,
            &stdin_stop,
        )?),
        None => None,
    };

    let t_run = Instant::now();
    let timeout = (cfg.timeout_ms > 0).then(|| Duration::from_millis(cfg.timeout_ms));
    let mut timed_out = false;
    let mut stopped_by_host = false;
    let mut used_force_kill = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if cfg
                    .stop_flag
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::SeqCst))
                {
                    stopped_by_host = true;
                    // FIRST drop stdin keepalive to trigger OpenVMM's vm_controller clean teardown.
                    drop(stdin_keepalive.take());
                    let grace_deadline = Instant::now() + Duration::from_millis(3_000);
                    let graceful_status = loop {
                        match child.try_wait() {
                            Ok(Some(status)) => break Some(status),
                            Ok(None) if Instant::now() < grace_deadline => {
                                thread::sleep(Duration::from_millis(10));
                            }
                            _ => break None,
                        }
                    };
                    if let Some(status) = graceful_status {
                        break Some(status);
                    }
                    used_force_kill = true;
                    if let Err(err) = child.kill() {
                        eprintln!("Warning: failed to kill stopped openvmm.exe: {err}");
                    }
                    break child.wait().ok();
                }
                if timeout.is_some_and(|t| t_run.elapsed() >= t) {
                    timed_out = true;
                    drop(stdin_keepalive.take());
                    let grace_deadline = Instant::now() + Duration::from_millis(1_500);
                    let graceful_status = loop {
                        match child.try_wait() {
                            Ok(Some(status)) => break Some(status),
                            Ok(None) if Instant::now() < grace_deadline => {
                                thread::sleep(Duration::from_millis(10));
                            }
                            _ => break None,
                        }
                    };
                    if let Some(status) = graceful_status {
                        break Some(status);
                    }
                    used_force_kill = true;
                    if let Err(err) = child.kill() {
                        eprintln!("Warning: failed to kill timed-out openvmm.exe: {err}");
                    }
                    break child.wait().ok();
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                drop(stdin_keepalive.take());
                if let Err(kill_err) = child.kill() {
                    eprintln!("Warning: failed to kill openvmm.exe after wait error: {kill_err}");
                }
                stdin_stop.store(true, Ordering::SeqCst);
                remove_temp_file(&console_file);
                remove_temp_file(&log_file);
                return Err(format!("Failed waiting for openvmm.exe: {err}"));
            }
        }
    };
    drop(stdin_keepalive.take());
    let total_run_ms = t_run.elapsed().as_secs_f64() * 1000.0;
    stdin_stop.store(true, Ordering::SeqCst);
    if let Some(mut bridge) = tcp_bridge.take() {
        drop(bridge._resize_poller.take());
        drop(bridge._ctrl_c_guard.take());
        drop(bridge._raw_guard.take());
        if let Some(handle) = bridge.reader_handle.take() {
            if handle.join().is_err() {
                eprintln!("Warning: OpenVMM TCP console reader thread panicked");
            }
        }
    }
    if let Some(mut fwd) = vsock_forwarder.take() {
        fwd.stop();
    }

    let console_output = if use_tcp_console {
        captured_tcp_output
            .lock()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    } else {
        fs::read(&console_file)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let vmm_log_tail = fs::read_to_string(&log_file).unwrap_or_default();

    remove_temp_file(&console_file);
    remove_temp_file(&log_file);
    if let Some(vsock_path) = &cfg.vsock_base_path {
        remove_temp_file(vsock_path);
    }

    if !use_tcp_console && cfg.stream_console && !console_output.is_empty() {
        print!("{console_output}");
    }

    let guest_exit_code = parse_guest_exit_code(&console_output);
    let openvmm_exit_code = exit_status.and_then(|s| s.code());

    let (stop_reason, error) = if stopped_by_host {
        if used_force_kill {
            ("StoppedByForceKill".to_owned(), None)
        } else {
            ("StoppedGracefully(stdin-eof)".to_owned(), None)
        }
    } else if timed_out {
        (
            format!("Timeout({}ms)", cfg.timeout_ms),
            Some(format!(
                "OpenVMM container exceeded timeout of {} ms",
                cfg.timeout_ms
            )),
        )
    } else if openvmm_exit_code == Some(0) {
        ("OpenVmmGuestReset(exit:0)".to_owned(), None)
    } else {
        let tail = vmm_log_tail
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        (
            format!("OpenVmmExit({openvmm_exit_code:?})"),
            Some(if tail.is_empty() {
                format!("openvmm.exe exited with {openvmm_exit_code:?}")
            } else {
                format!("openvmm.exe exited with {openvmm_exit_code:?}: {tail}")
            }),
        )
    };

    let succeeded = error.is_none() && (stopped_by_host || guest_exit_code == Some(0));

    Ok(OpenVmmRunReport {
        backend: "openvmm".to_owned(),
        succeeded,
        guest_exit_code,
        openvmm_exit_code,
        used_force_kill,
        stop_reason,
        error,
        openvmm_bin: cfg.openvmm_bin.to_string_lossy().into_owned(),
        kernel_path: cfg.kernel_path.to_string_lossy().into_owned(),
        rootfs_path: cfg.rootfs_erofs_path.to_string_lossy().into_owned(),
        cpus: cfg.cpus,
        memory_mib: cfg.memory_mib,
        cmdline,
        openvmm_args,
        timings_ms: OpenVmmTimingsMs {
            spawn_ms,
            total_run_ms,
            total_wall_ms: t_wall.elapsed().as_secs_f64() * 1000.0,
        },
        console_output,
    })
}
