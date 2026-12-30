//! Optional Windows Service (`TinboxGpuBroker`) SCM installer and UAC elevation helpers.

use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use super::broker::{call_default_broker, run_broker_server, GpuBrokerRequest};
use super::{DEFAULT_GPU_BROKER_PIPE, GPU_SERVICE_NAME};
use crate::win_pipe::validate_windows_sid;

type Raw = *mut c_void;

const SC_MANAGER_ALL_ACCESS: u32 = 0x000F_003F;
const SERVICE_ALL_ACCESS: u32 = 0x000F_01FF;
const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;
const SERVICE_DEMAND_START: u32 = 0x0000_0003;
const SERVICE_ERROR_NORMAL: u32 = 0x0000_0001;
const SERVICE_CONTROL_STOP: u32 = 0x0000_0001;
const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
const SERVICE_RUNNING: u32 = 0x0000_0004;
const SERVICE_STOPPED: u32 = 0x0000_0001;
const SERVICE_ACCEPT_STOP: u32 = 0x0000_0001;
const ERROR_SERVICE_EXISTS: u32 = 1073;
const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;

#[repr(C)]
struct ServiceStatus {
    service_type: u32,
    current_state: u32,
    controls_accepted: u32,
    win32_exit_code: u32,
    service_specific_exit_code: u32,
    check_point: u32,
    wait_hint: u32,
}

#[repr(C)]
struct ServiceTableEntryW {
    service_name: *mut u16,
    service_proc: Option<unsafe extern "system" fn(u32, *mut *mut u16)>,
}

#[repr(C)]
struct ShellExecuteInfoW {
    cb_size: u32,
    f_mask: u32,
    hwnd: Raw,
    lp_verb: *const u16,
    lp_file: *const u16,
    lp_parameters: *const u16,
    lp_directory: *const u16,
    n_show: i32,
    h_inst_app: Raw,
    lp_id_list: Raw,
    lp_class: *const u16,
    hkey_class: Raw,
    dw_hot_key: u32,
    h_icon: Raw,
    h_process: Raw,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
    fn WaitForSingleObject(h: Raw, ms: u32) -> u32;
    fn CloseHandle(h: Raw) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenSCManagerW(machine: *const u16, db: *const u16, access: u32) -> Raw;
    fn CreateServiceW(
        scm: Raw,
        name: *const u16,
        display: *const u16,
        access: u32,
        svc_type: u32,
        start_type: u32,
        err_ctrl: u32,
        binary_path: *const u16,
        load_order: *const u16,
        tag_id: *mut u32,
        deps: *const u16,
        svc_start_name: *const u16,
        password: *const u16,
    ) -> Raw;
    fn OpenServiceW(scm: Raw, name: *const u16, access: u32) -> Raw;
    fn StartServiceW(svc: Raw, argc: u32, argv: *const *const u16) -> i32;
    fn ControlService(svc: Raw, ctrl: u32, status: *mut ServiceStatus) -> i32;
    fn DeleteService(svc: Raw) -> i32;
    fn CloseServiceHandle(h: Raw) -> i32;
    fn StartServiceCtrlDispatcherW(table: *const ServiceTableEntryW) -> i32;
    fn RegisterServiceCtrlHandlerW(
        name: *const u16,
        handler: unsafe extern "system" fn(u32),
    ) -> Raw;
    fn SetServiceStatus(h: Raw, status: *const ServiceStatus) -> i32;
}

#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Formats the SCM binary path for `TinboxGpuBroker`.
pub fn format_service_bin_path(
    exe: &Path,
    user_sid: &str,
    engine_root: &Path,
) -> Result<String, String> {
    let sid = validate_windows_sid(user_sid)?;
    Ok(format!(
        "\"{}\" __gpu-service --user-sid {sid} --engine-root \"{}\"",
        exe.display(),
        engine_root.display()
    ))
}

