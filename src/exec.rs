//! `tinbox exec` client speaking the `WHPX-EXEC/1` loopback TCP protocol to the
//! in-guest exec agent spawned by `/sbin/whpx-ctr-init` (works on both `whpx` via
//! `virtio-vsock` and `openvmm` via `consomme:hostfwd`).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::oci::base64::encode_url_nopad;
use crate::tty::{spawn_stdin_forwarder, CtrlCHandlerGuard, RawTerminalGuard, ResizePoller};

/// Options for executing a command inside a running detached container.
#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub host_port: u16,
    pub token: String,
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub workdir: Option<String>,
    pub interactive: bool,
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    pub connect_timeout_ms: u64,
    pub stream_stdout: bool,
}

/// Structured outcome of a `tinbox exec` invocation.
#[derive(Debug, Clone, Serialize)]
pub struct ExecOutcome {
    pub exit_code: i32,
    pub output: String,
    pub rtt_ms: f64,
}

fn format_exec_header(opts: &ExecOptions) -> String {
    let mut out = String::new();
    out.push_str("WHPX-EXEC/1\n");
    out.push_str(&format!("TOKEN {}\n", opts.token));
    out.push_str(&format!("TTY {}\n", u8::from(opts.tty)));
    out.push_str(&format!(
        "STDIN {}\n",
        u8::from(opts.interactive || opts.tty)
    ));
    out.push_str(&format!("COLS {}\n", opts.cols.max(1)));
    out.push_str(&format!("ROWS {}\n", opts.rows.max(1)));
    if let Some(wd) = &opts.workdir {
        out.push_str(&format!("WORKDIR {}\n", encode_url_nopad(wd.as_bytes())));
    }
    for kv in &opts.env {
        out.push_str(&format!("ENV {}\n", encode_url_nopad(kv.as_bytes())));
    }
    for arg in &opts.cmd {
        out.push_str(&format!("ARG {}\n", encode_url_nopad(arg.as_bytes())));
    }
    out.push_str("END\n");
    out
}

fn send_stdin_frame(writer: &Arc<Mutex<TcpStream>>, bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    if let Ok(mut stream) = writer.lock() {
        let mut hdr = [0u8; 5];
        hdr[0] = 0x01;
        hdr[1..5].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
        if let Err(err) = stream
            .write_all(&hdr)
            .and_then(|()| stream.write_all(bytes))
            .and_then(|()| stream.flush())
        {
            eprintln!("exec stdin write error: {err}");
        }
    }
}

fn send_resize_frame(writer: &Arc<Mutex<TcpStream>>, cols: u16, rows: u16) {
    if let Ok(mut stream) = writer.lock() {
        let mut frame = [0u8; 5];
        frame[0] = 0x02;
        frame[1..3].copy_from_slice(&cols.to_be_bytes());
        frame[3..5].copy_from_slice(&rows.to_be_bytes());
        if let Err(err) = stream.write_all(&frame).and_then(|()| stream.flush()) {
            eprintln!("exec resize write error: {err}");
        }
    }
}

enum HandshakeResult {
    Ready(BufReader<TcpStream>, TcpStream),
    Rejected(String),
    Retryable(String),
}

fn try_handshake(addr: SocketAddr, header: &str) -> HandshakeResult {
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(250)) {
        Ok(s) => s,
        Err(err) => return HandshakeResult::Retryable(format!("TCP connect failed: {err}")),
    };
    if let Err(err) = stream.set_nodelay(true) {
        eprintln!("Warning: exec TCP_NODELAY failed: {err}");
    }
    if let Err(err) = stream.set_read_timeout(Some(Duration::from_secs(3))) {
        eprintln!("Warning: exec read timeout setup failed: {err}");
    }
    if let Err(err) = stream
        .write_all(header.as_bytes())
        .and_then(|()| stream.flush())
    {
        return HandshakeResult::Retryable(format!("Failed sending exec header: {err}"));
    }

    let writer = match stream.try_clone() {
        Ok(w) => w,
        Err(err) => {
            return HandshakeResult::Retryable(format!("Failed cloning exec stream: {err}"))
        }
    };
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    match reader.read_line(&mut status_line) {
        Ok(0) => HandshakeResult::Retryable("Exec agent closed before handshake".to_owned()),
        Ok(_) => {
            let trimmed = status_line.trim();
            if trimmed == "OK" {
                if let Err(err) = reader.get_ref().set_read_timeout(None) {
                    eprintln!("Warning: failed clearing exec read timeout: {err}");
                }
                HandshakeResult::Ready(reader, writer)
            } else {
                HandshakeResult::Rejected(trimmed.to_owned())
            }
        }
        Err(err) => HandshakeResult::Retryable(format!("Handshake read error: {err}")),
    }
}

