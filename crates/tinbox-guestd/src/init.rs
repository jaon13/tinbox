use crate::nat;
use crate::netlink;
use crate::sys::{
    self, mount_fs, mount_null, MS_NODEV, MS_NOEXEC, MS_NOSUID, MS_PRIVATE, MS_RDONLY, MS_REC,
};
use crate::sys_fs::{chmod_path, mkdir_p, read_file_str, symlink_force, write_file_str};
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use tinbox_proto::{GUEST_BRIDGE_IP, GUEST_BRIDGE_NAME, GUEST_ETH0_GW, GUEST_ETH0_IP};

static ETH0_UP: AtomicBool = AtomicBool::new(false);
static NAT_MASQUERADE_OK: AtomicBool = AtomicBool::new(false);
static ACTIVE_ETH0_DNS: OnceLock<String> = OnceLock::new();

/// Returns the active `eth0` DNS server IP (preferring a DHCP lease over cmdline defaults).
pub fn active_eth0_dns() -> Option<String> {
    ACTIVE_ETH0_DNS.get().cloned()
}

/// Returns `true` when containers should use isolated `br0/veth` namespaces.
/// Falls back to sharing the VM `eth0` network namespace when `eth0` is UP (HNS NAT attached)
/// but the kernel lacks legacy `iptable_nat` masquerade so outbound internet works natively.
pub fn should_isolate_container_net() -> bool {
    crate::sys::if_index(GUEST_BRIDGE_NAME).is_ok()
        && (NAT_MASQUERADE_OK.load(Ordering::Relaxed) || !ETH0_UP.load(Ordering::Relaxed))
}

/// Returns the container `/etc/resolv.conf` nameserver IP matching the active network mode.
pub fn effective_container_dns() -> String {
    if should_isolate_container_net() {
        return GUEST_BRIDGE_IP.to_owned();
    }
    active_eth0_dns()
        .or_else(|| parse_cmdline_str("tinbox.eth0_dns"))
        .or_else(|| parse_cmdline_str("tinbox.eth0_gw"))
        .unwrap_or_else(|| GUEST_BRIDGE_IP.to_owned())
}

pub const CACHE_MOUNT_PATH: &str = "/mnt/tinbox-cache";
pub const NVLIB_MOUNT_PATH: &str = "/mnt/nvlib";
pub const NVDRIVERS_MOUNT_PATH: &str = "/mnt/nvdrivers";
pub const NVLIB_PKG_MOUNT_PATH: &str = "/mnt/nvlib_pkg";
pub const NVLIB_MERGED_MOUNT_PATH: &str = "/mnt/nvlib_merged";
pub const HOST_MOUNT_ROOT: &str = "/mnt/host";
pub const CTRS_ROOT: &str = "/run/tinbox/ctrs";
pub const LOGS_ROOT: &str = "/run/tinbox/logs";
pub const CGROUP_ROOT: &str = "/sys/fs/cgroup/tinbox";

/// Parses an integer `<key>=<u32>` token from `/proc/cmdline`.
pub fn parse_cmdline_u32(key: &str) -> Option<u32> {
    let cmdline = read_file_str("/proc/cmdline").ok()?;
    parse_cmdline_u32_str(&cmdline, key)
}

fn parse_cmdline_u32_str(cmdline: &str, key: &str) -> Option<u32> {
    let prefix = format!("{key}=");
    for raw_tok in cmdline.split_whitespace() {
        let tok = raw_tok.trim_matches('"');
        if let Some(val) = tok.strip_prefix(&prefix) {
            if let Ok(parsed) = val.parse::<u32>() {
                return Some(parsed);
            }
        }
    }
    None
}

/// Parses a string `<key>=<value>` token from `/proc/cmdline`.
pub fn parse_cmdline_str(key: &str) -> Option<String> {
    let cmdline = read_file_str("/proc/cmdline").ok()?;
    parse_cmdline_str_val(&cmdline, key)
}

