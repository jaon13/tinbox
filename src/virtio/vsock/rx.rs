//! VirtIO-vsock host socket pumping and host-to-guest RX ring serialization.

use std::io::{ErrorKind, Read};

use crate::virtio::queue::{VirtDesc, VRING_DESC_F_WRITE};
use crate::whpx::win_ffi::PageBuffer;

use super::conn::ConnState;
use super::device::VirtioVsock;
use super::protocol::VirtioVsockHdr;
use super::{
    VIRTIO_VSOCK_OP_CREDIT_REQUEST, VIRTIO_VSOCK_OP_RW, VIRTIO_VSOCK_OP_SHUTDOWN,
    VIRTIO_VSOCK_SHUTDOWN_SEND, VSOCK_HDR_SIZE,
};

impl VirtioVsock {
    pub(super) fn pump_host_sockets(&mut self) {
        let mut keys = std::mem::take(&mut self.keys_scratch);
        keys.clear();
        keys.extend(self.conns.keys().copied());
        let mut to_remove: Vec<(u32, u32, bool, u32)> = Vec::new();
        let mut scratch = std::mem::take(&mut self.rx_scratch);
        let host_buf_cap = self.host_buf_alloc as usize;

        for &key in &keys {
            self.flush_conn_guest_to_host(key);

            let mut emit_shutdown: Option<(u32, u32, u32)> = None;
            let Some(conn) = self.conns.get_mut(&key) else {
                continue;
            };
            if conn.state == ConnState::Established && !conn.host_eof && !conn.reset_needed {
                if let Some(reader) = &conn.rx_reader {
                    let (_moved, eof) = reader.drain_into(&mut conn.host_to_guest, host_buf_cap);
                    if eof {
                        conn.host_eof = true;
                    }
                } else {
                    while conn.host_to_guest.len() < host_buf_cap {
                        let cap = (host_buf_cap - conn.host_to_guest.len()).min(scratch.len());
                        match conn.stream.read(&mut scratch[..cap]) {
                            Ok(0) => {
                                conn.host_eof = true;
                                break;
                            }
                            Ok(n) => {
                                conn.host_to_guest.extend(&scratch[..n]);
                            }
                            Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => {
                                conn.host_eof = true;
                                break;
                            }
                        }
                    }
                }
            }

            if conn.reset_needed {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
                continue;
            }

            if conn.guest_shutdown_send && conn.guest_shutdown_rcv && conn.guest_to_host.is_empty()
            {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
                continue;
            }

            if conn.state == ConnState::Established
                && conn.host_eof
                && conn.host_to_guest.is_empty()
                && !conn.host_shutdown_sent
            {
                let fwd_cnt = conn.local_fwd_cnt;
                conn.last_sent_fwd_cnt = fwd_cnt;
                conn.host_shutdown_sent = true;
                emit_shutdown = Some((conn.host_port, conn.guest_port, fwd_cnt));
            }

            if conn.host_shutdown_sent && conn.guest_shutdown_send && conn.guest_to_host.is_empty()
            {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
            }

            if let Some((hp, gp, fwd_cnt)) = emit_shutdown {
                let sd_hdr = self.make_hdr(
                    hp,
                    gp,
                    VIRTIO_VSOCK_OP_SHUTDOWN,
                    0,
                    VIRTIO_VSOCK_SHUTDOWN_SEND,
                    fwd_cnt,
                );
                self.pending_ctrl.push_back(sd_hdr);
            }
        }
        self.rx_scratch = scratch;
        self.keys_scratch = keys;

        for (host_port, guest_port, send_rst, fwd_cnt) in to_remove {
            if let Some(mut conn) = self.conns.remove(&(host_port, guest_port)) {
                if conn.shutdown_and_join() {
                    self.local_stats.errors += 1;
                }
                self.local_stats.connections_closed += 1;
                if send_rst {
                    self.enqueue_rst(host_port, guest_port, fwd_cnt);
                }
            }
        }
    }

    fn write_rx_chain_slices(
        chain: &[VirtDesc],
        hdr: &VirtioVsockHdr,
        front: &[u8],
        back: &[u8],
        chunk_len: usize,
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        let hdr_bytes = hdr.to_bytes();
        let front_take = front.len().min(chunk_len);
        let back_take = chunk_len - front_take;
        let front_end = VSOCK_HDR_SIZE + front_take;
        let total_len = front_end + back_take;
        let mut written = 0usize;

        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 || desc.len == 0 {
                continue;
            }
            if written >= total_len {
                break;
            }
            let mut desc_off = 0usize;
            let desc_len = desc.len as usize;
            while desc_off < desc_len && written < total_len {
                if written < VSOCK_HDR_SIZE {
                    let take = (VSOCK_HDR_SIZE - written).min(desc_len - desc_off);
                    ram.write_at(
                        desc.addr as usize + desc_off,
                        &hdr_bytes[written..written + take],
                    )?;
                    written += take;
                    desc_off += take;
                } else if written < front_end {
                    let p_off = written - VSOCK_HDR_SIZE;
                    let take = (front_take - p_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &front[p_off..p_off + take])?;
                    written += take;
                    desc_off += take;
                } else {
                    let p_off = written - front_end;
                    let take = (back_take - p_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &back[p_off..p_off + take])?;
                    written += take;
                    desc_off += take;
                }
            }
        }

