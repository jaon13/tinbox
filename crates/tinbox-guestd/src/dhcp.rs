//! Minimal pure-Rust RFC 2131 DHCPv4 client for Windows `Default Switch` (`ICS`) endpoints.

use crate::netlink;
use crate::sys::{
    self, close_fd, last_err, SockAddrIn, TimeVal, AF_INET, IPPROTO_UDP, SOCK_DGRAM, SOL_SOCKET,
    SO_BINDTODEVICE, SO_BROADCAST, SO_RCVTIMEO, SO_REUSEADDR,
};
use crate::sys_fs::read_file_str;
use std::net::Ipv4Addr;
use std::os::raw::{c_int, c_void};

const DHCP_CLIENT_PORT: u16 = 68;
const DHCP_SERVER_PORT: u16 = 67;
const DHCP_MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
const DHCP_FIXED_LEN: usize = 240;
const DHCP_MIN_PKT_LEN: usize = 300;
const DHCP_MSG_DISCOVER: u8 = 1;
const DHCP_MSG_OFFER: u8 = 2;
const DHCP_MSG_REQUEST: u8 = 3;
const DHCP_MSG_ACK: u8 = 5;

const OPT_PAD: u8 = 0;
const OPT_SUBNET_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_MSG_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_PARAM_REQ_LIST: u8 = 55;
const OPT_END: u8 = 255;

const MAX_RETRIES: u32 = 2;
const RECV_TIMEOUT_USEC: i64 = 600_000;

/// IPv4 configuration acquired via DHCPv4.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpLease {
    pub ip: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway: Option<Ipv4Addr>,
    pub dns: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedDhcpReply {
    msg_type: u8,
    yiaddr: Ipv4Addr,
    server_id: Option<Ipv4Addr>,
    subnet_mask: Option<Ipv4Addr>,
    gateway: Option<Ipv4Addr>,
    dns: Option<Ipv4Addr>,
}

struct FdGuard(c_int);

impl Drop for FdGuard {
    fn drop(&mut self) {
        close_fd(self.0);
    }
}

