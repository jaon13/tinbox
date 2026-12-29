//! OpenVMM production backend (`--backend openvmm`) running on Windows WHP (`--hypervisor whp`).
//!
//! Launches `openvmm.exe` using verified flags from `openvmm.exe --help` (`v0.6.0`),
//! reusing the same pure-Rust `EROFS` rootfs images and `/sbin/whpx-ctr-init` guest init
//! while unlocking multi-vCPU SMP (`-p <N>`), configurable memory (`-m <MiB>M`),
//! `virtio-fs` (`--virtio-fs`), `consomme` userspace networking + `hostfwd=` (`--net`),
//! and bidirectional TCP console bridging (`--virtio-console listen=tcp:127.0.0.1:<port>`)
//! for interactive `-it` TTY/Signals and detached live log streaming.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::settings::OpenVmmNetMode;
use crate::tty::{
    format_resize_sequence, spawn_stdin_forwarder, CtrlCHandlerGuard, RawTerminalGuard,
    ResizePoller,
};
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::runner::{parse_guest_exit_code, FsMountConfig};
use crate::volume::BlockVolumeMount;
use crate::vsock_fwd::OpenVmmVsockForwarder;

static TEMP_RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Runtime configuration for launching a container under `openvmm.exe`.
#[derive(Debug, Clone)]
pub struct OpenVmmConfig {
    pub openvmm_bin: PathBuf,
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub cpus: u32,
    pub memory_mib: u64,
    pub init_path: String,
    pub extra_cmdline_tokens: Vec<String>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub export_tar_mount: Option<(PathBuf, String)>,
    pub port_forwards: Vec<PortForwardRule>,
    pub enable_net: bool,
    pub net_mode: OpenVmmNetMode,
    pub use_vsock_port_forwards: bool,
    pub vsock_base_path: Option<PathBuf>,
    pub stream_console: bool,
    pub interactive: bool,
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    pub console_log_path: Option<PathBuf>,
    pub stop_flag: Option<Arc<AtomicBool>>,
    pub child_pid_slot: Option<Arc<AtomicU32>>,
    pub timeout_ms: u64,
    pub restore_snapshot: Option<PathBuf>,
}

/// Timing breakdown for an OpenVMM container run.
#[derive(Debug, Default, Clone, Serialize)]
pub struct OpenVmmTimingsMs {
    pub spawn_ms: f64,
    pub total_run_ms: f64,
    pub total_wall_ms: f64,
}

/// Structured execution report produced by [`run_openvmm`].
#[derive(Debug, Clone, Serialize)]
pub struct OpenVmmRunReport {
    pub backend: String,
    pub succeeded: bool,
    pub guest_exit_code: Option<i32>,
    pub openvmm_exit_code: Option<i32>,
    pub used_force_kill: bool,
    pub stop_reason: String,
    pub error: Option<String>,
    pub openvmm_bin: String,
    pub kernel_path: String,
    pub rootfs_path: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub cmdline: String,
    pub openvmm_args: Vec<String>,
    pub timings_ms: OpenVmmTimingsMs,
    pub console_output: String,
}

/// Resolves `openvmm.exe` from an explicit CLI override, local `bin/openvmm.exe`, or `PATH`.
pub fn resolve_openvmm_bin(
    engine_root: &Path,
    cli_override: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(p) = cli_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "Specified --openvmm-bin '{}' does not exist",
            p.display()
        ));
    }

    let local = engine_root.join("bin").join("openvmm.exe");
    if local.is_file() {
        return Ok(local);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let exe = dir.join("openvmm.exe");
            if exe.is_file() {
                return Ok(exe);
            }
        }
    }

    Err(format!(
        "Could not locate openvmm.exe (checked '{}' and PATH). Pass --openvmm-bin <path>.",
        local.display()
    ))
}

