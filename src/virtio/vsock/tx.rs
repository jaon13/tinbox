//! VirtIO-vsock guest-to-host TX ring processing and control dispatch.

use std::io::{ErrorKind, Write};
use std::net::Shutdown;

use crate::virtio::queue::{VirtDesc, VRING_DESC_F_WRITE};
use crate::whpx::win_ffi::PageBuffer;

use super::async_rx::AsyncTcpRx;
use super::conn::{ConnState, VsockConn};
use super::device::VirtioVsock;
use super::protocol::VirtioVsockHdr;
use super::{
    VsockStats, VIRTIO_VSOCK_OP_CREDIT_REQUEST, VIRTIO_VSOCK_OP_CREDIT_UPDATE,
    VIRTIO_VSOCK_OP_REQUEST, VIRTIO_VSOCK_OP_RESPONSE, VIRTIO_VSOCK_OP_RST, VIRTIO_VSOCK_OP_RW,
    VIRTIO_VSOCK_OP_SHUTDOWN, VIRTIO_VSOCK_SHUTDOWN_RCV, VIRTIO_VSOCK_SHUTDOWN_SEND,
    VSOCK_HDR_SIZE,
};

impl VirtioVsock {
    pub(super) fn process_tx_queue(&mut self, ram: &mut PageBuffer) -> bool {
        let mut processed_any = false;
        let mut chain = std::mem::take(&mut self.chain_scratch);
        loop {
            let popped = match self.transport.queues[1].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some(head) = popped else {
                break;
            };
            self.handle_tx_chain(&chain, ram);
            if self.transport.queues[1].push_used(ram, head, 0).is_err() {
                self.local_stats.errors += 1;
            }
            processed_any = true;
        }
        self.chain_scratch = chain;
        processed_any
    }

