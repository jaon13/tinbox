//! Loopback TCP console bridging and temporary file helpers for OpenVMM runs.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::OpenVmmConfig;
use crate::tty::{
    format_resize_sequence, spawn_stdin_forwarder, CtrlCHandlerGuard, RawTerminalGuard,
    ResizePoller,
};

static TEMP_RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) fn unique_temp_files() -> (PathBuf, PathBuf) {
    let seq = TEMP_RUN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir();
    let console = dir.join(format!("tinbox_openvmm_{pid}_{seq}_console.tmp"));
    let log = dir.join(format!("tinbox_openvmm_{pid}_{seq}_vmm.tmp"));
    (console, log)
}

pub(super) fn reserve_ephemeral_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed to allocate ephemeral loopback port: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read ephemeral loopback port: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

pub(super) fn connect_openvmm_console_tcp(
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

pub(super) fn write_tcp_chunk(writer: &Arc<Mutex<TcpStream>>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut stream) = writer.lock() {
        if let Err(err) = stream.write_all(bytes).and_then(|()| stream.flush()) {
            eprintln!("openvmm console TCP write error: {err}");
        }
    }
}

pub(super) fn remove_temp_file(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_file(path) {
            eprintln!(
                "Warning: failed to remove temporary file '{}': {err}",
                path.display()
            );
        }
    }
}

pub(super) struct TcpConsoleBridge {
    pub(super) reader_handle: Option<thread::JoinHandle<()>>,
    pub(super) _raw_guard: Option<RawTerminalGuard>,
    pub(super) _ctrl_c_guard: Option<CtrlCHandlerGuard>,
    pub(super) _resize_poller: Option<ResizePoller>,
}

pub(super) fn setup_tcp_console_bridge(
    cfg: &OpenVmmConfig,
    port: u16,
    child: &mut Child,
    console_file: &Path,
    log_file: &Path,
    interactive_enabled: bool,
    captured_tcp_output: &Arc<Mutex<Vec<u8>>>,
    stdin_stop: &Arc<AtomicBool>,
) -> Result<TcpConsoleBridge, String> {
    let stream = match connect_openvmm_console_tcp(port, child, Duration::from_secs(5)) {
        Ok(s) => s,
        Err(err) => {
            if let Err(kill_err) = child.kill() {
                eprintln!("Warning: failed to kill openvmm.exe after TCP error: {kill_err}");
            }
            if let Err(wait_err) = child.wait() {
                eprintln!("Warning: failed waiting for openvmm.exe after TCP error: {wait_err}");
            }
            remove_temp_file(console_file);
            remove_temp_file(log_file);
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
    let captured_clone = Arc::clone(captured_tcp_output);
    let reader_handle = thread::spawn(move || {
        let mut log_sink = log_file_sink;
        let mut buf = [0u8; 4096];
        loop {
            match reader_stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    if stream_stdout {
                        let mut stdout = std::io::stdout().lock();
                        if let Err(err) = stdout.write_all(chunk).and_then(|()| stdout.flush()) {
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
    });

    let mut raw_guard = None;
    let mut ctrl_c_guard = None;
    let mut resize_poller = None;

    if interactive_enabled {
        let raw = RawTerminalGuard::enter(cfg.tty);
        let stdout_is_console = raw.stdout_is_console();
        raw_guard = Some(raw);

        if cfg.tty {
            let w_ctrl = Arc::clone(&writer_stream);
            ctrl_c_guard = Some(CtrlCHandlerGuard::install(move || {
                write_tcp_chunk(&w_ctrl, &[0x03]);
            }));

            if stdout_is_console {
                let w_resize = Arc::clone(&writer_stream);
                resize_poller = Some(ResizePoller::start(cfg.cols, cfg.rows, move |c, r| {
                    write_tcp_chunk(&w_resize, &format_resize_sequence(c, r));
                }));
            }
        }

        let w_stdin = Arc::clone(&writer_stream);
        spawn_stdin_forwarder(Arc::clone(stdin_stop), move |bytes| {
            write_tcp_chunk(&w_stdin, bytes);
        });
    }

    Ok(TcpConsoleBridge {
        reader_handle: Some(reader_handle),
        _raw_guard: raw_guard,
        _ctrl_c_guard: ctrl_c_guard,
        _resize_poller: resize_poller,
    })
}
