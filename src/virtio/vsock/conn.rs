//! Per-connection state and credit accounting for VirtIO-vsock streams.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;

use super::async_rx::AsyncTcpRx;
use super::protocol::VirtioVsockHdr;

pub(super) struct AcceptedConn {
    pub(super) guest_port: u16,
    pub(super) stream: TcpStream,
}

pub(super) struct ListenerHandle {
    pub(super) local_addr: SocketAddr,
    pub(super) stop: Arc<AtomicBool>,
    pub(super) thread: Option<thread::JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConnState {
    Connecting,
    Established,
}

pub(super) struct VsockConn {
    pub(super) host_port: u32,
    pub(super) guest_port: u32,
    pub(super) state: ConnState,
    pub(super) stream: TcpStream,
    pub(super) rx_reader: Option<AsyncTcpRx>,
    pub(super) host_to_guest: VecDeque<u8>,
    pub(super) guest_to_host: VecDeque<u8>,
    pub(super) peer_buf_alloc: u32,
    pub(super) peer_fwd_cnt: u32,
    pub(super) tx_cnt: u32,
    pub(super) local_fwd_cnt: u32,
    pub(super) last_sent_fwd_cnt: u32,
    pub(super) credit_requested: bool,
    pub(super) host_eof: bool,
    pub(super) host_shutdown_sent: bool,
    pub(super) guest_shutdown_send: bool,
    pub(super) guest_shutdown_rcv: bool,
    pub(super) host_write_shutdown_done: bool,
    pub(super) reset_needed: bool,
}

impl VsockConn {
    pub(super) fn new(host_port: u32, guest_port: u32, stream: TcpStream) -> Self {
        Self {
            host_port,
            guest_port,
            state: ConnState::Connecting,
            stream,
            rx_reader: None,
            host_to_guest: VecDeque::new(),
            guest_to_host: VecDeque::new(),
            peer_buf_alloc: 0,
            peer_fwd_cnt: 0,
            tx_cnt: 0,
            local_fwd_cnt: 0,
            last_sent_fwd_cnt: 0,
            credit_requested: false,
            host_eof: false,
            host_shutdown_sent: false,
            guest_shutdown_send: false,
            guest_shutdown_rcv: false,
            host_write_shutdown_done: false,
            reset_needed: false,
        }
    }

    pub(super) fn shutdown_and_join(&mut self) -> bool {
        let mut had_err = false;
        if let Err(err) = self.stream.shutdown(Shutdown::Both) {
            if err.kind() != ErrorKind::NotConnected {
                had_err = true;
            }
        }
        if let Some(mut reader) = self.rx_reader.take() {
            reader.stop();
        }
        had_err
    }

    pub(super) fn peer_credit_avail(&self) -> u32 {
        let in_flight = self.tx_cnt.wrapping_sub(self.peer_fwd_cnt);
        self.peer_buf_alloc.saturating_sub(in_flight)
    }

    pub(super) fn update_peer_credit(&mut self, hdr: &VirtioVsockHdr) {
        self.peer_buf_alloc = hdr.buf_alloc;
        self.peer_fwd_cnt = hdr.fwd_cnt;
        if self.peer_credit_avail() > 0 {
            self.credit_requested = false;
        }
    }
}
