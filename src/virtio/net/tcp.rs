//! TCP NAT session table, async host connects, and bidirectional `smoltcp` forwarding.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpStream};
use std::sync::mpsc;
use std::thread;

use smoltcp::iface::SocketHandle;
use smoltcp::socket::tcp;
use smoltcp::wire::{IpAddress, IpListenEndpoint};

use crate::vmm::openvmm_rpc::set_tcp_buffer_sizes;

use super::nat::UserspaceNat;
use super::tcp_rx::AsyncNetTcpRx;
use super::{NetStats, GATEWAY_IP, MAX_TCP_SESSIONS, TCP_CONNECT_TIMEOUT, TCP_SOCKET_BUF_FAST};

pub(super) enum HostTcpState {
    Connecting(mpsc::Receiver<Result<TcpStream, String>>),
    Connected(TcpStream),
    Failed,
}

pub(super) struct TcpNatSession {
    pub(super) handle: SocketHandle,
    pub(super) guest_ep: (Ipv4Addr, u16),
    pub(super) remote_ep: (Ipv4Addr, u16),
    pub(super) host_state: HostTcpState,
    pub(super) rx_reader: Option<AsyncNetTcpRx>,
    pub(super) to_host_buf: VecDeque<u8>,
    pub(super) to_guest_buf: VecDeque<u8>,
    pub(super) host_eof: bool,
    pub(super) guest_closed_write: bool,
    pub(super) abort_issued: bool,
}

impl TcpNatSession {
    pub(super) fn shutdown_and_join(&mut self) {
        if let HostTcpState::Connected(stream) = &self.host_state {
            if let Err(err) = stream.shutdown(Shutdown::Both) {
                if err.kind() != ErrorKind::NotConnected {
                    eprintln!("virtio-net TCP shutdown during drop: {err}");
                }
            }
        }
        if let Some(mut reader) = self.rx_reader.take() {
            reader.stop();
        }
    }
}

impl Drop for TcpNatSession {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

impl UserspaceNat {
    pub(super) fn maybe_spawn_tcp_session(
        &mut self,
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        l4: &[u8],
        stats: &mut NetStats,
    ) {
        if l4.len() < 20 {
            return;
        }
        let src_port = u16::from_be_bytes([l4[0], l4[1]]);
        let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
        let flags = l4[13];
        let is_pure_syn = (flags & 0x02) != 0 && (flags & 0x10) == 0;
        if !is_pure_syn {
            return;
        }
        if self
            .tcp_sessions
            .iter()
            .any(|s| s.guest_ep == (src_ip, src_port) && s.remote_ep == (dst_ip, dst_port))
        {
            return;
        }
        if self.tcp_sessions.len() >= MAX_TCP_SESSIONS {
            stats.errors += 1;
            return;
        }

        let rx_buf = tcp::SocketBuffer::new(vec![0u8; self.tcp_buf_size]);
        let tx_buf = tcp::SocketBuffer::new(vec![0u8; self.tcp_buf_size]);
        let mut sock = tcp::Socket::new(rx_buf, tx_buf);
        if self.tuning.fast_path {
            sock.set_ack_delay(None);
            sock.set_nagle_enabled(false);
        }
        let listen_ep = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(dst_ip)),
            port: dst_port,
        };
        if sock.listen(listen_ep).is_err() {
            stats.errors += 1;
            return;
        }
        let handle = self.sockets.add(sock);

