//! Compose private service mesh: deterministic virtual IP assignment, RFC 1035
//! built-in DNS `A`/`AAAA` responder for `VirtioNet`, and zero-admin host-side
//! `AF_UNIX` <-> loopback TCP relay for OpenVMM `--virtio-vsock-path`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::vmm::openvmm_rpc::{set_tcp_buffer_sizes, RecvError, UnixListener, UnixStream};

/// Default guest->host AF_VSOCK port used by OpenVMM mesh outbound forwarders.
pub const DEFAULT_MESH_VSOCK_PORT: u32 = 19900;

/// Default relay chunk size (256 KiB) for OpenVMM mesh `AF_UNIX` <-> TCP forwarding.
pub const DEFAULT_MESH_RELAY_BUF: usize = 262_144;

const MESH_SOCK_BUF_BYTES: usize = 1_048_576;

/// 6-byte all-zero `WARM` ping header sent once at guest boot to warm `virtio_vsock` rings
/// and the host `AF_UNIX` relay before user traffic arrives.
pub const MESH_WARMUP_HEADER: [u8; 6] = [0, 0, 0, 0, 0, 0];

/// `/etc/hosts` and DNS mapping entry persisted in container metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshHostMapping {
    pub ip: String,
    pub names: Vec<String>,
}

/// Outbound virtual `(ip, service_port)` -> host loopback `127.0.0.1:<target_host_port>` route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshTcpRoute {
    pub virtual_ip: String,
    pub service_port: u16,
    pub target_host_port: u16,
}

/// Builds a case-insensitive hostname -> IPv4 map from persisted host mappings.
#[must_use]
pub fn build_mesh_dns_table(hosts: &[MeshHostMapping]) -> HashMap<String, Ipv4Addr> {
    let mut table = HashMap::new();
    for entry in hosts {
        let Ok(ip) = entry.ip.parse::<Ipv4Addr>() else {
            continue;
        };
        for name in &entry.names {
            let norm = name.trim().trim_end_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                table.insert(norm, ip);
            }
        }
    }
    table
}

/// Builds a `(virtual_ip, service_port) -> host_loopback_port` lookup table.
#[must_use]
pub fn build_mesh_tcp_routes(routes: &[MeshTcpRoute]) -> HashMap<(Ipv4Addr, u16), u16> {
    let mut map = HashMap::new();
    for route in routes {
        if let Ok(ip) = route.virtual_ip.parse::<Ipv4Addr>() {
            if route.service_port > 0 && route.target_host_port > 0 {
                map.insert((ip, route.service_port), route.target_host_port);
            }
        }
    }
    map
}

/// Attempts to answer a raw UDP DNS query packet locally using `records`.
///
/// Returns `Some(reply_bytes)` when QNAME matches an entry in `records` (answering
/// `A`/`ANY` with an authoritative A record and `AAAA` with an empty `NOERROR`
/// response so musl `getaddrinfo` does not stall). Returns `None` for unknown names
/// so callers fall back to upstream DNS resolvers.
#[must_use]
pub fn try_build_dns_reply(query: &[u8], records: &HashMap<String, Ipv4Addr>) -> Option<Vec<u8>> {
    if records.is_empty() || query.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([query[2], query[3]]);
    // Must be a standard query (QR == 0, OPCODE == 0) with at least 1 question.
    if (flags & 0xF800) != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([query[4], query[5]]);
    if qdcount == 0 {
        return None;
    }

    // Parse QNAME labels starting at offset 12.
    let mut pos = 12usize;
    let mut labels: Vec<String> = Vec::new();
    loop {
        let len = usize::from(*query.get(pos)?);
        pos += 1;
        if len == 0 {
            break;
        }
        // Reject compression pointers or oversized labels in question section.
        if (len & 0xC0) != 0 || len > 63 {
            return None;
        }
        let end = pos.checked_add(len)?;
        let label_bytes = query.get(pos..end)?;
        let label = std::str::from_utf8(label_bytes).ok()?;
        labels.push(label.to_ascii_lowercase());
        pos = end;
    }

    let qtype_bytes = query.get(pos..pos + 2)?;
    let qclass_bytes = query.get(pos + 2..pos + 4)?;
    let qtype = u16::from_be_bytes([qtype_bytes[0], qtype_bytes[1]]);
    let qclass = u16::from_be_bytes([qclass_bytes[0], qclass_bytes[1]]);
    let question_end = pos + 4;

    if qclass != 1 && qclass != 255 {
        return None;
    }

    let qname = labels.join(".");
    let &ip = records.get(&qname)?;

    let rd_bit = flags & 0x0100;
    // QR=1 (0x8000), AA=1 (0x0400), RA=1 (0x0080), RCODE=0
    let resp_flags: u16 = 0x8480 | rd_bit;
    let include_a_answer = qtype == 1 || qtype == 255;
    let ancount: u16 = u16::from(include_a_answer);

    let mut reply = Vec::with_capacity(question_end + if include_a_answer { 16 } else { 0 });
    reply.extend_from_slice(&query[0..2]); // Transaction ID
    reply.extend_from_slice(&resp_flags.to_be_bytes());
    reply.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    reply.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
    reply.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    reply.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    reply.extend_from_slice(&query[12..question_end]); // Echo Question

    if include_a_answer {
        reply.extend_from_slice(&[0xC0, 0x0C]); // Name pointer to offset 12
        reply.extend_from_slice(&1u16.to_be_bytes()); // TYPE = A
        reply.extend_from_slice(&1u16.to_be_bytes()); // CLASS = IN
        reply.extend_from_slice(&30u32.to_be_bytes()); // TTL = 30s
        reply.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH = 4
        reply.extend_from_slice(&ip.octets());
    }

    Some(reply)
}

