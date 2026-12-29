//! Multi-container lifecycle management under `.cache/containers/<id>/`.
//!
//! Provides detached launch (`-d`, `--name`) via a background supervisor process
//! (`tinbox __supervise <id>`), Win32 PID reconciliation (`OpenProcess` + `GetExitCodeProcess`),
//! live log streaming (`logs [-f] [--tail N]`), graceful stop with hard-kill fallback (`stop`),
//! container listing (`ps [-a]`), and removal (`rm [-f]`).

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::size_of;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::exec::send_shutdown_command;
use crate::mesh::{
    build_mesh_dns_table, build_mesh_tcp_routes, MeshHostMapping, MeshTcpRoute, OpenVmmMeshRelay,
    DEFAULT_MESH_VSOCK_PORT,
};
use crate::oci::base64::encode_url_nopad;
use crate::virtio::fs::FsCacheMode;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::openvmm_backend::{run_openvmm, OpenVmmConfig};
use crate::vmm::runner::{run_microvm, FsMountConfig, VmConfig};
use crate::vmm::VmmBackend;
use crate::volume::BlockVolumeMount;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const STILL_ACTIVE: u32 = 259;

/// Default guest TCP port for the in-guest `whpx-ctr-init` exec agent.
pub const DEFAULT_EXEC_GUEST_PORT: u16 = 19001;

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct StartupInfoW {
    cb: u32,
    lp_reserved: *mut u16,
    lp_desktop: *mut u16,
    lp_title: *mut u16,
    dw_x: u32,
    dw_y: u32,
    dw_x_size: u32,
    dw_y_size: u32,
    dw_x_count_chars: u32,
    dw_y_count_chars: u32,
    dw_fill_attribute: u32,
    dw_flags: u32,
    w_show_window: u16,
    cb_reserved2: u16,
    lp_reserved2: *mut u8,
    h_std_input: *mut c_void,
    h_std_output: *mut c_void,
    h_std_error: *mut c_void,
}

#[repr(C)]
struct ProcessInformation {
    h_process: *mut c_void,
    h_thread: *mut c_void,
    dw_process_id: u32,
    dw_thread_id: u32,
}

#[repr(C)]
#[derive(Default)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(
        dw_desired_access: u32,
        b_inherit_handle: i32,
        dw_process_id: u32,
    ) -> *mut c_void;
    fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
    fn TerminateProcess(h_process: *mut c_void, u_exit_code: u32) -> i32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
    fn GetLastError() -> u32;
    fn K32GetProcessMemoryInfo(
        h_process: *mut c_void,
        ppsmem_counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
    fn GetProcessTimes(
        h_process: *mut c_void,
        lp_creation_time: *mut FileTime,
        lp_exit_time: *mut FileTime,
        lp_kernel_time: *mut FileTime,
        lp_user_time: *mut FileTime,
    ) -> i32;
    fn CreateProcessW(
        lp_application_name: *const u16,
        lp_command_line: *mut u16,
        lp_process_attributes: *const c_void,
        lp_thread_attributes: *const c_void,
        b_inherit_handles: i32,
        dw_creation_flags: u32,
        lp_environment: *const c_void,
        lp_current_directory: *const u16,
        lp_startup_info: *const StartupInfoW,
        lp_process_information: *mut ProcessInformation,
    ) -> i32;
}

/// Spawns `exe __supervise <id>` completely detached with `bInheritHandles = FALSE` so the
/// supervisor never inherits parent stdout/stderr pipes (e.g., PowerShell/CI capture pipes).
fn spawn_detached_supervisor_no_inherit(exe: &Path, id: &str) -> Result<u32, String> {
    let app_str = exe.to_string_lossy();
    let app_wide: Vec<u16> = app_str.encode_utf16().chain(std::iter::once(0)).collect();
    let cmd_str = format!("\"{app_str}\" __supervise {id}");
    let mut cmd_wide: Vec<u16> = cmd_str.encode_utf16().chain(std::iter::once(0)).collect();

    let si = StartupInfoW {
        cb: size_of::<StartupInfoW>() as u32,
        lp_reserved: ptr::null_mut(),
        lp_desktop: ptr::null_mut(),
        lp_title: ptr::null_mut(),
        dw_x: 0,
        dw_y: 0,
        dw_x_size: 0,
        dw_y_size: 0,
        dw_x_count_chars: 0,
        dw_y_count_chars: 0,
        dw_fill_attribute: 0,
        dw_flags: 0,
        w_show_window: 0,
        cb_reserved2: 0,
        lp_reserved2: ptr::null_mut(),
        h_std_input: ptr::null_mut(),
        h_std_output: ptr::null_mut(),
        h_std_error: ptr::null_mut(),
    };
    let mut pi = ProcessInformation {
        h_process: ptr::null_mut(),
        h_thread: ptr::null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };

    // SAFETY: `app_wide` and `cmd_wide` are valid null-terminated UTF-16 buffers (`cmd_wide`
    // is mutable as required by `CreateProcessW`), `si.cb` matches `sizeof(STARTUPINFOW)`, and
    // `b_inherit_handles = 0` ensures zero handle inheritance.
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_wide.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_NO_WINDOW | DETACHED_PROCESS,
            ptr::null(),
            ptr::null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        // SAFETY: `GetLastError` reads thread-local Win32 error state.
        let err = unsafe { GetLastError() };
        return Err(format!(
            "CreateProcessW detached supervisor failed (win32 error {err})"
        ));
    }
    let _proc_h = WinHandle(pi.h_process);
    let _thread_h = WinHandle(pi.h_thread);
    Ok(pi.dw_process_id)
}

struct WinHandle(*mut c_void);

impl Drop for WinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is a valid Win32 handle returned by `OpenProcess`.
            let _ok = unsafe { CloseHandle(self.0) };
            self.0 = std::ptr::null_mut();
        }
    }
}

/// Live Win32 process memory and CPU telemetry for a single PID.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct ProcessMetrics {
    pub pid: u32,
    pub working_set_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub private_bytes: u64,
    pub cpu_kernel_ms: f64,
    pub cpu_user_ms: f64,
    pub cpu_total_ms: f64,
}

/// Live container resource telemetry combining supervisor and optional child VMM (`openvmm.exe`).
#[derive(Debug, Clone, Serialize)]
pub struct ContainerStatsSnapshot {
    pub id: String,
    pub name: String,
    pub image: String,
    pub backend: String,
    pub status: String,
    pub pid: Option<u32>,
    pub child_pid: Option<u32>,
    pub working_set_bytes: u64,
    pub memory_limit_bytes: u64,
    pub memory_percent: f64,
    pub cpu_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supervisor_metrics: Option<ProcessMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_metrics: Option<ProcessMetrics>,
}