fn parse_cmdline_str_val(cmdline: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for raw_tok in cmdline.split_whitespace() {
        let tok = raw_tok.trim_matches('"');
        if let Some(val) = tok.strip_prefix(&prefix) {
            let val = val.trim_matches('"');
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn parse_ipv4_cidr(raw: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip_str, prefix_str) = raw.split_once('/')?;
    let ip = ip_str.parse::<Ipv4Addr>().ok()?;
    let prefix = prefix_str.parse::<u8>().ok()?;
    if prefix <= 32 {
        Some((ip, prefix))
    } else {
        None
    }
}

fn wait_for_netdev(ifname: &str) {
    let sys_path = format!("/sys/class/net/{ifname}");
    let path = Path::new(&sys_path);
    if path.exists() {
        return;
    }
    // Hyper-V hv_netvsc probes asynchronously on VMBus (wait up to 40 x 50 ms = 2 s).
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(50));
        if path.exists() {
            return;
        }
    }
    eprintln!("[guestd] timed out waiting for {sys_path}");
}

/// Mounts an HCS hosted Plan9 share over an `AF_VSOCK` stream connected to the host.
pub fn mount_plan9_vsock(
    port: u32,
    aname: &str,
    target: &str,
    readonly: bool,
) -> Result<(), String> {
    mkdir_p(target, 0o755)?;
    let fd = crate::sys_sock::vsock_connect_host(port)?;
    let opts = format!("msize=65536,trans=fd,rfdno={fd},wfdno={fd},cache=mmap,aname={aname}");
    let flags = if readonly { MS_RDONLY } else { 0 };
    let res = mount_fs(aname, target, "9p", flags, Some(&opts));
    sys::close_fd(fd);
    res
}

fn dir_has_entries(path: &str) -> bool {
    std::fs::read_dir(path)
        .ok()
        .is_some_and(|mut it| it.next().is_some())
}

/// Lazily mounts the Plan9 `tinbox_cache` share when virtio-fs is absent (HCS GPU-PV VM).
pub fn ensure_cache_mounted() {
    if Path::new(CACHE_MOUNT_PATH).join("images").is_dir() || dir_has_entries(CACHE_MOUNT_PATH) {
        return;
    }
    if let Some(port) = parse_cmdline_u32("tinbox.plan9_cache") {
        match mount_plan9_vsock(port, "tinbox_cache", CACHE_MOUNT_PATH, false) {
            Ok(()) => eprintln!("[guestd] mounted 9p tinbox_cache:{port} -> {CACHE_MOUNT_PATH}"),
            Err(e) => eprintln!("[guestd] 9p tinbox_cache:{port} warning: {e}"),
        }
    }
}

/// Lazily mounts the read-only Plan9 `nvlib` share containing host NVIDIA GPU-PV `.so` files.
pub fn ensure_nvlib_mounted() {
    if dir_has_entries(NVLIB_MOUNT_PATH) {
        return;
    }
    let port = parse_cmdline_u32("tinbox.plan9_nvlib").unwrap_or(50001);
    match mount_plan9_vsock(port, "nvlib", NVLIB_MOUNT_PATH, true) {
        Ok(()) => eprintln!("[guestd] mounted 9p nvlib:{port} -> {NVLIB_MOUNT_PATH}"),
        Err(e) => eprintln!("[guestd] 9p nvlib:{port} warning: {e}"),
    }
}

/// Lazily mounts the read-only Plan9 `nvdrivers` share (`DriverStore\FileRepository`).
pub fn ensure_nvdrivers_mounted() {
    if dir_has_entries(NVDRIVERS_MOUNT_PATH) {
        return;
    }
    let port = parse_cmdline_u32("tinbox.plan9_nvdrivers").unwrap_or(50003);
    match mount_plan9_vsock(port, "nvdrivers", NVDRIVERS_MOUNT_PATH, true) {
        Ok(()) => eprintln!("[guestd] mounted 9p nvdrivers:{port} -> {NVDRIVERS_MOUNT_PATH}"),
        Err(e) => eprintln!("[guestd] 9p nvdrivers:{port} warning: {e}"),
    }
}

