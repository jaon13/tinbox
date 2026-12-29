use crate::sys::{self, close_fd, last_err, AF_INET, IPPROTO_RAW, SOCK_RAW};
use std::net::Ipv4Addr;
use std::os::raw::{c_int, c_void};

const SOL_IP: c_int = 0;
const IPT_SO_GET_INFO: c_int = 64;
const IPT_SO_SET_REPLACE: c_int = 64;

const NF_ACCEPT: i32 = 1;
const VERDICT_ACCEPT: i32 = -NF_ACCEPT - 1;

const NF_INET_PRE_ROUTING: usize = 0;
const NF_INET_LOCAL_IN: usize = 1;
const NF_INET_LOCAL_OUT: usize = 3;
const NF_INET_POST_ROUTING: usize = 4;

const NAT_VALID_HOOKS: u32 = (1 << NF_INET_PRE_ROUTING)
    | (1 << NF_INET_LOCAL_IN)
    | (1 << NF_INET_LOCAL_OUT)
    | (1 << NF_INET_POST_ROUTING);

const IPT_REPLACE_HDR_LEN: usize = 96;
const IPT_ENTRY_HDR_LEN: usize = 112;
const XT_TARGET_HDR_LEN: usize = 32;
const XT_STD_TARGET_LEN: usize = 40;
const XT_ERROR_TARGET_LEN: usize = 64;
const XT_MASQ_PAYLOAD_LEN: usize = 24; // align8(sizeof(nf_nat_ipv4_multi_range_compat) = 20)
const XT_MASQ_TARGET_LEN: usize = XT_TARGET_HDR_LEN + XT_MASQ_PAYLOAD_LEN;

fn write_name(dst: &mut [u8], name: &str) {
    let bytes = name.as_bytes();
    let n = bytes.len().min(dst.len().saturating_sub(1));
    dst[..n].copy_from_slice(&bytes[..n]);
}

fn build_standard_entry(out_iface: Option<&str>, src: Option<(Ipv4Addr, u8)>) -> Vec<u8> {
    let total = IPT_ENTRY_HDR_LEN + XT_STD_TARGET_LEN;
    let mut e = vec![0u8; total];
    fill_ipt_ip(&mut e[..84], out_iface, src);
    e[88..90].copy_from_slice(&(IPT_ENTRY_HDR_LEN as u16).to_ne_bytes());
    e[90..92].copy_from_slice(&(total as u16).to_ne_bytes());
    let t = &mut e[IPT_ENTRY_HDR_LEN..];
    t[0..2].copy_from_slice(&(XT_STD_TARGET_LEN as u16).to_ne_bytes());
    t[32..36].copy_from_slice(&VERDICT_ACCEPT.to_ne_bytes());
    e
}

fn build_masquerade_entry(src: Ipv4Addr, prefix: u8, out_iface: &str) -> Vec<u8> {
    let total = IPT_ENTRY_HDR_LEN + XT_MASQ_TARGET_LEN;
    let mut e = vec![0u8; total];
    fill_ipt_ip(&mut e[..84], Some(out_iface), Some((src, prefix)));
    e[88..90].copy_from_slice(&(IPT_ENTRY_HDR_LEN as u16).to_ne_bytes());
    e[90..92].copy_from_slice(&(total as u16).to_ne_bytes());
    let t = &mut e[IPT_ENTRY_HDR_LEN..];
    t[0..2].copy_from_slice(&(XT_MASQ_TARGET_LEN as u16).to_ne_bytes());
    write_name(&mut t[2..31], "MASQUERADE");
    t[31] = 0; // revision 0
               // nf_nat_ipv4_multi_range_compat: rangesize = 1, rest zeroed
    t[32..36].copy_from_slice(&1u32.to_ne_bytes());
    e
}

fn build_error_entry() -> Vec<u8> {
    let total = IPT_ENTRY_HDR_LEN + XT_ERROR_TARGET_LEN;
    let mut e = vec![0u8; total];
    e[88..90].copy_from_slice(&(IPT_ENTRY_HDR_LEN as u16).to_ne_bytes());
    e[90..92].copy_from_slice(&(total as u16).to_ne_bytes());
    let t = &mut e[IPT_ENTRY_HDR_LEN..];
    t[0..2].copy_from_slice(&(XT_ERROR_TARGET_LEN as u16).to_ne_bytes());
    write_name(&mut t[2..31], "ERROR");
    write_name(&mut t[32..62], "ERROR");
    e
}