fn filetime_to_ms(ft: &FileTime) -> f64 {
    let ticks = (u64::from(ft.dw_high_date_time) << 32) | u64::from(ft.dw_low_date_time);
    (ticks as f64) / 10_000.0
}

/// Queries live Win32 working-set RAM (`K32GetProcessMemoryInfo`) and CPU time (`GetProcessTimes`)
/// for a running Windows PID.
#[must_use]
pub fn query_process_metrics(pid: u32) -> Option<ProcessMetrics> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `OpenProcess` with query/read flags has no memory-safety preconditions.
    let mut raw =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid) };
    if raw.is_null() {
        // SAFETY: Fallback to `PROCESS_QUERY_LIMITED_INFORMATION` alone.
        raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    }
    if raw.is_null() {
        return None;
    }
    let handle = WinHandle(raw);

    let mut mem = ProcessMemoryCounters {
        cb: size_of::<ProcessMemoryCounters>() as u32,
        ..ProcessMemoryCounters::default()
    };
    // SAFETY: `handle.0` is a valid process handle and `mem.cb` matches `sizeof(ProcessMemoryCounters)`.
    let mem_ok = unsafe { K32GetProcessMemoryInfo(handle.0, &mut mem, mem.cb) };

    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: `handle.0` is a valid process handle and all `FileTime` outputs are writable.
    let time_ok =
        unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) };
    if mem_ok == 0 && time_ok == 0 {
        return None;
    }

    let cpu_kernel_ms = if time_ok != 0 {
        filetime_to_ms(&kernel)
    } else {
        0.0
    };
    let cpu_user_ms = if time_ok != 0 {
        filetime_to_ms(&user)
    } else {
        0.0
    };
    Some(ProcessMetrics {
        pid,
        working_set_bytes: if mem_ok != 0 {
            mem.working_set_size as u64
        } else {
            0
        },
        peak_working_set_bytes: if mem_ok != 0 {
            mem.peak_working_set_size as u64
        } else {
            0
        },
        private_bytes: if mem_ok != 0 {
            mem.pagefile_usage as u64
        } else {
            0
        },
        cpu_kernel_ms,
        cpu_user_ms,
        cpu_total_ms: cpu_kernel_ms + cpu_user_ms,
    })
}

/// Collects live Win32 RAM and CPU stats for a container (supervisor + child VM process).
#[must_use]
pub fn collect_container_stats(meta: &ContainerMeta) -> ContainerStatsSnapshot {
    let sup = meta.pid.and_then(query_process_metrics);
    let child = meta
        .child_pid
        .filter(|&cpid| Some(cpid) != meta.pid)
        .and_then(query_process_metrics);
    let working_set_bytes = sup
        .map_or(0, |m| m.working_set_bytes)
        .saturating_add(child.map_or(0, |m| m.working_set_bytes));
    let cpu_ms = sup.map_or(0.0, |m| m.cpu_total_ms) + child.map_or(0.0, |m| m.cpu_total_ms);
    let memory_limit_bytes = meta.memory_mib.saturating_mul(1024 * 1024);
    let memory_percent = if memory_limit_bytes > 0 {
        (working_set_bytes as f64 / memory_limit_bytes as f64) * 100.0
    } else {
        0.0
    };
    ContainerStatsSnapshot {
        id: meta.id.clone(),
        name: meta.name.clone(),
        image: meta.image.clone(),
        backend: meta.backend.clone(),
        status: meta.status.clone(),
        pid: meta.pid,
        child_pid: meta.child_pid,
        working_set_bytes,
        memory_limit_bytes,
        memory_percent,
        cpu_ms,
        supervisor_metrics: sup,
        child_metrics: child,
    }
}

/// Checks whether a Windows process ID is currently alive (`STILL_ACTIVE`).
#[must_use]
pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` has no memory-safety preconditions.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return false;
    }
    let handle = WinHandle(raw);
    let mut exit_code: u32 = 0;
    // SAFETY: `handle.0` is a valid process handle and `exit_code` is writable.
    let ok = unsafe { GetExitCodeProcess(handle.0, &mut exit_code) };
    ok != 0 && exit_code == STILL_ACTIVE
}

/// Forcefully terminates a Windows process ID if still running.
pub fn terminate_pid(pid: u32) -> Result<(), String> {
    if pid == 0 || !is_pid_alive(pid) {
        return Ok(());
    }
    // SAFETY: `OpenProcess` with `PROCESS_TERMINATE | SYNCHRONIZE` requests termination access.
    let raw = unsafe { OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid) };
    if raw.is_null() {
        if !is_pid_alive(pid) {
            return Ok(());
        }
        return Err(format!("OpenProcess({pid}) failed for termination"));
    }
    let handle = WinHandle(raw);
    // SAFETY: `handle.0` is a valid process handle with `PROCESS_TERMINATE` rights.
    let ok = unsafe { TerminateProcess(handle.0, 137) };
    if ok == 0 && is_pid_alive(pid) {
        return Err(format!("TerminateProcess({pid}) failed"));
    }
    // SAFETY: `handle.0` has `SYNCHRONIZE` rights; bounded wait for kernel cleanup.
    let _wait = unsafe { WaitForSingleObject(handle.0, 3_000) };
    Ok(())
}

/// Persisted port-forwarding specification stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredPortForward {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Persisted volume mount specification stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredVolumeMount {
    pub host_dir: String,
    pub guest_dir: String,
    pub tag: String,
    pub cache_mode: String,
}

/// Persisted named block volume mount stored in `meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBlockVolumeMount {
    pub volume_name: String,
    pub image_path: String,
    pub guest_dir: String,
}

/// Structured telemetry recorded when stopping a container via [`stop_container`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShutdownTelemetry {
    pub graceful: bool,
    pub used_force_kill: bool,
    pub method: String,
    pub stop_ms: f64,
    pub ports_released: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_bound_ports: Vec<u16>,
}

/// Persistent container metadata written to `.cache/containers/<id>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerMeta {
    pub id: String,
    pub name: String,
    pub image: String,
    pub backend: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    pub created_at_unix_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_unix_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at_unix_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default = "default_restart_policy")]
    pub restart_policy: String,
    #[serde(default)]
    pub restart_count: u32,
    #[serde(default)]
    pub manually_stopped: bool,
    pub port_forwards: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_port_forwards: Vec<StoredPortForward>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_hosts: Vec<MeshHostMapping>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mesh_tcp_routes: Vec<MeshTcpRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<StoredVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<StoredVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_volumes: Vec<StoredBlockVolumeMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default)]
    pub auto_remove: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_host_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_guest_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_token: Option<String>,
    pub enable_net: bool,
    pub cmd: Vec<String>,
    pub kernel_path: String,
    pub erofs_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openvmm_bin: Option<String>,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_stop: Option<ShutdownTelemetry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Input parameters for launching a detached container.