/// Builds the Linux kernel command line for OpenVMM direct boot.
#[must_use]
pub fn build_openvmm_cmdline(cfg: &OpenVmmConfig) -> String {
    let mut parts = vec![
        "console=hvc0".to_owned(),
        "root=/dev/vda".to_owned(),
        "ro".to_owned(),
        "rootfstype=erofs".to_owned(),
        format!("init={}", cfg.init_path),
        "quiet".to_owned(),
        "reboot=a".to_owned(),
        "panic=1".to_owned(),
    ];

    if let Some((_, tag)) = &cfg.export_tar_mount {
        parts.push(format!("whpx.export_tar={tag}"));
    }
    for (idx, mount) in cfg.fs_mounts.iter().enumerate() {
        let tag = openvmm_mount_tag(cfg.fs_mounts.len(), idx, &mount.tag);
        parts.push(format!("whpx.mount={tag}:{}", mount.guest_dir));
    }
    for (idx, vol) in cfg.block_volumes.iter().enumerate() {
        let dev_letter = (b'a' + idx as u8) as char;
        parts.push(format!("whpx.blkvol=/dev/sd{dev_letter}:{}", vol.guest_dir));
    }
    if cfg.enable_net || !cfg.port_forwards.is_empty() {
        parts.push("whpx.net=consomme".to_owned());
    }
    if cfg.use_vsock_port_forwards {
        let mut seen_ports: Vec<u16> = Vec::new();
        for rule in &cfg.port_forwards {
            if !seen_ports.contains(&rule.guest_port) {
                seen_ports.push(rule.guest_port);
                parts.push(format!("whpx.fwd={}", rule.guest_port));
            }
        }
    }
    if cfg.tty {
        parts.push("whpx.tty=1".to_owned());
        parts.push(format!("whpx.size={}x{}", cfg.cols.max(1), cfg.rows.max(1)));
    }
    parts.extend(cfg.extra_cmdline_tokens.iter().cloned());
    parts.join(" ")
}

/// Builds the `--net consomme[...]` argument value when networking or `-p` is enabled.
#[must_use]
pub fn build_consomme_net_spec(
    enable_net: bool,
    port_forwards: &[PortForwardRule],
) -> Option<String> {
    if !enable_net && port_forwards.is_empty() {
        return None;
    }
    if port_forwards.is_empty() {
        return Some("consomme".to_owned());
    }
    let fwds: Vec<String> = port_forwards
        .iter()
        .map(|r| format!("hostfwd=tcp:127.0.0.1:{}-:{}", r.host_port, r.guest_port))
        .collect();
    Some(format!("consomme:{}", fwds.join(",")))
}

fn openvmm_mount_tag(total: usize, idx: usize, configured_tag: &str) -> String {
    if total <= 1 {
        configured_tag.to_owned()
    } else {
        format!("hostshare{idx}")
    }
}

/// Builds exact CLI arguments for `openvmm.exe` strictly matching `openvmm.exe --help` (`v0.6.0`).
#[must_use]
pub fn build_openvmm_args(
    cfg: &OpenVmmConfig,
    cmdline: &str,
    console_spec: &str,
    log_file: &Path,
) -> Vec<String> {
    let mut args = vec![
        "--hypervisor".to_owned(),
        "whp".to_owned(),
        "--hv".to_owned(),
        "--single-process".to_owned(),
        "-p".to_owned(),
        cfg.cpus.to_string(),
        "-m".to_owned(),
        format!("{}M", cfg.memory_mib),
        "-k".to_owned(),
        cfg.kernel_path.to_string_lossy().into_owned(),
        "-c".to_owned(),
        cmdline.to_owned(),
        "--virtio-blk".to_owned(),
        format!("file:{},ro", cfg.rootfs_erofs_path.to_string_lossy()),
    ];

    for vol in &cfg.block_volumes {
        args.push("--disk".to_owned());
        args.push(format!("file:{}", vol.image_path.to_string_lossy()));
    }

    if let Some((export_dir, tag)) = &cfg.export_tar_mount {
        args.push("--virtio-fs".to_owned());
        args.push(format!("{tag},{}", export_dir.to_string_lossy()));
    }
    for (idx, mount) in cfg.fs_mounts.iter().enumerate() {
        let tag = openvmm_mount_tag(cfg.fs_mounts.len(), idx, &mount.tag);
        args.push("--virtio-fs".to_owned());
        args.push(format!("{tag},{}", mount.host_dir.to_string_lossy()));
    }

    match cfg.net_mode {
        OpenVmmNetMode::Consomme => {
            let fwd_rules: &[PortForwardRule] = if cfg.use_vsock_port_forwards {
                &[]
            } else {
                &cfg.port_forwards
            };
            let need_consomme = cfg.enable_net || !fwd_rules.is_empty();
            if let Some(net_spec) = build_consomme_net_spec(need_consomme, fwd_rules) {
                args.push("--net".to_owned());
                args.push(net_spec);
            }
        }
        OpenVmmNetMode::KernelVmnic => {
            args.push("--kernel-vmnic".to_owned());
            args.push("default".to_owned());
        }
        OpenVmmNetMode::Dio => {
            args.push("--net".to_owned());
            args.push("dio".to_owned());
        }
    }

    if let Some(vsock_path) = &cfg.vsock_base_path {
        args.push("--virtio-vsock-path".to_owned());
        args.push(vsock_path.to_string_lossy().into_owned());
    }

    if let Some(snap_dir) = &cfg.restore_snapshot {
        args.push("--restore-snapshot".to_owned());
        args.push(snap_dir.to_string_lossy().into_owned());
    }

    args.push("--virtio-console".to_owned());
    args.push(console_spec.to_owned());
    args.push("--log-file".to_owned());
    args.push(log_file.to_string_lossy().into_owned());
    args.push("--guest-reset-action".to_owned());
    args.push("exit:0".to_owned());
    args.push("--guest-shutdown-action".to_owned());
    args.push("exit:0".to_owned());
    args.push("--guest-crash-action".to_owned());
    args.push("exit:1".to_owned());

    args
}

