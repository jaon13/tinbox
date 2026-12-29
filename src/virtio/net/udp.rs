//! UDP NAT session table and DNS forwarding (mesh local replies + upstream fallback).

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Instant;

use super::nat::UserspaceNat;
use super::{
    NetStats, DNS_FALLBACK_DELAY, DNS_IP, GATEWAY_IP, GUEST_IP, MAX_UDP_SESSIONS, UDP_IDLE_TIMEOUT,
    UPSTREAM_DNS_FALLBACK, UPSTREAM_DNS_PRIMARY,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct UdpNatKey {
    pub(super) guest_src_port: u16,
    pub(super) orig_dst_ip: Ipv4Addr,
    pub(super) orig_dst_port: u16,
}

pub(super) struct UdpNatSession {
    socket: UdpSocket,
    is_dns: bool,
    last_query: Vec<u8>,
    retried_fallback: bool,
    replied: bool,
    last_activity: Instant,
}

impl UserspaceNat {
    pub(super) fn handle_guest_udp(
        &mut self,
        _src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        l4: &[u8],
        stats: &mut NetStats,
    ) {
        if l4.len() < 8 {
            return;
        }
        let src_port = u16::from_be_bytes([l4[0], l4[1]]);
        let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
        let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]]));
        if udp_len < 8 || udp_len > l4.len() {
            return;
        }
        let payload = &l4[8..udp_len];
        let key = UdpNatKey {
            guest_src_port: src_port,
            orig_dst_ip: dst_ip,
            orig_dst_port: dst_port,
        };
        let is_dns = dst_ip == DNS_IP && dst_port == 53;
        if is_dns {
            if let Some(reply) = crate::mesh::try_build_dns_reply(payload, &self.mesh_dns) {
                stats.dns_queries += 1;
                stats.dns_replies += 1;
                if let Some(frame) =
                    self.build_udp_reply_frame(DNS_IP, 53, GUEST_IP, src_port, &reply)
                {
                    self.phy.tx_queue.push_back(frame);
                }
                return;
            }
        }
        let target = if is_dns {
            UPSTREAM_DNS_PRIMARY
        } else if dst_ip == GATEWAY_IP {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, dst_port)
        } else {
            SocketAddrV4::new(dst_ip, dst_port)
        };

        if !self.udp_sessions.contains_key(&key) {
            if self.udp_sessions.len() >= MAX_UDP_SESSIONS {
                self.prune_oldest_udp();
            }
            let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
                stats.errors += 1;
                return;
            };
            if sock.set_nonblocking(true).is_err() {
                stats.errors += 1;
                return;
            }
            self.udp_sessions.insert(
                key,
                UdpNatSession {
                    socket: sock,
                    is_dns,
                    last_query: Vec::new(),
                    retried_fallback: false,
                    replied: false,
                    last_activity: Instant::now(),
                },
            );
        }

        if let Some(sess) = self.udp_sessions.get_mut(&key) {
            sess.last_activity = Instant::now();
            sess.replied = false;
            sess.retried_fallback = false;
            if is_dns {
                sess.last_query = payload.to_vec();
                stats.dns_queries += 1;
            }
            match sess.socket.send_to(payload, target) {
                Ok(_) => {
                    stats.udp_nat_tx += 1;
                }
                Err(_) => {
                    if is_dns {
                        if sess.socket.send_to(payload, UPSTREAM_DNS_FALLBACK).is_ok() {
                            sess.retried_fallback = true;
                            stats.udp_nat_tx += 1;
                        } else {
                            stats.errors += 1;
                        }
                    } else {
                        stats.errors += 1;
                    }
                }
            }
        }
    }

    fn prune_oldest_udp(&mut self) {
        let oldest = self
            .udp_sessions
            .iter()
            .min_by_key(|(_, s)| s.last_activity)
            .map(|(k, _)| *k);
        if let Some(k) = oldest {
            self.udp_sessions.remove(&k);
        }
    }

    pub(super) fn poll_udp_sessions(&mut self, stats: &mut NetStats) {
        let mut recv_buf = [0u8; 2048];
        let mut replies: Vec<(UdpNatKey, Vec<u8>)> = Vec::new();
        let now = Instant::now();

        for (&key, sess) in &mut self.udp_sessions {
            loop {
                match sess.socket.recv_from(&mut recv_buf) {
                    Ok((n, _peer)) => {
                        sess.last_activity = now;
                        sess.replied = true;
                        stats.udp_nat_rx += 1;
                        if sess.is_dns {
                            stats.dns_replies += 1;
                        }
                        replies.push((key, recv_buf[..n].to_vec()));
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }

            if sess.is_dns
                && !sess.replied
                && !sess.retried_fallback
                && !sess.last_query.is_empty()
                && now.duration_since(sess.last_activity) >= DNS_FALLBACK_DELAY
            {
                sess.retried_fallback = true;
                if sess
                    .socket
                    .send_to(&sess.last_query, UPSTREAM_DNS_FALLBACK)
                    .is_ok()
                {
                    stats.udp_nat_tx += 1;
                }
            }
        }

        self.udp_sessions
            .retain(|_, s| now.duration_since(s.last_activity) < UDP_IDLE_TIMEOUT);

        for (key, payload) in replies {
            if let Some(frame) = self.build_udp_reply_frame(
                key.orig_dst_ip,
                key.orig_dst_port,
                GUEST_IP,
                key.guest_src_port,
                &payload,
            ) {
                self.phy.tx_queue.push_back(frame);
            }
        }
    }
}
