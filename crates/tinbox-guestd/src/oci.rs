use crate::dns::{self, DnsTable};
use crate::init::LOGS_ROOT;
use crate::netlink;
use crate::oci_caps::{compute_cap_mask, parse_rlimits, resolve_user};
use crate::oci_launch::{
    attach_container_veth, find_path_env, load_image_config, merge_argv, merge_env,
    run_intermediate_child, setup_cgroup, ChildLaunchCfg,
};
use crate::oci_mounts::{cleanup_mounts, prepare_mounts, ContainerMounts};
use crate::sys::{
    self, close_fd, cstr, current_time_ms, decode_wait_status, kill_pid, last_err, O_CLOEXEC,
    O_CREAT, O_WRONLY, SIGKILL, SIGTERM,
};
use crate::sys_fs::{
    make_pipe, mkdir_p, read_exact_fd, read_file_tail, write_all_fd, write_file_str,
};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tinbox_proto::{ContainerSpec, GuestContainerInfo, GUEST_BRIDGE_IP};

struct ContainerRecord {
    info: GuestContainerInfo,
    ip: Ipv4Addr,
    host_pid: Option<i32>,
    ns_pid: Option<i32>,
    veth_host: String,
    cgroup_dir: String,
    log_path: String,
    mounts: ContainerMounts,
    dns_names: Vec<String>,
}

struct ManagerState {
    containers: HashMap<String, ContainerRecord>,
    used_octets: Vec<bool>,
}

#[derive(Clone)]
pub struct ContainerManager {
    state: Arc<Mutex<ManagerState>>,
    dns: DnsTable,
}

