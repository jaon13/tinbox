use crate::init::CGROUP_ROOT;
use crate::netlink;
use crate::oci_caps::{
    apply_capabilities, apply_rlimits, apply_user, keep_caps_for_user_switch, UserIdentity,
};
use crate::oci_mounts::enter_container_rootfs;
use crate::sys::{
    self, close_fd, decode_wait_status, last_err, CLONE_NEWCGROUP, CLONE_NEWIPC, CLONE_NEWNET,
    CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWUTS,
};
use crate::sys_fs::{mkdir_p, read_exact_fd, write_all_fd, write_file_str};
use serde_json::{Map, Value};
use std::ffi::CString;
use std::fs;
use std::net::Ipv4Addr;
use std::os::raw::c_char;
use tinbox_proto::GUEST_BRIDGE_NAME;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct ImageConfig {
    pub entrypoint: Option<Vec<String>>,
    pub cmd: Option<Vec<String>>,
    pub env: Vec<String>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
}

fn find_key<'a>(obj: &'a Map<String, Value>, candidates: &[&str]) -> Option<&'a Value> {
    for (k, v) in obj {
        if candidates.iter().any(|c| k.eq_ignore_ascii_case(c)) && !v.is_null() {
            return Some(v);
        }
    }
    None
}

fn pick_value<'a>(
    root: &'a Map<String, Value>,
    nested: Option<&'a Map<String, Value>>,
    candidates: &[&str],
) -> Option<&'a Value> {
    find_key(root, candidates).or_else(|| nested.and_then(|n| find_key(n, candidates)))
}

fn as_string_vec(val: Option<&Value>) -> Option<Vec<String>> {
    let arr = val?.as_array()?;
    Some(
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
    )
}

fn as_non_empty_string(val: Option<&Value>) -> Option<String> {
    val?.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn parse_image_config(text: &str) -> ImageConfig {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(text) else {
        return ImageConfig::default();
    };
    let nested = find_key(&root, &["config"]).and_then(Value::as_object);
    ImageConfig {
        entrypoint: as_string_vec(pick_value(&root, nested, &["entrypoint"])),
        cmd: as_string_vec(pick_value(&root, nested, &["cmd"])),
        env: as_string_vec(pick_value(&root, nested, &["env"])).unwrap_or_default(),
        working_dir: as_non_empty_string(pick_value(&root, nested, &["working_dir", "workingdir"])),
        user: as_non_empty_string(pick_value(&root, nested, &["user"])),
    }
}

pub fn attach_container_veth(host_name: &str, peer_name: &str, pid: u32) -> Result<(), String> {
    netlink::create_veth(host_name, peer_name)?;
    netlink::set_master(host_name, GUEST_BRIDGE_NAME)?;
    netlink::set_link_up(host_name)?;
    netlink::set_netns_pid(peer_name, pid)?;
    Ok(())
}

pub fn setup_cgroup(
    id: &str,
    cpus: Option<f64>,
    mem_mib: Option<u64>,
    pids: Option<u64>,
) -> String {
    let dir = format!("{CGROUP_ROOT}/{id}");
    if let Err(e) = mkdir_p(&dir, 0o755) {
        eprintln!("[guestd] mkdir cgroup {dir}: {e}");
        return String::new();
    }
    if let Some(c) = cpus {
        if c > 0.0 {
            let quota = ((c * 100_000.0).round() as u64).max(1000);
            if let Err(e) = write_file_str(&format!("{dir}/cpu.max"), &format!("{quota} 100000\n"))
            {
                eprintln!("[guestd] cgroup cpu.max: {e}");
            }
        }
    }
    if let Some(m) = mem_mib {
        if m > 0 {
            let bytes = m.saturating_mul(1024 * 1024);
            if let Err(e) = write_file_str(&format!("{dir}/memory.max"), &format!("{bytes}\n")) {
                eprintln!("[guestd] cgroup memory.max: {e}");
            }
        }
    }
    if let Some(p) = pids {
        if p > 0 {
            if let Err(e) = write_file_str(&format!("{dir}/pids.max"), &format!("{p}\n")) {
                eprintln!("[guestd] cgroup pids.max: {e}");
            }
        }
    }
    dir
}

pub fn load_image_config(merged: &str) -> ImageConfig {
    let path = format!("{merged}/etc/whpx-ctr/config.json");
    match fs::read_to_string(&path) {
        Ok(text) => parse_image_config(&text),
        Err(_) => ImageConfig::default(),
    }
}

pub fn merge_argv(
    spec_ep: &Option<Vec<String>>,
    spec_cmd: &Option<Vec<String>>,
    img: &ImageConfig,
) -> Vec<String> {
    let ep = spec_ep.as_ref().or(img.entrypoint.as_ref());
    let cmd = spec_cmd.as_ref().or(if spec_ep.is_some() {
        None
    } else {
        img.cmd.as_ref()
    });
    let mut out = Vec::new();
    if let Some(e) = ep {
        out.extend(e.iter().cloned());
    }
    if let Some(c) = cmd {
        out.extend(c.iter().cloned());
    }
    if out.is_empty() {
        out.push("/bin/sh".to_string());
    }
    out
}

pub fn merge_env(base: &[String], overrides: &[String]) -> Vec<String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    for src in [base, overrides] {
        for kv in src {
            let key = kv.split_once('=').map_or(kv.as_str(), |(k, _)| k);
            if let Some(pos) = entries.iter().position(|(k, _)| k == key) {
                entries[pos].1 = kv.clone();
            } else {
                entries.push((key.to_string(), kv.clone()));
            }
        }
    }
    if !entries.iter().any(|(k, _)| k == "PATH") {
        entries.push((
            "PATH".to_string(),
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string(),
        ));
    }
    entries.into_iter().map(|(_, v)| v).collect()
}