struct ScmHandle(Raw);
impl Drop for ScmHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Owned SCM/service handle closed once on drop.
            let _ = unsafe { CloseServiceHandle(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}

/// Installs and starts `TinboxGpuBroker` (requires an elevated process).
pub fn install_service(exe: &Path, user_sid: &str, engine_root: &Path) -> Result<(), String> {
    let bin_path = format_service_bin_path(exe, user_sid, engine_root)?;
    // SAFETY: Null machine/db opens local SCM.
    let scm_raw = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS) };
    if scm_raw.is_null() {
        // SAFETY: Reads thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        return Err(format!("OpenSCManagerW failed ({err}) — run elevated"));
    }
    let scm = ScmHandle(scm_raw);
    let name_w = wide_null(GPU_SERVICE_NAME);
    let disp_w = wide_null("Tinbox GPU-PV Broker");
    let bin_w = wide_null(&bin_path);

    // SAFETY: All pointers are valid NUL-terminated UTF-16 strings; LocalSystem by default.
    let mut svc_raw = unsafe {
        CreateServiceW(
            scm.0,
            name_w.as_ptr(),
            disp_w.as_ptr(),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_DEMAND_START,
            SERVICE_ERROR_NORMAL,
            bin_w.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
        )
    };
    if svc_raw.is_null() {
        // SAFETY: Reads thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        if err != ERROR_SERVICE_EXISTS {
            return Err(format!("CreateServiceW failed ({err})"));
        }
        // SAFETY: Re-open existing service to start it.
        svc_raw = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), SERVICE_ALL_ACCESS) };
        if svc_raw.is_null() {
            return Err("OpenServiceW failed on existing TinboxGpuBroker".to_owned());
        }
    }
    let svc = ScmHandle(svc_raw);
    // SAFETY: Starts the demand-start service with no extra arguments.
    let _ = unsafe { StartServiceW(svc.0, 0, ptr::null()) };
    Ok(())
}

/// Stops and removes `TinboxGpuBroker` (requires an elevated process).
pub fn uninstall_service() -> Result<(), String> {
    // SAFETY: Opens local SCM.
    let scm_raw = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_ALL_ACCESS) };
    if scm_raw.is_null() {
        // SAFETY: Reads thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        return Err(format!("OpenSCManagerW failed ({err}) — run elevated"));
    }
    let scm = ScmHandle(scm_raw);
    let name_w = wide_null(GPU_SERVICE_NAME);
    // SAFETY: Opens `TinboxGpuBroker` service handle.
    let svc_raw = unsafe { OpenServiceW(scm.0, name_w.as_ptr(), SERVICE_ALL_ACCESS) };
    if svc_raw.is_null() {
        // SAFETY: Reads thread-local Win32 error code.
        let err = unsafe { GetLastError() };
        if err == ERROR_SERVICE_DOES_NOT_EXIST {
            return Ok(());
        }
        return Err(format!("OpenServiceW failed ({err})"));
    }
    let svc = ScmHandle(svc_raw);
    let mut st = ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: 0,
        controls_accepted: 0,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        check_point: 0,
        wait_hint: 0,
    };
    // SAFETY: Requests graceful service stop (ignore if already stopped).
    let _ = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut st) };
    // SAFETY: Deletes service registration from SCM.
    if unsafe { DeleteService(svc.0) } == 0 {
        // SAFETY: Reads thread-local Win32 error code.
        return Err(format!("DeleteService failed ({})", unsafe {
            GetLastError()
        }));
    }
    Ok(())
}

fn launch_elevated_subcommand(exe: &Path, args: &str) -> Result<(), String> {
    const SEE_MASK_NOCLOSEPROCESS: u32 = 0x0000_0040;
    const SW_HIDE: i32 = 0;
    let verb = wide_null("runas");
    let file = wide_null(&exe.to_string_lossy());
    let params = wide_null(args);
    let mut sei = ShellExecuteInfoW {
        cb_size: size_of::<ShellExecuteInfoW>() as u32,
        f_mask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: ptr::null_mut(),
        lp_verb: verb.as_ptr(),
        lp_file: file.as_ptr(),
        lp_parameters: params.as_ptr(),
        lp_directory: ptr::null(),
        n_show: SW_HIDE,
        h_inst_app: ptr::null_mut(),
        lp_id_list: ptr::null_mut(),
        lp_class: ptr::null(),
        hkey_class: ptr::null_mut(),
        dw_hot_key: 0,
        h_icon: ptr::null_mut(),
        h_process: ptr::null_mut(),
    };
    // SAFETY: All UTF-16 buffers outlive the `ShellExecuteExW` call.
    if unsafe { ShellExecuteExW(&mut sei) } == 0 {
        // SAFETY: Reads thread-local Win32 error code (1223 = user cancelled UAC).
        return Err(format!("Elevation failed or cancelled ({})", unsafe {
            GetLastError()
        }));
    }
    if !sei.h_process.is_null() {
        // SAFETY: Wait briefly for the elevated install/uninstall helper to exit.
        let _ = unsafe { WaitForSingleObject(sei.h_process, 30_000) };
        // SAFETY: Close owned process handle from `SEE_MASK_NOCLOSEPROCESS`.
        let _ = unsafe { CloseHandle(sei.h_process) };
    }
    Ok(())
}