fn validate_config(cfg: &OpenVmmConfig) -> Result<(), String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    if !cfg.kernel_path.is_file() {
        return Err(format!(
            "Kernel image '{}' not found. Run `tinbox kernel status` or pass `--kernel <path>`.",
            cfg.kernel_path.display()
        ));
    }
    if !cfg.rootfs_erofs_path.is_file() {
        return Err(format!(
            "EROFS rootfs '{}' not found",
            cfg.rootfs_erofs_path.display()
        ));
    }
    if cfg.cpus == 0 || cfg.cpus > 64 {
        return Err(format!("Invalid --cpus {}: expected 1..=64", cfg.cpus));
    }
    if cfg.memory_mib < 64 || cfg.memory_mib > 65_536 {
        return Err(format!(
            "Invalid --memory {} MiB: expected 64..=65536",
            cfg.memory_mib
        ));
    }
    for mount in &cfg.fs_mounts {
        if !mount.host_dir.is_dir() {
            return Err(format!(
                "Host virtio-fs directory '{}' does not exist",
                mount.host_dir.display()
            ));
        }
    }
    for vol in &cfg.block_volumes {
        if !vol.image_path.is_file() {
            return Err(format!(
                "Block volume image '{}' (volume '{}') does not exist",
                vol.image_path.display(),
                vol.volume_name
            ));
        }
    }
    if let Some((export_dir, _)) = &cfg.export_tar_mount {
        if !export_dir.is_dir() {
            return Err(format!(
                "Export staging directory '{}' does not exist",
                export_dir.display()
            ));
        }
    }
    Ok(())
}

fn unique_temp_files() -> (PathBuf, PathBuf) {
    let seq = TEMP_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir();
    let console = dir.join(format!("tinbox_openvmm_{pid}_{seq}_console.tmp"));
    let log = dir.join(format!("tinbox_openvmm_{pid}_{seq}_vmm.tmp"));
    (console, log)
}

