use crate::sys::{
    self, close_fd, last_err, SockAddrNl, AF_INET, AF_NETLINK, NETLINK_ROUTE, SOCK_RAW,
};
use std::net::Ipv4Addr;
use std::os::raw::{c_int, c_void};

const RTM_NEWLINK: u16 = 16;
const RTM_DELLINK: u16 = 17;
const RTM_SETLINK: u16 = 19;
const RTM_NEWADDR: u16 = 20;
const RTM_NEWROUTE: u16 = 24;

const NLMSG_ERROR: u16 = 2;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_ACK: u16 = 4;
const NLM_F_EXCL: u16 = 0x200;
const NLM_F_CREATE: u16 = 0x400;

const IFLA_IFNAME: u16 = 3;
const IFLA_MASTER: u16 = 10;
const IFLA_LINKINFO: u16 = 18;
const IFLA_INFO_KIND: u16 = 1;
const IFLA_INFO_DATA: u16 = 2;
const IFLA_NET_NS_PID: u16 = 19;
const VETH_INFO_PEER: u16 = 1;

const IFA_ADDRESS: u16 = 1;
const IFA_LOCAL: u16 = 2;
const IFA_BROADCAST: u16 = 4;

const RTA_DST: u16 = 1;
const RTA_OIF: u16 = 4;
const RTA_GATEWAY: u16 = 5;

const IFF_UP: u32 = 1;
const RT_TABLE_MAIN: u8 = 254;
const RTPROT_BOOT: u8 = 3;
const RT_SCOPE_UNIVERSE: u8 = 0;
const RTN_UNICAST: u8 = 1;

fn align4(len: usize) -> usize {
    (len + 3) & !3
}

struct NlBuf {
    data: Vec<u8>,
}

impl NlBuf {
    fn new(msg_type: u16, flags: u16, seq: u32) -> Self {
        let mut data = vec![0u8; 16];
        data[4..6].copy_from_slice(&msg_type.to_ne_bytes());
        data[6..8].copy_from_slice(&flags.to_ne_bytes());
        data[8..12].copy_from_slice(&seq.to_ne_bytes());
        Self { data }
    }

    fn push_ifinfo(&mut self, index: i32, flags: u32, change: u32) {
        let mut hdr = [0u8; 16];
        hdr[0] = 0; // AF_UNSPEC
        hdr[4..8].copy_from_slice(&index.to_ne_bytes());
        hdr[8..12].copy_from_slice(&flags.to_ne_bytes());
        hdr[12..16].copy_from_slice(&change.to_ne_bytes());
        self.data.extend_from_slice(&hdr);
    }

    fn push_ifaddr(&mut self, prefixlen: u8, scope: u8, index: u32) {
        let mut hdr = [0u8; 8];
        hdr[0] = AF_INET as u8;
        hdr[1] = prefixlen;
        hdr[3] = scope;
        hdr[4..8].copy_from_slice(&index.to_ne_bytes());
        self.data.extend_from_slice(&hdr);
    }

    fn push_rtmsg(&mut self, dst_len: u8) {
        let mut hdr = [0u8; 12];
        hdr[0] = AF_INET as u8;
        hdr[1] = dst_len;
        hdr[4] = RT_TABLE_MAIN;
        hdr[5] = RTPROT_BOOT;
        hdr[6] = RT_SCOPE_UNIVERSE;
        hdr[7] = RTN_UNICAST;
        self.data.extend_from_slice(&hdr);
    }

    fn push_attr(&mut self, attr_type: u16, payload: &[u8]) {
        let total = 4 + payload.len();
        let len_u16 = total as u16;
        self.data.extend_from_slice(&len_u16.to_ne_bytes());
        self.data.extend_from_slice(&attr_type.to_ne_bytes());
        self.data.extend_from_slice(payload);
        let pad = align4(total) - total;
        self.data.resize(self.data.len() + pad, 0);
    }