        if written != total_len {
            return Err(format!(
                "vsock RX chain too small: wrote {written}/{total_len} bytes"
            ));
        }
        Ok(written as u32)
    }

    fn write_rx_chain(
        chain: &[VirtDesc],
        hdr: &VirtioVsockHdr,
        payload: &[u8],
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        Self::write_rx_chain_slices(chain, hdr, payload, &[], payload.len(), ram)
    }

    fn chain_write_capacity(chain: &[VirtDesc]) -> usize {
        chain
            .iter()
            .filter(|d| (d.flags & VRING_DESC_F_WRITE) != 0)
            .map(|d| d.len as usize)
            .sum()
    }

    pub(super) fn flush_rx_queue(&mut self, ram: &mut PageBuffer) -> bool {
        if !self.transport.queues[0].ready {
            return false;
        }
        let mut pushed_any = false;
        let mut chain = std::mem::take(&mut self.chain_scratch);

        // 1. Drain control packets first (REQUEST, RST, SHUTDOWN, CREDIT_UPDATE/REQUEST).
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
            let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some(head) = popped else {
                break;
            };
            self.pending_ctrl.pop_front();
            match Self::write_rx_chain(&chain, &ctrl_hdr, &[], ram) {
                Ok(written) => {
                    if self.transport.queues[0]
                        .push_used(ram, head, written)
                        .is_err()
                    {
                        self.local_stats.errors += 1;
                    } else {
                        self.local_stats.rx_packets += 1;
                        pushed_any = true;
                    }
                }
                Err(_) => {
                    self.local_stats.errors += 1;
                    if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                        self.local_stats.errors += 1;
                    }
                }
            }
        }

        // 2. Drain host->guest stream data across Established connections.
        let mut keys = std::mem::take(&mut self.keys_scratch);
        keys.clear();
        keys.extend(self.conns.keys().copied());
        for &key in &keys {
            loop {
                let (can_send, avail_credit, pending_len, need_credit_req, fwd_cnt) = {
                    let Some(conn) = self.conns.get(&key) else {
                        break;
                    };
                    if conn.state != ConnState::Established || conn.host_to_guest.is_empty() {
                        break;
                    }
                    let avail = conn.peer_credit_avail();
                    (
                        avail > 0,
                        avail as usize,
                        conn.host_to_guest.len(),
                        avail == 0 && !conn.credit_requested,
                        conn.local_fwd_cnt,
                    )
                };

                if !can_send {
                    if need_credit_req {
                        if let Some(conn) = self.conns.get_mut(&key) {
                            conn.credit_requested = true;
                            conn.last_sent_fwd_cnt = fwd_cnt;
                        }
                        let cr_hdr = self.make_hdr(
                            key.0,
                            key.1,
                            VIRTIO_VSOCK_OP_CREDIT_REQUEST,
                            0,
                            0,
                            fwd_cnt,
                        );
                        self.pending_ctrl.push_back(cr_hdr);
                    }
                    break;
                }

                let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                    Ok(v) => v,
                    Err(_) => {
                        self.local_stats.errors += 1;
                        break;
                    }
                };
                let Some(head) = popped else {
                    break;
                };
                let max_payload = Self::chain_write_capacity(&chain).saturating_sub(VSOCK_HDR_SIZE);
                if max_payload == 0 {
                    self.local_stats.errors += 1;
                    if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                        self.local_stats.errors += 1;
                    }
                    continue;
                }
                let chunk_len = pending_len.min(avail_credit).min(max_payload);
                let buf_alloc = self.host_buf_alloc;
                let write_res = if let Some(conn) = self.conns.get_mut(&key) {
                    let rw_hdr = VirtioVsockHdr::host_to_guest_with_alloc(
                        self.guest_cid,
                        key.0,
                        key.1,
                        VIRTIO_VSOCK_OP_RW,
                        chunk_len as u32,
                        0,
                        conn.local_fwd_cnt,
                        buf_alloc,
                    );
                    let res = {
                        let (front, back) = conn.host_to_guest.as_slices();
                        Self::write_rx_chain_slices(&chain, &rw_hdr, front, back, chunk_len, ram)
                    };
                    conn.host_to_guest.drain(..chunk_len);
                    conn.tx_cnt = conn.tx_cnt.wrapping_add(chunk_len as u32);
                    conn.last_sent_fwd_cnt = conn.local_fwd_cnt;
                    res
                } else {
                    Err("vsock connection vanished".to_owned())
                };

                match write_res {
                    Ok(written) => {
                        if self.transport.queues[0]
                            .push_used(ram, head, written)
                            .is_err()
                        {
                            self.local_stats.errors += 1;
                        } else {
                            self.local_stats.rx_packets += 1;
                            self.local_stats.bytes_host_to_guest += chunk_len as u64;
                            pushed_any = true;
                        }
                    }
                    Err(_) => {
                        self.local_stats.errors += 1;
                        if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                            self.local_stats.errors += 1;
                        }
                    }
                }
            }
        }
        self.keys_scratch = keys;

        // 3. Flush any newly queued CREDIT_REQUEST / SHUTDOWN packets immediately.
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
            let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => break,
            };
            let Some(head) = popped else {
                break;
            };
            self.pending_ctrl.pop_front();
            match Self::write_rx_chain(&chain, &ctrl_hdr, &[], ram) {
                Ok(written) => {
                    if self.transport.queues[0]
                        .push_used(ram, head, written)
                        .is_ok()
                    {
                        self.local_stats.rx_packets += 1;
                        pushed_any = true;
                    } else {
                        self.local_stats.errors += 1;
                    }
                }
                Err(_) => {
                    self.local_stats.errors += 1;
                    if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                        self.local_stats.errors += 1;
                    }
                }
            }
        }
        self.chain_scratch = chain;

        pushed_any
    }
}