fn parse_mac_str(raw: &str) -> Option<[u8; 6]> {
    let mut parts = raw.trim().split(':');
    let mut mac = [0u8; 6];
    for slot in &mut mac {
        let hex = parts.next()?;
        *slot = u8::from_str_radix(hex, 16).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(mac)
}

fn mask_to_prefix_len(mask: Ipv4Addr) -> u8 {
    let bits = u32::from(mask);
    let ones = bits.leading_ones();
    if ones == 0 || ones > 30 || bits != (!0u32).checked_shl(32 - ones).unwrap_or(0) {
        return 24;
    }
    ones as u8
}

fn build_dhcp_packet(
    msg_type: u8,
    xid: u32,
    mac: [u8; 6],
    requested_ip: Option<Ipv4Addr>,
    server_id: Option<Ipv4Addr>,
) -> Vec<u8> {
    let mut pkt = vec![0u8; DHCP_FIXED_LEN];
    pkt[0] = 1; // BOOTREQUEST
    pkt[1] = 1; // Ethernet
    pkt[2] = 6; // MAC length
    pkt[4..8].copy_from_slice(&xid.to_be_bytes());
    pkt[10..12].copy_from_slice(&0x8000u16.to_be_bytes()); // Broadcast flag
    pkt[28..34].copy_from_slice(&mac);
    pkt[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);

    pkt.extend_from_slice(&[OPT_MSG_TYPE, 1, msg_type]);
    if let Some(ip) = requested_ip {
        pkt.push(OPT_REQUESTED_IP);
        pkt.push(4);
        pkt.extend_from_slice(&ip.octets());
    }
    if let Some(sid) = server_id {
        pkt.push(OPT_SERVER_ID);
        pkt.push(4);
        pkt.extend_from_slice(&sid.octets());
    }
    pkt.extend_from_slice(&[
        OPT_PARAM_REQ_LIST,
        3,
        OPT_SUBNET_MASK,
        OPT_ROUTER,
        OPT_DNS,
        OPT_END,
    ]);
    if pkt.len() < DHCP_MIN_PKT_LEN {
        pkt.resize(DHCP_MIN_PKT_LEN, 0);
    }
    pkt
}

fn parse_dhcp_reply(pkt: &[u8], expected_xid: u32) -> Option<ParsedDhcpReply> {
    if pkt.len() < DHCP_FIXED_LEN || pkt[0] != 2 {
        return None;
    }
    if u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]) != expected_xid {
        return None;
    }
    if pkt[236..240] != DHCP_MAGIC_COOKIE {
        return None;
    }
    let yiaddr = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);
    let mut msg_type = None;
    let mut server_id = None;
    let mut subnet_mask = None;
    let mut gateway = None;
    let mut dns = None;

    let mut idx = DHCP_FIXED_LEN;
    while idx < pkt.len() {
        let opt = pkt[idx];
        idx += 1;
        if opt == OPT_PAD {
            continue;
        }
        if opt == OPT_END {
            break;
        }
        if idx >= pkt.len() {
            break;
        }
        let len = pkt[idx] as usize;
        idx += 1;
        if idx + len > pkt.len() {
            break;
        }
        let data = &pkt[idx..idx + len];
        idx += len;
        match opt {
            OPT_MSG_TYPE if len >= 1 => msg_type = Some(data[0]),
            OPT_SUBNET_MASK if len >= 4 => {
                subnet_mask = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
            OPT_ROUTER if len >= 4 => {
                gateway = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
            OPT_DNS if len >= 4 => {
                dns = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
            OPT_SERVER_ID if len >= 4 => {
                server_id = Some(Ipv4Addr::new(data[0], data[1], data[2], data[3]));
            }
            _ => {}
        }
    }

    Some(ParsedDhcpReply {
        msg_type: msg_type?,
        yiaddr,
        server_id,
        subnet_mask,
        gateway,
        dns,
    })
}

fn open_dhcp_socket(ifname: &str) -> Result<FdGuard, String> {
    // SAFETY: Creates a standard IPv4 UDP socket for DHCPv4 broadcast exchange.
    let raw_fd = unsafe { sys::socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP) };
    if raw_fd < 0 {
        return Err(last_err("socket DHCP UDP"));
    }
    let fd = FdGuard(raw_fd);
    if let Err(e) = sys::set_cloexec(fd.0) {
        eprintln!("[guestd] dhcp set_cloexec: {e}");
    }

    let one: c_int = 1;
    // SAFETY: `one` is a valid `c_int` for `SO_REUSEADDR`.
    if unsafe {
        sys::setsockopt(
            fd.0,
            SOL_SOCKET,
            SO_REUSEADDR,
            &one as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        )
    } != 0
    {
        return Err(last_err("setsockopt SO_REUSEADDR"));
    }
    // SAFETY: `one` is a valid `c_int` for `SO_BROADCAST`.
    if unsafe {
        sys::setsockopt(
            fd.0,
            SOL_SOCKET,
            SO_BROADCAST,
            &one as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        )
    } != 0
    {
        return Err(last_err("setsockopt SO_BROADCAST"));
    }

    let tv = TimeVal {
        tv_sec: 0,
        tv_usec: RECV_TIMEOUT_USEC,
    };
    // SAFETY: `tv` matches Linux 64-bit `struct timeval` for `SO_RCVTIMEO`.
    if unsafe {
        sys::setsockopt(
            fd.0,
            SOL_SOCKET,
            SO_RCVTIMEO,
            &tv as *const TimeVal as *const c_void,
            std::mem::size_of::<TimeVal>() as u32,
        )
    } != 0
    {
        return Err(last_err("setsockopt SO_RCVTIMEO"));
    }

    let c_if = sys::cstr(ifname)?;
    // SAFETY: `c_if` is a NUL-terminated interface name for `SO_BINDTODEVICE`.
    if unsafe {
        sys::setsockopt(
            fd.0,
            SOL_SOCKET,
            SO_BINDTODEVICE,
            c_if.as_ptr() as *const c_void,
            (c_if.as_bytes_with_nul().len()) as u32,
        )
    } != 0
    {
        eprintln!(
            "[guestd] dhcp SO_BINDTODEVICE({ifname}) warning: {}",
            last_err("setsockopt")
        );
    }

    let bind_addr = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: DHCP_CLIENT_PORT.to_be(),
        sin_addr: [0, 0, 0, 0],
        sin_zero: [0; 8],
    };
    // SAFETY: `bind_addr` matches Linux `struct sockaddr_in` (16 bytes).
    if unsafe {
        sys::bind(
            fd.0,
            &bind_addr as *const SockAddrIn as *const c_void,
            std::mem::size_of::<SockAddrIn>() as u32,
        )
    } != 0
    {
        return Err(last_err("bind 0.0.0.0:68"));
    }
    Ok(fd)
}