#[derive(Debug, Clone)]
pub struct DetachedLaunchSpec {
    pub name: Option<String>,
    pub image: String,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub port_forwards: Vec<PortForwardRule>,
    pub mesh_port_forwards: Vec<PortForwardRule>,
    pub mesh_hosts: Vec<MeshHostMapping>,
    pub mesh_tcp_routes: Vec<MeshTcpRoute>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub env: Vec<String>,
    pub workdir: Option<String>,
    pub user: Option<String>,
    pub auto_remove: bool,
    pub enable_net: bool,
    pub cmd: Vec<String>,
    pub kernel_path: PathBuf,
    pub erofs_path: PathBuf,
    pub openvmm_bin: Option<PathBuf>,
    pub timeout_ms: u64,
    pub restart_policy: String,
}

fn default_restart_policy() -> String {
    "no".to_owned()
}

/// Resolves the supervisor binary, preferring a sibling `tinbox.exe` next to `current_exe()`
/// so GUI launches from `tinbox-ui.exe` spawn lightweight `tinbox.exe __supervise <id>`.
fn resolve_supervisor_exe() -> Result<PathBuf, String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Failed to locate current tinbox executable: {e}"))?;
    if let Some(dir) = current_exe.parent() {
        let sibling = dir.join("tinbox.exe");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    Ok(current_exe)
}

/// Manages `.cache/containers/<id>/` directories.
#[derive(Debug, Clone)]
pub struct ContainerStore {
    root: PathBuf,
}

