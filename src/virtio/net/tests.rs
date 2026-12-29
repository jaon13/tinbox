use std::collections::HashMap;
use std::net::Ipv4Addr;

use smoltcp::phy::Device;

use crate::virtio::mmio_bus::MmioDevice;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

use super::phy::internet_checksum;
use super::*;

fn build_arp_request(sender_mac: [u8; 6], sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Vec<u8> {
    let mut frame = vec![0u8; 42];
    // Ethernet broadcast
    frame[0..6].copy_from_slice(&[0xFF; 6]);
    frame[6..12].copy_from_slice(&sender_mac);
    frame[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
    // ARP header (Ethernet=1, IPv4=0x0800, hlen=6, plen=4, op=1 Request)
    frame[14..16].copy_from_slice(&1u16.to_be_bytes());
    frame[16..18].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    frame[18] = 6;
    frame[19] = 4;
    frame[20..22].copy_from_slice(&1u16.to_be_bytes());
    frame[22..28].copy_from_slice(&sender_mac);
    frame[28..32].copy_from_slice(&sender_ip.octets());
    frame[32..38].copy_from_slice(&[0u8; 6]);
    frame[38..42].copy_from_slice(&target_ip.octets());
    frame
}

#[test]
fn userspace_nat_replies_to_arp_for_gateway_and_dns() {
    let mut nat = UserspaceNat::new(VcpuWaker::new());
    let mut stats = NetStats::default();

    for target_ip in [GATEWAY_IP, DNS_IP] {
        let req = build_arp_request(GUEST_MAC, GUEST_IP, target_ip);
        nat.handle_guest_frame(&req, &mut stats);

        let reply = nat.pop_guest_rx().expect("expected ARP reply frame");
        assert!(reply.len() >= 42);
        // Ethernet dst == guest MAC, src == gateway MAC, type == ARP
        assert_eq!(&reply[0..6], &GUEST_MAC);
        assert_eq!(&reply[6..12], &GATEWAY_MAC);
        assert_eq!(u16::from_be_bytes([reply[12], reply[13]]), ETH_TYPE_ARP);
        // ARP op == 2 (Reply), sender MAC == gateway MAC, sender IP == target_ip
        assert_eq!(u16::from_be_bytes([reply[20], reply[21]]), 2);
        assert_eq!(&reply[22..28], &GATEWAY_MAC);
        assert_eq!(&reply[28..32], &target_ip.octets());
        assert_eq!(&reply[32..38], &GUEST_MAC);
        assert_eq!(&reply[38..42], &GUEST_IP.octets());
    }
    assert_eq!(stats.arp_requests, 2);
}

#[test]
fn userspace_nat_replies_to_icmp_echo_for_gateway() {
    let mut nat = UserspaceNat::new(VcpuWaker::new());
    let mut stats = NetStats::default();

    // Populate ARP first
    let arp = build_arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
    nat.handle_guest_frame(&arp, &mut stats);
    let _arp_reply = nat.pop_guest_rx().unwrap();

    // Build Ethernet + IPv4 + ICMP Echo Request (type=8, code=0, id=0x1234, seq=1)
    let mut frame = vec![0u8; 14 + 20 + 12];
    frame[0..6].copy_from_slice(&GATEWAY_MAC);
    frame[6..12].copy_from_slice(&GUEST_MAC);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&32u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = IP_PROTO_ICMP;
    ip[12..16].copy_from_slice(&GUEST_IP.octets());
    ip[16..20].copy_from_slice(&GATEWAY_IP.octets());
    let ip_ck = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    let icmp = &mut frame[34..46];
    icmp[0] = 8; // Echo Request
    icmp[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
    icmp[6..8].copy_from_slice(&1u16.to_be_bytes());
    icmp[8..12].copy_from_slice(b"PING");
    let icmp_ck = internet_checksum(icmp);
    icmp[2..4].copy_from_slice(&icmp_ck.to_be_bytes());

    nat.handle_guest_frame(&frame, &mut stats);
    let reply = nat.pop_guest_rx().expect("expected ICMP Echo Reply frame");
    assert_eq!(u16::from_be_bytes([reply[12], reply[13]]), ETH_TYPE_IPV4);
    assert_eq!(reply[14 + 9], IP_PROTO_ICMP);
    assert_eq!(&reply[14 + 12..14 + 16], &GATEWAY_IP.octets());
    assert_eq!(&reply[14 + 16..14 + 20], &GUEST_IP.octets());
    assert_eq!(reply[34], 0); // Echo Reply
    assert_eq!(&reply[42..46], b"PING");
    assert_eq!(stats.icmp_echo_requests, 1);
}

#[test]
fn userspace_nat_tcp_syn_to_external_ip_emits_syn_ack() {
    let mut nat = UserspaceNat::new(VcpuWaker::new());
    let mut stats = NetStats::default();

    // Populate ARP
    let arp = build_arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
    nat.handle_guest_frame(&arp, &mut stats);
    let _arp_reply = nat.pop_guest_rx().unwrap();

    // Build Ethernet + IPv4 + TCP SYN from 10.0.2.15:54321 -> 104.20.23.154:80
    let dst_ip = Ipv4Addr::new(104, 20, 23, 154);
    let mut frame = vec![0u8; 14 + 20 + 20];
    frame[0..6].copy_from_slice(&GATEWAY_MAC);
    frame[6..12].copy_from_slice(&GUEST_MAC);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&40u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = IP_PROTO_TCP;
    ip[12..16].copy_from_slice(&GUEST_IP.octets());
    ip[16..20].copy_from_slice(&dst_ip.octets());
    let ip_ck = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    let tcp = &mut frame[34..54];
    tcp[0..2].copy_from_slice(&54321u16.to_be_bytes());
    tcp[2..4].copy_from_slice(&80u16.to_be_bytes());
    tcp[4..8].copy_from_slice(&0x0102_0304u32.to_be_bytes()); // seq
    tcp[12] = 0x50; // data offset = 5 (20 bytes)
    tcp[13] = 0x02; // SYN
    tcp[14..16].copy_from_slice(&65535u16.to_be_bytes()); // window
                                                          // TCP pseudo-header checksum
    let mut sum: u32 = 0;
    let s = GUEST_IP.octets();
    let d = dst_ip.octets();
    sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
    sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
    sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
    sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
    sum += u32::from(IP_PROTO_TCP);
    sum += 20u32;
    let (chunks, _) = tcp.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let tcp_ck = !(sum as u16);
    tcp[16..18].copy_from_slice(&tcp_ck.to_be_bytes());

    nat.handle_guest_frame(&frame, &mut stats);
    let syn_ack = nat
        .pop_guest_rx()
        .expect("expected TCP SYN-ACK from smoltcp for external IP");
    assert_eq!(
        u16::from_be_bytes([syn_ack[12], syn_ack[13]]),
        ETH_TYPE_IPV4
    );
    assert_eq!(syn_ack[14 + 9], IP_PROTO_TCP);
    assert_eq!(&syn_ack[14 + 12..14 + 16], &dst_ip.octets());
    assert_eq!(&syn_ack[14 + 16..14 + 20], &GUEST_IP.octets());
    let flags = syn_ack[34 + 13];
    assert_eq!(flags & 0x12, 0x12, "expected SYN|ACK flags");
}

#[test]
fn virtio_net_config_space_exposes_mac_and_link_up() {
    let mut ram = PageBuffer::allocate(0x4000).unwrap();
    let (mut dev, _stats) = VirtioNet::new(VcpuWaker::new());

    let mut buf = [0u8; 8];
    dev.mmio_read(0x100, 4, &mut buf, &mut ram);
    assert_eq!(&buf[0..4], &GUEST_MAC[0..4]);
    dev.mmio_read(0x104, 4, &mut buf, &mut ram);
    assert_eq!(&buf[0..2], &GUEST_MAC[4..6]);
    assert_eq!(u16::from_le_bytes([buf[2], buf[3]]), VIRTIO_NET_S_LINK_UP);
}

#[test]
fn userspace_nat_answers_mesh_dns_a_query_locally() {
    let mut dns_map = HashMap::new();
    dns_map.insert("backend".to_owned(), Ipv4Addr::new(10, 89, 0, 10));
    let mut nat = UserspaceNat::with_mesh(VcpuWaker::new(), dns_map, HashMap::new());
    let mut stats = NetStats::default();

    // Build DNS query payload for "backend" (QTYPE=A, QCLASS=IN)
    let mut dns_q = vec![
        0xAB, 0xCD, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    dns_q.push(7);
    dns_q.extend_from_slice(b"backend");
    dns_q.push(0);
    dns_q.extend_from_slice(&1u16.to_be_bytes());
    dns_q.extend_from_slice(&1u16.to_be_bytes());

    let udp_len = 8 + dns_q.len();
    let ip_len = 20 + udp_len;
    let mut frame = vec![0u8; ETH_HEADER_LEN + ip_len];
    frame[0..6].copy_from_slice(&GATEWAY_MAC);
    frame[6..12].copy_from_slice(&GUEST_MAC);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    let ip = &mut frame[ETH_HEADER_LEN..ETH_HEADER_LEN + 20];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = IP_PROTO_UDP;
    ip[12..16].copy_from_slice(&GUEST_IP.octets());
    ip[16..20].copy_from_slice(&DNS_IP.octets());
    let ip_ck = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    let udp = &mut frame[ETH_HEADER_LEN + 20..];
    udp[0..2].copy_from_slice(&53000u16.to_be_bytes());
    udp[2..4].copy_from_slice(&53u16.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp[8..].copy_from_slice(&dns_q);

    nat.handle_guest_frame(&frame, &mut stats);
    let reply = nat
        .pop_guest_rx()
        .expect("expected local DNS A reply frame");
    assert_eq!(stats.dns_queries, 1);
    assert_eq!(stats.dns_replies, 1);
    let dns_resp = &reply[ETH_HEADER_LEN + 20 + 8..];
    assert_eq!(&dns_resp[0..2], &[0xAB, 0xCD]);
    assert_eq!(&dns_resp[dns_resp.len() - 4..], &[10, 89, 0, 10]);
}

#[test]
fn jumbo_mtu_and_fast_path_configure_capabilities_and_mtu() {
    let (std_dev, _) = VirtioNet::new(VcpuWaker::new());
    let std_cfg = std_dev.config_space();
    assert_eq!(u16::from_le_bytes([std_cfg[10], std_cfg[11]]), 1500);
    assert_eq!(std_dev.nat.phy.capabilities().max_transmission_unit, 1514);

    let (fast_dev, _) = VirtioNet::with_mesh_and_tuning(
        VcpuWaker::new(),
        HashMap::new(),
        HashMap::new(),
        VirtioNetTuning {
            fast_path: true,
            jumbo_mtu: true,
        },
    );
    assert_eq!(jumbo_cfg_mtu(&fast_dev), 9000);
    assert_eq!(fast_dev.nat.phy.capabilities().max_transmission_unit, 9014);
    assert_eq!(fast_dev.nat.tcp_buf_size, TCP_SOCKET_BUF_FAST);
    assert_eq!(fast_dev.transport.queues[0].max_size, NET_QUEUE_MAX_FAST);
    assert_eq!(fast_dev.nat.phy.capabilities().max_burst_size, None);
}

fn jumbo_cfg_mtu(dev: &VirtioNet) -> u16 {
    let cfg = dev.config_space();
    u16::from_le_bytes([cfg[10], cfg[11]])
}

#[test]
fn jumbo_mtu_emits_syn_ack_with_valid_ipv4_header_checksum() {
    let mut nat = UserspaceNat::with_mesh_and_tuning(
        VcpuWaker::new(),
        HashMap::new(),
        HashMap::new(),
        VirtioNetTuning {
            fast_path: true,
            jumbo_mtu: true,
        },
    );
    let mut stats = NetStats::default();

    // Populate ARP
    let arp = build_arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
    nat.handle_guest_frame(&arp, &mut stats);
    let _arp_reply = nat.pop_guest_rx().unwrap();

    let dst_ip = Ipv4Addr::new(104, 20, 23, 154);
    let mut frame = vec![0u8; 14 + 20 + 20];
    frame[0..6].copy_from_slice(&GATEWAY_MAC);
    frame[6..12].copy_from_slice(&GUEST_MAC);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&40u16.to_be_bytes());
    ip[8] = 64;
    ip[9] = IP_PROTO_TCP;
    ip[12..16].copy_from_slice(&GUEST_IP.octets());
    ip[16..20].copy_from_slice(&dst_ip.octets());
    let ip_ck = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    let tcp = &mut frame[34..54];
    tcp[0..2].copy_from_slice(&54322u16.to_be_bytes());
    tcp[2..4].copy_from_slice(&80u16.to_be_bytes());
    tcp[4..8].copy_from_slice(&0x0506_0708u32.to_be_bytes());
    tcp[12] = 0x50;
    tcp[13] = 0x02; // SYN
    tcp[14..16].copy_from_slice(&65535u16.to_be_bytes());
    // Valid TCP checksum is ignored by smoltcp when Checksum::None, but compute anyway for sanity.
    let mut sum: u32 = 0;
    for b in [GUEST_IP.octets(), dst_ip.octets()] {
        sum += u32::from(u16::from_be_bytes([b[0], b[1]]));
        sum += u32::from(u16::from_be_bytes([b[2], b[3]]));
    }
    sum += u32::from(IP_PROTO_TCP) + 20u32;
    let (chunks, _) = tcp.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    tcp[16..18].copy_from_slice(&(!(sum as u16)).to_be_bytes());

    nat.handle_guest_frame(&frame, &mut stats);
    let syn_ack = nat
        .pop_guest_rx()
        .expect("expected SYN-ACK under jumbo_mtu");
    assert_eq!(syn_ack[34 + 13] & 0x12, 0x12);
    // Critical: IPv4 header checksum MUST validate to 0 so Linux ip_rcv_core() accepts it!
    assert_eq!(internet_checksum(&syn_ack[14..34]), 0);
}