/// Computes the Windows `AF_UNIX` listener path OpenVMM `virtio_vsock::unix_relay` connects to
/// when the guest connects to `AF_VSOCK(CID=2, port=vsock_port)`.
#[must_use]
pub fn openvmm_vsock_port_path(base_path: &Path, vsock_port: u32) -> PathBuf {
    PathBuf::from(format!("{}_{vsock_port}", base_path.display()))
}

fn handle_vsock_mesh_connection(
    unix_stream: UnixStream,
    routes: &HashMap<(Ipv4Addr, u16), u16>,
    buf_size: usize,
) {
    if let Err(err) = unix_stream.set_read_timeout(Some(Duration::from_secs(3))) {
        eprintln!("mesh vsock relay timeout setup failed: {err}");
        return;
    }

    let mut hdr = [0u8; 6];
    if unix_stream.read_exact(&mut hdr).is_err() {
        return;
    }

    if hdr == MESH_WARMUP_HEADER {
        if let Err(err) = unix_stream.write_all(b"OK") {
            eprintln!("mesh vsock relay warm-up reply failed: {err}");
        }
        unix_stream.shutdown_write();
        return;
    }

    let vip = Ipv4Addr::new(hdr[0], hdr[1], hdr[2], hdr[3]);
    let svc_port = u16::from_be_bytes([hdr[4], hdr[5]]);
    let Some(&host_port) = routes.get(&(vip, svc_port)) else {
        eprintln!("mesh vsock relay denied unauthorized route {vip}:{svc_port}");
        return;
    };

    if let Err(err) = unix_stream.set_read_timeout(None) {
        eprintln!("mesh vsock relay clear timeout failed: {err}");
        return;
    }

    let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, host_port);
    let tcp_stream = match TcpStream::connect_timeout(&target.into(), Duration::from_secs(3)) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("mesh vsock relay connect 127.0.0.1:{host_port} failed: {err}");
            return;
        }
    };
    if let Err(err) = tcp_stream.set_nodelay(true) {
        eprintln!("mesh vsock relay TCP_NODELAY failed: {err}");
    }
    unix_stream.set_buffer_sizes(MESH_SOCK_BUF_BYTES);
    set_tcp_buffer_sizes(&tcp_stream, MESH_SOCK_BUF_BYTES);
    let Ok(mut tcp_reader) = tcp_stream.try_clone() else {
        return;
    };
    let mut tcp_writer = tcp_stream;
    let unix_arc = Arc::new(unix_stream);
    let unix_for_tcp = Arc::clone(&unix_arc);

    // Thread 1: Host TCP -> Guest AF_UNIX vsock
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

    // Current thread: Guest AF_UNIX vsock -> Host TCP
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
        eprintln!("Warning: mesh vsock relay writer thread panicked");
    }
}

/// Host-side Windows `AF_UNIX` listener relaying OpenVMM guest->host vsock mesh connections
/// to authorized loopback `127.0.0.1:<mesh_host_port>` endpoints.
pub struct OpenVmmMeshRelay {
    stop_flag: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    base_path: PathBuf,
    port_socket_path: PathBuf,
}

impl OpenVmmMeshRelay {
    /// Starts the `AF_UNIX` listener at `<base_path>_<vsock_port>` with default 256 KiB relay buffer.
    pub fn start(
        base_path: &Path,
        vsock_port: u32,
        routes: HashMap<(Ipv4Addr, u16), u16>,
    ) -> Result<Self, String> {
        Self::start_with_buf(base_path, vsock_port, routes, DEFAULT_MESH_RELAY_BUF)
    }

