use crate::dns::{self, DnsTable};
use crate::oci::ContainerManager;
use crate::sys::{self, close_fd};
use crate::sys_fs::{read_file_str, serve_vsock_loop};
use std::io::{self, Read, Write};
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use tinbox_proto::{
    read_frame, write_frame, GuestRequest, GuestResponse, GuestVmInfo, GUEST_RPC_VSOCK_PORT,
};

struct FdStream(c_int);

impl Read for FdStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        crate::sys_fs::read_fd(self.0, buf)
    }
}

impl Write for FdStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: buf is valid readable memory of length buf.len().
            let n = unsafe { sys::write(self.0, buf.as_ptr() as *const c_void, buf.len()) };
            if n < 0 {
                let err = sys::last_errno();
                if err == sys::EINTR {
                    continue;
                }
                return Err(io::Error::from_raw_os_error(err));
            }
            return Ok(n as usize);
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for FdStream {
    fn drop(&mut self) {
        close_fd(self.0);
    }
}

fn read_meminfo_mib() -> (u64, u64) {
    let Ok(text) = read_file_str("/proc/meminfo") else {
        return (0, 0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    (total_kb / 1024, avail_kb / 1024)
}

fn read_kernel_release() -> String {
    if let Ok(rel) = read_file_str("/proc/sys/kernel/osrelease") {
        return rel.trim().to_string();
    }
    "unknown".to_string()
}

fn read_uptime_secs() -> u64 {
    read_file_str("/proc/uptime")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .map_or(0, |secs| secs as u64)
}

fn handle_request(
    req: GuestRequest,
    mgr: &ContainerManager,
    dns: &DnsTable,
    shutdown: &Arc<AtomicBool>,
) -> GuestResponse {
    match req {
        GuestRequest::Ping => GuestResponse::Pong,
        GuestRequest::Info => {
            let (mem_total_mib, mem_avail_mib) = read_meminfo_mib();
            let (container_count, running_count) = mgr.counts();
            GuestResponse::Info(GuestVmInfo {
                kernel_release: read_kernel_release(),
                cpus: sys::online_cpus(),
                mem_total_mib,
                mem_avail_mib,
                uptime_secs: read_uptime_secs(),
                container_count,
                running_count,
            })
        }
        GuestRequest::RunContainer(spec) => match mgr.run_container(spec) {
            Ok(info) => GuestResponse::Container(info),
            Err(e) => GuestResponse::Error(e),
        },
        GuestRequest::StopContainer { id, timeout_secs } => {
            match mgr.stop_container(&id, timeout_secs) {
                Ok(info) => GuestResponse::Container(info),
                Err(e) => GuestResponse::Error(e),
            }
        }
        GuestRequest::RemoveContainer { id, force } => match mgr.remove_container(&id, force) {
            Ok(()) => GuestResponse::Ok,
            Err(e) => GuestResponse::Error(e),
        },
        GuestRequest::ListContainers => GuestResponse::Containers(mgr.list()),
        GuestRequest::InspectContainer { id } => match mgr.inspect(&id) {
            Ok(info) => GuestResponse::Container(info),
            Err(e) => GuestResponse::Error(e),
        },
        GuestRequest::GetLogs { id, tail, offset } => match mgr.get_logs(&id, tail, offset) {
            Ok((cid, data, next_offset)) => GuestResponse::Logs {
                id: cid,
                data,
                next_offset,
            },
            Err(e) => GuestResponse::Error(e),
        },
        GuestRequest::DnsUpdate { entries } => match dns::apply_updates(dns, &entries) {
            Ok(()) => GuestResponse::Ok,
            Err(e) => GuestResponse::Error(e),
        },
        GuestRequest::Shutdown => {
            shutdown.store(true, Ordering::SeqCst);
            GuestResponse::Ok
        }
    }
}

fn handle_client(fd: c_int, mgr: ContainerManager, dns: DnsTable, shutdown: Arc<AtomicBool>) {
    let mut stream = FdStream(fd);
    loop {
        let req: GuestRequest = match read_frame(&mut stream) {
            Ok(r) => r,
            Err(e) => {
                if e.kind() != io::ErrorKind::UnexpectedEof {
                    eprintln!("[guestd] rpc read_frame error: {e}");
                }
                break;
            }
        };
        let is_shutdown = matches!(req, GuestRequest::Shutdown);
        let resp = handle_request(req, &mgr, &dns, &shutdown);
        if let Err(e) = write_frame(&mut stream, &resp) {
            eprintln!("[guestd] rpc write_frame error: {e}");
            break;
        }
        if is_shutdown {
            break;
        }
    }
}

pub fn serve(
    mgr: ContainerManager,
    dns: DnsTable,
    shutdown: Arc<AtomicBool>,
) -> Result<(), String> {
    serve_vsock_loop(GUEST_RPC_VSOCK_PORT, 32, "RPC", &shutdown, |client_fd| {
        let m = mgr.clone();
        let d = dns.clone();
        let s = shutdown.clone();
        let _h = thread::spawn(move || handle_client(client_fd, m, d, s));
    })
}
