//! RPC dispatch, OpenVMM CLI builder, and guest health-check helpers for the shared VM daemon.

use std::fs;
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::{
    read_frame, write_frame, GuestRequest, GuestResponse, GuestVmInfo, GUEST_RPC_VSOCK_PORT,
};

use crate::settings::SharedVmConfig;
use crate::shared_vm::port_mgr::DynamicPortManager;
use crate::shared_vm::{DaemonRequest, DaemonResponse, SharedVmStatus, SHARED_VM_PIPE};
use crate::vmm::openvmm_rpc::{RecvError, UnixStream};
use crate::win_pipe::{connect_client, PipeStream};

struct UnixIo(UnixStream);

impl Read for UnixIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.recv_chunk(buf) {
            Ok(n) => Ok(n),
            Err(RecvError::TimedOut) => Err(io::Error::new(io::ErrorKind::TimedOut, "timeout")),
            Err(RecvError::Wsa(code)) => Err(io::Error::from_raw_os_error(code)),
        }
    }
}

impl Write for UnixIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .write_all(buf)
            .map(|()| buf.len())
            .map_err(io::Error::other)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct SharedState {
    pub(crate) cpus: u32,
    pub(crate) memory_mib: u64,
    pub(crate) idle_shutdown_secs: u64,
    pub(crate) openvmm_pid: u32,
    pub(crate) vsock_path: PathBuf,
    pub(crate) started_at: Instant,
    pub(crate) idle_since: Option<Instant>,
    pub(crate) last_info: Option<GuestVmInfo>,
    pub(crate) stdin_keepalive: Arc<Mutex<Option<ChildStdin>>>,
}

impl SharedState {
    pub(crate) fn drop_stdin_keepalive(&self) {
        if let Ok(mut guard) = self.stdin_keepalive.lock() {
            drop(guard.take());
        }
    }
    pub(crate) fn build_status(&self, running: bool) -> SharedVmStatus {
        let (container_count, running_count, mem_used_mb, kernel_release, guest_uptime) =
            match &self.last_info {
                Some(info) => (
                    info.container_count,
                    info.running_count,
                    info.mem_total_mib.saturating_sub(info.mem_avail_mib),
                    info.kernel_release.clone(),
                    info.uptime_secs,
                ),
                None => (
                    0,
                    0,
                    0,
                    "unknown".to_owned(),
                    self.started_at.elapsed().as_secs(),
                ),
            };
        let idle_secs = if running_count == 0 {
            self.idle_since.map_or(0, |t| t.elapsed().as_secs())
        } else {
            0
        };
        SharedVmStatus {
            running,
            pid: Some(std::process::id()),
            openvmm_pid: Some(self.openvmm_pid),
            cpus: self.cpus,
            memory_mib: self.memory_mib,
            memory_used_mb: mem_used_mb,
            uptime_secs: guest_uptime.max(self.started_at.elapsed().as_secs()),
            container_count,
            running_count,
            idle_secs,
            idle_shutdown_secs: self.idle_shutdown_secs,
            kernel_release,
            vsock_path: self.vsock_path.to_string_lossy().into_owned(),
            pipe_name: SHARED_VM_PIPE.to_owned(),
        }
    }

    pub(crate) fn update_info(&mut self, info: GuestVmInfo) {
        if info.running_count == 0 {
            if self.idle_since.is_none() {
                self.idle_since = Some(Instant::now());
            }
        } else {
            self.idle_since = None;
        }
        self.last_info = Some(info);
    }

    pub(crate) fn mark_active(&mut self) {
        self.idle_since = None;
    }
}

pub(crate) struct OpenVmmLaunchPaths<'a> {
    pub(crate) kernel_path: &'a Path,
    pub(crate) rootfs_path: &'a Path,
    pub(crate) cache_dir: &'a Path,
    pub(crate) vsock_path: &'a Path,
    pub(crate) console_log: &'a Path,
    pub(crate) vmm_log: &'a Path,
}

fn build_shared_vm_cmdline(drives: &[char]) -> String {
    let mut parts = vec![
        "console=hvc0".to_owned(),
        "root=/dev/vda".to_owned(),
        "ro".to_owned(),
        "rootfstype=erofs".to_owned(),
        "init=/sbin/tinbox-guestd".to_owned(),
        "quiet".to_owned(),
        "reboot=a".to_owned(),
        "panic=1".to_owned(),
    ];
    for d in drives {
        if d.is_ascii_alphabetic() {
            parts.push(format!("tinbox.host_drive={}", d.to_ascii_lowercase()));
        }
    }
    parts.join(" ")
}