    /// Starts the `AF_UNIX` listener at `<base_path>_<vsock_port>` with a custom relay buffer size.
    pub fn start_with_buf(
        base_path: &Path,
        vsock_port: u32,
        routes: HashMap<(Ipv4Addr, u16), u16>,
        buf_size: usize,
    ) -> Result<Self, String> {
        let relay_buf = buf_size.max(4_096);
        let port_socket_path = openvmm_vsock_port_path(base_path, vsock_port);
        let listener = UnixListener::bind(&port_socket_path)?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let routes_arc = Arc::new(routes);

        let accept_thread = thread::spawn(move || {
            while !stop_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok(stream) => {
                        if stop_clone.load(Ordering::SeqCst) {
                            drop(stream);
                            break;
                        }
                        let routes_c = Arc::clone(&routes_arc);
                        thread::spawn(move || {
                            handle_vsock_mesh_connection(stream, &routes_c, relay_buf);
                        });
                    }
                    Err(err) => {
                        if !stop_clone.load(Ordering::SeqCst) {
                            eprintln!("mesh vsock accept error: {err}");
                        }
                        break;
                    }
                }
            }
        });

        Ok(Self {
            stop_flag,
            accept_thread: Some(accept_thread),
            base_path: base_path.to_path_buf(),
            port_socket_path,
        })
    }

    /// Stops the blocking accept loop cleanly via self-connect wakeup and removes socket files.
    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.accept_thread.is_some() {
            if let Ok(wake) = UnixStream::connect(&self.port_socket_path) {
                drop(wake);
            }
        }
        if let Some(handle) = self.accept_thread.take() {
            if handle.join().is_err() {
                eprintln!("Warning: OpenVMM mesh relay accept thread panicked");
            }
        }
        for path in [&self.port_socket_path, &self.base_path] {
            if path.exists() {
                if let Err(err) = std::fs::remove_file(path) {
                    eprintln!(
                        "Warning: failed removing mesh vsock socket '{}': {err}",
                        path.display()
                    );
                }
            }
        }
    }
}

impl Drop for OpenVmmMeshRelay {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn build_dns_query(txid: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&txid.to_be_bytes());
        pkt.extend_from_slice(&0x0100u16.to_be_bytes()); // RD=1
        pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        for label in name.split('.') {
            pkt.push(label.len() as u8);
            pkt.extend_from_slice(label.as_bytes());
        }
        pkt.push(0);
        pkt.extend_from_slice(&qtype.to_be_bytes());
        pkt.extend_from_slice(&1u16.to_be_bytes()); // IN
        pkt
    }

    #[test]
    fn dns_responder_answers_service_a_and_aaaa_and_ignores_unknown() {
        let hosts = vec![MeshHostMapping {
            ip: "10.89.0.10".to_owned(),
            names: vec!["backend".to_owned(), "backend.demo.local".to_owned()],
        }];
        let table = build_mesh_dns_table(&hosts);

        let q_a = build_dns_query(0xBEEF, "BACKEND.demo.local", 1);
        let resp = try_build_dns_reply(&q_a, &table).expect("expected A answer");
        assert_eq!(&resp[0..2], &0xBEEFu16.to_be_bytes());
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 1); // ANCOUNT=1
        assert_eq!(&resp[resp.len() - 4..], &[10, 89, 0, 10]);

        let q_aaaa = build_dns_query(0xCAFE, "backend", 28);
        let resp_aaaa = try_build_dns_reply(&q_aaaa, &table).expect("expected NODATA AAAA");
        assert_eq!(u16::from_be_bytes([resp_aaaa[6], resp_aaaa[7]]), 0); // ANCOUNT=0
        assert_eq!(resp_aaaa[3] & 0x0F, 0); // RCODE=NOERROR

        let q_ext = build_dns_query(0x1234, "example.com", 1);
        assert!(try_build_dns_reply(&q_ext, &table).is_none());
    }

    #[test]
    fn openvmm_mesh_relay_forwards_authorized_route_over_af_unix() {
        let tcp_srv = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();
        let backend = thread::spawn(move || {
            let (mut sock, _) = tcp_srv.accept().unwrap();
            let mut req = [0u8; 4];
            sock.read_exact(&mut req).unwrap();
            assert_eq!(&req, b"PING");
            sock.write_all(b"PONG").unwrap();
        });

        let base = std::env::temp_dir().join(format!("whpx_mesh_test_{}", std::process::id()));
        let mut routes = HashMap::new();
        routes.insert((Ipv4Addr::new(127, 0, 10, 10), 8080), tcp_port);

        let mut relay = OpenVmmMeshRelay::start(&base, DEFAULT_MESH_VSOCK_PORT, routes).unwrap();
        let sock_path = openvmm_vsock_port_path(&base, DEFAULT_MESH_VSOCK_PORT);

        // Verify 6-byte WARM ping header returns immediate b"OK" without hitting backend.
        let warm_client = UnixStream::connect(&sock_path).unwrap();
        warm_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        warm_client.write_all(&MESH_WARMUP_HEADER).unwrap();
        let mut warm_resp = [0u8; 2];
        warm_client.read_exact(&mut warm_resp).unwrap();
        assert_eq!(&warm_resp, b"OK");
        drop(warm_client);

        let client = UnixStream::connect(&sock_path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut hdr = [127u8, 0, 10, 10, 0, 0];
        hdr[4..6].copy_from_slice(&8080u16.to_be_bytes());
        client.write_all(&hdr).unwrap();
        client.write_all(b"PING").unwrap();
        client.shutdown_write();

        let mut resp = [0u8; 4];
        client.read_exact(&mut resp).unwrap();
        assert_eq!(&resp, b"PONG");
        drop(client);

        backend.join().unwrap();
        relay.stop();
        assert!(!sock_path.exists());
    }
}
