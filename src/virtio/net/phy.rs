//! Virtual `smoltcp` Ethernet PHY device and IPv4/UDP checksum helpers.

use std::collections::VecDeque;
use std::net::Ipv4Addr;

use smoltcp::phy::{
    Checksum, ChecksumCapabilities, Device, DeviceCapabilities, Medium, RxToken, TxToken,
};
use smoltcp::time::Instant as SmolInstant;

use super::{
    ETH_HEADER_LEN, ETH_TYPE_IPV4, GATEWAY_MAC, IP_PROTO_UDP, JUMBO_ETH_FRAME, MAX_ETH_FRAME,
};

pub(super) struct NatPhyDevice {
    pub(super) rx_queue: VecDeque<Vec<u8>>,
    pub(super) tx_queue: VecDeque<Vec<u8>>,
    fast_path: bool,
    jumbo_mtu: bool,
}

impl NatPhyDevice {
    pub(super) fn new(fast_path: bool, jumbo_mtu: bool) -> Self {
        Self {
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
            fast_path,
            jumbo_mtu,
        }
    }
}

pub(super) struct NatRxToken(Vec<u8>);

impl RxToken for NatRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

pub(super) struct NatTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl TxToken for NatTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for NatPhyDevice {
    type RxToken<'a> = NatRxToken;
    type TxToken<'a> = NatTxToken<'a>;

    fn receive(
        &mut self,
        _timestamp: SmolInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = self.rx_queue.pop_front()?;
        Some((NatRxToken(frame), NatTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(NatTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = if self.jumbo_mtu {
            JUMBO_ETH_FRAME
        } else {
            MAX_ETH_FRAME
        };
        caps.max_burst_size = if self.fast_path { None } else { Some(64) };
        if self.jumbo_mtu {
            // Keep IPv4 header + ICMPv4 checksums computed in software so Linux ip_rcv_core()
            // never drops frames; offload TCP/UDP checksums via VIRTIO_NET_F_GUEST_CSUM/CSUM.
            let mut csum = ChecksumCapabilities::default();
            csum.ipv4 = Checksum::Tx;
            csum.icmpv4 = Checksum::Tx;
            csum.tcp = Checksum::None;
            csum.udp = Checksum::None;
            caps.checksum = csum;
        }
        caps
    }
}

pub(super) fn build_udp_reply_frame(
    guest_mac: [u8; 6],
    ip_id: u16,
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let udp_len = 8usize.checked_add(payload.len())?;
    let ip_len = 20usize.checked_add(udp_len)?;
    let total_len = ETH_HEADER_LEN.checked_add(ip_len)?;
    if total_len > MAX_ETH_FRAME {
        return None;
    }

    let mut frame = vec![0u8; total_len];
    // Ethernet header
    frame[0..6].copy_from_slice(&guest_mac);
    frame[6..12].copy_from_slice(&GATEWAY_MAC);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());

    // IPv4 header
    let ip = &mut frame[ETH_HEADER_LEN..ETH_HEADER_LEN + 20];
    ip[0] = 0x45;
    ip[1] = 0;
    ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&ip_id.to_be_bytes());
    ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't Fragment
    ip[8] = 64; // TTL
    ip[9] = IP_PROTO_UDP;
    ip[10..12].copy_from_slice(&[0, 0]);
    ip[12..16].copy_from_slice(&src_ip.octets());
    ip[16..20].copy_from_slice(&dst_ip.octets());
    let ip_cksum = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_cksum.to_be_bytes());

    // UDP header + payload
    let udp_off = ETH_HEADER_LEN + 20;
    frame[udp_off..udp_off + 2].copy_from_slice(&src_port.to_be_bytes());
    frame[udp_off + 2..udp_off + 4].copy_from_slice(&dst_port.to_be_bytes());
    frame[udp_off + 4..udp_off + 6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    frame[udp_off + 6..udp_off + 8].copy_from_slice(&[0, 0]);
    frame[udp_off + 8..].copy_from_slice(payload);

    let udp_cksum = udp_ipv4_checksum(src_ip, dst_ip, &frame[udp_off..]);
    frame[udp_off + 6..udp_off + 8].copy_from_slice(&udp_cksum.to_be_bytes());
    Some(frame)
}

pub(super) fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (chunks, remainder) = data.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    if let Some(&rem) = remainder.first() {
        sum += u32::from(u16::from_be_bytes([rem, 0]));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub(super) fn udp_ipv4_checksum(src_ip: Ipv4Addr, dst_ip: Ipv4Addr, udp_segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let s = src_ip.octets();
    let d = dst_ip.octets();
    sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
    sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
    sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
    sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
    sum += u32::from(IP_PROTO_UDP);
    sum += udp_segment.len() as u32;

    let (chunks, remainder) = udp_segment.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    if let Some(&rem) = remainder.first() {
        sum += u32::from(u16::from_be_bytes([rem, 0]));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let res = !(sum as u16);
    if res == 0 {
        0xFFFF
    } else {
        res
    }
}