    fn push_attr_str(&mut self, attr_type: u16, val: &str) {
        let mut buf = Vec::with_capacity(val.len() + 1);
        buf.extend_from_slice(val.as_bytes());
        buf.push(0);
        self.push_attr(attr_type, &buf);
    }

    fn begin_nest(&mut self, attr_type: u16) -> usize {
        let start = self.data.len();
        self.data.extend_from_slice(&0u16.to_ne_bytes());
        self.data.extend_from_slice(&attr_type.to_ne_bytes());
        start
    }

    fn end_nest(&mut self, start: usize) {
        let len = (self.data.len() - start) as u16;
        self.data[start..start + 2].copy_from_slice(&len.to_ne_bytes());
    }

    fn finalize(mut self) -> Vec<u8> {
        let len = self.data.len() as u32;
        self.data[0..4].copy_from_slice(&len.to_ne_bytes());
        self.data
    }
}

fn open_netlink() -> Result<c_int, String> {
    // SAFETY: Opening NETLINK_ROUTE raw socket.
    let fd = unsafe { sys::socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE) };
    if fd < 0 {
        return Err(last_err("socket AF_NETLINK"));
    }
    if let Err(e) = sys::set_cloexec(fd) {
        eprintln!("[guestd] netlink set_cloexec: {e}");
    }
    let addr = SockAddrNl {
        nl_family: AF_NETLINK as u16,
        nl_pad: 0,
        nl_pid: 0,
        nl_groups: 0,
    };
    // SAFETY: addr matches Linux struct sockaddr_nl (12 bytes).
    if unsafe {
        sys::bind(
            fd,
            &addr as *const SockAddrNl as *const c_void,
            std::mem::size_of::<SockAddrNl>() as u32,
        )
    } != 0
    {
        let err = last_err("bind AF_NETLINK");
        close_fd(fd);
        return Err(err);
    }
    Ok(fd)
}

fn nl_request(msg: NlBuf, ctx: &str) -> Result<(), String> {
    let payload = msg.finalize();
    let fd = open_netlink()?;
    // SAFETY: payload is a valid netlink message buffer.
    let sent = unsafe { sys::send(fd, payload.as_ptr() as *const c_void, payload.len(), 0) };
    if sent < 0 {
        let err = last_err(&format!("netlink send {ctx}"));
        close_fd(fd);
        return Err(err);
    }
    let mut resp = [0u8; 4096];
    // SAFETY: resp is a valid writable buffer for netlink ACK/error reply.
    let n = unsafe { sys::recv(fd, resp.as_mut_ptr() as *mut c_void, resp.len(), 0) };
    close_fd(fd);
    if n < 20 {
        return Err(format!("netlink short reply ({n} bytes) for {ctx}"));
    }
    let msg_type = u16::from_ne_bytes([resp[4], resp[5]]);
    if msg_type == NLMSG_ERROR {
        let code = i32::from_ne_bytes([resp[16], resp[17], resp[18], resp[19]]);
        if code != 0 {
            let os_err = std::io::Error::from_raw_os_error(-code);
            return Err(format!("netlink {ctx}: {os_err}"));
        }
    }
    Ok(())
}

pub fn create_bridge(name: &str) -> Result<(), String> {
    let mut msg = NlBuf::new(
        RTM_NEWLINK,
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        1,
    );
    msg.push_ifinfo(0, 0, 0);
    msg.push_attr_str(IFLA_IFNAME, name);
    let li = msg.begin_nest(IFLA_LINKINFO);
    msg.push_attr_str(IFLA_INFO_KIND, "bridge");
    msg.end_nest(li);
    nl_request(msg, &format!("create_bridge({name})"))
}