fn fill_ipt_ip(ip: &mut [u8], out_iface: Option<&str>, src: Option<(Ipv4Addr, u8)>) {
    if let Some((addr, prefix)) = src {
        let mask = if prefix == 0 {
            0u32
        } else {
            u32::MAX << (32 - prefix)
        };
        let mask_be = mask.to_be_bytes();
        let net_be = (u32::from_be_bytes(addr.octets()) & mask).to_be_bytes();
        ip[0..4].copy_from_slice(&net_be);
        ip[8..12].copy_from_slice(&mask_be);
    }
    if let Some(iface) = out_iface {
        let bytes = iface.as_bytes();
        let n = bytes.len().min(15);
        ip[32..32 + n].copy_from_slice(&bytes[..n]);
        // Mask includes the trailing NUL byte so only exact interface name matches.
        for b in &mut ip[64..64 + n + 1] {
            *b = 0xff;
        }
    }
}

const IPT_GETINFO_LEN: usize = 84;
const IPT_GETINFO_VALID_HOOKS_OFF: usize = 32;
const IPT_GETINFO_NUM_ENTRIES_OFF: usize = 76;

fn parse_getinfo(info: &[u8; IPT_GETINFO_LEN]) -> (u32, u32) {
    let valid_hooks = u32::from_ne_bytes([
        info[IPT_GETINFO_VALID_HOOKS_OFF],
        info[IPT_GETINFO_VALID_HOOKS_OFF + 1],
        info[IPT_GETINFO_VALID_HOOKS_OFF + 2],
        info[IPT_GETINFO_VALID_HOOKS_OFF + 3],
    ]);
    let num_entries = u32::from_ne_bytes([
        info[IPT_GETINFO_NUM_ENTRIES_OFF],
        info[IPT_GETINFO_NUM_ENTRIES_OFF + 1],
        info[IPT_GETINFO_NUM_ENTRIES_OFF + 2],
        info[IPT_GETINFO_NUM_ENTRIES_OFF + 3],
    ]);
    (valid_hooks, num_entries)
}

fn build_nat_replace(
    src: Ipv4Addr,
    prefix: u8,
    out_iface: &str,
    old_num_entries: u32,
) -> (Vec<u8>, Vec<[u64; 2]>) {
    let e_pre = build_standard_entry(None, None);
    let e_in = build_standard_entry(None, None);
    let e_out = build_standard_entry(None, None);
    let e_masq = build_masquerade_entry(src, prefix, out_iface);
    let e_post = build_standard_entry(None, None);
    let e_err = build_error_entry();

    let off_pre = 0u32;
    let off_in = off_pre + e_pre.len() as u32;
    let off_out = off_in + e_in.len() as u32;
    let off_post_start = off_out + e_out.len() as u32;
    let off_post_policy = off_post_start + e_masq.len() as u32;

    let mut entries = Vec::with_capacity(
        e_pre.len() + e_in.len() + e_out.len() + e_masq.len() + e_post.len() + e_err.len(),
    );
    entries.extend_from_slice(&e_pre);
    entries.extend_from_slice(&e_in);
    entries.extend_from_slice(&e_out);
    entries.extend_from_slice(&e_masq);
    entries.extend_from_slice(&e_post);
    entries.extend_from_slice(&e_err);

    let new_num_entries = 6u32;
    // Linux ip_tables __do_replace() requires num_counters to match the EXISTING table's num_entries.
    let counters = vec![[0u64; 2]; old_num_entries as usize];

    let mut req = vec![0u8; IPT_REPLACE_HDR_LEN + entries.len()];
    write_name(&mut req[0..32], "nat");
    req[32..36].copy_from_slice(&NAT_VALID_HOOKS.to_ne_bytes());
    req[36..40].copy_from_slice(&new_num_entries.to_ne_bytes());
    req[40..44].copy_from_slice(&(entries.len() as u32).to_ne_bytes());

    let hooks = [off_pre, off_in, 0u32, off_out, off_post_start];
    let underflow = [off_pre, off_in, 0u32, off_out, off_post_policy];
    for (i, v) in hooks.iter().enumerate() {
        let pos = 44 + i * 4;
        req[pos..pos + 4].copy_from_slice(&v.to_ne_bytes());
    }
    for (i, v) in underflow.iter().enumerate() {
        let pos = 64 + i * 4;
        req[pos..pos + 4].copy_from_slice(&v.to_ne_bytes());
    }
    req[84..88].copy_from_slice(&old_num_entries.to_ne_bytes());
    let counters_ptr = counters.as_ptr() as usize;
    req[88..96].copy_from_slice(&counters_ptr.to_ne_bytes());
    req[IPT_REPLACE_HDR_LEN..].copy_from_slice(&entries);

    (req, counters)
}