/// Lazily mounts a host Windows drive Plan9 share (`host_<letter>`) at `/mnt/host/<letter>`.
pub fn ensure_host_drive_mounted(letter: char) {
    let lower = letter.to_ascii_lowercase();
    if !lower.is_ascii_alphabetic() {
        return;
    }
    let target = format!("{HOST_MOUNT_ROOT}/{lower}");
    if dir_has_entries(&target) {
        return;
    }
    let key = format!("tinbox.plan9_host_{lower}");
    if let Some(port) = parse_cmdline_u32(&key) {
        let tag = format!("host_{lower}");
        match mount_plan9_vsock(port, &tag, &target, false) {
            Ok(()) => eprintln!("[guestd] mounted 9p {tag}:{port} -> {target}"),
            Err(e) => eprintln!("[guestd] 9p {tag}:{port} warning: {e}"),
        }
    }
}

/// Ensures `nvlib` (and optional packaged WSL `lib` overlay) are mounted, returning the
/// effective source directory to bind-mount at `/usr/lib/wsl/lib`.
pub fn ensure_nvlib_effective_dir() -> &'static str {
    ensure_nvlib_mounted();
    if dir_has_entries(NVLIB_MERGED_MOUNT_PATH) {
        return NVLIB_MERGED_MOUNT_PATH;
    }
    if let Some(port) = parse_cmdline_u32("tinbox.plan9_nvlib_pkg") {
        if !dir_has_entries(NVLIB_PKG_MOUNT_PATH) {
            match mount_plan9_vsock(port, "nvlib_pkg", NVLIB_PKG_MOUNT_PATH, true) {
                Ok(()) => {
                    eprintln!("[guestd] mounted 9p nvlib_pkg:{port} -> {NVLIB_PKG_MOUNT_PATH}")
                }
                Err(e) => eprintln!("[guestd] 9p nvlib_pkg:{port} warning: {e}"),
            }
        }
        if dir_has_entries(NVLIB_PKG_MOUNT_PATH) && dir_has_entries(NVLIB_MOUNT_PATH) {
            if let Err(e) = mkdir_p(NVLIB_MERGED_MOUNT_PATH, 0o755) {
                eprintln!("[guestd] mkdir {NVLIB_MERGED_MOUNT_PATH}: {e}");
                return NVLIB_MOUNT_PATH;
            }
            let opts = format!("lowerdir={NVLIB_PKG_MOUNT_PATH}:{NVLIB_MOUNT_PATH}");
            match mount_fs(
                "overlay",
                NVLIB_MERGED_MOUNT_PATH,
                "overlay",
                MS_RDONLY | MS_NOSUID | MS_NODEV,
                Some(&opts),
            ) {
                Ok(()) => {
                    eprintln!(
                        "[guestd] mounted overlay nvlib_pkg:nvlib -> {NVLIB_MERGED_MOUNT_PATH}"
                    );
                    return NVLIB_MERGED_MOUNT_PATH;
                }
                Err(e) => eprintln!("[guestd] overlay nvlib_merged warning: {e}"),
            }
        }
    }
    NVLIB_MOUNT_PATH
}

fn mount_optional(src: &str, target: &str, fstype: &str, flags: u64, data: Option<&str>) {
    if let Err(e) = mkdir_p(target, 0o755) {
        eprintln!("[guestd] mkdir {target}: {e}");
        return;
    }
    if let Err(e) = mount_fs(src, target, fstype, flags, data) {
        if !e.contains("Device or resource busy") {
            eprintln!("[guestd] mount optional {src} -> {target} ({fstype}): {e}");
        }
    }
}

fn parse_host_drives(cmdline: &str) -> Vec<String> {
    let mut drives = Vec::new();
    for raw_tok in cmdline.split_whitespace() {
        let tok = raw_tok.trim_matches('"');
        if let Some(val) = tok.strip_prefix("tinbox.host_drive=") {
            let letter = val.trim().to_ascii_lowercase();
            if letter.len() == 1
                && letter
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && !drives.contains(&letter)
            {
                drives.push(letter);
            }
        }
    }
    drives
}

