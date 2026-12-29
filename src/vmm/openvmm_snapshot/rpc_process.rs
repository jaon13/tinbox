//! OpenVMM `--rpc` child process guard, `VmConfigProto` builder, and clean RPC teardown.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use super::relay::remove_file_quiet;
use crate::vmm::openvmm_rpc::{
    DiskType, GuestPowerActionsConfig, OpenVmmRpcClient, ScsiDiskConfig, SerialPortConfig,
    VmConfigProto,
};

pub(super) struct OpenVmmRpcProcess {
    child: Child,
    log_path: PathBuf,
    pub(super) exited_code: Option<i32>,
}

impl OpenVmmRpcProcess {
    pub(super) fn spawn_and_connect(
        openvmm_bin: &Path,
        rpc_sock: &Path,
        log_path: PathBuf,
        timeout: Duration,
    ) -> Result<(Self, OpenVmmRpcClient), String> {
        remove_file_quiet(rpc_sock);
        let rpc_arg = format!("path={},transport=ttrpc", rpc_sock.to_string_lossy());
        let mut cmd = Command::new(openvmm_bin);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .args([
                "--hypervisor",
                "whp",
                "--hv",
                "--single-process",
                "--rpc",
                &rpc_arg,
                "--log-file",
                &log_path.to_string_lossy(),
            ])
            .env("OPENVMM_LOG", "error")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                format!(
                    "Failed to spawn OpenVMM RPC server '{}': {e}",
                    openvmm_bin.display()
                )
            })?;

        // OpenVMM closes stdout (`pal::close_stdout`) as soon as the RPC listener is ready.
        let stdout_closed = Arc::new(AtomicBool::new(false));
        let stdout_thread = child.stdout.take().map(|mut out| {
            let flag = Arc::clone(&stdout_closed);
            thread::spawn(move || {
                let mut sink = [0u8; 256];
                while matches!(out.read(&mut sink), Ok(n) if n > 0) {}
                flag.store(true, Ordering::SeqCst);
            })
        });

        let mut proc = Self {
            child,
            log_path,
            exited_code: None,
        };

        let deadline = Instant::now() + timeout;
        while !stdout_closed.load(Ordering::SeqCst) {
            if let Some(status) = proc
                .child
                .try_wait()
                .map_err(|e| format!("Failed polling openvmm.exe startup: {e}"))?
            {
                proc.exited_code = status.code();
                let tail = proc.read_log_tail();
                return Err(format!(
                    "openvmm.exe exited prematurely during RPC startup ({:?}): {tail}",
                    status.code()
                ));
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for openvmm.exe RPC readiness ({}ms)",
                    timeout.as_millis()
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }

        if let Some(h) = stdout_thread {
            if h.join().is_err() {
                eprintln!("Warning: openvmm stdout watcher thread failed");
            }
        }

        let rem = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::from_millis(500));
        let client = OpenVmmRpcClient::connect(rpc_sock, rem).map_err(|e| {
            let tail = proc.read_log_tail();
            if tail.is_empty() {
                e
            } else {
                format!("{e} (openvmm log: {tail})")
            }
        })?;
        Ok((proc, client))
    }

    pub(super) fn wait_exit_bounded(&mut self, timeout: Duration) -> Option<i32> {
        if self.exited_code.is_some() {
            return self.exited_code;
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.exited_code = status.code();
                    return self.exited_code;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    pub(super) fn terminate_and_wait(&mut self) -> Option<i32> {
        if let Some(code) = self.wait_exit_bounded(Duration::from_millis(300)) {
            return Some(code);
        }
        if let Err(err) = self.child.kill() {
            if self.child.try_wait().ok().flatten().is_none() {
                eprintln!("Warning: failed to kill openvmm.exe: {err}");
            }
        }
        self.exited_code = self.child.wait().ok().and_then(|s| s.code());
        self.exited_code
    }

    pub(super) fn read_log_tail(&self) -> String {
        fs::read_to_string(&self.log_path)
            .map(|content| {
                content
                    .lines()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default()
    }
}

impl Drop for OpenVmmRpcProcess {
    fn drop(&mut self) {
        if self.exited_code.is_none() {
            let _code = self.terminate_and_wait();
        }
        remove_file_quiet(&self.log_path);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_vm_config(
    memory_mib: u64,
    backing_file: Option<&Path>,
    cpus: u32,
    disk_path: &Path,
    disk_type: DiskType,
    com1_sock: &Path,
    kernel_path: &Path,
    cmdline: &str,
) -> VmConfigProto {
    VmConfigProto {
        memory_mb: memory_mib,
        backing_file_path: backing_file.map(|p| p.to_string_lossy().into_owned()),
        processor_count: cpus,
        scsi_disks: vec![ScsiDiskConfig {
            controller: 0,
            lun: 0,
            host_path: disk_path.to_string_lossy().into_owned(),
            disk_type,
            read_only: true,
        }],
        consomme_nics: Vec::new(),
        serial_ports: vec![SerialPortConfig {
            port: 0,
            socket_path: com1_sock.to_string_lossy().into_owned(),
            connect: true,
        }],
        kernel_path: kernel_path.to_string_lossy().into_owned(),
        initrd_path: String::new(),
        kernel_cmdline: cmdline.to_owned(),
        guest_power_actions: Some(GuestPowerActionsConfig::default()),
    }
}

pub(super) fn teardown_rpc_cleanly(
    mut client: OpenVmmRpcClient,
    proc: &mut OpenVmmRpcProcess,
    timeout_ms: u64,
) {
    let rpc_to = timeout_ms.min(5_000);
    if let Err(err) = client.teardown_vm(rpc_to) {
        if proc.wait_exit_bounded(Duration::from_millis(50)).is_none() {
            eprintln!("Warning: OpenVMM TeardownVM failed: {err}");
        }
    }
    if let Err(err) = client.quit(rpc_to) {
        if proc.wait_exit_bounded(Duration::from_millis(50)).is_none() {
            eprintln!("Warning: OpenVMM Quit failed: {err}");
        }
    }
    drop(client);
    let _code = proc.terminate_and_wait();
}