pub fn setup_masquerade(subnet_ip: Ipv4Addr, prefix: u8, out_iface: &str) -> Result<(), String> {
    // SAFETY: Creating raw IPv4 socket for iptables getsockopt/setsockopt.
    let fd = unsafe { sys::socket(AF_INET, SOCK_RAW, IPPROTO_RAW) };
    if fd < 0 {
        return Err(last_err("socket AF_INET SOCK_RAW for NAT"));
    }
    if let Err(e) = sys::set_cloexec(fd) {
        eprintln!("[guestd] nat set_cloexec: {e}");
    }

    let mut info = [0u8; IPT_GETINFO_LEN];
    write_name(&mut info[0..32], "nat");
    let mut info_len = info.len() as u32;
    // SAFETY: info matches struct ipt_getinfo (84 bytes).
    let get_rc = unsafe {
        sys::getsockopt(
            fd,
            SOL_IP,
            IPT_SO_GET_INFO,
            info.as_mut_ptr() as *mut c_void,
            &mut info_len,
        )
    };
    if get_rc != 0 {
        let err = last_err("IPT_SO_GET_INFO(nat) unavailable");
        close_fd(fd);
        return Err(err);
    }

    let (old_valid_hooks, old_num_entries) = parse_getinfo(&info);
    if old_valid_hooks != NAT_VALID_HOOKS {
        close_fd(fd);
        return Err(format!(
            "IPT_SO_GET_INFO(nat) valid_hooks mismatch: kernel={old_valid_hooks:#x} expected={NAT_VALID_HOOKS:#x}"
        ));
    }

    let (req, _counters) = build_nat_replace(subnet_ip, prefix, out_iface, old_num_entries);
    // SAFETY: req matches struct ipt_replace + aligned entries; _counters stays alive during call.
    let set_rc = unsafe {
        sys::setsockopt(
            fd,
            SOL_IP,
            IPT_SO_SET_REPLACE,
            req.as_ptr() as *const c_void,
            req.len() as u32,
        )
    };
    close_fd(fd);
    if set_rc != 0 {
        return Err(last_err(&format!(
            "IPT_SO_SET_REPLACE(nat MASQUERADE, old_entries={old_num_entries}, hooks={old_valid_hooks:#x})"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nat_replace_layout_matches_x86_64_abi() {
        let (req, counters) = build_nat_replace(Ipv4Addr::new(172, 20, 0, 0), 16, "eth0", 5);
        assert_eq!(std::mem::size_of_val(counters.as_slice()), 5 * 16);
        assert_eq!(&req[0..4], b"nat\0");
        assert_eq!(
            u32::from_ne_bytes([req[32], req[33], req[34], req[35]]),
            0x1b
        );
        assert_eq!(u32::from_ne_bytes([req[36], req[37], req[38], req[39]]), 6);
        let entries_size = u32::from_ne_bytes([req[40], req[41], req[42], req[43]]);
        assert_eq!(entries_size, 952);
        assert_eq!(req.len(), 96 + 952);
        // POSTROUTING hook points to MASQUERADE entry at 456
        assert_eq!(
            u32::from_ne_bytes([req[60], req[61], req[62], req[63]]),
            456
        );
        // POSTROUTING underflow points to policy ACCEPT at 624
        assert_eq!(
            u32::from_ne_bytes([req[80], req[81], req[82], req[83]]),
            624
        );
        // num_counters matches existing table num_entries
        assert_eq!(u32::from_ne_bytes([req[84], req[85], req[86], req[87]]), 5);
    }

    #[test]
    fn parse_getinfo_reads_valid_hooks_and_num_entries() {
        let mut info = [0u8; IPT_GETINFO_LEN];
        info[32..36].copy_from_slice(&0x1bu32.to_ne_bytes());
        info[76..80].copy_from_slice(&5u32.to_ne_bytes());
        assert_eq!(parse_getinfo(&info), (0x1b, 5));
    }
}
