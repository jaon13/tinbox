//! Win32 process spawning, liveness checks, termination, and live resource telemetry.

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::ptr;

use serde::Serialize;

use super::store::ContainerMeta;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const STILL_ACTIVE: u32 = 259;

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
pub(super) fn spawn_detached_supervisor_no_inherit(exe: &Path, id: &str) -> Result<u32, String> {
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