pub fn find_path_env(envp: &[String]) -> String {
    envp.iter()
        .find_map(|s| s.strip_prefix("PATH="))
        .unwrap_or("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .to_string()
}

pub struct ChildLaunchCfg<'a> {
    pub ready_wr: i32,
    pub net_rd: i32,
    pub pid_wr: i32,
    pub log_fd: i32,
    pub peer_name: &'a str,
    pub ip: Ipv4Addr,
    pub gw: Ipv4Addr,
    pub merged_dir: &'a str,
    pub hostname: &'a str,
    pub workdir: *const c_char,
    pub identity: UserIdentity,
    pub cap_mask: u64,
    pub rlimits: Vec<(i32, u64, u64)>,
    pub argv: Vec<CString>,
    pub envp: Vec<CString>,
    pub path_env: String,
    pub dxg_rdev: Option<(u64, u64)>,
    pub isolate_net: bool,
}

pub fn run_intermediate_child(cfg: ChildLaunchCfg<'_>) -> ! {
    let mut ns_flags = CLONE_NEWPID | CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWCGROUP;
    if cfg.isolate_net {
        ns_flags |= CLONE_NEWNET;
    }
    // SAFETY: Running in freshly forked single-threaded child process.
    if unsafe { sys::unshare(ns_flags) } != 0 {
        eprintln!("[guestd] unshare failed: {}", last_err("unshare"));
        let _w = write_all_fd(cfg.ready_wr, &[0u8]);
        // SAFETY: Immediate child exit after fork failure.
        unsafe { sys::_exit(126) };
    }
    let _w = write_all_fd(cfg.ready_wr, &[1u8]);
    close_fd(cfg.ready_wr);

    let mut go = [0u8; 1];
    if read_exact_fd(cfg.net_rd, &mut go).is_err() {
        // SAFETY: Immediate child exit if parent aborted setup.
        unsafe { sys::_exit(126) };
    }
    close_fd(cfg.net_rd);

    if cfg.isolate_net {
        if let Err(e) = netlink::set_link_up("lo") {
            eprintln!("[guestd] ctr lo up: {e}");
        }
        if let Err(e) = netlink::rename_link(cfg.peer_name, "eth0") {
            eprintln!("[guestd] ctr rename {} -> eth0: {e}", cfg.peer_name);
        }
        if let Err(e) = netlink::set_ipv4_addr("eth0", cfg.ip, 16) {
            eprintln!("[guestd] ctr eth0 ip: {e}");
        }
        if let Err(e) = netlink::set_link_up("eth0") {
            eprintln!("[guestd] ctr eth0 up: {e}");
        }
        if let Err(e) = netlink::add_default_route("eth0", cfg.gw) {
            eprintln!("[guestd] ctr default gw: {e}");
        }
    }

    // SAFETY: Second fork enters the new CLONE_NEWPID namespace as PID 1.
    let pid1 = unsafe { sys::fork() };
    if pid1 < 0 {
        // SAFETY: Exit intermediate child on fork error.
        unsafe { sys::_exit(126) };
    }
    if pid1 > 0 {
        let _w = write_all_fd(cfg.pid_wr, &pid1.to_ne_bytes());
        close_fd(cfg.pid_wr);
        close_fd(cfg.log_fd);
        let mut status: i32 = 0;
        // SAFETY: Intermediate child waits solely for its PID 1 grandchild.
        let _wp = unsafe { sys::waitpid(pid1, &mut status, 0) };
        // SAFETY: Exit with grandchild exit code.
        unsafe { sys::_exit(decode_wait_status(status)) };
    }

    close_fd(cfg.pid_wr);
    // SAFETY: Redirect stdio and detach session for container PID 1.
    unsafe {
        let _s = sys::setsid();
        let _d1 = sys::dup2(cfg.log_fd, 1);
        let _d2 = sys::dup2(cfg.log_fd, 2);
        let devnull = sys::open(c"/dev/null".as_ptr(), 0);
        if devnull >= 0 {
            let _d0 = sys::dup2(devnull, 0);
            if devnull > 2 {
                close_fd(devnull);
            }
        }
    }
    close_fd(cfg.log_fd);

    if let Err(e) = enter_container_rootfs(cfg.merged_dir, cfg.dxg_rdev) {
        eprintln!("[guestd] pivot_root failed: {e}");
        // SAFETY: Immediate exit on rootfs setup error.
        unsafe { sys::_exit(126) };
    }
    if let Err(e) = sys::set_hostname(cfg.hostname) {
        eprintln!("[guestd] ctr hostname: {e}");
    }
    // SAFETY: cfg.workdir is a valid NUL-terminated path pointer.
    if unsafe { sys::chdir(cfg.workdir) } != 0 {
        // SAFETY: Fallback to / when configured workdir does not exist.
        let _c = unsafe { sys::chdir(c"/".as_ptr()) };
    }
    if let Err(e) = apply_rlimits(&cfg.rlimits) {
        eprintln!("[guestd] ctr rlimits: {e}");
    }
    let is_root = cfg.identity.uid == 0 && cfg.identity.gid == 0;
    if !is_root {
        keep_caps_for_user_switch(true);
        if let Err(e) = apply_user(&cfg.identity) {
            eprintln!("[guestd] ctr setuid/setgid: {e}");
            // SAFETY: Exit on privilege drop error.
            unsafe { sys::_exit(126) };
        }
    }
    if let Err(e) = apply_capabilities(cfg.cap_mask, is_root) {
        eprintln!("[guestd] ctr capabilities: {e}");
    }

    exec_with_path(&cfg.argv, &cfg.envp, &cfg.path_env);
}

