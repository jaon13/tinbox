use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tinbox_proto::{GUEST_BRIDGE_IP, GUEST_ETH0_GW};

const DNS_PORT: u16 = 53;
const DNS_HDR_LEN: usize = 12;
const QTYPE_A: u16 = 1;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;
const LOCAL_TTL_SECS: u32 = 10;

pub type DnsTable = Arc<RwLock<HashMap<String, Ipv4Addr>>>;

pub fn new_table() -> DnsTable {
    Arc::new(RwLock::new(HashMap::new()))
}

pub fn register_aliases(table: &DnsTable, aliases: &[String], ip: Ipv4Addr) {
    if let Ok(mut guard) = table.write() {
        for alias in aliases {
            let key = normalize_name(alias);
            if !key.is_empty() {
                guard.insert(key, ip);
            }
        }
    }
}

pub fn remove_aliases(table: &DnsTable, aliases: &[String]) {
    if let Ok(mut guard) = table.write() {
        for alias in aliases {
            let key = normalize_name(alias);
            guard.remove(&key);
        }
    }
}

pub fn apply_updates(table: &DnsTable, entries: &[(String, String)]) -> Result<(), String> {
    let mut parsed = Vec::with_capacity(entries.len());
    for (name, ip_str) in entries {
        let ip = ip_str
            .parse::<Ipv4Addr>()
            .map_err(|e| format!("invalid DNS IP {ip_str:?} for {name:?}: {e}"))?;
        parsed.push((normalize_name(name), ip));
    }
    if let Ok(mut guard) = table.write() {
        for (name, ip) in parsed {
            if !name.is_empty() {
                guard.insert(name, ip);
            }
        }
    }
    Ok(())
}