impl ContainerManager {
    pub fn new(dns: DnsTable) -> Self {
        Self {
            state: Arc::new(Mutex::new(ManagerState {
                containers: HashMap::new(),
                used_octets: vec![false; 256],
            })),
            dns,
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        let Ok(guard) = self.state.lock() else {
            return (0, 0);
        };
        let total = guard.containers.len();
        let running = guard
            .containers
            .values()
            .filter(|r| r.info.status == "running")
            .count();
        (total, running)
    }

    pub fn list(&self) -> Vec<GuestContainerInfo> {
        let Ok(guard) = self.state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<GuestContainerInfo> =
            guard.containers.values().map(|r| r.info.clone()).collect();
        out.sort_by_key(|a| a.started_at_ms);
        out
    }

    pub fn inspect(&self, query: &str) -> Result<GuestContainerInfo, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "manager lock poisoned".to_string())?;
        find_record(&guard.containers, query)
            .map(|r| r.info.clone())
            .ok_or_else(|| format!("container not found: {query}"))
    }

    pub fn lookup_ns_pid(&self, query: &str) -> Result<i32, String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "manager lock poisoned".to_string())?;
        let rec = find_record(&guard.containers, query)
            .ok_or_else(|| format!("container not found: {query}"))?;
        if rec.info.status != "running" {
            return Err(format!(
                "container {} is not running ({})",
                rec.info.id, rec.info.status
            ));
        }
        rec.ns_pid
            .ok_or_else(|| format!("container {} has no namespace pid", rec.info.id))
    }

    pub fn get_logs(&self, query: &str, tail: usize) -> Result<(String, String), String> {
        let (id, log_path) = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "manager lock poisoned".to_string())?;
            let rec = find_record(&guard.containers, query)
                .ok_or_else(|| format!("container not found: {query}"))?;
            (rec.info.id.clone(), rec.log_path.clone())
        };
        let data = read_file_tail(&log_path, tail)?;
        Ok((id, data))
    }

    pub fn on_child_exit(&self, exited_pid: i32, wait_status: i32) {
        let code = decode_wait_status(wait_status);
        let now = current_time_ms();
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        for rec in guard.containers.values_mut() {
            if rec.host_pid == Some(exited_pid) {
                rec.info.status = "exited".to_string();
                rec.info.exit_code = Some(code);
                rec.info.finished_at_ms = Some(now);
                rec.info.pid = None;
                rec.host_pid = None;
                rec.ns_pid = None;
                break;
            }
        }
    }

    pub fn run_container(&self, spec: ContainerSpec) -> Result<GuestContainerInfo, String> {
        let ip = self.alloc_ip(&spec.id)?;
        let mounts = match prepare_mounts(&spec, ip) {
            Ok(m) => m,
            Err(e) => {
                self.free_ip(ip);
                return Err(e);
            }
        };
        match self.launch_prepared(&spec, ip, mounts) {
            Ok(info) => Ok(info),
            Err(e) => {
                self.free_ip(ip);
                Err(e)
            }
        }
    }

    fn launch_prepared(
        &self,
        spec: &ContainerSpec,
        ip: Ipv4Addr,
        mounts: ContainerMounts,
    ) -> Result<GuestContainerInfo, String> {
        let img_cfg = load_image_config(&mounts.merged_dir);
        let argv = merge_argv(&spec.entrypoint, &spec.cmd, &img_cfg);
        let mut envp = merge_env(&img_cfg.env, &spec.env);
        if spec.gpu {
            inject_gpu_env(&mut envp);
        }
        let workdir = spec
            .workdir
            .as_deref()
            .or(img_cfg.working_dir.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or("/")
            .to_string();
        let identity = resolve_user(
            &mounts.merged_dir,
            spec.user.as_deref().or(img_cfg.user.as_deref()),
        );
        let cap_mask = compute_cap_mask(&spec.cap_add, &spec.cap_drop);
        let rlimits = parse_rlimits(&spec.rlimits);
        let hostname = spec.hostname.as_deref().unwrap_or(&spec.name).to_string();
        let short_id: String = spec.id.chars().take(8).collect();
        let veth_host = format!("vh-{short_id}");
        let veth_peer = format!("vp-{short_id}");
        let cgroup_dir = setup_cgroup(&spec.id, spec.cpus, spec.memory_mib, spec.pids_limit);
        let log_path = format!("{LOGS_ROOT}/{}.log", spec.id);

        if let Err(e) = mkdir_p(LOGS_ROOT, 0o755) {
            eprintln!("[guestd] mkdir {LOGS_ROOT}: {e}");
        }
        let c_log = cstr(&log_path)?;
        // SAFETY: Opening log file with O_CREAT|O_WRONLY|O_CLOEXEC in parent before fork.
        let log_fd = unsafe { sys::open(c_log.as_ptr(), O_WRONLY | O_CREAT | O_CLOEXEC, 0o644) };
        if log_fd < 0 {
            cleanup_mounts(&mounts);
            return Err(last_err(&format!("open log {log_path}")));
        }

        let (ready_rd, ready_wr) = make_pipe()?;
        let (net_rd, net_wr) = make_pipe()?;
        let (pid_rd, pid_wr) = make_pipe()?;

        let c_argv: Vec<CString> = argv
            .iter()
            .map(|a| cstr(a))
            .collect::<Result<Vec<_>, _>>()?;
        let c_envp: Vec<CString> = envp
            .iter()
            .map(|e| cstr(e))
            .collect::<Result<Vec<_>, _>>()?;
        let c_merged = cstr(&mounts.merged_dir)?;
        let c_workdir = cstr(&workdir)?;
        let path_env = find_path_env(&envp);
        let br_gw: Ipv4Addr = GUEST_BRIDGE_IP
            .parse()
            .unwrap_or(Ipv4Addr::new(172, 20, 0, 1));
        let has_bridge = crate::init::should_isolate_container_net();
        let cgroup_procs = format!("{cgroup_dir}/cgroup.procs");

        // SAFETY: fork() creates the intermediate namespace holder; all CStrings are pre-built.
        let host_pid = unsafe { sys::fork() };
        if host_pid < 0 {
            for fd in [log_fd, ready_rd, ready_wr, net_rd, net_wr, pid_rd, pid_wr] {
                close_fd(fd);
            }
            cleanup_mounts(&mounts);
            return Err(last_err("fork container"));
        }
        if host_pid == 0 {
            close_fd(ready_rd);
            close_fd(net_wr);
            close_fd(pid_rd);
            run_intermediate_child(ChildLaunchCfg {
                ready_wr,
                net_rd,
                pid_wr,
                log_fd,
                peer_name: &veth_peer,
                ip,
                gw: br_gw,
                merged_dir: c_merged.to_str().unwrap_or("/"),
                hostname: &hostname,
                workdir: c_workdir.as_ptr(),
                identity,
                cap_mask,
                rlimits,
                argv: c_argv,
                envp: c_envp,
                path_env,
                dxg_rdev: mounts.dxg_rdev,
                isolate_net: has_bridge,
            });
        }

        close_fd(ready_wr);
        close_fd(net_rd);
        close_fd(pid_wr);
        close_fd(log_fd);

        let mut ready_byte = [0u8; 1];
        if read_exact_fd(ready_rd, &mut ready_byte).is_err() || ready_byte[0] != 1 {
            for fd in [ready_rd, net_wr, pid_rd] {
                close_fd(fd);
            }
            let _k = kill_pid(host_pid, SIGKILL);
            cleanup_mounts(&mounts);
            return Err("container child failed before unshare".to_string());
        }
        close_fd(ready_rd);

        if let Err(e) = write_file_str(&cgroup_procs, &format!("{host_pid}\n")) {
            eprintln!("[guestd] cgroup attach {host_pid}: {e}");
        }
        if has_bridge {
            if let Err(e) = attach_container_veth(&veth_host, &veth_peer, host_pid as u32) {
                eprintln!("[guestd] veth setup for {} failed: {e}", spec.id);
            }
        }
        let _w = write_all_fd(net_wr, &[1u8]);
        close_fd(net_wr);

        let mut ns_pid_bytes = [0u8; 4];
        let ns_pid = if read_exact_fd(pid_rd, &mut ns_pid_bytes).is_ok() {
            let p = i32::from_ne_bytes(ns_pid_bytes);
            if p > 0 {
                Some(p)
            } else {
                None
            }
        } else {
            None
        };
        close_fd(pid_rd);

        let mut dns_names = vec![spec.name.clone()];
        for alias in &spec.dns_aliases {
            if !dns_names.contains(alias) {
                dns_names.push(alias.clone());
            }
        }
        dns::register_aliases(&self.dns, &dns_names, ip);

        let info = GuestContainerInfo {
            id: spec.id.clone(),
            name: spec.name.clone(),
            image: spec.image.clone(),
            ip: if has_bridge {
                ip.to_string()
            } else {
                "127.0.0.1".to_owned()
            },
            status: "running".to_string(),
            exit_code: None,
            pid: ns_pid.map(|p| p as u32),
            ports: spec.ports.clone(),
            dns_aliases: spec.dns_aliases.clone(),
            started_at_ms: current_time_ms(),
            finished_at_ms: None,
        };
        if let Ok(mut guard) = self.state.lock() {
            guard.containers.insert(
                spec.id.clone(),
                ContainerRecord {
                    info: info.clone(),
                    ip,
                    host_pid: Some(host_pid),
                    ns_pid,
                    veth_host,
                    cgroup_dir,
                    log_path,
                    mounts,
                    dns_names,
                },
            );
        }
        Ok(info)
    }

    pub fn stop_container(
        &self,
        query: &str,
        timeout_secs: u32,
    ) -> Result<GuestContainerInfo, String> {
        let host_pid = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "manager lock poisoned".to_string())?;
            find_record(&guard.containers, query)
                .ok_or_else(|| format!("container not found: {query}"))?
                .host_pid
        };
        if let Some(pid) = host_pid {
            let _t = kill_pid(pid, SIGTERM);
            let deadline = Instant::now() + Duration::from_secs(u64::from(timeout_secs.max(1)));
            while Instant::now() < deadline && self.is_pid_running(query) {
                thread::sleep(Duration::from_millis(50));
            }
            if self.is_pid_running(query) {
                let _k = kill_pid(pid, SIGKILL);
                thread::sleep(Duration::from_millis(100));
            }
        }
        self.inspect(query)
    }

    pub fn remove_container(&self, query: &str, force: bool) -> Result<(), String> {
        let (is_running, id) = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "manager lock poisoned".to_string())?;
            let rec = find_record(&guard.containers, query)
                .ok_or_else(|| format!("container not found: {query}"))?;
            (rec.info.status == "running", rec.info.id.clone())
        };
        if is_running {
            if !force {
                return Err(format!(
                    "container {id} is running; stop it or pass force=true"
                ));
            }
            if let Err(e) = self.stop_container(&id, 3) {
                eprintln!("[guestd] force stop {id}: {e}");
            }
        }
        let rec = {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| "manager lock poisoned".to_string())?;
            guard.containers.remove(&id)
        };
        if let Some(rec) = rec {
            dns::remove_aliases(&self.dns, &rec.dns_names);
            if let Err(e) = netlink::del_link(&rec.veth_host) {
                eprintln!("[guestd] del_link {}: {e}", rec.veth_host);
            }
            cleanup_mounts(&rec.mounts);
            if !rec.cgroup_dir.is_empty() {
                if let Err(e) = fs::remove_dir(&rec.cgroup_dir) {
                    if Path::new(&rec.cgroup_dir).exists() {
                        eprintln!("[guestd] rmdir {}: {e}", rec.cgroup_dir);
                    }
                }
            }
            if let Err(e) = fs::remove_file(&rec.log_path) {
                if Path::new(&rec.log_path).exists() {
                    eprintln!("[guestd] rm {}: {e}", rec.log_path);
                }
            }
            self.free_ip(rec.ip);
        }
        Ok(())
    }

    pub fn stop_all(&self) {
        let ids: Vec<String> = self
            .list()
            .into_iter()
            .filter(|c| c.status == "running")
            .map(|c| c.id)
            .collect();
        for id in ids {
            if let Err(e) = self.stop_container(&id, 2) {
                eprintln!("[guestd] shutdown stop {id}: {e}");
            }
        }
    }

    fn is_pid_running(&self, query: &str) -> bool {
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        find_record(&guard.containers, query).is_some_and(|r| r.info.status == "running")
    }

    fn alloc_ip(&self, id: &str) -> Result<Ipv4Addr, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "manager lock poisoned".to_string())?;
        if guard.containers.contains_key(id) {
            return Err(format!("container id already exists: {id}"));
        }
        for octet in 10u8..=254u8 {
            if !guard.used_octets[octet as usize] {
                guard.used_octets[octet as usize] = true;
                return Ok(Ipv4Addr::new(172, 20, 0, octet));
            }
        }
        Err("no free container IPs in 172.20.0.10-254".to_string())
    }

    fn free_ip(&self, ip: Ipv4Addr) {
        let octet = ip.octets()[3] as usize;
        if let Ok(mut guard) = self.state.lock() {
            if octet < guard.used_octets.len() {
                guard.used_octets[octet] = false;
            }
        }
    }
}

fn find_record<'a>(
    map: &'a HashMap<String, ContainerRecord>,
    query: &str,
) -> Option<&'a ContainerRecord> {
    map.get(query)
        .or_else(|| map.values().find(|r| r.info.name == query))
}

fn inject_gpu_env(envp: &mut Vec<String>) {
    const WSL_LIB: &str = "/usr/lib/wsl/lib";
    if let Some(entry) = envp
        .iter_mut()
        .find(|kv| kv.starts_with("LD_LIBRARY_PATH="))
    {
        if !entry
            .split(':')
            .any(|p| p == WSL_LIB || p == format!("LD_LIBRARY_PATH={WSL_LIB}"))
        {
            entry.push(':');
            entry.push_str(WSL_LIB);
        }
    } else {
        envp.push(format!("LD_LIBRARY_PATH={WSL_LIB}"));
    }
    if let Some(entry) = envp.iter_mut().find(|kv| kv.starts_with("PATH=")) {
        if !entry.split(':').any(|p| p == WSL_LIB) {
            entry.push(':');
            entry.push_str(WSL_LIB);
        }
    } else {
        envp.push(format!(
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:{WSL_LIB}"
        ));
    }
}