pub fn create_veth(host_name: &str, peer_name: &str) -> Result<(), String> {
    let mut msg = NlBuf::new(
        RTM_NEWLINK,
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        2,
    );
    msg.push_ifinfo(0, 0, 0);
    msg.push_attr_str(IFLA_IFNAME, host_name);
    let li = msg.begin_nest(IFLA_LINKINFO);
    msg.push_attr_str(IFLA_INFO_KIND, "veth");
    let data = msg.begin_nest(IFLA_INFO_DATA);
    let peer = msg.begin_nest(VETH_INFO_PEER);
    msg.push_ifinfo(0, 0, 0);
    msg.push_attr_str(IFLA_IFNAME, peer_name);
    msg.end_nest(peer);
    msg.end_nest(data);
    msg.end_nest(li);
    nl_request(msg, &format!("create_veth({host_name},{peer_name})"))
}

pub fn set_netns_pid(ifname: &str, pid: u32) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let mut msg = NlBuf::new(RTM_SETLINK, NLM_F_REQUEST | NLM_F_ACK, 3);
    msg.push_ifinfo(idx as i32, 0, 0);
    msg.push_attr(IFLA_NET_NS_PID, &pid.to_ne_bytes());
    nl_request(msg, &format!("set_netns_pid({ifname},{pid})"))
}

pub fn set_master(ifname: &str, bridge: &str) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let br_idx = sys::if_index(bridge)?;
    let mut msg = NlBuf::new(RTM_SETLINK, NLM_F_REQUEST | NLM_F_ACK, 4);
    msg.push_ifinfo(idx as i32, 0, 0);
    msg.push_attr(IFLA_MASTER, &br_idx.to_ne_bytes());
    nl_request(msg, &format!("set_master({ifname},{bridge})"))
}

pub fn set_link_up(ifname: &str) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let mut msg = NlBuf::new(RTM_NEWLINK, NLM_F_REQUEST | NLM_F_ACK, 5);
    msg.push_ifinfo(idx as i32, IFF_UP, IFF_UP);
    nl_request(msg, &format!("set_link_up({ifname})"))
}

pub fn set_ipv4_addr(ifname: &str, ip: Ipv4Addr, prefix_len: u8) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let octets = ip.octets();
    let mask = if prefix_len == 0 {
        0u32
    } else {
        u32::MAX << (32 - prefix_len)
    };
    let bcast = (u32::from_be_bytes(octets) | !mask).to_be_bytes();
    let mut msg = NlBuf::new(
        RTM_NEWADDR,
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        6,
    );
    msg.push_ifaddr(prefix_len, RT_SCOPE_UNIVERSE, idx);
    msg.push_attr(IFA_LOCAL, &octets);
    msg.push_attr(IFA_ADDRESS, &octets);
    msg.push_attr(IFA_BROADCAST, &bcast);
    nl_request(msg, &format!("set_ipv4_addr({ifname},{ip}/{prefix_len})"))
}

pub fn add_default_route(ifname: &str, gateway: Ipv4Addr) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let mut msg = NlBuf::new(
        RTM_NEWROUTE,
        NLM_F_REQUEST | NLM_F_ACK | NLM_F_CREATE | NLM_F_EXCL,
        7,
    );
    msg.push_rtmsg(0);
    msg.push_attr(RTA_DST, &[0u8; 4]);
    msg.push_attr(RTA_GATEWAY, &gateway.octets());
    msg.push_attr(RTA_OIF, &idx.to_ne_bytes());
    nl_request(msg, &format!("add_default_route({ifname},{gateway})"))
}

pub fn del_link(ifname: &str) -> Result<(), String> {
    let idx = sys::if_index(ifname)?;
    let mut msg = NlBuf::new(RTM_DELLINK, NLM_F_REQUEST | NLM_F_ACK, 8);
    msg.push_ifinfo(idx as i32, 0, 0);
    nl_request(msg, &format!("del_link({ifname})"))
}

pub fn rename_link(old_name: &str, new_name: &str) -> Result<(), String> {
    let idx = sys::if_index(old_name)?;
    let mut msg = NlBuf::new(RTM_SETLINK, NLM_F_REQUEST | NLM_F_ACK, 9);
    msg.push_ifinfo(idx as i32, 0, 0);
    msg.push_attr_str(IFLA_IFNAME, new_name);
    nl_request(msg, &format!("rename_link({old_name},{new_name})"))
}
