//! Client API for communicating with the persistent Shared OpenVMM VM daemon.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::{
    read_frame, write_frame, ContainerSpec, ExecSpec, GuestContainerInfo, GuestRequest,
    GuestResponse, EXEC_FRAME_DATA, EXEC_FRAME_EXIT, GUEST_EXEC_VSOCK_PORT, MAX_FRAME_LEN,
};

use crate::shared_vm::{
    shared_vm_vsock_path, vsock_connect, ActivePortForward, DaemonRequest, DaemonResponse,
    SharedVmStatus, SHARED_VM_PIPE,
};
use crate::tty::RawTerminalGuard;
use crate::vmm::openvmm_rpc::{RecvError, UnixStream};
use crate::win_pipe::{connect_client, pipe_exists};

#[cfg(windows)]
fn spawn_daemon_detached(exe: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

    #[link(name = "kernel32")]
    extern "system" {
        // Private `container::StartupInfoW` / `ProcessInformation` have identical C ABI layout.
        #[allow(clashing_extern_declarations)]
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
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    let mut app_name: Vec<u16> = exe.as_os_str().encode_wide().collect();
    if app_name.contains(&0) {
        return Err("Executable path contains interior NUL byte".to_owned());
    }
    app_name.push(0);

    let mut cmd_line: Vec<u16> = Vec::with_capacity(app_name.len() + 18);
    cmd_line.push(u16::from(b'"'));
    cmd_line.extend(exe.as_os_str().encode_wide());
    cmd_line.extend("\" __vm-daemon\0".encode_utf16());

    let si = StartupInfoW {
        cb: std::mem::size_of::<StartupInfoW>() as u32,
        lp_reserved: null_mut(),
        lp_desktop: null_mut(),
        lp_title: null_mut(),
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
        lp_reserved2: null_mut(),
        h_std_input: null_mut(),
        h_std_output: null_mut(),
        h_std_error: null_mut(),
    };
    let mut pi = ProcessInformation {
        h_process: null_mut(),
        h_thread: null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };
    let flags = DETACHED_PROCESS | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    // SAFETY: `app_name` and `cmd_line` are valid NUL-terminated UTF-16 buffers (`cmd_line` is
    // mutable as required by CreateProcessW), `si.cb` matches `StartupInfoW`, `pi` is valid for
    // writes, and `b_inherit_handles = 0` prevents inheriting caller stdio pipe handles.
    let ok = unsafe {
        CreateProcessW(
            app_name.as_ptr(),
            cmd_line.as_mut_ptr(),
            null(),
            null(),
            0,
            flags,
            null(),
            null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(format!(
            "Failed spawning shared VM daemon '{}': {}",
            exe.display(),
            io::Error::last_os_error()
        ));
    }
    let invalid = (-1isize) as *mut c_void;
    for (label, handle) in [("h_thread", pi.h_thread), ("h_process", pi.h_process)] {
        if !handle.is_null() && handle != invalid {
            // SAFETY: Handle was returned by a successful `CreateProcessW` call and closed once.
            if unsafe { CloseHandle(handle) } == 0 {
                eprintln!(
                    "Warning: CloseHandle({label}) failed: {}",
                    io::Error::last_os_error()
                );
            }
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn spawn_daemon_detached(exe: &Path) -> Result<(), String> {
    std::process::Command::new(exe)
        .arg("__vm-daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed spawning shared VM daemon '{}': {e}", exe.display()))
}

fn recv_exact_or_eof(stream: &UnixStream, buf: &mut [u8]) -> Result<bool, String> {
    let mut off = 0usize;
    while off < buf.len() {
        match stream.recv_chunk(&mut buf[off..]) {
            Ok(0) => {
                if off == 0 {
                    return Ok(false);
                }
                return Err("exec stream EOF mid-frame".to_owned());
            }
            Ok(n) => off += n,
            Err(RecvError::TimedOut) => continue,
            Err(RecvError::Wsa(code)) => {
                return Err(format!("exec stream recv failed (WSA error {code})"));
            }
        }
    }
    Ok(true)
}

/// Result returned by [`SharedVmClient::exec_container`].
#[derive(Debug, Clone)]
pub struct SharedExecOutcome {
    pub stdout: String,
    pub exit_code: i32,
}

/// Stateless client for the host shared VM daemon (`\\.\pipe\tinbox_shared_vm`).
pub struct SharedVmClient;

impl SharedVmClient {
    /// Returns `true` if the shared VM named pipe currently exists and responds to `Status`.
    #[must_use]
    pub fn is_running() -> bool {
        if !pipe_exists(SHARED_VM_PIPE) {
            return false;
        }
        Self::status().is_ok_and(|s| s.running)
    }

    /// Sends a [`DaemonRequest`] over [`SHARED_VM_PIPE`] and returns the decoded [`DaemonResponse`].
    pub fn send(req: &DaemonRequest, timeout_ms: u32) -> Result<DaemonResponse, String> {
        let mut pipe = connect_client(SHARED_VM_PIPE, timeout_ms)?;
        write_frame(&mut pipe, req)
            .map_err(|e| format!("Failed writing to shared VM pipe: {e}"))?;
        read_frame(&mut pipe).map_err(|e| format!("Failed reading from shared VM pipe: {e}"))
    }

    /// Ensures the shared VM daemon is running, spawning `tinbox.exe __vm-daemon` detached if needed.
    pub fn ensure_running(_engine_root: &Path) -> Result<SharedVmStatus, String> {
        if let Ok(st) = Self::status() {
            if st.running {
                return Ok(st);
            }
        }
        let exe = std::env::current_exe()
            .map_err(|e| format!("Failed locating current executable: {e}"))?;
        spawn_daemon_detached(&exe)?;

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if pipe_exists(SHARED_VM_PIPE) {
                if let Ok(st) = Self::status() {
                    if st.running {
                        return Ok(st);
                    }
                }
            }
            if Instant::now() >= deadline {
                return Err(
                    "Timed out waiting for shared OpenVMM VM daemon to become ready (check .cache/shared_vm_console.log)"
                        .to_owned(),
                );
            }
            thread::sleep(Duration::from_millis(120));
        }
    }

    /// Queries live status of the shared VM daemon.
    pub fn status() -> Result<SharedVmStatus, String> {
        match Self::send(&DaemonRequest::Status, 2_000)? {
            DaemonResponse::Status(s) => Ok(s),
            DaemonResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected status response: {other:?}")),
        }
    }

    /// Explicitly starts the shared VM daemon (alias for [`Self::ensure_running`]).
    pub fn start(engine_root: &Path) -> Result<SharedVmStatus, String> {
        Self::ensure_running(engine_root)
    }

    /// Stops the shared VM gracefully and waits up to 8 seconds for the pipe to disappear.
    pub fn stop() -> Result<(), String> {
        if !pipe_exists(SHARED_VM_PIPE) {
            return Ok(());
        }
        match Self::send(&DaemonRequest::StopVm, 5_000) {
            Ok(DaemonResponse::Ok) => {}
            Ok(DaemonResponse::Error(e)) => return Err(e),
            Ok(other) => return Err(format!("Unexpected stop response: {other:?}")),
            Err(err) => {
                if pipe_exists(SHARED_VM_PIPE) {
                    return Err(err);
                }
                return Ok(());
            }
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if !pipe_exists(SHARED_VM_PIPE) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(50));
        }
        Err("Timed out waiting for shared VM daemon to stop".to_owned())
    }

    /// Restarts the shared VM daemon cleanly.
    pub fn restart(engine_root: &Path) -> Result<SharedVmStatus, String> {
        Self::stop()?;
        Self::start(engine_root)
    }

    /// Sends a typed [`GuestRequest`] through the daemon to `tinbox-guestd`.
    pub fn call(req: GuestRequest) -> Result<GuestResponse, String> {
        match Self::send(&DaemonRequest::Guest(req), 10_000)? {
            DaemonResponse::Guest(r) => Ok(r),
            DaemonResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected guest RPC response: {other:?}")),
        }
    }

    /// Lists active host port forwards registered in the shared VM daemon.
    pub fn list_ports() -> Result<Vec<ActivePortForward>, String> {
        match Self::send(&DaemonRequest::ListPorts, 2_000)? {
            DaemonResponse::Ports(p) => Ok(p),
            DaemonResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected ports response: {other:?}")),
        }
    }

    /// Runs a container inside the shared VM and returns its metadata.
    pub fn run_container(spec: ContainerSpec) -> Result<GuestContainerInfo, String> {
        match Self::call(GuestRequest::RunContainer(spec))? {
            GuestResponse::Container(info) => Ok(info),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected RunContainer response: {other:?}")),
        }
    }

    /// Stops a container inside the shared VM.
    pub fn stop_container(id: &str, timeout_secs: u32) -> Result<GuestContainerInfo, String> {
        match Self::call(GuestRequest::StopContainer {
            id: id.to_owned(),
            timeout_secs,
        })? {
            GuestResponse::Container(info) => Ok(info),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected StopContainer response: {other:?}")),
        }
    }

    /// Removes a container inside the shared VM.
    pub fn remove_container(id: &str, force: bool) -> Result<(), String> {
        match Self::call(GuestRequest::RemoveContainer {
            id: id.to_owned(),
            force,
        })? {
            GuestResponse::Ok => Ok(()),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected RemoveContainer response: {other:?}")),
        }
    }

    /// Lists all containers known to the shared VM.
    pub fn list_containers() -> Result<Vec<GuestContainerInfo>, String> {
        match Self::call(GuestRequest::ListContainers)? {
            GuestResponse::Containers(list) => Ok(list),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected ListContainers response: {other:?}")),
        }
    }

    /// Inspects a container by ID or name inside the shared VM.
    pub fn inspect_container(id: &str) -> Result<GuestContainerInfo, String> {
        match Self::call(GuestRequest::InspectContainer { id: id.to_owned() })? {
            GuestResponse::Container(info) => Ok(info),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected InspectContainer response: {other:?}")),
        }
    }

    /// Fetches the last `tail` lines (or all when `tail == 0`) of logs for a container.
    pub fn get_logs(id: &str, tail: usize) -> Result<(String, String), String> {
        match Self::call(GuestRequest::GetLogs {
            id: id.to_owned(),
            tail,
            offset: None,
        })? {
            GuestResponse::Logs { id, data, .. } => Ok((id, data)),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected GetLogs response: {other:?}")),
        }
    }

    /// Updates in-guest DNS aliases mapped to container IPs.
    pub fn update_dns(entries: Vec<(String, String)>) -> Result<(), String> {
        match Self::call(GuestRequest::DnsUpdate { entries })? {
            GuestResponse::Ok => Ok(()),
            GuestResponse::Error(e) => Err(e),
            other => Err(format!("Unexpected DnsUpdate response: {other:?}")),
        }
    }

    /// Connects directly to hybrid vsock `19911` and executes `spec` inside the container.
    pub fn exec_container(
        spec: &ExecSpec,
        interactive: bool,
        stream_stdout: bool,
    ) -> Result<SharedExecOutcome, String> {
        let vsock_path = shared_vm_vsock_path();
        let stream = vsock_connect(&vsock_path, GUEST_EXEC_VSOCK_PORT, Duration::from_secs(5))?;
        let mut wire_spec = spec.clone();
        wire_spec.interactive = interactive;
        let payload = serde_json::to_vec(&wire_spec)
            .map_err(|e| format!("Failed serializing ExecSpec: {e}"))?;
        let len_bytes = (payload.len() as u32).to_be_bytes();
        stream.write_all(&len_bytes)?;
        stream.write_all(&payload)?;

        let _raw_guard = RawTerminalGuard::enter(spec.tty);

        let unix_arc = Arc::new(stream);
        let stdin_thread = if interactive {
            let unix_in = Arc::clone(&unix_arc);
            Some(thread::spawn(move || {
                let mut stdin = io::stdin().lock();
                let mut buf = [0u8; 4096];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) => {
                            unix_in.shutdown_write();
                            break;
                        }
                        Ok(n) => {
                            if unix_in.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            unix_in.shutdown_write();
                            break;
                        }
                    }
                }
            }))
        } else {
            // Do not call `shutdown_write()` on Windows AF_UNIX <-> OpenVMM hybrid vsock before
            // receiving `EXEC_FRAME_EXIT`; `guestd` closes the child stdin pipe immediately when
            // `!spec.interactive`, and early host `SD_SEND` races with the exit frame.
            None
        };

        let mut captured = Vec::new();
        let mut header = [0u8; 5];
        let mut data_buf = Vec::new();
        let mut exit_code: Option<i32> = None;
        while recv_exact_or_eof(&unix_arc, &mut header)? {
            let tag = header[0];
            let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if len > MAX_FRAME_LEN {
                return Err(format!("exec frame too large: {len} > {MAX_FRAME_LEN}"));
            }
            match tag {
                EXEC_FRAME_DATA => {
                    if len == 0 {
                        continue;
                    }
                    data_buf.resize(len, 0);
                    if !recv_exact_or_eof(&unix_arc, &mut data_buf)? {
                        return Err("exec stream EOF inside data frame".to_owned());
                    }
                    if stream_stdout {
                        let mut out = io::stdout().lock();
                        if let Err(err) = out.write_all(&data_buf).and_then(|()| out.flush()) {
                            eprintln!("exec stdout write error: {err}");
                        }
                    }
                    captured.extend_from_slice(&data_buf);
                }
                EXEC_FRAME_EXIT => {
                    if len != 4 {
                        return Err(format!("invalid exec exit frame length: {len}"));
                    }
                    let mut code_bytes = [0u8; 4];
                    if !recv_exact_or_eof(&unix_arc, &mut code_bytes)? {
                        return Err("exec stream EOF inside exit frame".to_owned());
                    }
                    exit_code = Some(i32::from_be_bytes(code_bytes));
                    if unix_arc.write_all(&[1]).is_err() {
                        // Peer may already be closing after sending EXEC_FRAME_EXIT.
                    }
                    break;
                }
                other => return Err(format!("unknown exec frame tag: {other}")),
            }
        }
        drop(stdin_thread);

        let stdout = String::from_utf8_lossy(&captured).into_owned();
        let exit_code = exit_code.unwrap_or(1);
        Ok(SharedExecOutcome { stdout, exit_code })
    }
}