fn setup_base_mounts() -> Result<(), String> {
    if let Err(e) = mount_null("/", MS_REC | MS_PRIVATE) {
        eprintln!("[guestd] make / private warning: {e}");
    }
    mount_optional(
        "proc",
        "/proc",
        "proc",
        MS_NOSUID | MS_NODEV | MS_NOEXEC,
        None,
    );
    mount_optional(
        "sysfs",
        "/sys",
        "sysfs",
        MS_NOSUID | MS_NODEV | MS_NOEXEC,
        None,
    );
    mount_optional("devtmpfs", "/dev", "devtmpfs", MS_NOSUID, Some("mode=0755"));
    if let Err(e) = symlink_force("/proc/self/fd", "/dev/fd") {
        eprintln!("[guestd] symlink /dev/fd: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/0", "/dev/stdin") {
        eprintln!("[guestd] symlink /dev/stdin: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/1", "/dev/stdout") {
        eprintln!("[guestd] symlink /dev/stdout: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/2", "/dev/stderr") {
        eprintln!("[guestd] symlink /dev/stderr: {e}");
    }
    mount_optional(
        "devpts",
        "/dev/pts",
        "devpts",
        MS_NOSUID | MS_NOEXEC,
        Some("gid=5,mode=620"),
    );
    mount_optional(
        "tmpfs",
        "/dev/shm",
        "tmpfs",
        MS_NOSUID | MS_NODEV,
        Some("mode=1777"),
    );
    if let Err(e) = chmod_path("/dev/shm", 0o1777) {
        eprintln!("[guestd] chmod /dev/shm: {e}");
    }
    mount_optional("tmpfs", "/tmp", "tmpfs", 0, Some("mode=1777"));
    mount_optional(
        "tmpfs",
        "/run",
        "tmpfs",
        MS_NOSUID | MS_NODEV,
        Some("mode=0755"),
    );
    mount_optional(
        "cgroup2",
        "/sys/fs/cgroup",
        "cgroup2",
        MS_NOSUID | MS_NODEV | MS_NOEXEC,
        None,
    );

    mkdir_p(CTRS_ROOT, 0o755)?;
    mkdir_p(LOGS_ROOT, 0o755)?;
    if let Err(e) = mkdir_p(CGROUP_ROOT, 0o755) {
        eprintln!("[guestd] mkdir {CGROUP_ROOT}: {e}");
    }
    if let Err(e) = write_file_str(
        "/sys/fs/cgroup/cgroup.subtree_control",
        "+cpu +memory +pids\n",
    ) {
        eprintln!("[guestd] cgroup root subtree_control: {e}");
    }
    if let Err(e) = write_file_str(
        &format!("{CGROUP_ROOT}/cgroup.subtree_control"),
        "+cpu +memory +pids\n",
    ) {
        eprintln!("[guestd] cgroup tinbox subtree_control: {e}");
    }
    Ok(())
}

fn mount_virtiofs_shares() {
    if let Err(e) = mkdir_p(CACHE_MOUNT_PATH, 0o755) {
        eprintln!("[guestd] mkdir {CACHE_MOUNT_PATH}: {e}");
    } else if let Err(e) = mount_fs("tinbox_cache", CACHE_MOUNT_PATH, "virtiofs", 0, None) {
        eprintln!("[guestd] virtiofs tinbox_cache unavailable: {e}");
        ensure_cache_mounted();
    } else {
        eprintln!("[guestd] mounted virtiofs tinbox_cache -> {CACHE_MOUNT_PATH}");
    }

    let cmdline = match read_file_str("/proc/cmdline") {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[guestd] read /proc/cmdline failed: {e}");
            return;
        }
    };
    for letter in parse_host_drives(&cmdline) {
        let tag = format!("host_{letter}");
        let target = format!("{HOST_MOUNT_ROOT}/{letter}");
        if let Err(e) = mkdir_p(&target, 0o755) {
            eprintln!("[guestd] mkdir {target}: {e}");
            continue;
        }
        if let Err(e) = mount_fs(&tag, &target, "virtiofs", 0, None) {
            eprintln!("[guestd] virtiofs {tag} -> {target} failed: {e}");
        } else {
            eprintln!("[guestd] mounted virtiofs {tag} -> {target}");
        }
    }
}

fn setup_network() {
    if let Err(e) = netlink::set_link_up("lo") {
        eprintln!("[guestd] lo up failed: {e}");
    }

    let cmdline_eth0_ip = parse_cmdline_str("tinbox.eth0_ip");
    let use_dhcp = parse_cmdline_u32("tinbox.eth0_dhcp") == Some(1);
    if cmdline_eth0_ip.is_some() || use_dhcp {
        wait_for_netdev("eth0");
    }
    let static_eth0_cfg = cmdline_eth0_ip
        .as_deref()
        .and_then(|raw| {
            let parsed = parse_ipv4_cidr(raw);
            if parsed.is_none() {
                eprintln!(
                    "[guestd] invalid tinbox.eth0_ip={raw:?}; falling back to {GUEST_ETH0_IP}/24"
                );
            }
            parsed
        })
        .or_else(|| GUEST_ETH0_IP.parse::<Ipv4Addr>().ok().map(|ip| (ip, 24)));
    let static_eth0_gw = parse_cmdline_str("tinbox.eth0_gw")
        .and_then(|raw| {
            let parsed = raw.parse::<Ipv4Addr>().ok();
            if parsed.is_none() {
                eprintln!(
                    "[guestd] invalid tinbox.eth0_gw={raw:?}; falling back to {GUEST_ETH0_GW}"
                );
            }
            parsed
        })
        .or_else(|| GUEST_ETH0_GW.parse::<Ipv4Addr>().ok());
    let static_eth0_dns = parse_cmdline_str("tinbox.eth0_dns")
        .and_then(|raw| {
            let parsed = raw.parse::<Ipv4Addr>().ok();
            if parsed.is_none() {
                eprintln!("[guestd] invalid tinbox.eth0_dns={raw:?}; falling back to gateway");
            }
            parsed
        })
        .or(static_eth0_gw);

    let (eth0_cfg, eth0_gw, eth0_dns) = if use_dhcp {
        if let Some(lease) = crate::dhcp::obtain_dhcp_lease("eth0") {
            eprintln!(
                "[guestd] DHCP lease on eth0: {}/{} gw={:?} dns={:?}",
                lease.ip, lease.prefix_len, lease.gateway, lease.dns
            );
            let gw = lease.gateway.or(static_eth0_gw);
            let dns = lease.dns.or(lease.gateway).or(static_eth0_dns);
            (Some((lease.ip, lease.prefix_len)), gw, dns)
        } else {
            eprintln!("[guestd] DHCPv4 lease unavailable on eth0; falling back to static cmdline");
            (static_eth0_cfg, static_eth0_gw, static_eth0_dns)
        }
    } else {
        (static_eth0_cfg, static_eth0_gw, static_eth0_dns)
    };
    if let Some(dns) = eth0_dns {
        let _already_set = ACTIVE_ETH0_DNS.set(dns.to_string());
    }

    if let Some((eth0_ip, prefix)) = eth0_cfg {
        if let Err(e) = netlink::set_ipv4_addr("eth0", eth0_ip, prefix) {
            eprintln!("[guestd] eth0 addr {eth0_ip}/{prefix}: {e}");
        }
        if let Err(e) = netlink::set_link_up("eth0") {
            eprintln!("[guestd] eth0 up: {e}");
        } else {
            ETH0_UP.store(true, Ordering::Relaxed);
        }
        if let Some(gw) = eth0_gw {
            if let Err(e) = netlink::add_default_route("eth0", gw) {
                eprintln!("[guestd] default route via {gw}: {e}");
            }
        }
    }

    if let Err(e) = netlink::create_bridge(GUEST_BRIDGE_NAME) {
        eprintln!("[guestd] create_bridge {GUEST_BRIDGE_NAME}: {e}");
    }
    if let Ok(br_ip) = GUEST_BRIDGE_IP.parse::<Ipv4Addr>() {
        if let Err(e) = netlink::set_ipv4_addr(GUEST_BRIDGE_NAME, br_ip, 16) {
            eprintln!("[guestd] br0 addr {br_ip}/16: {e}");
        }
    }
    if let Err(e) = netlink::set_link_up(GUEST_BRIDGE_NAME) {
        eprintln!("[guestd] br0 up: {e}");
    }

    if let Err(e) = write_file_str("/proc/sys/net/ipv4/ip_forward", "1\n") {
        eprintln!("[guestd] enable ip_forward failed: {e}");
    }
    if let Err(e) = nat::setup_masquerade(Ipv4Addr::new(172, 20, 0, 0), 16, "eth0") {
        eprintln!("[guestd] NAT masquerade setup skipped/failed: {e}");
    } else {
        NAT_MASQUERADE_OK.store(true, Ordering::Relaxed);
        eprintln!("[guestd] NAT masquerade 172.20.0.0/16 -> eth0 enabled");
    }

    if let Err(e) = mkdir_p("/etc", 0o755) {
        eprintln!("[guestd] mkdir /etc: {e}");
    }
    let resolv = match eth0_dns {
        Some(dns) => format!("nameserver {dns}\n"),
        None => format!("nameserver {GUEST_ETH0_GW}\n"),
    };
    if read_file_str("/etc/resolv.conf").is_ok_and(|cur| cur == resolv) {
        // Already configured (common on read-only EROFS rootfs).
    } else if let Err(e) = std::fs::write("/etc/resolv.conf", &resolv) {
        if e.raw_os_error() != Some(sys::EROFS) {
            eprintln!("[guestd] write /etc/resolv.conf: {e}");
        }
    }
    if let Err(e) = sys::set_hostname("tinbox-vm") {
        eprintln!("[guestd] sethostname warning: {e}");
    }
}

pub fn bootstrap() -> Result<(), String> {
    setup_base_mounts()?;
    mount_virtiofs_shares();
    setup_network();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_cmdline_str_val, parse_cmdline_u32_str, parse_host_drives};

    #[test]
    fn parses_unique_host_drive_tokens() {
        let cmdline =
            "console=ttyS0 tinbox.host_drive=C tinbox.host_drive=d tinbox.host_drive=c tinbox.host_drive=bad";
        assert_eq!(parse_host_drives(cmdline), vec!["c", "d"]);
    }

    #[test]
    fn parses_plan9_port_tokens() {
        let cmdline = "console=hvc0 tinbox.plan9_nvlib=50001 tinbox.plan9_cache=50002";
        assert_eq!(
            parse_cmdline_u32_str(cmdline, "tinbox.plan9_nvlib"),
            Some(50001)
        );
        assert_eq!(
            parse_cmdline_u32_str(cmdline, "tinbox.plan9_cache"),
            Some(50002)
        );
        assert_eq!(parse_cmdline_u32_str(cmdline, "tinbox.missing"), None);
    }

    #[test]
    fn parses_eth0_cmdline_str_tokens() {
        let cmdline = "console=hvc0 tinbox.eth0_ip=172.24.10.2/20 tinbox.eth0_gw=172.24.0.1 tinbox.eth0_dns=\"172.24.0.1\"";
        assert_eq!(
            parse_cmdline_str_val(cmdline, "tinbox.eth0_ip").as_deref(),
            Some("172.24.10.2/20")
        );
        assert_eq!(
            parse_cmdline_str_val(cmdline, "tinbox.eth0_gw").as_deref(),
            Some("172.24.0.1")
        );
        assert_eq!(
            parse_cmdline_str_val(cmdline, "tinbox.eth0_dns").as_deref(),
            Some("172.24.0.1")
        );
        assert_eq!(parse_cmdline_str_val(cmdline, "tinbox.missing"), None);
    }
}