/// Triggers a single UAC prompt to install `TinboxGpuBroker` for `user_sid`.
pub fn launch_elevated_install(
    exe: &Path,
    user_sid: &str,
    engine_root: &Path,
) -> Result<(), String> {
    let sid = validate_windows_sid(user_sid)?;
    let args = format!(
        "__gpu-service-install --user-sid {sid} --engine-root \"{}\"",
        engine_root.display()
    );
    launch_elevated_subcommand(exe, &args)
}

/// Triggers a single UAC prompt to uninstall `TinboxGpuBroker`.
pub fn launch_elevated_uninstall(exe: &Path) -> Result<(), String> {
    launch_elevated_subcommand(exe, "__gpu-service-uninstall")
}

struct ServiceCtx {
    engine_root: std::path::PathBuf,
    user_sid: String,
    stop: Arc<AtomicBool>,
}

static SVC_CTX: OnceLock<ServiceCtx> = OnceLock::new();
static SVC_STATUS_HANDLE: AtomicUsize = AtomicUsize::new(0);

fn report_state(h: Raw, state: u32) {
    let st = ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP
        } else {
            0
        },
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        check_point: 0,
        wait_hint: if state == SERVICE_STOP_PENDING {
            3_000
        } else {
            0
        },
    };
    // SAFETY: `h` is the registered SCM status handle.
    let _ = unsafe { SetServiceStatus(h, &st) };
}

unsafe extern "system" fn svc_ctrl_handler(ctrl: u32) {
    if ctrl == SERVICE_CONTROL_STOP {
        if let Some(ctx) = SVC_CTX.get() {
            ctx.stop.store(true, Ordering::SeqCst);
            let raw_h = SVC_STATUS_HANDLE.load(Ordering::SeqCst) as Raw;
            if !raw_h.is_null() {
                report_state(raw_h, SERVICE_STOP_PENDING);
            }
            if let Err(e) = call_default_broker(&GpuBrokerRequest::Shutdown) {
                eprintln!("[gpu-service] shutdown notify warning: {e}");
            }
        }
    }
}

unsafe extern "system" fn svc_main(_argc: u32, _argv: *mut *mut u16) {
    let name_w = wide_null(GPU_SERVICE_NAME);
    // SAFETY: Registers service control handler with SCM.
    let h = unsafe { RegisterServiceCtrlHandlerW(name_w.as_ptr(), svc_ctrl_handler) };
    if h.is_null() {
        return;
    }
    SVC_STATUS_HANDLE.store(h as usize, Ordering::SeqCst);
    if let Some(ctx) = SVC_CTX.get() {
        report_state(h, SERVICE_RUNNING);
        if let Err(e) = run_broker_server(
            DEFAULT_GPU_BROKER_PIPE,
            &ctx.engine_root,
            &ctx.user_sid,
            Arc::clone(&ctx.stop),
        ) {
            eprintln!("[gpu-service] broker exited with error: {e}");
        }
        report_state(h, SERVICE_STOPPED);
    }
}

/// Runs as a Windows Service via SCM (or directly in console when not launched by SCM).
pub fn run_as_windows_service(engine_root: &Path, user_sid: &str) -> Result<(), String> {
    let sid = validate_windows_sid(user_sid)?.to_owned();
    if SVC_CTX
        .set(ServiceCtx {
            engine_root: engine_root.to_path_buf(),
            user_sid: sid.clone(),
            stop: Arc::new(AtomicBool::new(false)),
        })
        .is_err()
    {
        return Err("TinboxGpuBroker service context already initialized".to_owned());
    }
    let mut name_w = wide_null(GPU_SERVICE_NAME);
    let table = [
        ServiceTableEntryW {
            service_name: name_w.as_mut_ptr(),
            service_proc: Some(svc_main),
        },
        ServiceTableEntryW {
            service_name: ptr::null_mut(),
            service_proc: None,
        },
    ];
    // SAFETY: `table` is null-terminated and valid for the dispatcher call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return run_broker_server(
            DEFAULT_GPU_BROKER_PIPE,
            engine_root,
            &sid,
            Arc::new(AtomicBool::new(false)),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_service_bin_path_and_rejects_bad_sid() {
        let ok = format_service_bin_path(
            Path::new(r"C:\Program Files\Tinbox\tinbox.exe"),
            "S-1-5-21-1-2-3-1001",
            Path::new(r"D:\tinbox"),
        )
        .unwrap();
        assert_eq!(
            ok,
            r#""C:\Program Files\Tinbox\tinbox.exe" __gpu-service --user-sid S-1-5-21-1-2-3-1001 --engine-root "D:\tinbox""#
        );
        assert!(
            format_service_bin_path(Path::new("tinbox.exe"), "S-1-5;bad", Path::new("."),).is_err()
        );
    }
}
