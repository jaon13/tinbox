//! Host-side direct `virtio-vsock` TCP port forwarder for OpenVMM (`--virtio-vsock-path`).
//!
//! Bypasses `consomme` userspace NAT for `-p <host>:<guest>` traffic by connecting
//! directly to OpenVMM's hybrid vsock Windows `AF_UNIX` socket, performing the
//! `CONNECT <port>\n` -> `OK <host_port>\n` handshake, and relaying with 128 KiB buffers.

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::virtio::vsock::PortForwardRule;
use crate::vmm::openvmm_rpc::{set_tcp_buffer_sizes, RecvError, UnixStream};

/// Relay buffer size (256 KiB) for high-throughput host<->guest `virtio-vsock` streaming.
pub const VSOCK_FWD_RELAY_BUF: usize = 262_144;

const VSOCK_FWD_SOCK_BUF_BYTES: usize = 1_048_576;

struct ForwarderHandle {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Manages host `127.0.0.1:<host_port>` listeners forwarding over OpenVMM hybrid `virtio-vsock`.
pub struct OpenVmmVsockForwarder {
    handles: Vec<ForwarderHandle>,
}

/// Connects to an OpenVMM hybrid `AF_UNIX` vsock socket and performs `CONNECT <port>\n` -> `OK `.
pub fn connect_vsock_port(
    base_path: &Path,
    guest_port: u32,
    timeout: Duration,
) -> Result<UnixStream, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(base_path) {
            Ok(stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                let req = format!("CONNECT {guest_port}\n");
                stream.write_all(req.as_bytes())?;
                let mut resp = Vec::with_capacity(64);
                let mut byte = [0u8; 1];
                let mut eof_early = false;
                while resp.len() < 128 {
                    match stream.recv_chunk(&mut byte) {
                        Ok(0) => {
                            eof_early = true;
                            break;
                        }
                        Ok(_) => {
                            resp.push(byte[0]);
                            if byte[0] == b'\n' {
                                break;
                            }
                        }
                        Err(RecvError::TimedOut) => {
                            eof_early = true;
                            break;
                        }
                        Err(err) => {
                            return Err(format!(
                                "vsock handshake read failed for port {guest_port}: {err:?}"
                            ));
                        }
                    }
                }
                if eof_early && resp.is_empty() {
                    if Instant::now() < deadline {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    }
                    return Err(format!(
                        "vsock handshake EOF/timeout for guest port {guest_port}"
                    ));
                }
                let line = String::from_utf8_lossy(&resp);
                if line.starts_with("OK ") {
                    stream.set_read_timeout(None)?;
                    return Ok(stream);
                }
                if Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                return Err(format!(
                    "vsock handshake rejected for guest port {guest_port}: {}",
                    line.trim()
                ));
            }
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Timed out connecting to OpenVMM vsock '{}': {err}",
                        base_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn relay_tcp_and_vsock(tcp_stream: TcpStream, vsock_stream: UnixStream, buf_size: usize) {
    if let Err(err) = tcp_stream.set_nodelay(true) {
        eprintln!("vsock_fwd set_nodelay failed: {err}");
    }
    vsock_stream.set_buffer_sizes(VSOCK_FWD_SOCK_BUF_BYTES);
    set_tcp_buffer_sizes(&tcp_stream, VSOCK_FWD_SOCK_BUF_BYTES);
    let Ok(mut tcp_reader) = tcp_stream.try_clone() else {
        return;
    };
    let mut tcp_writer = tcp_stream;
    let unix_arc = Arc::new(vsock_stream);
    let unix_for_tcp = Arc::clone(&unix_arc);

    // Host TCP -> Guest vsock
    let t_to_guest = thread::spawn(move || {
        let mut buf = vec![0u8; buf_size];
        loop {
            match tcp_reader.read(&mut buf) {
                Ok(0) => {
                    unix_for_tcp.shutdown_write();
                    break;
                }
                Ok(n) => {
                    if unix_for_tcp.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    unix_for_tcp.shutdown_write();
                    break;
                }
            }
        }
    });

    // Guest vsock -> Host TCP
    let mut buf = vec![0u8; buf_size];
    loop {
        match unix_arc.recv_chunk(&mut buf) {
            Ok(0) | Err(RecvError::Wsa(_)) => {
                let _sd = tcp_writer.shutdown(Shutdown::Write);
                break;
            }
            Ok(n) => {
                if tcp_writer.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(RecvError::TimedOut) => continue,
        }
    }

    if t_to_guest.join().is_err() {
        eprintln!("Warning: vsock_fwd writer thread panicked");
    }
}

impl OpenVmmVsockForwarder {
    /// Starts host loopback listeners forwarding every rule over OpenVMM's `base_path` hybrid vsock.
    pub fn start(base_path: &Path, rules: &[PortForwardRule]) -> Result<Self, String> {
        let mut handles = Vec::with_capacity(rules.len());
        for rule in rules {
            let listener = TcpListener::bind(("127.0.0.1", rule.host_port)).map_err(|e| {
                format!(
                    "Failed to bind vsock forwarder 127.0.0.1:{}: {e}",
                    rule.host_port
                )
            })?;
            let local_addr = listener.local_addr().map_err(|e| {
                format!(
                    "Failed to query local addr for 127.0.0.1:{}: {e}",
                    rule.host_port
                )
            })?;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = Arc::clone(&stop);
            let sock_base: PathBuf = base_path.to_path_buf();
            let guest_port = rule.guest_port;

            let thread = thread::spawn(move || {
                while !stop_c.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((tcp_stream, _)) => {
                            if stop_c.load(Ordering::SeqCst) {
                                break;
                            }
                            let base_c = sock_base.clone();
                            thread::spawn(move || {
                                match connect_vsock_port(
                                    &base_c,
                                    u32::from(guest_port),
                                    Duration::from_secs(2),
                                ) {
                                    Ok(unix) => {
                                        relay_tcp_and_vsock(tcp_stream, unix, VSOCK_FWD_RELAY_BUF);
                                    }
                                    Err(err) => {
                                        eprintln!("vsock_fwd connect :{guest_port} failed: {err}");
                                    }
                                }
                            });
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            if stop_c.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
            });

            handles.push(ForwarderHandle {
                local_addr,
                stop,
                thread: Some(thread),
            });
        }
        Ok(Self { handles })
    }

    /// Returns bound local socket addresses (useful for tests with ephemeral port `0`).
    #[must_use]
    pub fn bound_addrs(&self) -> Vec<SocketAddr> {
        self.handles.iter().map(|h| h.local_addr).collect()
    }

    /// Stops all listeners and joins their accept threads cleanly.
    pub fn stop(&mut self) {
        for h in &self.handles {
            h.stop.store(true, Ordering::SeqCst);
            let _wake = TcpStream::connect_timeout(&h.local_addr, Duration::from_millis(150));
        }
        for h in &mut self.handles {
            if let Some(t) = h.thread.take() {
                if t.join().is_err() {
                    eprintln!("Warning: vsock_fwd accept thread panicked");
                }
            }
        }
    }
}

impl Drop for OpenVmmVsockForwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vmm::openvmm_rpc::UnixListener;

    #[test]
    fn handshakes_and_streams_256kib_round_trip() {
        let base = std::env::temp_dir().join(format!("tinbox_vsock_fwd_{}", std::process::id()));
        if base.exists() {
            std::fs::remove_file(&base).unwrap();
        }
        let listener = UnixListener::bind(&base).unwrap();

        let mock_srv = thread::spawn(move || {
            let stream = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            loop {
                let n = stream.recv_chunk(&mut b).unwrap();
                assert_eq!(n, 1);
                line.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
            assert_eq!(String::from_utf8_lossy(&line), "CONNECT 8080\n");
            stream.write_all(b"OK 42000\n").unwrap();

            let mut received = Vec::with_capacity(262_144);
            let mut buf = [0u8; 16_384];
            loop {
                let res = stream.recv_chunk(&mut buf);
                assert!(res.is_ok(), "unexpected recv err: {res:?}");
                let n = res.unwrap();
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
            }
            assert_eq!(received.len(), 262_144);
            stream.write_all(&received).unwrap();
            stream.shutdown_write();
        });

        let rules = vec![PortForwardRule {
            host_port: 0,
            guest_port: 8080,
        }];
        let mut fwd = OpenVmmVsockForwarder::start(&base, &rules).unwrap();
        let addr = fwd.bound_addrs()[0];

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let payload: Vec<u8> = (0..262_144).map(|i| (i % 251) as u8).collect();
        client.write_all(&payload).unwrap();
        client.shutdown(Shutdown::Write).unwrap();

        let mut echoed = Vec::new();
        client.read_to_end(&mut echoed).unwrap();
        assert_eq!(echoed, payload);

        mock_srv.join().unwrap();
        fwd.stop();
        if base.exists() {
            std::fs::remove_file(&base).unwrap();
        }
    }
}