pub(crate) fn build_shared_vm_args(
    cfg: &SharedVmConfig,
    paths: &OpenVmmLaunchPaths<'_>,
    drives: &[char],
) -> Vec<String> {
    let cpus = cfg.resolved_cpus();
    let mem_mib = cfg.memory_mib.clamp(256, 65_536);
    let cmdline = build_shared_vm_cmdline(drives);

    let mut args = vec![
        "--hypervisor".to_owned(),
        "whp".to_owned(),
        "--hv".to_owned(),
        "--single-process".to_owned(),
        "-p".to_owned(),
        cpus.to_string(),
        "-m".to_owned(),
        format!("{mem_mib}M"),
        "-k".to_owned(),
        paths.kernel_path.to_string_lossy().into_owned(),
        "-c".to_owned(),
        cmdline,
        "--virtio-blk".to_owned(),
        format!("file:{},ro", paths.rootfs_path.to_string_lossy()),
        "--net".to_owned(),
        "consomme".to_owned(),
        "--virtio-vsock-path".to_owned(),
        paths.vsock_path.to_string_lossy().into_owned(),
        "--virtio-fs".to_owned(),
        format!("tinbox_cache,{}", paths.cache_dir.to_string_lossy()),
    ];

    for d in drives {
        if d.is_ascii_alphabetic() {
            let lower = d.to_ascii_lowercase();
            let upper = d.to_ascii_uppercase();
            args.push("--virtio-fs".to_owned());
            args.push(format!("host_{lower},{upper}:\\"));
        }
    }

    args.extend([
        "--virtio-console".to_owned(),
        format!("file={}", paths.console_log.to_string_lossy()),
        "--log-file".to_owned(),
        paths.vmm_log.to_string_lossy().into_owned(),
        "--guest-reset-action".to_owned(),
        "exit:0".to_owned(),
        "--guest-shutdown-action".to_owned(),
        "exit:0".to_owned(),
        "--guest-crash-action".to_owned(),
        "exit:1".to_owned(),
    ]);
    args
}

pub(crate) fn rpc_guest_call(
    vsock_path: &Path,
    req: &GuestRequest,
    timeout: Duration,
) -> Result<GuestResponse, String> {
    let stream = crate::shared_vm::vsock_connect(vsock_path, GUEST_RPC_VSOCK_PORT, timeout)?;
    if let Err(err) = stream.set_read_timeout(Some(timeout)) {
        eprintln!("Warning: vsock RPC read timeout failed: {err}");
    }
    let mut io_stream = UnixIo(stream);
    write_frame(&mut io_stream, req).map_err(|e| format!("RPC write failed: {e}"))?;
    read_frame(&mut io_stream).map_err(|e| format!("RPC read failed: {e}"))
}

pub(crate) fn wait_for_guest_ready(
    vsock_path: &Path,
    child: &mut Child,
    console_log: &Path,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let tail = read_log_tail(console_log, 2048);
            return Err(format!(
                "Shared OpenVMM exited early ({status}) during boot.\n{tail}"
            ));
        }
        match rpc_guest_call(vsock_path, &GuestRequest::Ping, Duration::from_secs(2)) {
            Ok(GuestResponse::Pong) => return Ok(()),
            Ok(other) => return Err(format!("Unexpected ping response from guestd: {other:?}")),
            Err(_) => {
                if Instant::now() >= deadline {
                    let tail = read_log_tail(console_log, 2048);
                    return Err(format!(
                        "Timed out waiting for tinbox-guestd RPC on AF_VSOCK:{GUEST_RPC_VSOCK_PORT}.\n{tail}"
                    ));
                }
                thread::sleep(Duration::from_millis(120));
            }
        }
    }
}

fn read_log_tail(path: &Path, max_bytes: usize) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

pub(crate) fn poke_pipe_to_unblock() {
    if let Ok(mut s) = connect_client(SHARED_VM_PIPE, 250) {
        if let Err(err) = s.write_all(b"") {
            eprintln!("Warning: pipe wake write error: {err}");
        }
    }
}

pub(crate) fn handle_pipe_client(
    mut stream: PipeStream,
    state: &Arc<Mutex<SharedState>>,
    port_mgr: &Arc<DynamicPortManager>,
    shutting_down: &Arc<AtomicBool>,
) {
    let mut len_buf = [0u8; 4];
    match stream.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return,
        Err(err) => {
            eprintln!("shared_vm daemon pipe read length error: {err}");
            return;
        }
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > tinbox_proto::MAX_FRAME_LEN {
        send_pipe_response(
            &mut stream,
            &DaemonResponse::Error(format!("Invalid pipe frame length: {len}")),
        );
        return;
    }
    let mut raw = vec![0u8; len];
    if let Err(err) = stream.read_exact(&mut raw) {
        eprintln!("shared_vm daemon pipe read payload error: {err}");
        return;
    }
    let req: DaemonRequest = match serde_json::from_slice(&raw) {
        Ok(r) => r,
        Err(err) => {
            send_pipe_response(
                &mut stream,
                &DaemonResponse::Error(format!("Bad request JSON: {err}")),
            );
            return;
        }
    };
    let vsock_path = match state.lock() {
        Ok(g) => g.vsock_path.clone(),
        Err(_) => {
            send_pipe_response(
                &mut stream,
                &DaemonResponse::Error("Daemon state lock poisoned".to_owned()),
            );
            return;
        }
    };

    let resp = dispatch_request(req, &vsock_path, state, port_mgr, shutting_down);
    send_pipe_response(&mut stream, &resp);
    if shutting_down.load(Ordering::SeqCst) {
        poke_pipe_to_unblock();
    }
}