impl ContainerStore {
    /// Creates a store rooted at `<engine_root>/.cache/containers`.
    #[must_use]
    pub fn from_engine_root(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(".cache").join("containers"),
        }
    }

    /// Creates a store rooted at an explicit directory (useful for tests).
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Derives the engine root directory from `<engine_root>/.cache/containers`.
    #[must_use]
    pub fn engine_root(&self) -> &Path {
        self.root
            .parent()
            .and_then(Path::parent)
            .unwrap_or(&self.root)
    }

    /// Directory path for container `id`.
    #[must_use]
    pub fn container_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Metadata file path `.cache/containers/<id>/meta.json`.
    #[must_use]
    pub fn meta_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("meta.json")
    }

    /// Live console log path `.cache/containers/<id>/console.log`.
    #[must_use]
    pub fn log_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("console.log")
    }

    /// Stop flag sentinel path `.cache/containers/<id>/stop.flag`.
    #[must_use]
    pub fn stop_flag_path(&self, id: &str) -> PathBuf {
        self.container_dir(id).join("stop.flag")
    }

    /// Validates a user-supplied container name (`[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`).
    pub fn validate_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name.len() > 64 {
            return Err("Container --name must be 1..=64 characters".to_owned());
        }
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Err("Container --name cannot be empty".to_owned());
        };
        if !first.is_ascii_alphanumeric() {
            return Err(format!(
                "Invalid container --name '{name}': must start with an ASCII letter or digit"
            ));
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
            return Err(format!(
                "Invalid container --name '{name}': allowed characters are [A-Za-z0-9_.-]"
            ));
        }
        Ok(())
    }

    /// Generates a unique 12-character lowercase hex container ID.
    pub fn generate_id(&self) -> String {
        for _ in 0..32 {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0u128, |d| d.as_nanos());
            let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let mut hasher = Sha256::new();
            hasher.update(nanos.to_le_bytes());
            hasher.update(seq.to_le_bytes());
            hasher.update(pid.to_le_bytes());
            let digest = hasher.finalize();
            let mut id = String::with_capacity(12);
            for &b in &digest[..6] {
                id.push_str(&format!("{b:02x}"));
            }
            if !self.container_dir(&id).exists() {
                return id;
            }
        }
        format!("{:012x}", now_unix_ms())
    }

    /// Saves `meta.json` atomically via temp file + rename (fallback to direct write on Windows lock).
    pub fn save_meta(&self, meta: &ContainerMeta) -> Result<(), String> {
        let dir = self.container_dir(&meta.id);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create container dir '{}': {e}", dir.display()))?;
        let text = serde_json::to_string_pretty(meta)
            .map_err(|e| format!("Failed to serialize container meta: {e}"))?;
        let target = self.meta_path(&meta.id);
        let tmp = dir.join(format!(
            "meta.{}.{}.tmp",
            std::process::id(),
            ID_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&tmp, &text)
            .map_err(|e| format!("Failed to write temp meta '{}': {e}", tmp.display()))?;
        if fs::rename(&tmp, &target).is_err() {
            // Windows rename cannot replace an existing open file; fall back cleanly.
            if let Err(rm_err) = fs::remove_file(&tmp) {
                eprintln!(
                    "Warning: failed removing temp meta '{}': {rm_err}",
                    tmp.display()
                );
            }
            fs::write(&target, text)
                .map_err(|e| format!("Failed to write meta '{}': {e}", target.display()))?;
        }
        Ok(())
    }

    /// Loads `meta.json` for `id`.
    pub fn load_meta(&self, id: &str) -> Result<ContainerMeta, String> {
        let path = self.meta_path(id);
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed to parse '{}': {e}", path.display()))
    }

    /// Lists all containers, reconciling live Windows PIDs and sorting newest-first.
    pub fn list_reconciled(&self) -> Result<Vec<ContainerMeta>, String> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let entries = fs::read_dir(&self.root)
            .map_err(|e| format!("Failed to read '{}': {e}", self.root.display()))?;
        for entry in entries {
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !self.meta_path(id).is_file() {
                continue;
            }
            if let Ok(mut meta) = self.load_meta(id) {
                if reconcile_meta(&mut meta) {
                    if let Err(err) = self.save_meta(&meta) {
                        eprintln!(
                            "Warning: failed saving reconciled meta for {}: {err}",
                            meta.id
                        );
                    }
                }
                out.push(meta);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_unix_ms));
        Ok(out)
    }

    /// Resolves a container by exact `id`, exact `name`, or unique `id` prefix.
    pub fn resolve(&self, query: &str) -> Result<ContainerMeta, String> {
        let all = self.list_reconciled()?;
        if let Some(found) = all.iter().find(|m| m.id == query || m.name == query) {
            return Ok(found.clone());
        }
        let prefix_matches: Vec<&ContainerMeta> =
            all.iter().filter(|m| m.id.starts_with(query)).collect();
        match prefix_matches.len() {
            0 => Err(format!("No such container: '{query}'")),
            1 => Ok(prefix_matches[0].clone()),
            n => Err(format!(
                "Ambiguous container prefix '{query}': matched {n} containers"
            )),
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Reconciles a `ContainerMeta`'s status against live Windows PIDs. Returns `true` if modified.
fn reconcile_meta(meta: &mut ContainerMeta) -> bool {
    if meta.status == "running" || meta.status == "created" {
        let alive = meta.pid.is_some_and(is_pid_alive);
        if !alive {
            // Avoid prematurely marking freshly created containers before supervisor writes PID.
            if meta.status == "created"
                && meta.pid.is_none()
                && now_unix_ms().saturating_sub(meta.created_at_unix_ms) < 5_000
            {
                return false;
            }
            meta.status = if meta.exit_code == Some(0) {
                "exited".to_owned()
            } else {
                "stopped".to_owned()
            };
            if meta.finished_at_unix_ms.is_none() {
                meta.finished_at_unix_ms = Some(now_unix_ms());
            }
            return true;
        }
    }
    false
}

fn allocate_ephemeral_exec_port(avoid_host_ports: &[u16]) -> Result<u16, String> {
    for _ in 0..32 {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to allocate ephemeral exec loopback port: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect ephemeral exec port: {e}"))?
            .port();
        drop(listener);
        if !avoid_host_ports.contains(&port) {
            return Ok(port);
        }
    }
    Err("Failed to allocate non-conflicting ephemeral loopback port for exec agent".to_owned())
}

fn choose_exec_guest_port(user_forwards: &[PortForwardRule]) -> u16 {
    for port in DEFAULT_EXEC_GUEST_PORT..=19_099 {
        if !user_forwards.iter().any(|r| r.guest_port == port) {
            return port;
        }
    }
    DEFAULT_EXEC_GUEST_PORT
}

fn generate_exec_token(container_id: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let seq = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut hasher = Sha256::new();
    hasher.update(b"whpx-exec-token-v1:");
    hasher.update(container_id.as_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(32);
    for &b in &digest[..16] {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Creates container metadata (`status: "created"`) and an empty console log without starting the VM.
pub fn create_container(
    store: &ContainerStore,
    spec: DetachedLaunchSpec,
) -> Result<ContainerMeta, String> {
    let existing = store.list_reconciled()?;
    let id = store.generate_id();
    let name = match spec.name {
        Some(n) => {
            ContainerStore::validate_name(&n)?;
            if existing.iter().any(|m| m.name == n || m.id == n) {
                return Err(format!(
                    "Container name '{n}' is already in use. Remove the existing container or choose another --name."
                ));
            }
            n
        }
        None => format!("ctr-{}", &id[..8]),
    };

    let restart_policy = crate::restart::RestartPolicy::parse(&spec.restart_policy)?.as_str();

    let mut avoid_ports: Vec<u16> = spec.port_forwards.iter().map(|r| r.host_port).collect();
    avoid_ports.extend(spec.mesh_port_forwards.iter().map(|r| r.host_port));
    let mut all_guest_fwds = spec.port_forwards.clone();
    all_guest_fwds.extend(spec.mesh_port_forwards.iter().copied());
    let exec_host_port = allocate_ephemeral_exec_port(&avoid_ports)?;
    let exec_guest_port = choose_exec_guest_port(&all_guest_fwds);
    let exec_token = generate_exec_token(&id);

    let stored_volumes: Vec<StoredVolumeMount> = spec
        .fs_mounts
        .iter()
        .map(|m| StoredVolumeMount {
            host_dir: m.host_dir.to_string_lossy().into_owned(),
            guest_dir: m.guest_dir.clone(),
            tag: m.tag.clone(),
            cache_mode: format!("{:?}", m.cache_mode).to_ascii_lowercase(),
        })
        .collect();

    let stored_block_volumes: Vec<StoredBlockVolumeMount> = spec
        .block_volumes
        .iter()
        .map(|b| StoredBlockVolumeMount {
            volume_name: b.volume_name.clone(),
            image_path: b.image_path.to_string_lossy().into_owned(),
            guest_dir: b.guest_dir.clone(),
        })
        .collect();

    let meta = ContainerMeta {
        id: id.clone(),
        name,
        image: spec.image,
        backend: spec.backend.as_str().to_owned(),
        cpus: spec.cpus,
        memory_mib: spec.memory_mib,
        status: "created".to_owned(),
        pid: None,
        child_pid: None,
        created_at_unix_ms: now_unix_ms(),
        started_at_unix_ms: None,
        finished_at_unix_ms: None,
        exit_code: None,
        restart_policy,
        restart_count: 0,
        manually_stopped: false,
        port_forwards: spec
            .port_forwards
            .iter()
            .map(|r| StoredPortForward {
                host_port: r.host_port,
                guest_port: r.guest_port,
            })
            .collect(),
        mesh_port_forwards: spec
            .mesh_port_forwards
            .iter()
            .map(|r| StoredPortForward {
                host_port: r.host_port,
                guest_port: r.guest_port,
            })
            .collect(),
        mesh_hosts: spec.mesh_hosts,
        mesh_tcp_routes: spec.mesh_tcp_routes,
        volume: stored_volumes.first().cloned(),
        volumes: stored_volumes,
        block_volumes: stored_block_volumes,
        env: spec.env,
        workdir: spec.workdir,
        user: spec.user,
        auto_remove: spec.auto_remove,
        exec_host_port: Some(exec_host_port),
        exec_guest_port: Some(exec_guest_port),
        exec_token: Some(exec_token),
        enable_net: spec.enable_net,
        cmd: spec.cmd,
        kernel_path: spec.kernel_path.to_string_lossy().into_owned(),
        erofs_path: spec.erofs_path.to_string_lossy().into_owned(),
        openvmm_bin: spec.openvmm_bin.map(|p| p.to_string_lossy().into_owned()),
        timeout_ms: spec.timeout_ms,
        last_stop: None,
        error: None,
    };

    store.save_meta(&meta)?;
    let log_path = store.log_path(&id);
    File::create(&log_path)
        .map_err(|e| format!("Failed to create console log '{}': {e}", log_path.display()))?;
    Ok(meta)
}

/// Starts (or restarts) an existing container via a detached `tinbox.exe __supervise <id>` process.
pub fn start_existing_container(
    store: &ContainerStore,
    query: &str,
    is_auto_restart: bool,
) -> Result<ContainerMeta, String> {
    let mut meta = store.resolve(query)?;
    if meta.status == "running" && meta.pid.is_some_and(is_pid_alive) {
        return Ok(meta);
    }

    let flag_path = store.stop_flag_path(&meta.id);
    if flag_path.exists() {
        fs::remove_file(&flag_path).map_err(|e| {
            format!(
                "Failed to clear stale stop.flag '{}': {e}",
                flag_path.display()
            )
        })?;
    }

    meta.manually_stopped = false;
    meta.finished_at_unix_ms = None;
    meta.exit_code = None;
    meta.error = None;
    meta.pid = None;
    meta.child_pid = None;
    meta.status = "created".to_owned();
    if is_auto_restart {
        meta.restart_count = meta.restart_count.saturating_add(1);
    }
    store.save_meta(&meta)?;

    let log_path = store.log_path(&meta.id);
    if !log_path.exists() {
        File::create(&log_path)
            .map_err(|e| format!("Failed to create console log '{}': {e}", log_path.display()))?;
    }

    let supervisor_exe = resolve_supervisor_exe()?;
    let id = meta.id.clone();
    let sup_pid = spawn_detached_supervisor_no_inherit(&supervisor_exe, &id)?;

    // Wait briefly for supervisor to claim `running` state so `tinbox ps` immediately sees it.
    let wait_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(cur) = store.load_meta(&id) {
            if cur.pid.is_some() && cur.status != "created" {
                return Ok(cur);
            }
        }
        if !is_pid_alive(sup_pid) || Instant::now() >= wait_deadline {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }

    let mut fallback = store.load_meta(&id).unwrap_or(meta);
    if fallback.pid.is_none() {
        fallback.pid = Some(sup_pid);
        fallback.status = if is_pid_alive(sup_pid) {
            "running".to_owned()
        } else {
            "exited".to_owned()
        };
        if let Err(err) = store.save_meta(&fallback) {
            eprintln!("Warning: failed saving detached fallback meta: {err}");
        }
    }
    Ok(fallback)
}

/// Creates container metadata and spawns a detached background supervisor (`tinbox __supervise <id>`).
pub fn start_detached_container(
    store: &ContainerStore,
    spec: DetachedLaunchSpec,
) -> Result<ContainerMeta, String> {
    let meta = create_container(store, spec)?;
    start_existing_container(store, &meta.id, false)
}

fn encode_hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn build_cmd_override_tokens_for_supervisor(cmd: &[String]) -> Vec<String> {
    if cmd.is_empty() {
        return Vec::new();
    }
    if cmd.len() == 3 && (cmd[0] == "/bin/sh" || cmd[0] == "sh") && cmd[1] == "-c" {
        return vec![format!("whpx.sh={}", encode_url_nopad(cmd[2].as_bytes()))];
    }
    cmd.iter()
        .map(|arg| format!("whpx.arg={}", encode_hex_bytes(arg.as_bytes())))
        .collect()
}

/// Runs inside the detached `tinbox __supervise <id>` process: streams console output to
/// `console.log`, watches `stop.flag`, executes the VM backend, and updates `meta.json` on exit.
pub fn run_supervisor(store: &ContainerStore, id: &str) -> Result<(), String> {
    let mut meta = store.load_meta(id)?;
    meta.pid = Some(std::process::id());
    meta.status = "running".to_owned();
    meta.started_at_unix_ms = Some(now_unix_ms());
    store.save_meta(&meta)?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let watcher_done = Arc::new(AtomicBool::new(false));
    let child_pid_slot = Arc::new(AtomicU32::new(0));

    let stop_flag_path = store.stop_flag_path(id);
    let stop_flag_w = Arc::clone(&stop_flag);
    let watcher_done_w = Arc::clone(&watcher_done);
    let child_pid_w = Arc::clone(&child_pid_slot);
    let store_w = store.clone();
    let id_w = id.to_owned();

    let watcher = thread::spawn(move || {
        let mut recorded_child_pid = 0u32;
        while !watcher_done_w.load(Ordering::Relaxed) {
            let cur_child = child_pid_w.load(Ordering::SeqCst);
            if cur_child != 0 && cur_child != recorded_child_pid {
                recorded_child_pid = cur_child;
                if let Ok(mut m) = store_w.load_meta(&id_w) {
                    m.child_pid = Some(cur_child);
                    if let Err(err) = store_w.save_meta(&m) {
                        eprintln!("Supervisor failed recording child_pid: {err}");
                    }
                }
            }
            if stop_flag_path.exists() {
                stop_flag_w.store(true, Ordering::SeqCst);
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    });

    let backend = VmmBackend::parse(&meta.backend).unwrap_or(VmmBackend::Whpx);
    let mut port_forwards: Vec<PortForwardRule> = meta
        .port_forwards
        .iter()
        .chain(meta.mesh_port_forwards.iter())
        .map(|p| PortForwardRule {
            host_port: p.host_port,
            guest_port: p.guest_port,
        })
        .collect();
    let stored_mounts: Vec<&StoredVolumeMount> = if !meta.volumes.is_empty() {
        meta.volumes.iter().collect()
    } else {
        meta.volume.iter().collect()
    };
    let fs_mounts: Vec<FsMountConfig> = stored_mounts
        .into_iter()
        .map(|v| FsMountConfig {
            host_dir: PathBuf::from(&v.host_dir),
            guest_dir: v.guest_dir.clone(),
            tag: v.tag.clone(),
            cache_mode: FsCacheMode::parse(&v.cache_mode).unwrap_or(FsCacheMode::Auto),
        })
        .collect();
    let block_volumes: Vec<BlockVolumeMount> = meta
        .block_volumes
        .iter()
        .map(|b| BlockVolumeMount {
            volume_name: b.volume_name.clone(),
            image_path: PathBuf::from(&b.image_path),
            guest_dir: b.guest_dir.clone(),
        })
        .collect();
    let mut extra_tokens = Vec::new();
    for kv in &meta.env {
        extra_tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if let Some(wd) = &meta.workdir {
        extra_tokens.push(format!("whpx.workdir={}", encode_url_nopad(wd.as_bytes())));
    }
    if let Some(u) = &meta.user {
        extra_tokens.push(format!("whpx.user={u}"));
    }
    for host in &meta.mesh_hosts {
        if !host.names.is_empty() {
            extra_tokens.push(format!("whpx.host={}:{}", host.ip, host.names.join(",")));
        }
    }
    if let (Some(ehp), Some(token)) = (meta.exec_host_port, meta.exec_token.as_ref()) {
        let egp = meta.exec_guest_port.unwrap_or(DEFAULT_EXEC_GUEST_PORT);
        port_forwards.push(PortForwardRule {
            host_port: ehp,
            guest_port: egp,
        });
        extra_tokens.push(format!("whpx.exec_port={egp}"));
        extra_tokens.push(format!("whpx.exec_token={token}"));
    }
    extra_tokens.extend(build_cmd_override_tokens_for_supervisor(&meta.cmd));
    let log_path = store.log_path(id);

    let (exit_code, stop_reason, run_err, vmm_force_killed) = match backend {
        VmmBackend::Whpx => {
            let mut cfg = VmConfig::new(
                PathBuf::from(&meta.kernel_path),
                PathBuf::from(&meta.erofs_path),
            );
            cfg.stream_console = false;
            cfg.console_log_path = Some(log_path);
            cfg.stop_flag = Some(Arc::clone(&stop_flag));
            cfg.timeout_ms = meta.timeout_ms;
            let net_tuning = crate::settings::load_settings(store.engine_root())
                .net_tuning
                .with_env_overrides();
            cfg.extra_cmdline_tokens = extra_tokens;
            cfg.port_forwards = port_forwards;
            cfg.fs_mounts = fs_mounts;
            cfg.block_volumes = block_volumes;
            cfg.enable_net = meta.enable_net || !meta.mesh_tcp_routes.is_empty();
            cfg.mesh_dns = build_mesh_dns_table(&meta.mesh_hosts);
            cfg.mesh_tcp_routes = build_mesh_tcp_routes(&meta.mesh_tcp_routes);
            cfg.net_tuning = net_tuning;
            match run_microvm(&cfg, Vec::new()) {
                Ok(rep) => (rep.guest_exit_code, rep.stop_reason, rep.error, false),
                Err(err) => (None, "Error".to_owned(), Some(err), false),
            }
        }
        VmmBackend::OpenVmm => {
            let openvmm_bin = meta
                .openvmm_bin
                .as_deref()
                .map(PathBuf::from)
                .ok_or_else(|| "Missing openvmm_bin in container meta.json".to_owned())?;
            let net_tuning = crate::settings::load_settings(store.engine_root())
                .net_tuning
                .with_env_overrides();
            let mesh_route_map = build_mesh_tcp_routes(&meta.mesh_tcp_routes);
            let relay_buf_size = crate::mesh::DEFAULT_MESH_RELAY_BUF;
            let need_vsock_base = !mesh_route_map.is_empty()
                || (net_tuning.openvmm_vsock_fwd && !port_forwards.is_empty());
            let mut mesh_relay: Option<OpenVmmMeshRelay> = None;
            let vsock_base_path = if need_vsock_base {
                let base = std::env::temp_dir().join(format!("whpx_m_{}", meta.id));
                if !mesh_route_map.is_empty() {
                    let relay = OpenVmmMeshRelay::start_with_buf(
                        &base,
                        DEFAULT_MESH_VSOCK_PORT,
                        mesh_route_map,
                        relay_buf_size,
                    )?;
                    mesh_relay = Some(relay);
                    extra_tokens.push(format!("whpx.mesh_vsock_port={DEFAULT_MESH_VSOCK_PORT}"));
                    for route in &meta.mesh_tcp_routes {
                        extra_tokens.push(format!(
                            "whpx.mesh_out={}:{}",
                            route.virtual_ip, route.service_port
                        ));
                    }
                }
                Some(base)
            } else {
                None
            };
            let cfg = OpenVmmConfig {
                openvmm_bin,
                kernel_path: PathBuf::from(&meta.kernel_path),
                rootfs_erofs_path: PathBuf::from(&meta.erofs_path),
                cpus: meta.cpus,
                memory_mib: meta.memory_mib,
                init_path: "/sbin/whpx-ctr-init".to_owned(),
                extra_cmdline_tokens: extra_tokens,
                fs_mounts,
                block_volumes,
                export_tar_mount: None,
                port_forwards,
                enable_net: meta.enable_net || !meta.mesh_port_forwards.is_empty(),
                net_mode: net_tuning.openvmm_net_mode,
                use_vsock_port_forwards: net_tuning.openvmm_vsock_fwd,
                vsock_base_path,
                stream_console: false,
                interactive: false,
                tty: false,
                cols: 80,
                rows: 24,
                console_log_path: Some(log_path),
                stop_flag: Some(Arc::clone(&stop_flag)),
                child_pid_slot: Some(Arc::clone(&child_pid_slot)),
                timeout_ms: meta.timeout_ms,
                restore_snapshot: None,
            };
            let result = match run_openvmm(&cfg) {
                Ok(rep) => (
                    rep.guest_exit_code,
                    rep.stop_reason,
                    rep.error,
                    rep.used_force_kill,
                ),
                Err(err) => (None, "Error".to_owned(), Some(err), false),
            };
            if let Some(mut relay) = mesh_relay {
                relay.stop();
            }
            result
        }
    };

    watcher_done.store(true, Ordering::SeqCst);
    if watcher.join().is_err() {
        eprintln!("Supervisor stop-flag watcher thread panicked");
    }

    let was_stopped = stop_flag.load(Ordering::SeqCst) || stop_reason.starts_with("Stopped");
    let mut final_meta = store.load_meta(id).unwrap_or(meta);
    final_meta.status = if was_stopped {
        "stopped".to_owned()
    } else {
        "exited".to_owned()
    };
    final_meta.exit_code = if was_stopped && exit_code.is_none() {
        Some(0)
    } else {
        exit_code
    };
    final_meta.finished_at_unix_ms = Some(now_unix_ms());
    final_meta.error = run_err;
    if vmm_force_killed {
        final_meta.last_stop = Some(ShutdownTelemetry {
            graceful: false,
            used_force_kill: true,
            method: "vmm_force_kill".to_owned(),
            stop_ms: 0.0,
            ports_released: false,
            remaining_bound_ports: Vec::new(),
        });
    }
    let cpid = child_pid_slot.load(Ordering::SeqCst);
    if cpid != 0 {
        final_meta.child_pid = Some(cpid);
    }
    store.save_meta(&final_meta)?;
    if final_meta.auto_remove {
        let dir = store.container_dir(id);
        if dir.exists() {
            if let Err(err) = fs::remove_dir_all(&dir) {
                eprintln!(
                    "Warning: --rm auto-remove failed for '{}': {err}",
                    dir.display()
                );
            }
        }
    }
    Ok(())
}

fn wait_for_container_exit(
    store: &ContainerStore,
    meta: &mut ContainerMeta,
    deadline: Instant,
) -> bool {
    loop {
        if let Ok(updated) = store.load_meta(&meta.id) {
            *meta = updated;
        }
        let sup_alive = meta.pid.is_some_and(is_pid_alive);
        let child_alive = meta.child_pid.is_some_and(is_pid_alive);
        if !sup_alive && !child_alive {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn collect_bound_host_ports(meta: &ContainerMeta) -> Vec<u16> {
    let mut ports = Vec::new();
    for p in meta
        .port_forwards
        .iter()
        .chain(meta.mesh_port_forwards.iter())
    {
        if p.host_port > 0 && !ports.contains(&p.host_port) {
            ports.push(p.host_port);
        }
    }
    if let Some(ep) = meta.exec_host_port {
        if ep > 0 && !ports.contains(&ep) {
            ports.push(ep);
        }
    }
    ports
}

fn verify_ports_released(ports: &[u16], max_wait: Duration) -> (bool, Vec<u16>) {
    if ports.is_empty() {
        return (true, Vec::new());
    }
    let deadline = Instant::now() + max_wait;
    loop {
        let mut still_bound = Vec::new();
        for &port in ports {
            match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => drop(listener),
                Err(_) => still_bound.push(port),
            }
        }
        if still_bound.is_empty() || Instant::now() >= deadline {
            return (still_bound.is_empty(), still_bound);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// Gracefully stops a container using a 3-step escalation ladder:
/// 1. Authenticated `SHUTDOWN <token>\n` via loopback exec agent (clean `SIGTERM` -> `reboot()`).
/// 2. `stop.flag` sentinel (triggers OpenVMM stdin-EOF clean partition teardown or WHPX cancel).
/// 3. Last-resort Win32 `TerminateProcess` only if still alive after full `timeout_secs`.
pub fn stop_container(
    store: &ContainerStore,
    query: &str,
    timeout_secs: u64,
) -> Result<ContainerMeta, String> {
    let t0 = Instant::now();
    let mut meta = store.resolve(query)?;
    let total_timeout = Duration::from_secs(timeout_secs.max(1));
    let half_timeout = Duration::from_millis((total_timeout.as_millis() as u64 / 2).max(1_000));
    let full_deadline = t0 + total_timeout;

    let mut method = "already_stopped".to_owned();
    let mut used_force_kill = false;

    let initially_alive =
        meta.pid.is_some_and(is_pid_alive) || meta.child_pid.is_some_and(is_pid_alive);
    if initially_alive {
        // Persist manual stop intent early so a concurrent restart watchdog will not respawn it.
        meta.manually_stopped = true;
        if let Err(err) = store.save_meta(&meta) {
            eprintln!("Warning: failed persisting manually_stopped flag: {err}");
        }
        // Step 1: Authenticated in-guest SHUTDOWN command over loopback exec port.
        let mut exited = false;
        if let (Some(ehp), Some(token)) = (meta.exec_host_port, meta.exec_token.as_deref()) {
            if send_shutdown_command(ehp, token, Duration::from_millis(1_000)).is_ok() {
                let step1_deadline = (t0 + half_timeout).min(full_deadline);
                if wait_for_container_exit(store, &mut meta, step1_deadline) {
                    method = "exec_shutdown".to_owned();
                    exited = true;
                }
            }
        }

        // Step 2: stop.flag -> triggers OpenVMM stdin-EOF clean teardown (or WHPX vCPU cancel).
        if !exited {
            let flag_path = store.stop_flag_path(&meta.id);
            fs::write(&flag_path, b"stop\n")
                .map_err(|e| format!("Failed to write '{}': {e}", flag_path.display()))?;
            let step2_deadline = full_deadline.max(Instant::now() + Duration::from_millis(500));
            if wait_for_container_exit(store, &mut meta, step2_deadline) {
                method = "stop_flag_graceful".to_owned();
                exited = true;
            }
        }

        // Step 3: Absolute last-resort TerminateProcess if still alive after full timeout.
        if !exited {
            if let Some(cpid) = meta.child_pid {
                if is_pid_alive(cpid) {
                    terminate_pid(cpid)?;
                    used_force_kill = true;
                }
            }
            if let Some(pid) = meta.pid {
                if is_pid_alive(pid) {
                    terminate_pid(pid)?;
                    used_force_kill = true;
                }
            }
            method = if used_force_kill {
                "force_kill".to_owned()
            } else {
                "stop_flag_graceful".to_owned()
            };
        }
    }

    if let Ok(updated) = store.load_meta(&meta.id) {
        meta = updated;
    }
    if meta.last_stop.as_ref().is_some_and(|s| s.used_force_kill) {
        used_force_kill = true;
        if method != "force_kill" {
            method = "vmm_force_kill".to_owned();
        }
    }

    let host_ports = collect_bound_host_ports(&meta);
    let (ports_released, remaining_bound_ports) =
        verify_ports_released(&host_ports, Duration::from_millis(500));
    let stop_ms = t0.elapsed().as_secs_f64() * 1000.0;

    meta.status = "stopped".to_owned();
    meta.manually_stopped = true;
    if meta.finished_at_unix_ms.is_none() {
        meta.finished_at_unix_ms = Some(now_unix_ms());
    }
    meta.last_stop = Some(ShutdownTelemetry {
        graceful: !used_force_kill,
        used_force_kill,
        method,
        stop_ms,
        ports_released,
        remaining_bound_ports,
    });

    if !meta.auto_remove && store.container_dir(&meta.id).exists() {
        store.save_meta(&meta)?;
    } else if meta.auto_remove && store.container_dir(&meta.id).exists() {
        if let Err(err) = fs::remove_dir_all(store.container_dir(&meta.id)) {
            eprintln!("Warning: auto-remove cleanup on stop failed: {err}");
        }
    }
    Ok(meta)
}

/// Removes a stopped container (or force-stops and removes when `force == true`).
pub fn remove_container(
    store: &ContainerStore,
    query: &str,
    force: bool,
) -> Result<ContainerMeta, String> {
    let meta = store.resolve(query)?;
    let alive = meta.status == "running" && meta.pid.is_some_and(is_pid_alive);
    if alive {
        if !force {
            return Err(format!(
                "Container '{}' ({}) is running; run `tinbox stop {}` first or pass `-f`",
                meta.name, meta.id, meta.name
            ));
        }
        let _ = stop_container(store, &meta.id, 3)?;
    }

    let dir = store.container_dir(&meta.id);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("Failed to remove '{}': {e}", dir.display()))?;
    }
    Ok(meta)
}

/// Streams container logs to `out` with optional `--tail <N>` and `-f` (`--follow`).
pub fn stream_container_logs<W: Write>(
    store: &ContainerStore,
    query: &str,
    tail: Option<usize>,
    follow: bool,
    out: &mut W,
) -> Result<(), String> {
    let meta = store.resolve(query)?;
    let log_path = store.log_path(&meta.id);
    if !log_path.exists() {
        return Err(format!(
            "Console log '{}' not found for container '{}'",
            log_path.display(),
            meta.id
        ));
    }

    let initial =
        fs::read(&log_path).map_err(|e| format!("Failed to read '{}': {e}", log_path.display()))?;
    let mut offset = initial.len() as u64;

    if let Some(n) = tail {
        let text = String::from_utf8_lossy(&initial);
        let lines: Vec<&str> = text.lines().collect();
        let start = lines.len().saturating_sub(n);
        for line in &lines[start..] {
            writeln!(out, "{line}").map_err(|e| format!("Log write error: {e}"))?;
        }
    } else if !initial.is_empty() {
        out.write_all(&initial)
            .map_err(|e| format!("Log write error: {e}"))?;
    }
    out.flush().map_err(|e| format!("Log flush error: {e}"))?;

    if !follow {
        return Ok(());
    }

    let mut file = File::open(&log_path)
        .map_err(|e| format!("Failed to open '{}': {e}", log_path.display()))?;
    let _ = file
        .seek(SeekFrom::Start(offset))
        .map_err(|e| format!("Failed to seek '{}': {e}", log_path.display()))?;
    let mut buf = [0u8; 4096];
    let mut idle_after_exit = 0u32;

    loop {
        match file.read(&mut buf) {
            Ok(0) => {
                let alive = store
                    .load_meta(&meta.id)
                    .ok()
                    .is_some_and(|m| m.status == "running" && m.pid.is_some_and(is_pid_alive));
                if !alive {
                    idle_after_exit += 1;
                    if idle_after_exit >= 3 {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(50));
            }
            Ok(n) => {
                idle_after_exit = 0;
                offset += n as u64;
                let _ = offset;
                out.write_all(&buf[..n])
                    .and_then(|()| out.flush())
                    .map_err(|e| format!("Log write error: {e}"))?;
            }
            Err(err) => return Err(format!("Log read error: {err}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_container_names_and_resolves_prefixes() {
        assert!(ContainerStore::validate_name("web-1").is_ok());
        assert!(ContainerStore::validate_name("ctr_01.test").is_ok());
        assert!(ContainerStore::validate_name("").is_err());
        assert!(ContainerStore::validate_name("-bad").is_err());
        assert!(ContainerStore::validate_name("bad name").is_err());

        let root = std::env::temp_dir().join(format!(
            "tinbox_store_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let store = ContainerStore::new(root.clone());

        let m1 = ContainerMeta {
            id: "aabbcc112233".to_owned(),
            name: "alpha".to_owned(),
            image: "alpine:latest".to_owned(),
            backend: "whpx".to_owned(),
            cpus: 1,
            memory_mib: 256,
            status: "stopped".to_owned(),
            pid: None,
            child_pid: None,
            created_at_unix_ms: 1000,
            started_at_unix_ms: Some(1001),
            finished_at_unix_ms: Some(1050),
            exit_code: Some(0),
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            exec_host_port: None,
            exec_guest_port: None,
            exec_token: None,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: "k".to_owned(),
            erofs_path: "e".to_owned(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
        };
        store.save_meta(&m1).unwrap();
        fs::write(store.log_path(&m1.id), "line1\nline2\nline3\n").unwrap();

        assert_eq!(store.resolve("alpha").unwrap().id, "aabbcc112233");
        assert_eq!(store.resolve("aabb").unwrap().name, "alpha");
        assert!(store.resolve("missing").is_err());

        let mut buf = Vec::new();
        stream_container_logs(&store, "alpha", Some(2), false, &mut buf).unwrap();
        assert_eq!(String::from_utf8(buf).unwrap(), "line2\nline3\n");

        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(0));
        let metrics = query_process_metrics(std::process::id()).unwrap();
        assert!(metrics.working_set_bytes > 0);

        remove_container(&store, "alpha", false).unwrap();
        assert!(store.list_reconciled().unwrap().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_container_and_stop_persist_restart_metadata() {
        let root = std::env::temp_dir().join(format!(
            "tinbox_create_stop_test_{}_{}",
            std::process::id(),
            now_unix_ms()
        ));
        let store = ContainerStore::new(root.clone());

        let spec = DetachedLaunchSpec {
            name: Some("svc-restart".to_owned()),
            image: "alpine:latest".to_owned(),
            backend: VmmBackend::Whpx,
            cpus: 1,
            memory_mib: 256,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            fs_mounts: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            enable_net: false,
            cmd: Vec::new(),
            kernel_path: PathBuf::from("k"),
            erofs_path: PathBuf::from("e"),
            openvmm_bin: None,
            timeout_ms: 0,
            restart_policy: "unless-stopped".to_owned(),
        };

        let created = create_container(&store, spec.clone()).unwrap();
        assert_eq!(created.status, "created");
        assert_eq!(created.restart_policy, "unless-stopped");
        assert_eq!(created.restart_count, 0);
        assert!(!created.manually_stopped);
        assert!(store.log_path(&created.id).is_file());

        // Duplicate name rejected.
        assert!(create_container(&store, spec).is_err());

        // stop_container records manually_stopped = true.
        let stopped = stop_container(&store, &created.id, 1).unwrap();
        assert_eq!(stopped.status, "stopped");
        assert!(stopped.manually_stopped);
        let reloaded = store.load_meta(&created.id).unwrap();
        assert!(reloaded.manually_stopped);
        assert_eq!(reloaded.restart_policy, "unless-stopped");

        // Legacy JSON without restart fields deserializes with defaults.
        let legacy_json = serde_json::json!({
            "id": "deadbeef0001",
            "name": "legacy",
            "image": "alpine:latest",
            "backend": "whpx",
            "cpus": 1,
            "memory_mib": 256,
            "status": "stopped",
            "created_at_unix_ms": 1,
            "port_forwards": [],
            "enable_net": false,
            "cmd": [],
            "kernel_path": "k",
            "erofs_path": "e",
            "timeout_ms": 0
        });
        let legacy: ContainerMeta = serde_json::from_value(legacy_json).unwrap();
        assert_eq!(legacy.restart_policy, "no");
        assert_eq!(legacy.restart_count, 0);
        assert!(!legacy.manually_stopped);

        fs::remove_dir_all(&root).unwrap();
    }
}