fn reserve_ephemeral_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed to allocate ephemeral loopback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read ephemeral loopback port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn connect_openvmm_console_tcp(
    port: u16,
    child: &mut Child,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    // Brief initial yield so OpenVMM creates its listening socket before the first SYN.
    thread::sleep(Duration::from_millis(15));
    loop {
        match TcpStream::connect_timeout(&addr, Duration::from_millis(25)) {
            Ok(stream) => {
                if let Err(err) = stream.set_nodelay(true) {
                    eprintln!("Warning: TCP_NODELAY failed on OpenVMM console: {err}");
                }
                return Ok(stream);
            }
            Err(err) => {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(format!(
                        "openvmm.exe exited early ({status}) before opening TCP console on 127.0.0.1:{port}"
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Timed out connecting to OpenVMM TCP console 127.0.0.1:{port}: {err}"
                    ));
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn write_tcp_chunk(writer: &Arc<Mutex<TcpStream>>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut stream) = writer.lock() {
        if let Err(err) = stream.write_all(bytes).and_then(|()| stream.flush()) {
            eprintln!("openvmm console TCP write error: {err}");
        }
    }
}

fn remove_temp_file(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_file(path) {
            eprintln!(
                "Warning: failed to remove temporary file '{}': {err}",
                path.display()
            );
        }
    }
}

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
    let mut tcp_reader_handle: Option<thread::JoinHandle<()>> = None;
    let mut _raw_guard: Option<RawTerminalGuard> = None;
    let mut _ctrl_c_guard: Option<CtrlCHandlerGuard> = None;
    let mut _resize_poller: Option<ResizePoller> = None;

    if let Some(port) = tcp_port {
        let stream = match connect_openvmm_console_tcp(port, &mut child, Duration::from_secs(5)) {
            Ok(s) => s,
            Err(err) => {
                if let Err(kill_err) = child.kill() {
                    eprintln!("Warning: failed to kill openvmm.exe after TCP error: {kill_err}");
                }
                if let Err(wait_err) = child.wait() {
                    eprintln!(
                        "Warning: failed waiting for openvmm.exe after TCP error: {wait_err}"
                    );
                }
                remove_temp_file(&console_file);
                remove_temp_file(&log_file);
                return Err(err);
            }
        };

        let mut reader_stream = stream.try_clone().map_err(|e| {
            if let Err(kill_err) = child.kill() {
                eprintln!("Warning: failed to kill openvmm.exe after clone error: {kill_err}");
            }
            if let Err(wait_err) = child.wait() {
                eprintln!("Warning: failed waiting for openvmm.exe after clone error: {wait_err}");
            }
            format!("Failed to clone OpenVMM TCP console stream: {e}")
        })?;
        let writer_stream = Arc::new(Mutex::new(stream));

        let log_file_sink = match &cfg.console_log_path {
            Some(path) => {
                let file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|e| {
                        if let Err(kill_err) = child.kill() {
                            eprintln!(
                                "Warning: failed to kill openvmm.exe after log error: {kill_err}"
                            );
                        }
                        if let Err(wait_err) = child.wait() {
                            eprintln!(
                                "Warning: failed waiting for openvmm.exe after log error: {wait_err}"
                            );
                        }
                        format!("Failed to open console log '{}': {e}", path.display())
                    })?;
                Some(file)
            }
            None => None,
        };

        let stream_stdout = cfg.stream_console;
        let captured_clone = Arc::clone(&captured_tcp_output);
        tcp_reader_handle = Some(thread::spawn(move || {
            let mut log_sink = log_file_sink;
            let mut buf = [0u8; 4096];
            loop {
                match reader_stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if stream_stdout {
                            let mut stdout = std::io::stdout().lock();
                            if let Err(err) = stdout.write_all(chunk).and_then(|()| stdout.flush())
                            {
                                eprintln!("openvmm console stdout write error: {err}");
                            }
                        }
                        if let Some(file) = log_sink.as_mut() {
                            if let Err(err) = file.write_all(chunk).and_then(|()| file.flush()) {
                                eprintln!("openvmm console log write error: {err}");
                            }
                        }
                        if let Ok(mut out) = captured_clone.lock() {
                            out.extend_from_slice(chunk);
                        }
                    }
                    Err(err) => {
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                }
            }
        }));

        if interactive_enabled {
            let raw = RawTerminalGuard::enter(cfg.tty);
            let stdout_is_console = raw.stdout_is_console();
            _raw_guard = Some(raw);

            if cfg.tty {
                let w_ctrl = Arc::clone(&writer_stream);
                _ctrl_c_guard = Some(CtrlCHandlerGuard::install(move || {
                    write_tcp_chunk(&w_ctrl, &[0x03]);
                }));

                if stdout_is_console {
                    let w_resize = Arc::clone(&writer_stream);
                    _resize_poller = Some(ResizePoller::start(cfg.cols, cfg.rows, move |c, r| {
                        write_tcp_chunk(&w_resize, &format_resize_sequence(c, r));
                    }));
                }
            }

            let w_stdin = Arc::clone(&writer_stream);
            spawn_stdin_forwarder(Arc::clone(&stdin_stop), move |bytes| {
                write_tcp_chunk(&w_stdin, bytes);
            });
        }
    }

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
    drop(_resize_poller);
    drop(_ctrl_c_guard);
    drop(_raw_guard);

    if let Some(handle) = tcp_reader_handle.take() {
        if handle.join().is_err() {
            eprintln!("Warning: OpenVMM TCP console reader thread panicked");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::fs::FsCacheMode;

    #[test]
    fn builds_exact_openvmm_cli_args_with_fs_and_consomme_hostfwd() {
        let cfg = OpenVmmConfig {
            openvmm_bin: PathBuf::from(r"D:\bin\openvmm.exe"),
            kernel_path: PathBuf::from(r"D:\artifacts\vmlinux-openvmm.elf"),
            rootfs_erofs_path: PathBuf::from(r"D:\cache\alpine_latest.erofs"),
            cpus: 4,
            memory_mib: 512,
            init_path: "/sbin/whpx-ctr-init".to_owned(),
            extra_cmdline_tokens: vec!["whpx.sh=ZWNobyBvaw".to_owned()],
            fs_mounts: vec![FsMountConfig {
                host_dir: PathBuf::from(r"C:\Temp\work"),
                guest_dir: "/work".to_owned(),
                tag: "hostshare".to_owned(),
                cache_mode: FsCacheMode::Auto,
            }],
            block_volumes: vec![BlockVolumeMount {
                volume_name: "pgdata".to_owned(),
                image_path: PathBuf::from(r"D:\cache\volumes\pgdata.img"),
                guest_dir: "/var/lib/postgresql/data".to_owned(),
            }],
            export_tar_mount: None,
            port_forwards: vec![PortForwardRule {
                host_port: 18080,
                guest_port: 8080,
            }],
            enable_net: true,
            net_mode: OpenVmmNetMode::Consomme,
            use_vsock_port_forwards: false,
            vsock_base_path: None,
            stream_console: false,
            interactive: false,
            tty: true,
            cols: 120,
            rows: 40,
            console_log_path: None,
            stop_flag: None,
            child_pid_slot: None,
            timeout_ms: 15_000,
            restore_snapshot: None,
        };

        let cmdline = build_openvmm_cmdline(&cfg);
        assert!(cmdline.contains("console=hvc0"));
        assert!(cmdline.contains("reboot=a"));
        assert!(cmdline.contains("whpx.mount=hostshare:/work"));
        assert!(cmdline.contains("whpx.blkvol=/dev/sda:/var/lib/postgresql/data"));
        assert!(cmdline.contains("whpx.net=consomme"));
        assert!(cmdline.contains("whpx.tty=1"));
        assert!(cmdline.contains("whpx.size=120x40"));
        assert!(cmdline.contains("whpx.sh=ZWNobyBvaw"));

        let args = build_openvmm_args(
            &cfg,
            &cmdline,
            "listen=tcp:127.0.0.1:45123",
            Path::new(r"C:\Temp\l.tmp"),
        );
        assert!(args.windows(2).any(|w| w == ["--hypervisor", "whp"]));
        assert!(args.contains(&"--hv".to_owned()));
        assert!(args.contains(&"--single-process".to_owned()));
        assert!(args.windows(2).any(|w| w == ["-p", "4"]));
        assert!(args.windows(2).any(|w| w == ["-m", "512M"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-blk", r"file:D:\cache\alpine_latest.erofs,ro"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--disk", r"file:D:\cache\volumes\pgdata.img"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-fs", r"hostshare,C:\Temp\work"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--net", "consomme:hostfwd=tcp:127.0.0.1:18080-:8080"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-console", "listen=tcp:127.0.0.1:45123"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--guest-reset-action", "exit:0"]));
    }

    #[test]
    fn builds_consomme_net_spec_variants() {
        assert_eq!(build_consomme_net_spec(false, &[]), None);
        assert_eq!(
            build_consomme_net_spec(true, &[]),
            Some("consomme".to_owned())
        );
        assert_eq!(
            build_consomme_net_spec(
                false,
                &[
                    PortForwardRule {
                        host_port: 18080,
                        guest_port: 8080
                    },
                    PortForwardRule {
                        host_port: 18443,
                        guest_port: 8443
                    }
                ]
            ),
            Some(
                "consomme:hostfwd=tcp:127.0.0.1:18080-:8080,hostfwd=tcp:127.0.0.1:18443-:8443"
                    .to_owned()
            )
        );
    }
}