fn send_pipe_response(stream: &mut PipeStream, resp: &DaemonResponse) {
    if let Err(err) = write_frame(stream, resp) {
        eprintln!("shared_vm daemon response write error: {err}");
    }
}

fn dispatch_request(
    req: DaemonRequest,
    vsock_path: &Path,
    state: &Arc<Mutex<SharedState>>,
    port_mgr: &Arc<DynamicPortManager>,
    shutting_down: &Arc<AtomicBool>,
) -> DaemonResponse {
    match req {
        DaemonRequest::Status => {
            if let Ok(GuestResponse::Info(info)) =
                rpc_guest_call(vsock_path, &GuestRequest::Info, Duration::from_secs(3))
            {
                if let Ok(mut g) = state.lock() {
                    g.update_info(info);
                }
            }
            match state.lock() {
                Ok(g) => {
                    DaemonResponse::Status(g.build_status(!shutting_down.load(Ordering::Relaxed)))
                }
                Err(_) => DaemonResponse::Error("Daemon state lock poisoned".to_owned()),
            }
        }
        DaemonRequest::ListPorts => DaemonResponse::Ports(port_mgr.list_forwards()),
        DaemonRequest::StopVm => {
            port_mgr.stop_all();
            if let Err(err) =
                rpc_guest_call(vsock_path, &GuestRequest::Shutdown, Duration::from_secs(3))
            {
                eprintln!("Warning: guest shutdown RPC returned error: {err}");
            }
            if let Ok(g) = state.lock() {
                g.drop_stdin_keepalive();
            }
            shutting_down.store(true, Ordering::SeqCst);
            DaemonResponse::Ok
        }
        DaemonRequest::Guest(guest_req) => {
            handle_guest_request(guest_req, vsock_path, state, port_mgr, shutting_down)
        }
    }
}

fn handle_guest_request(
    req: GuestRequest,
    vsock_path: &Path,
    state: &Arc<Mutex<SharedState>>,
    port_mgr: &Arc<DynamicPortManager>,
    shutting_down: &Arc<AtomicBool>,
) -> DaemonResponse {
    let run_ports = match &req {
        GuestRequest::RunContainer(spec) => Some(spec.ports.clone()),
        _ => None,
    };
    let remove_key = match &req {
        GuestRequest::StopContainer { id, .. } | GuestRequest::RemoveContainer { id, .. } => {
            Some(id.clone())
        }
        _ => None,
    };
    let is_shutdown = matches!(req, GuestRequest::Shutdown);

    let guest_resp = match rpc_guest_call(vsock_path, &req, Duration::from_secs(30)) {
        Ok(r) => r,
        Err(err) => return DaemonResponse::Error(err),
    };

    if let GuestResponse::Info(ref info) = guest_resp {
        if let Ok(mut g) = state.lock() {
            g.update_info(info.clone());
        }
    }
    if let (Some(ports), GuestResponse::Container(ref info)) = (run_ports, &guest_resp) {
        if let Ok(mut g) = state.lock() {
            g.mark_active();
        }
        if !ports.is_empty() {
            let ip: Ipv4Addr = match info.ip.parse() {
                Ok(a) => a,
                Err(err) => {
                    return DaemonResponse::Error(format!(
                        "Guest returned invalid container IP '{}': {err}",
                        info.ip
                    ));
                }
            };
            if let Err(err) = port_mgr.add_forwards(&info.id, ip, &ports) {
                if let Err(stop_err) = rpc_guest_call(
                    vsock_path,
                    &GuestRequest::StopContainer {
                        id: info.id.clone(),
                        timeout_secs: 2,
                    },
                    Duration::from_secs(5),
                ) {
                    eprintln!("Warning: cleanup StopContainer failed: {stop_err}");
                }
                if let Err(rm_err) = rpc_guest_call(
                    vsock_path,
                    &GuestRequest::RemoveContainer {
                        id: info.id.clone(),
                        force: true,
                    },
                    Duration::from_secs(5),
                ) {
                    eprintln!("Warning: cleanup RemoveContainer failed: {rm_err}");
                }
                return DaemonResponse::Error(err);
            }
        }
    }
    if let Some(key) = remove_key {
        port_mgr.remove_container(&key);
        if let GuestResponse::Container(ref info) = guest_resp {
            port_mgr.remove_container(&info.id);
        }
    }
    if is_shutdown {
        port_mgr.stop_all();
        if let Ok(g) = state.lock() {
            g.drop_stdin_keepalive();
        }
        shutting_down.store(true, Ordering::SeqCst);
    }

    DaemonResponse::Guest(guest_resp)
}
