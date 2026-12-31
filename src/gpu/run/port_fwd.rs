//! Host TCP to guest `AF_HYPERV` proxy port forwarding for GPU-PV containers.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tinbox_proto::{encode_proxy_header, GUEST_PROXY_VSOCK_PORT};

use super::super::hvsock::connect_hvsock;
use crate::virtio::vsock::PortForwardRule;

const RELAY_BUF_SIZE: usize = 64 * 1024;

pub(super) struct GpuPortForwardGuard {
    entries: Vec<(SocketAddr, Arc<AtomicBool>, Option<JoinHandle<()>>)>,
}

impl GpuPortForwardGuard {
    pub(super) fn start(
        runtime_id: &str,
        container_ip: Ipv4Addr,
        rules: &[PortForwardRule],
    ) -> Result<Self, String> {
        let mut entries = Vec::with_capacity(rules.len());
        let ip_octets = container_ip.octets();
        for rule in rules {
            let listener = TcpListener::bind(("127.0.0.1", rule.host_port)).map_err(|e| {
                format!(
                    "Failed binding GPU port forward 127.0.0.1:{}: {e}",
                    rule.host_port
                )
            })?;
            let local_addr = listener
                .local_addr()
                .map_err(|e| format!("Failed reading bound port addr: {e}"))?;
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let rt_id = runtime_id.to_owned();
            let guest_port = rule.guest_port;
            let handle = thread::spawn(move || {
                for incoming in listener.incoming() {
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(tcp) = incoming else {
                        continue;
                    };
                    let rt_conn = rt_id.clone();
                    let _relay = thread::spawn(move || {
                        relay_tcp_to_hvsock(tcp, &rt_conn, ip_octets, guest_port);
                    });
                }
            });
            entries.push((local_addr, stop, Some(handle)));
        }
        Ok(Self { entries })
    }
}

impl Drop for GpuPortForwardGuard {
    fn drop(&mut self) {
        for (addr, stop, handle) in &mut self.entries {
            stop.store(true, Ordering::SeqCst);
            if let Err(e) = TcpStream::connect_timeout(addr, Duration::from_millis(120)) {
                if e.kind() != std::io::ErrorKind::ConnectionRefused {
                    eprintln!("[gpu-run] port forward wake {addr}: {e}");
                }
            }
            if let Some(h) = handle.take() {
                if h.join().is_err() {
                    eprintln!("[gpu-run] port forward thread panicked for {addr}");
                }
            }
        }
    }
}

fn relay_tcp_to_hvsock(
    mut tcp_rd: TcpStream,
    runtime_id: &str,
    ip_octets: [u8; 4],
    guest_port: u16,
) {
    let Ok(hvs) = connect_hvsock(runtime_id, GUEST_PROXY_VSOCK_PORT, Duration::from_secs(5)) else {
        return;
    };
    let hdr = encode_proxy_header(ip_octets, guest_port);
    if hvs.write_all_raw(&hdr).is_err() {
        return;
    }
    let Ok(mut tcp_wr) = tcp_rd.try_clone() else {
        return;
    };
    let hvs = Arc::new(hvs);
    let hvs_in = Arc::clone(&hvs);
    let t_up = thread::spawn(move || {
        let mut buf = [0u8; RELAY_BUF_SIZE];
        loop {
            match tcp_rd.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if hvs_in.write_all_raw(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        hvs_in.shutdown_both();
    });
    let mut buf = [0u8; RELAY_BUF_SIZE];
    loop {
        match hvs.read_raw(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tcp_wr.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _sh = tcp_wr.shutdown(Shutdown::Both);
    hvs.shutdown_both();
    if t_up.join().is_err() {
        eprintln!("[gpu-run] tcp->hvsock relay thread panicked");
    }
}