    fn handle_tx_chain(&mut self, chain: &[VirtDesc], ram: &PageBuffer) {
        self.tx_scratch.clear();
        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 && desc.len > 0 {
                let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) else {
                    self.local_stats.errors += 1;
                    return;
                };
                self.tx_scratch.extend_from_slice(slice);
            }
        }
        let Some(hdr) = VirtioVsockHdr::from_bytes(&self.tx_scratch) else {
            self.local_stats.errors += 1;
            return;
        };
        let payload_len =
            (hdr.len as usize).min(self.tx_scratch.len().saturating_sub(VSOCK_HDR_SIZE));
        let payload_end = VSOCK_HDR_SIZE + payload_len;
        self.local_stats.tx_packets += 1;

        let key = (hdr.dst_port, hdr.src_port);
        match hdr.op {
            VIRTIO_VSOCK_OP_RESPONSE => {
                let waker = self.waker.clone();
                let fast = self.fast_path;
                let cap = self.host_buf_alloc as usize;
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if conn.state == ConnState::Connecting {
                        conn.state = ConnState::Established;
                        self.local_stats.connections_established += 1;
                        if fast && conn.rx_reader.is_none() {
                            if let Ok(cloned) = conn.stream.try_clone() {
                                conn.rx_reader = Some(AsyncTcpRx::spawn(cloned, cap, waker));
                            }
                        }
                    }
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_RW => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if payload_len > 0 {
                        let mut rem = &self.tx_scratch[VSOCK_HDR_SIZE..payload_end];
                        if conn.guest_to_host.is_empty() {
                            while !rem.is_empty() {
                                match conn.stream.write(rem) {
                                    Ok(0) => {
                                        conn.reset_needed = true;
                                        break;
                                    }
                                    Ok(n) => {
                                        rem = &rem[n..];
                                        conn.local_fwd_cnt =
                                            conn.local_fwd_cnt.wrapping_add(n as u32);
                                        self.local_stats.bytes_guest_to_host += n as u64;
                                    }
                                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                                    Err(_) => {
                                        conn.reset_needed = true;
                                        break;
                                    }
                                }
                            }
                        }
                        if !rem.is_empty() && !conn.reset_needed {
                            conn.guest_to_host.extend(rem);
                        }
                    }
                    self.flush_conn_guest_to_host(key);
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_UPDATE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_REQUEST => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    let fwd_cnt = conn.local_fwd_cnt;
                    conn.last_sent_fwd_cnt = fwd_cnt;
                    let hdr_out =
                        self.make_hdr(key.0, key.1, VIRTIO_VSOCK_OP_CREDIT_UPDATE, 0, 0, fwd_cnt);
                    self.pending_ctrl.push_back(hdr_out);
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_SHUTDOWN => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if (hdr.flags & VIRTIO_VSOCK_SHUTDOWN_SEND) != 0 {
                        conn.guest_shutdown_send = true;
                    }
                    if (hdr.flags & VIRTIO_VSOCK_SHUTDOWN_RCV) != 0 {
                        conn.guest_shutdown_rcv = true;
                    }
                    self.flush_conn_guest_to_host(key);
                }
            }
            VIRTIO_VSOCK_OP_RST => {
                self.local_stats.rst_received += 1;
                if let Some(mut conn) = self.conns.remove(&key) {
                    Self::drain_remaining_to_stream(&mut conn, &mut self.local_stats);
                    if conn.shutdown_and_join() {
                        self.local_stats.errors += 1;
                    }
                    self.local_stats.connections_closed += 1;
                }
            }
            VIRTIO_VSOCK_OP_REQUEST => {
                // Guest-initiated connections to host CID 2 are not exposed; reject immediately.
                self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
            }
            _ => {}
        }
    }

    pub(super) fn enqueue_rst(&mut self, host_port: u32, guest_port: u32, fwd_cnt: u32) {
        self.local_stats.rst_sent += 1;
        let hdr = self.make_hdr(host_port, guest_port, VIRTIO_VSOCK_OP_RST, 0, 0, fwd_cnt);
        self.pending_ctrl.push_back(hdr);
    }

    fn drain_remaining_to_stream(conn: &mut VsockConn, stats: &mut VsockStats) {
        while !conn.guest_to_host.is_empty() {
            let (front, _) = conn.guest_to_host.as_slices();
            if front.is_empty() {
                conn.guest_to_host.make_contiguous();
                continue;
            }
            match conn.stream.write(front) {
                Ok(0) => {
                    conn.reset_needed = true;
                    break;
                }
                Ok(n) => {
                    conn.guest_to_host.drain(..n);
                    conn.local_fwd_cnt = conn.local_fwd_cnt.wrapping_add(n as u32);
                    stats.bytes_guest_to_host += n as u64;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    conn.reset_needed = true;
                    break;
                }
            }
        }
    }

    pub(super) fn flush_conn_guest_to_host(&mut self, key: (u32, u32)) {
        let Some(conn) = self.conns.get_mut(&key) else {
            return;
        };
        Self::drain_remaining_to_stream(conn, &mut self.local_stats);

        let delta = conn.local_fwd_cnt.wrapping_sub(conn.last_sent_fwd_cnt);
        let credit_threshold = self.credit_threshold;
        if delta >= credit_threshold && !conn.reset_needed && !conn.guest_shutdown_send {
            let fwd_cnt = conn.local_fwd_cnt;
            conn.last_sent_fwd_cnt = fwd_cnt;
            let buf_alloc = self.host_buf_alloc;
            self.pending_ctrl
                .push_back(VirtioVsockHdr::host_to_guest_with_alloc(
                    self.guest_cid,
                    conn.host_port,
                    conn.guest_port,
                    VIRTIO_VSOCK_OP_CREDIT_UPDATE,
                    0,
                    0,
                    fwd_cnt,
                    buf_alloc,
                ));
        }

        if conn.guest_shutdown_send
            && conn.guest_to_host.is_empty()
            && !conn.host_write_shutdown_done
        {
            if let Err(err) = conn.stream.shutdown(Shutdown::Write) {
                if err.kind() != ErrorKind::NotConnected {
                    conn.reset_needed = true;
                }
            }
            conn.host_write_shutdown_done = true;
        }
    }
}