fn normalize_name(raw: &str) -> String {
    raw.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn parse_question(pkt: &[u8]) -> Option<(String, u16, u16, usize)> {
    if pkt.len() < DNS_HDR_LEN + 5 {
        return None;
    }
    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
    if qdcount == 0 {
        return None;
    }
    let mut idx = DNS_HDR_LEN;
    let mut labels = Vec::new();
    let mut jumps = 0u32;
    let mut end_idx = None;
    loop {
        if idx >= pkt.len() || jumps > 8 {
            return None;
        }
        let len = pkt[idx];
        if len == 0 {
            if end_idx.is_none() {
                end_idx = Some(idx + 1);
            }
            break;
        }
        if (len & 0xc0) == 0xc0 {
            if idx + 1 >= pkt.len() {
                return None;
            }
            if end_idx.is_none() {
                end_idx = Some(idx + 2);
            }
            let ptr = (((len & 0x3f) as usize) << 8) | (pkt[idx + 1] as usize);
            idx = ptr;
            jumps += 1;
            continue;
        }
        let l = len as usize;
        if idx + 1 + l > pkt.len() {
            return None;
        }
        let label = std::str::from_utf8(&pkt[idx + 1..idx + 1 + l]).ok()?;
        labels.push(label);
        idx += 1 + l;
    }
    let qend = end_idx?;
    if qend + 4 > pkt.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([pkt[qend], pkt[qend + 1]]);
    let qclass = u16::from_be_bytes([pkt[qend + 2], pkt[qend + 3]]);
    let name = labels.join(".").to_ascii_lowercase();
    Some((name, qtype, qclass, qend + 4))
}

fn build_local_response(query: &[u8], qend: usize, qtype: u16, ip: Ipv4Addr) -> Vec<u8> {
    let mut resp = Vec::with_capacity(qend + 16);
    resp.extend_from_slice(&query[..qend]);
    let rd = query[2] & 0x01;
    // QR=1, AA=1, RD copied, RA=1, RCODE=0 (NOERROR)
    resp[2] = 0x84 | rd;
    resp[3] = 0x80;
    resp[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    let ancount: u16 = if qtype == QTYPE_A { 1 } else { 0 };
    resp[6..8].copy_from_slice(&ancount.to_be_bytes());
    resp[8..12].copy_from_slice(&[0, 0, 0, 0]);
    if qtype == QTYPE_A {
        // Compression pointer to question name at offset 12
        resp.extend_from_slice(&[0xc0, 0x0c]);
        resp.extend_from_slice(&QTYPE_A.to_be_bytes());
        resp.extend_from_slice(&QCLASS_IN.to_be_bytes());
        resp.extend_from_slice(&LOCAL_TTL_SECS.to_be_bytes());
        resp.extend_from_slice(&4u16.to_be_bytes());
        resp.extend_from_slice(&ip.octets());
    }
    resp
}

fn lookup_local(table: &DnsTable, name: &str) -> Option<Ipv4Addr> {
    let guard = table.read().ok()?;
    if let Some(ip) = guard.get(name) {
        return Some(*ip);
    }
    // Also check bare label if caller sent `<name>.tinbox` or `<name>.local`.
    if let Some((short, _)) = name.split_once('.') {
        if let Some(ip) = guard.get(short) {
            return Some(*ip);
        }
    }
    None
}

fn forward_upstream(query: &[u8], upstream: SocketAddr) -> Option<Vec<u8>> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    if let Err(e) = sock.set_read_timeout(Some(Duration::from_secs(2))) {
        eprintln!("[guestd] dns upstream timeout set failed: {e}");
    }
    if sock.send_to(query, upstream).is_err() {
        return None;
    }
    let mut buf = [0u8; 4096];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    Some(buf[..n].to_vec())
}

fn resolve_upstream_dns() -> SocketAddr {
    let ip = crate::init::active_eth0_dns()
        .and_then(|s| s.parse::<Ipv4Addr>().ok())
        .or_else(|| {
            crate::init::parse_cmdline_str("tinbox.eth0_dns")
                .and_then(|s| s.parse::<Ipv4Addr>().ok())
        })
        .or_else(|| {
            crate::init::parse_cmdline_str("tinbox.eth0_gw")
                .and_then(|s| s.parse::<Ipv4Addr>().ok())
        })
        .or_else(|| GUEST_ETH0_GW.parse::<Ipv4Addr>().ok())
        .unwrap_or(Ipv4Addr::new(10, 0, 0, 1));
    SocketAddr::from((ip, DNS_PORT))
}

pub fn serve(table: DnsTable, shutdown: Arc<AtomicBool>) {
    let bind_addr = format!("{GUEST_BRIDGE_IP}:{DNS_PORT}");
    let sock = match UdpSocket::bind(&bind_addr) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[guestd] dns bind {bind_addr} failed: {e}");
            return;
        }
    };
    if let Err(e) = sock.set_read_timeout(Some(Duration::from_millis(250))) {
        eprintln!("[guestd] dns read timeout failed: {e}");
    }
    let upstream = resolve_upstream_dns();
    eprintln!("[guestd] DNS server listening on {bind_addr} (upstream {upstream})");

    let mut buf = [0u8; 4096];
    while !shutdown.load(Ordering::Relaxed) {
        let (n, peer) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => {
                eprintln!("[guestd] dns recv error: {e}");
                continue;
            }
        };
        let pkt = &buf[..n];
        let reply = match parse_question(pkt) {
            Some((name, qtype, qclass, qend))
                if qclass == QCLASS_IN && (qtype == QTYPE_A || qtype == QTYPE_AAAA) =>
            {
                if let Some(ip) = lookup_local(&table, &name) {
                    Some(build_local_response(pkt, qend, qtype, ip))
                } else {
                    forward_upstream(pkt, upstream)
                }
            }
            _ => forward_upstream(pkt, upstream),
        };
        if let Some(data) = reply {
            if let Err(e) = sock.send_to(&data, peer) {
                eprintln!("[guestd] dns send_to {peer}: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_query(name: &str, qtype: u16) -> Vec<u8> {
        let mut p = vec![
            0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        for label in name.split('.') {
            p.push(label.len() as u8);
            p.extend_from_slice(label.as_bytes());
        }
        p.push(0);
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&QCLASS_IN.to_be_bytes());
        p
    }

    #[test]
    fn resolves_local_a_and_nodata_aaaa() {
        let q_a = sample_query("db", QTYPE_A);
        let (name, qt, qc, qend) = parse_question(&q_a).unwrap();
        assert_eq!(name, "db");
        assert_eq!(qt, QTYPE_A);
        assert_eq!(qc, QCLASS_IN);
        let resp_a = build_local_response(&q_a, qend, qt, Ipv4Addr::new(172, 20, 0, 12));
        assert_eq!(u16::from_be_bytes([resp_a[6], resp_a[7]]), 1);
        assert_eq!(&resp_a[resp_a.len() - 4..], &[172, 20, 0, 12]);

        let q_aaaa = sample_query("db", QTYPE_AAAA);
        let (_, qt6, _, qend6) = parse_question(&q_aaaa).unwrap();
        let resp_aaaa = build_local_response(&q_aaaa, qend6, qt6, Ipv4Addr::new(172, 20, 0, 12));
        assert_eq!(u16::from_be_bytes([resp_aaaa[6], resp_aaaa[7]]), 0);
        assert_eq!(resp_aaaa[3] & 0x0f, 0);
    }
}