fn exchange_dhcp(
    fd: c_int,
    pkt: &[u8],
    xid: u32,
    expected_msg_type: u8,
) -> Option<ParsedDhcpReply> {
    let bcast = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: DHCP_SERVER_PORT.to_be(),
        sin_addr: [255, 255, 255, 255],
        sin_zero: [0; 8],
    };
    let mut buf = [0u8; 1500];
    for _ in 0..MAX_RETRIES {
        // SAFETY: `pkt` and `bcast` are valid immutable buffers for `sendto`.
        let sent = unsafe {
            sys::sendto(
                fd,
                pkt.as_ptr() as *const c_void,
                pkt.len(),
                0,
                &bcast as *const SockAddrIn as *const c_void,
                std::mem::size_of::<SockAddrIn>() as u32,
            )
        };
        if sent < 0 {
            eprintln!("[guestd] dhcp sendto warning: {}", last_err("sendto"));
            continue;
        }
        // Read up to 4 packets per attempt to skip unrelated broadcast traffic.
        for _ in 0..4 {
            // SAFETY: `buf` is writable; null source addr skips peer writeback.
            let n = unsafe {
                sys::recvfrom(
                    fd,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len(),
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if n <= 0 {
                break;
            }
            if let Some(reply) = parse_dhcp_reply(&buf[..n as usize], xid) {
                if reply.msg_type == expected_msg_type && !reply.yiaddr.is_unspecified() {
                    return Some(reply);
                }
            }
        }
    }
    None
}

/// Attempts a quick DHCPv4 DORA handshake on `ifname`, returning `None` if no server answers.
pub fn obtain_dhcp_lease(ifname: &str) -> Option<DhcpLease> {
    if let Err(e) = netlink::set_link_up(ifname) {
        eprintln!("[guestd] dhcp link up {ifname}: {e}");
    }
    let mac_path = format!("/sys/class/net/{ifname}/address");
    let mac_str = read_file_str(&mac_path).ok()?;
    let mac = parse_mac_str(&mac_str)?;
    let fd = match open_dhcp_socket(ifname) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[guestd] dhcp socket open failed: {e}");
            return None;
        }
    };
    // SAFETY: `getpid` takes no arguments and cannot fail.
    let pid = unsafe { sys::getpid() } as u32;
    let xid = (sys::current_time_ms() as u32) ^ pid.rotate_left(11) ^ 0x5449_4e42;

    let discover = build_dhcp_packet(DHCP_MSG_DISCOVER, xid, mac, None, None);
    let offer = exchange_dhcp(fd.0, &discover, xid, DHCP_MSG_OFFER)?;
    let request = build_dhcp_packet(
        DHCP_MSG_REQUEST,
        xid,
        mac,
        Some(offer.yiaddr),
        offer.server_id,
    );
    let ack = exchange_dhcp(fd.0, &request, xid, DHCP_MSG_ACK)?;
    let prefix_len = ack
        .subnet_mask
        .or(offer.subnet_mask)
        .map_or(24, mask_to_prefix_len);
    Some(DhcpLease {
        ip: ack.yiaddr,
        prefix_len,
        gateway: ack.gateway.or(offer.gateway),
        dns: ack.dns.or(offer.dns),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mac_and_subnet_mask() {
        assert_eq!(
            parse_mac_str("00:15:5d:4c:bb:ac\n"),
            Some([0x00, 0x15, 0x5d, 0x4c, 0xbb, 0xac])
        );
        assert_eq!(parse_mac_str("bad:mac"), None);
        assert_eq!(mask_to_prefix_len(Ipv4Addr::new(255, 255, 240, 0)), 20);
        assert_eq!(mask_to_prefix_len(Ipv4Addr::new(255, 255, 255, 0)), 24);
        assert_eq!(mask_to_prefix_len(Ipv4Addr::new(0, 0, 0, 0)), 24);
    }

    #[test]
    fn builds_and_parses_dhcp_dora_packets() {
        let mac = [0x00, 0x15, 0x5d, 0xaa, 0xbb, 0xcc];
        let xid = 0x1234_5678;
        let discover = build_dhcp_packet(DHCP_MSG_DISCOVER, xid, mac, None, None);
        assert!(discover.len() >= DHCP_MIN_PKT_LEN);
        assert_eq!(discover[0], 1);
        assert_eq!(&discover[236..240], &DHCP_MAGIC_COOKIE);
        assert_eq!(&discover[240..243], &[OPT_MSG_TYPE, 1, DHCP_MSG_DISCOVER]);

        let mut ack = vec![0u8; DHCP_FIXED_LEN];
        ack[0] = 2; // BOOTREPLY
        ack[4..8].copy_from_slice(&xid.to_be_bytes());
        ack[16..20].copy_from_slice(&[172, 29, 241, 77]);
        ack[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        ack.extend_from_slice(&[OPT_MSG_TYPE, 1, DHCP_MSG_ACK]);
        ack.extend_from_slice(&[OPT_SUBNET_MASK, 4, 255, 255, 240, 0]);
        ack.extend_from_slice(&[OPT_ROUTER, 4, 172, 29, 240, 1]);
        ack.extend_from_slice(&[OPT_DNS, 4, 172, 29, 240, 1]);
        ack.extend_from_slice(&[OPT_SERVER_ID, 4, 172, 29, 240, 1]);
        ack.push(OPT_END);

        let parsed = parse_dhcp_reply(&ack, xid).unwrap();
        assert_eq!(parsed.msg_type, DHCP_MSG_ACK);
        assert_eq!(parsed.yiaddr, Ipv4Addr::new(172, 29, 241, 77));
        assert_eq!(parsed.subnet_mask, Some(Ipv4Addr::new(255, 255, 240, 0)));
        assert_eq!(parsed.gateway, Some(Ipv4Addr::new(172, 29, 240, 1)));
        assert_eq!(parsed.dns, Some(Ipv4Addr::new(172, 29, 240, 1)));
        assert_eq!(parsed.server_id, Some(Ipv4Addr::new(172, 29, 240, 1)));

        assert!(parse_dhcp_reply(&ack, 0xdead_beef).is_none());
    }
}