pub fn exec_with_path(argv: &[CString], envp: &[CString], path_env: &str) -> ! {
    let mut argv_ptrs: Vec<*const c_char> = argv.iter().map(|s| s.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let mut envp_ptrs: Vec<*const c_char> = envp.iter().map(|s| s.as_ptr()).collect();
    envp_ptrs.push(std::ptr::null());

    if let Some(first) = argv.first() {
        if first.as_bytes().contains(&b'/') {
            // SAFETY: argv_ptrs and envp_ptrs are NUL-terminated arrays of valid CStrings.
            unsafe {
                sys::execve(first.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
            }
        } else if let Ok(cmd_str) = first.to_str() {
            for dir in path_env.split(':') {
                if dir.is_empty() {
                    continue;
                }
                if let Ok(c_cand) = CString::new(format!("{dir}/{cmd_str}")) {
                    // SAFETY: c_cand, argv_ptrs, and envp_ptrs are valid NUL-terminated pointers.
                    unsafe {
                        sys::execve(c_cand.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
                    }
                }
            }
        }
    }
    eprintln!("[guestd] execve failed: {}", last_err("execve"));
    // SAFETY: Standard POSIX exit code 127 when command cannot be executed.
    unsafe { sys::_exit(127) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flat_image_config() {
        let json = r#"{"entrypoint":["/app"],"cmd":["--port","80"],"env":["A=1"],"working_dir":"/srv","user":"1000"}"#;
        let cfg = parse_image_config(json);
        assert_eq!(cfg.entrypoint, Some(vec!["/app".to_string()]));
        assert_eq!(cfg.cmd, Some(vec!["--port".to_string(), "80".to_string()]));
        assert_eq!(cfg.env, vec!["A=1".to_string()]);
        assert_eq!(cfg.working_dir.as_deref(), Some("/srv"));
        assert_eq!(cfg.user.as_deref(), Some("1000"));
    }

    #[test]
    fn parses_nested_oci_image_config_case_insensitively() {
        let json = r#"{"architecture":"amd64","config":{"Entrypoint":["/bin/ep"],"Cmd":["run"],"Env":["PATH=/bin"],"WorkingDir":"/work","User":"nobody"}}"#;
        let cfg = parse_image_config(json);
        assert_eq!(cfg.entrypoint, Some(vec!["/bin/ep".to_string()]));
        assert_eq!(cfg.cmd, Some(vec!["run".to_string()]));
        assert_eq!(cfg.env, vec!["PATH=/bin".to_string()]);
        assert_eq!(cfg.working_dir.as_deref(), Some("/work"));
        assert_eq!(cfg.user.as_deref(), Some("nobody"));
    }
}