        let host_target = if let Some(&mesh_port) = self.mesh_tcp_routes.get(&(dst_ip, dst_port)) {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, mesh_port)
        } else if dst_ip == GATEWAY_IP {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, dst_port)
        } else {
            SocketAddrV4::new(dst_ip, dst_port)
        };
        let (tx, rx) = mpsc::channel::<Result<TcpStream, String>>();
        let waker = self.waker.clone();
        let fast_path = self.tuning.fast_path;
        thread::spawn(move || {
            let res = TcpStream::connect_timeout(&host_target.into(), TCP_CONNECT_TIMEOUT)
                .map_err(|e| e.to_string())
                .and_then(|stream| {
                    stream.set_nodelay(true).map_err(|e| e.to_string())?;
                    if fast_path {
                        set_tcp_buffer_sizes(&stream, TCP_SOCKET_BUF_FAST);
                    }
                    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
                    Ok(stream)
                });
            let _sent = tx.send(res);
            waker.wake();
        });

        stats.tcp_sessions_opened += 1;
        self.tcp_sessions.push(TcpNatSession {
            handle,
            guest_ep: (src_ip, src_port),
            remote_ep: (dst_ip, dst_port),
            host_state: HostTcpState::Connecting(rx),
            rx_reader: None,
            to_host_buf: VecDeque::new(),
            to_guest_buf: VecDeque::new(),
            host_eof: false,
            guest_closed_write: false,
            abort_issued: false,
        });
    }

    pub(super) fn poll_tcp_sessions(&mut self, stats: &mut NetStats) -> bool {
        let fast = self.tuning.fast_path;
        let tcp_buf_cap = self.tcp_buf_size;
        let waker = self.waker.clone();
        let mut scratch = std::mem::take(&mut self.poll_scratch);
        let mut finished_indices: Vec<usize> = Vec::new();
        let mut moved_any = false;

        for (idx, sess) in self.tcp_sessions.iter_mut().enumerate() {
            // 1. Check async TCP connect completion
            if let HostTcpState::Connecting(rx) = &sess.host_state {
                match rx.try_recv() {
                    Ok(Ok(stream)) => {
                        if fast && sess.rx_reader.is_none() {
                            if let Ok(cloned) = stream.try_clone() {
                                sess.rx_reader =
                                    Some(AsyncNetTcpRx::spawn(cloned, tcp_buf_cap, waker.clone()));
                            }
                        }
                        sess.host_state = HostTcpState::Connected(stream);
                        stats.tcp_sessions_established += 1;
                    }
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                        sess.host_state = HostTcpState::Failed;
                        stats.tcp_connect_errors += 1;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            let sock = self.sockets.get_mut::<tcp::Socket<'_>>(sess.handle);

            if matches!(sess.host_state, HostTcpState::Failed) {
                if !sess.abort_issued {
                    sock.abort();
                    sess.abort_issued = true;
                }
                if sock.state() == tcp::State::Closed {
                    finished_indices.push(idx);
                }
                continue;
            }

            if let HostTcpState::Connected(stream) = &mut sess.host_state {
                // Guest -> Host (direct write fast-path avoids intermediate VecDeque copy)
                if fast && sess.to_host_buf.is_empty() {
                    while sock.can_recv() {
                        let mut broke = false;
                        let recv_res = sock.recv(|data| match stream.write(data) {
                            Ok(0) => {
                                broke = true;
                                (0, 0)
                            }
                            Ok(n) => (n, n),
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                broke = true;
                                (0, 0)
                            }
                            Err(err) if err.kind() == ErrorKind::Interrupted => (0, 0),
                            Err(_) => {
                                broke = true;
                                (0, usize::MAX)
                            }
                        });
                        match recv_res {
                            Ok(usize::MAX) => {
                                sock.abort();
                                break;
                            }
                            Ok(0) | Err(_) if broke => break,
                            Ok(0) | Err(_) => break,
                            Ok(_) if broke => break,
                            Ok(_) => {}
                        }
                    }
                }
                while sock.can_recv() && sess.to_host_buf.len() < tcp_buf_cap {
                    let cap = tcp_buf_cap - sess.to_host_buf.len();
                    let recv_res = sock.recv(|data| {
                        let take = data.len().min(cap);
                        sess.to_host_buf.extend(&data[..take]);
                        (take, take)
                    });
                    match recv_res {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                while !sess.to_host_buf.is_empty() {
                    let (front, _) = sess.to_host_buf.as_slices();
                    if front.is_empty() {
                        sess.to_host_buf.make_contiguous();
                        continue;
                    }
                    match stream.write(front) {
                        Ok(0) => {
                            sock.abort();
                            break;
                        }
                        Ok(n) => {
                            sess.to_host_buf.drain(..n);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            sock.abort();
                            break;
                        }
                    }
                }
                if sock.state() == tcp::State::CloseWait
                    && sess.to_host_buf.is_empty()
                    && !sess.guest_closed_write
                {
                    let _sd = stream.shutdown(Shutdown::Write);
                    sess.guest_closed_write = true;
                }

                // Host -> Guest (event-driven reader thread when fast_path is active)
                if let Some(reader) = &sess.rx_reader {
                    if !sess.host_eof {
                        let (sent, eof) = reader.drain_into_socket(sock);
                        if sent > 0 {
                            moved_any = true;
                        }
                        if eof {
                            sess.host_eof = true;
                        }
                    }
                } else {
                    if fast && !sess.host_eof && sess.to_guest_buf.is_empty() {
                        while sock.can_send() {
                            let mut eof = false;
                            let mut stop = false;
                            let send_res = sock.send(|buf| match stream.read(buf) {
                                Ok(0) => {
                                    eof = true;
                                    stop = true;
                                    (0, 0)
                                }
                                Ok(n) => (n, n),
                                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                    stop = true;
                                    (0, 0)
                                }
                                Err(err) if err.kind() == ErrorKind::Interrupted => (0, 0),
                                Err(_) => {
                                    eof = true;
                                    stop = true;
                                    (0, 0)
                                }
                            });
                            if eof {
                                sess.host_eof = true;
                            }
                            if matches!(send_res, Ok(n) if n > 0) {
                                moved_any = true;
                            }
                            if stop || !matches!(send_res, Ok(n) if n > 0) {
                                break;
                            }
                        }
                    }
                    if !sess.host_eof {
                        while sess.to_guest_buf.len() < tcp_buf_cap {
                            let cap = (tcp_buf_cap - sess.to_guest_buf.len()).min(scratch.len());
                            match stream.read(&mut scratch[..cap]) {
                                Ok(0) => {
                                    sess.host_eof = true;
                                    break;
                                }
                                Ok(n) => {
                                    sess.to_guest_buf.extend(&scratch[..n]);
                                    moved_any = true;
                                }
                                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                                Err(_) => {
                                    sess.host_eof = true;
                                    break;
                                }
                            }
                        }
                    }
                    while sock.can_send() && !sess.to_guest_buf.is_empty() {
                        let (front, _) = sess.to_guest_buf.as_slices();
                        if front.is_empty() {
                            sess.to_guest_buf.make_contiguous();
                            continue;
                        }
                        match sock.send_slice(front) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                sess.to_guest_buf.drain(..n);
                                moved_any = true;
                            }
                        }
                    }
                }
                if sess.host_eof
                    && sess.to_guest_buf.is_empty()
                    && matches!(
                        sock.state(),
                        tcp::State::Established | tcp::State::CloseWait
                    )
                {
                    sock.close();
                }
            }

            if sock.state() == tcp::State::Closed {
                finished_indices.push(idx);
            }
        }

        self.poll_scratch = scratch;
        for idx in finished_indices.into_iter().rev() {
            let mut sess = self.tcp_sessions.remove(idx);
            sess.shutdown_and_join();
            self.sockets.remove(sess.handle);
            stats.tcp_sessions_closed += 1;
        }
        moved_any
    }
}