/// Sends an authenticated `SHUTDOWN <token>\n` request to the in-guest `WHPX-EXEC/1`
/// agent so PID 1 sends `SIGTERM` to the container process group, syncs, and triggers
/// clean guest ACPI reboot (`reboot(LINUX_REBOOT_CMD_RESTART)`).
pub fn send_shutdown_command(host_port: u16, token: &str, timeout: Duration) -> Result<(), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], host_port));
    let connect_timeout = timeout.min(Duration::from_millis(500));
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|e| format!("SHUTDOWN TCP connect 127.0.0.1:{host_port} failed: {e}"))?;
    if let Err(err) = stream.set_nodelay(true) {
        eprintln!("Warning: SHUTDOWN TCP_NODELAY failed: {err}");
    }
    if let Err(err) = stream.set_read_timeout(Some(timeout)) {
        eprintln!("Warning: SHUTDOWN read timeout setup failed: {err}");
    }
    if let Err(err) = stream.set_write_timeout(Some(timeout)) {
        eprintln!("Warning: SHUTDOWN write timeout setup failed: {err}");
    }
    let req = format!("SHUTDOWN {token}\n");
    stream
        .write_all(req.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("Failed sending SHUTDOWN command: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => Err("Exec agent closed connection before SHUTDOWN ack".to_owned()),
        Ok(_) => {
            let trimmed = line.trim();
            if trimmed == "OK" {
                Ok(())
            } else {
                Err(format!("Exec agent rejected SHUTDOWN: {trimmed}"))
            }
        }
        Err(err) => Err(format!("Failed reading SHUTDOWN ack: {err}")),
    }
}

