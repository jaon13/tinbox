//! Dynamic host `127.0.0.1:<host_port>` TCP forwarder over OpenVMM hybrid vsock proxy (`19912`).

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tinbox_proto::{encode_proxy_header, PortSpec, GUEST_PROXY_VSOCK_PORT};

use crate::shared_vm::{vsock_connect, ActivePortForward};
use crate::vmm::openvmm_rpc::{set_tcp_buffer_sizes, RecvError, UnixStream};

/// Relay buffer size (256 KiB) for host <-> guest dynamic port forwarding.
pub const SVM_PORT_RELAY_BUF: usize = 262_144;
/// Socket buffer size (1 MiB) on both TCP and `AF_UNIX` vsock legs.
const SVM_SOCK_BUF_BYTES: usize = 1_048_576;

struct ForwardEntry {
    info: ActivePortForward,
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ForwardEntry {
    fn shutdown_and_join(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Err(err) = TcpStream::connect_timeout(&self.local_addr, Duration::from_millis(120)) {
            if err.kind() != std::io::ErrorKind::ConnectionRefused {
                eprintln!(
                    "Warning: port_mgr wake connect {} failed: {err}",
                    self.local_addr
                );
            }
        }
        if let Some(handle) = self.thread.take() {
            if handle.join().is_err() {
                eprintln!(
                    "Warning: port_mgr accept thread panicked for {}",
                    self.local_addr
                );
            }
        }
    }
}

/// Manages live host loopback listeners forwarding into containers inside the shared VM.
pub struct DynamicPortManager {
    vsock_path: PathBuf,
    entries: Mutex<HashMap<String, Vec<ForwardEntry>>>,
}

impl DynamicPortManager {
    /// Creates a new manager targeting `vsock_path` (OpenVMM hybrid vsock base path).
    #[must_use]
    pub fn new(vsock_path: PathBuf) -> Self {
        Self {
            vsock_path,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Binds and starts forwarding every TCP port rule in `ports` to `container_ip`.
    /// On error, any listeners bound during this call are torn down cleanly.
    pub fn add_forwards(
        &self,
        container_id: &str,
        container_ip: Ipv4Addr,
        ports: &[PortSpec],
    ) -> Result<(), String> {
        if ports.is_empty() {
            return Ok(());
        }
        let mut created: Vec<ForwardEntry> = Vec::with_capacity(ports.len());
        let ip_octets = container_ip.octets();
        let ip_str = container_ip.to_string();

        for spec in ports {
            let proto = if spec.protocol.is_empty() {
                "tcp".to_owned()
            } else {
                spec.protocol.to_ascii_lowercase()
            };
            if proto != "tcp" {
                eprintln!(
                    "Warning: shared VM dynamic port forwarding only supports tcp (skipping {}:{}/{proto})",
                    spec.host_port, spec.container_port
                );
                continue;
            }
            let listener = match TcpListener::bind(("127.0.0.1", spec.host_port)) {
                Ok(l) => l,
                Err(err) => {
                    for entry in &mut created {
                        entry.shutdown_and_join();
                    }
                    return Err(format!(
                        "Failed to bind host port 127.0.0.1:{} for container '{container_id}': {err}",
                        spec.host_port
                    ));
                }
            };
            let local_addr = match listener.local_addr() {
                Ok(a) => a,
                Err(err) => {
                    for entry in &mut created {
                        entry.shutdown_and_join();
                    }
                    return Err(format!(
                        "Failed to query local addr for port {}: {err}",
                        spec.host_port
                    ));
                }
            };

            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = Arc::clone(&stop);
            let vsock_c = self.vsock_path.clone();
            let c_port = spec.container_port;

            let thread = thread::spawn(move || {
                accept_loop(listener, stop_c, vsock_c, ip_octets, c_port);
            });

            created.push(ForwardEntry {
                info: ActivePortForward {
                    container_id: container_id.to_owned(),
                    host_port: local_addr.port(),
                    container_ip: ip_str.clone(),
                    container_port: spec.container_port,
                    protocol: proto,
                },
                local_addr,
                stop,
                thread: Some(thread),
            });
        }

        if let Ok(mut guard) = self.entries.lock() {
            guard
                .entry(container_id.to_owned())
                .or_default()
                .extend(created);
            Ok(())
        } else {
            for entry in &mut created {
                entry.shutdown_and_join();
            }
            Err("DynamicPortManager lock poisoned".to_owned())
        }
    }

    /// Stops and removes all port forwards registered for `container_id`.
    pub fn remove_container(&self, container_id: &str) {
        let removed = if let Ok(mut guard) = self.entries.lock() {
            guard.remove(container_id)
        } else {
            None
        };
        if let Some(mut list) = removed {
            for entry in &mut list {
                entry.shutdown_and_join();
            }
        }
    }

    /// Returns a snapshot of all currently bound host port forwards.
    #[must_use]
    pub fn list_forwards(&self) -> Vec<ActivePortForward> {
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for list in guard.values() {
            for entry in list {
                out.push(entry.info.clone());
            }
        }
        out.sort_by_key(|f| f.host_port);
        out
    }

    /// Stops and removes every active port forward across all containers.
    pub fn stop_all(&self) {
        let drained: Vec<ForwardEntry> = if let Ok(mut guard) = self.entries.lock() {
            guard.drain().flat_map(|(_, v)| v).collect()
        } else {
            Vec::new()
        };
        for mut entry in drained {
            entry.shutdown_and_join();
        }
    }
}

impl Drop for DynamicPortManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn accept_loop(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    vsock_path: PathBuf,
    ip_octets: [u8; 4],
    container_port: u16,
) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((tcp_stream, _)) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let base_c = vsock_path.clone();
                thread::spawn(move || {
                    handle_connection(&base_c, tcp_stream, ip_octets, container_port);
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn handle_connection(
    vsock_path: &Path,
    tcp_stream: TcpStream,
    ip_octets: [u8; 4],
    container_port: u16,
) {
    let unix = match vsock_connect(vsock_path, GUEST_PROXY_VSOCK_PORT, Duration::from_secs(3)) {
        Ok(u) => u,
        Err(err) => {
            eprintln!(
                "port_mgr proxy connect to {}.{}.{}.{}:{container_port} failed: {err}",
                ip_octets[0], ip_octets[1], ip_octets[2], ip_octets[3]
            );
            return;
        }
    };
    let header = encode_proxy_header(ip_octets, container_port);
    if let Err(err) = unix.write_all(&header) {
        eprintln!("port_mgr failed writing 6-byte proxy header: {err}");
        return;
    }
    relay_bidirectional(tcp_stream, unix);
}

fn relay_bidirectional(tcp_stream: TcpStream, vsock_stream: UnixStream) {
    if let Err(err) = tcp_stream.set_nodelay(true) {
        eprintln!("port_mgr set_nodelay failed: {err}");
    }
    vsock_stream.set_buffer_sizes(SVM_SOCK_BUF_BYTES);
    set_tcp_buffer_sizes(&tcp_stream, SVM_SOCK_BUF_BYTES);
    let Ok(mut tcp_reader) = tcp_stream.try_clone() else {
        return;
    };
    let mut tcp_writer = tcp_stream;
    let unix_arc = Arc::new(vsock_stream);
    let unix_for_tcp = Arc::clone(&unix_arc);
    let guest_done = Arc::new(AtomicBool::new(false));
    let guest_done_tx = Arc::clone(&guest_done);

    let t_to_guest = thread::spawn(move || {
        let mut buf = vec![0u8; SVM_PORT_RELAY_BUF];
        loop {
            match tcp_reader.read(&mut buf) {
                Ok(0) => {
                    // Brief grace window so a fast guest reply/close can finish without racing
                    // an early Windows AF_UNIX SD_SEND half-close on OpenVMM hybrid vsock.
                    for _ in 0..8 {
                        if guest_done_tx.load(Ordering::Acquire) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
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
                    if !guest_done_tx.load(Ordering::Acquire) {
                        unix_for_tcp.shutdown_write();
                    }
                    break;
                }
            }
        }
    });

    let mut buf = vec![0u8; SVM_PORT_RELAY_BUF];
    loop {
        match unix_arc.recv_chunk(&mut buf) {
            Ok(0) | Err(RecvError::Wsa(_)) => {
                guest_done.store(true, Ordering::Release);
                if let Err(err) = tcp_writer.shutdown(Shutdown::Write) {
                    if err.kind() != std::io::ErrorKind::NotConnected {
                        eprintln!("port_mgr tcp shutdown write error: {err}");
                    }
                }
                break;
            }
            Ok(n) => {
                if tcp_writer.write_all(&buf[..n]).is_err() {
                    guest_done.store(true, Ordering::Release);
                    break;
                }
            }
            Err(RecvError::TimedOut) => continue,
        }
    }
    guest_done.store(true, Ordering::Release);

    if t_to_guest.join().is_err() {
        eprintln!("Warning: port_mgr relay writer thread panicked");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vmm::openvmm_rpc::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tinbox_proto::decode_proxy_header;

    #[test]
    fn forwards_tcp_with_6byte_proxy_header_and_cleans_up() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let sock_path =
            std::env::temp_dir().join(format!("tinbox_pm_test_{}_{nanos}", std::process::id()));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = thread::spawn(move || {
            let conn = listener.accept().unwrap();
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            loop {
                conn.read_exact(&mut b).unwrap();
                line.push(b[0]);
                if b[0] == b'\n' {
                    break;
                }
            }
            assert_eq!(
                String::from_utf8(line).unwrap(),
                format!("CONNECT {GUEST_PROXY_VSOCK_PORT}\n")
            );
            conn.write_all(b"OK 1234\n").unwrap();

            let mut hdr = [0u8; 6];
            conn.read_exact(&mut hdr).unwrap();
            let (ip, port) = decode_proxy_header(&hdr);
            assert_eq!(ip, [172, 20, 0, 10]);
            assert_eq!(port, 8080);

            let mut payload = [0u8; 5];
            conn.read_exact(&mut payload).unwrap();
            assert_eq!(&payload, b"hello");
            conn.write_all(b"world").unwrap();
        });

        let mgr = DynamicPortManager::new(sock_path.clone());
        mgr.add_forwards(
            "ctr-1",
            Ipv4Addr::new(172, 20, 0, 10),
            &[PortSpec {
                host_port: 0,
                container_port: 8080,
                protocol: "tcp".to_owned(),
            }],
        )
        .unwrap();
        let list = mgr.list_forwards();
        assert_eq!(list.len(), 1);
        let bound_port = list[0].host_port;

        let mut client = TcpStream::connect(("127.0.0.1", bound_port)).unwrap();
        client.write_all(b"hello").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).unwrap();
        assert_eq!(resp, b"world");

        srv.join().unwrap();
        mgr.remove_container("ctr-1");
        assert!(mgr.list_forwards().is_empty());
    }
}