/// Connects to the running container's loopback exec agent, executes `opts.cmd`,
/// streams output live (when `opts.stream_stdout` is true), and returns the exact guest exit code.
pub fn exec_in_container(opts: &ExecOptions) -> Result<ExecOutcome, String> {
    if opts.cmd.is_empty() {
        return Err("tinbox exec requires a command to execute".to_owned());
    }
    let t0 = Instant::now();
    let header = format_exec_header(opts);
    let addr = SocketAddr::from(([127, 0, 0, 1], opts.host_port));
    let deadline = Instant::now() + Duration::from_millis(opts.connect_timeout_ms.max(250));

    let (mut reader, writer_stream) = loop {
        match try_handshake(addr, &header) {
            HandshakeResult::Ready(r, w) => break (r, w),
            HandshakeResult::Rejected(msg) => {
                return Err(format!("Exec agent rejected request: {msg}"));
            }
            HandshakeResult::Retryable(err) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Failed connecting to container exec agent on 127.0.0.1:{}: {err}",
                        opts.host_port
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    };

    let writer = Arc::new(Mutex::new(writer_stream));
    let interactive_enabled = opts.interactive || opts.tty;
    let stdin_stop = Arc::new(AtomicBool::new(false));
    let mut _raw_guard: Option<RawTerminalGuard> = None;
    let mut _ctrl_c_guard: Option<CtrlCHandlerGuard> = None;
    let mut _resize_poller: Option<ResizePoller> = None;

    if interactive_enabled {
        let raw = RawTerminalGuard::enter(opts.tty);
        let stdout_is_console = raw.stdout_is_console();
        _raw_guard = Some(raw);

        if opts.tty {
            let w_ctrl = Arc::clone(&writer);
            _ctrl_c_guard = Some(CtrlCHandlerGuard::install(move || {
                send_stdin_frame(&w_ctrl, &[0x03]);
            }));
            if stdout_is_console {
                let w_res = Arc::clone(&writer);
                _resize_poller = Some(ResizePoller::start(opts.cols, opts.rows, move |c, r| {
                    send_resize_frame(&w_res, c, r);
                }));
            }
        }

        let w_in = Arc::clone(&writer);
        let stop_clone = Arc::clone(&stdin_stop);
        spawn_stdin_forwarder(stop_clone, move |bytes| {
            send_stdin_frame(&w_in, bytes);
        });
    }

    let mut captured = Vec::<u8>::new();
    let mut exit_code: Option<i32> = None;
    let mut tag_buf = [0u8; 1];

    loop {
        match reader.read_exact(&mut tag_buf) {
            Ok(()) => match tag_buf[0] {
                0x01 => {
                    let mut len_buf = [0u8; 4];
                    reader
                        .read_exact(&mut len_buf)
                        .map_err(|e| format!("Exec output length read failed: {e}"))?;
                    let len = u32::from_be_bytes(len_buf) as usize;
                    if len > 16 * 1024 * 1024 {
                        return Err(format!("Exec output frame too large ({len} B)"));
                    }
                    let mut chunk = vec![0u8; len];
                    reader
                        .read_exact(&mut chunk)
                        .map_err(|e| format!("Exec output payload read failed: {e}"))?;
                    if opts.stream_stdout {
                        let mut stdout = std::io::stdout().lock();
                        if let Err(err) = stdout.write_all(&chunk).and_then(|()| stdout.flush()) {
                            eprintln!("exec stdout write error: {err}");
                        }
                    }
                    captured.extend_from_slice(&chunk);
                }
                0x04 => {
                    let mut code_buf = [0u8; 4];
                    reader
                        .read_exact(&mut code_buf)
                        .map_err(|e| format!("Exec exit code read failed: {e}"))?;
                    exit_code = Some(i32::from_be_bytes(code_buf));
                    break;
                }
                other => {
                    return Err(format!("Unknown exec response frame tag 0x{other:02x}"));
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(format!("Exec stream read failed: {err}")),
        }
    }

    stdin_stop.store(true, Ordering::SeqCst);
    drop(_resize_poller);
    drop(_ctrl_c_guard);
    drop(_raw_guard);

    let rtt_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let code = exit_code.ok_or_else(|| "Exec stream ended without exit code trailer".to_owned())?;
    Ok(ExecOutcome {
        exit_code: code,
        output: String::from_utf8_lossy(&captured).into_owned(),
        rtt_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn exec_client_authenticates_streams_output_and_rejects_bad_token() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_token = "0123456789abcdef0123456789abcdef".to_owned();
        let tok_srv = expected_token.clone();

        let srv = thread::spawn(move || {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut token = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let t = line.trim();
                    if let Some(rest) = t.strip_prefix("TOKEN ") {
                        token = rest.to_owned();
                    }
                    if t == "END" {
                        break;
                    }
                }
                if token != tok_srv {
                    sock.write_all(b"ERR unauthorized\n").unwrap();
                    continue;
                }
                sock.write_all(b"OK\n").unwrap();
                let payload = b"hello-exec\n";
                let mut out_frame = vec![0x01u8];
                out_frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                out_frame.extend_from_slice(payload);
                sock.write_all(&out_frame).unwrap();
                let mut exit_frame = vec![0x04u8];
                exit_frame.extend_from_slice(&42i32.to_be_bytes());
                sock.write_all(&exit_frame).unwrap();
            }
        });

        let ok_res = exec_in_container(&ExecOptions {
            host_port: port,
            token: expected_token,
            cmd: vec!["/bin/echo".to_owned(), "hello-exec".to_owned()],
            env: vec!["FOO=bar".to_owned()],
            workdir: Some("/tmp".to_owned()),
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            connect_timeout_ms: 2_000,
            stream_stdout: false,
        })
        .unwrap();
        assert_eq!(ok_res.exit_code, 42);
        assert_eq!(ok_res.output, "hello-exec\n");

        let bad_res = exec_in_container(&ExecOptions {
            host_port: port,
            token: "deadbeef".to_owned(),
            cmd: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: None,
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            connect_timeout_ms: 2_000,
            stream_stdout: false,
        });
        assert!(bad_res.is_err());
        assert!(bad_res.unwrap_err().contains("unauthorized"));

        srv.join().unwrap();
    }

    #[test]
    fn shutdown_command_authenticates_and_rejects_bad_token() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let expected_token = "fedcba9876543210fedcba9876543210".to_owned();
        let tok_srv = expected_token.clone();

        let srv = thread::spawn(move || {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let trimmed = line.trim();
                if trimmed == format!("SHUTDOWN {tok_srv}") {
                    sock.write_all(b"OK\n").unwrap();
                } else {
                    sock.write_all(b"ERR unauthorized\n").unwrap();
                }
            }
        });

        assert!(send_shutdown_command(port, &expected_token, Duration::from_secs(2)).is_ok());
        let err = send_shutdown_command(port, "wrong", Duration::from_secs(2)).unwrap_err();
        assert!(err.contains("unauthorized"));
        srv.join().unwrap();
    }
}
