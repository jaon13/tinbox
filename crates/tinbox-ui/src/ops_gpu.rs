//! Optional-privilege GPU-PV (`tinbox.exe gpu ...`) helpers and background UI controller.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::model::{GpuContainerView, GpuStatusView};
use crate::ops_vm::{hidden_command, locate_cli_binary};

/// Windows service name for the optional privileged HCS GPU-PV broker.
pub const GPU_BROKER_SERVICE_NAME: &str = "TinboxGpuBroker";

/// Background event emitted by GPU-PV status polling and lifecycle actions.
#[derive(Debug)]
pub enum GpuWorkerEvent {
    Polled {
        status: GpuStatusView,
        containers: Vec<GpuContainerView>,
    },
    ActionFinished {
        text: String,
        is_error: bool,
        status: Option<GpuStatusView>,
        refresh: bool,
    },
}

/// Self-contained state and event channel for non-blocking GPU-PV UI operations.
pub struct GpuUiController {
    pub status: GpuStatusView,
    pub containers: Vec<GpuContainerView>,
    pub busy: bool,
    pub poll_inflight: Arc<AtomicBool>,
    tx: Sender<GpuWorkerEvent>,
    rx: Receiver<GpuWorkerEvent>,
}

impl Default for GpuUiController {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            status: GpuStatusView::default(),
            containers: Vec::new(),
            busy: false,
            poll_inflight: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
        }
    }
}

impl GpuUiController {
    /// Returns a cloned channel sender for background worker threads.
    #[must_use]
    pub fn sender(&self) -> Sender<GpuWorkerEvent> {
        self.tx.clone()
    }

    /// Applies queued worker events and returns `(toasts, should_refresh)`.
    pub fn drain_events(&mut self) -> (Vec<(String, bool)>, bool) {
        let mut toasts = Vec::new();
        let mut refresh = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                GpuWorkerEvent::Polled { status, containers } => {
                    self.status = status;
                    self.containers = containers;
                }
                GpuWorkerEvent::ActionFinished {
                    text,
                    is_error,
                    status,
                    refresh: ev_refresh,
                } => {
                    self.busy = false;
                    if let Some(next_status) = status {
                        self.status = next_status;
                    }
                    toasts.push((text, is_error));
                    refresh |= ev_refresh;
                }
            }
        }
        (toasts, refresh)
    }
}

fn gpu_ui_mutex() -> &'static Mutex<GpuUiController> {
    static STATE: OnceLock<Mutex<GpuUiController>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(GpuUiController::default()))
}

/// Locks the singleton [`GpuUiController`], recovering cleanly from mutex poisoning.
pub fn lock_gpu_ui() -> std::sync::MutexGuard<'static, GpuUiController> {
    gpu_ui_mutex()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Returns `(status, busy)` without blocking on CLI execution.
#[must_use]
pub fn gpu_status_snapshot() -> (GpuStatusView, bool) {
    let ctrl = lock_gpu_ui();
    (ctrl.status.clone(), ctrl.busy)
}

/// Returns the cached live GPU-PV containers discovered by the latest read-only poll.
#[must_use]
pub fn gpu_containers_snapshot() -> Vec<GpuContainerView> {
    lock_gpu_ui().containers.clone()
}

/// Returns whether the last read-only GPU status poll reported a live broker pipe.
#[must_use]
pub fn is_gpu_broker_cached_live() -> bool {
    lock_gpu_ui().status.broker_pipe_live
}

/// Attempts to start a non-blocking GPU status poll (never wakes the GPU VM).
pub fn spawn_gpu_poll(engine_root: &Path) {
    let (flag, tx) = {
        let ctrl = lock_gpu_ui();
        if ctrl
            .poll_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        (Arc::clone(&ctrl.poll_inflight), ctrl.sender())
    };
    let root = engine_root.to_path_buf();
    std::thread::spawn(move || {
        let status = query_gpu_status(&root).unwrap_or_default();
        let containers = if status.broker_pipe_live {
            query_gpu_containers(&root)
        } else {
            Vec::new()
        };
        flag.store(false, Ordering::Release);
        if let Err(err) = tx.send(GpuWorkerEvent::Polled { status, containers }) {
            eprintln!("GUI GPU poll channel closed: {err}");
        }
    });
}

/// Parses JSON returned by `tinbox.exe gpu status --json`.
pub fn parse_gpu_status_json(raw: &str) -> Result<GpuStatusView, String> {
    serde_json::from_str::<GpuStatusView>(raw.trim())
        .map_err(|e| format!("Failed parsing gpu status JSON: {e}"))
}

/// Filters `tinbox.exe ps -a --json` rows to `backend == "gpu"`.
#[must_use]
pub fn filter_gpu_container_rows(rows: Vec<serde_json::Value>) -> Vec<GpuContainerView> {
    rows.into_iter()
        .filter(|row| row.get("backend").and_then(serde_json::Value::as_str) == Some("gpu"))
        .filter_map(|row| serde_json::from_value::<GpuContainerView>(row).ok())
        .collect()
}

/// Queries `tinbox.exe gpu status --json` without waking the GPU VM.
pub fn query_gpu_status(engine_root: &Path) -> Result<GpuStatusView, String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Ok(GpuStatusView::default());
    }
    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args(["gpu", "status", "--json"])
        .output()
        .map_err(|e| format!("Failed invoking tinbox.exe gpu status: {e}"))?;
    if !out.status.success() {
        return Ok(GpuStatusView::default());
    }
    parse_gpu_status_json(&String::from_utf8_lossy(&out.stdout))
}

/// Queries `tinbox.exe ps -a --json` for `backend == "gpu"` containers.
/// Callers must only invoke this when the GPU broker pipe is already live.
#[must_use]
pub fn query_gpu_containers(engine_root: &Path) -> Vec<GpuContainerView> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Vec::new();
    }
    let Ok(out) = hidden_command(&cli)
        .current_dir(engine_root)
        .args(["ps", "-a", "--json"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(rows) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };
    filter_gpu_container_rows(rows)
}

fn run_gpu_cmd(engine_root: &Path, args: &[&str], label: &str) -> Result<String, String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Err(format!("tinbox.exe not found at '{}'", cli.display()));
    }
    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args(args)
        .output()
        .map_err(|e| format!("Failed invoking tinbox.exe {}: {e}", args.join(" ")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if !out.status.success() {
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(format!("{label} failed: {detail}"));
    }
    Ok(stdout)
}

fn format_probe_summary(stdout: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) {
        if let Some(detail) = val.get("detail").and_then(serde_json::Value::as_str) {
            return format!("GPU probe succeeded: {detail}");
        }
    }
    "GPU probe completed".to_owned()
}

fn format_fetch_kernel_summary(stdout: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) {
        let profile = val
            .get("profile")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("gpu");
        if let Some(path) = val
            .get("inspection")
            .and_then(|v| v.get("path"))
            .and_then(serde_json::Value::as_str)
        {
            return format!("Fetched GPU kernel ({profile}): {path}");
        }
    }
    "Fetched GPU-PV kernel".to_owned()
}

/// Requests elevated installation of the optional `TinboxGpuBroker` service.
pub fn action_gpu_install_service(
    engine_root: &Path,
) -> Result<(String, Option<GpuStatusView>), String> {
    let _out = run_gpu_cmd(
        engine_root,
        &["gpu", "install-service"],
        "GPU broker install",
    )?;
    let status = query_gpu_status(engine_root).ok();
    Ok((
        format!("Requested installation of {GPU_BROKER_SERVICE_NAME}"),
        status,
    ))
}

/// Requests elevated removal of the optional `TinboxGpuBroker` service.
pub fn action_gpu_uninstall_service(
    engine_root: &Path,
) -> Result<(String, Option<GpuStatusView>), String> {
    let _out = run_gpu_cmd(
        engine_root,
        &["gpu", "uninstall-service"],
        "GPU broker uninstall",
    )?;
    let status = query_gpu_status(engine_root).ok();
    Ok((
        format!("Requested removal of {GPU_BROKER_SERVICE_NAME}"),
        status,
    ))
}

/// Downloads and verifies the signed GPU-PV `dxgkrnl` kernel.
pub fn action_gpu_fetch_kernel(
    engine_root: &Path,
) -> Result<(String, Option<GpuStatusView>), String> {
    let stdout = run_gpu_cmd(
        engine_root,
        &["gpu", "fetch-kernel", "--json"],
        "Fetch GPU kernel",
    )?;
    let status = query_gpu_status(engine_root).ok();
    Ok((format_fetch_kernel_summary(&stdout), status))
}

/// Stops the running GPU-PV UtilityVM via `TinboxGpuBroker`.
pub fn action_gpu_stop_vm(engine_root: &Path) -> Result<(String, Option<GpuStatusView>), String> {
    let _out = run_gpu_cmd(engine_root, &["gpu", "stop-vm", "--json"], "Stop GPU VM")?;
    let status = query_gpu_status(engine_root).ok();
    Ok(("GPU-PV UtilityVM stopped".to_owned(), status))
}

/// Runs a live GPU-PV HCS probe (`tinbox.exe gpu probe --json`).
pub fn action_gpu_probe(engine_root: &Path) -> Result<(String, Option<GpuStatusView>), String> {
    let stdout = run_gpu_cmd(engine_root, &["gpu", "probe", "--json"], "GPU probe")?;
    let status = query_gpu_status(engine_root).ok();
    Ok((format_probe_summary(&stdout), status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gpu_status_json_fields() {
        let raw = r#"{
            "computecore_available": true,
            "computecore_error": null,
            "lxss_lib_dir": "C:\\Windows\\System32\\lxss\\lib",
            "lxss_lib_exists": true,
            "nvidia_lib_count": 42,
            "missing_nvidia_libs": [],
            "kernel_source": "tinbox_gpu_elf",
            "kernel_path": "D:\\tinbox\\artifacts\\kernel-gpu-x64.bin",
            "broker_pipe_live": true,
            "process_elevated": false,
            "ready_for_probe": true
        }"#;
        let parsed = parse_gpu_status_json(raw).unwrap();
        assert!(parsed.computecore_available);
        assert!(parsed.lxss_lib_exists);
        assert_eq!(parsed.nvidia_lib_count, 42);
        assert_eq!(parsed.kernel_source, "tinbox_gpu_elf");
        assert!(parsed.broker_pipe_live);
        assert!(parsed.ready_for_probe);
    }

    #[test]
    fn filters_only_gpu_backend_rows() {
        let rows = vec![
            serde_json::json!({"id":"g-1","name":"cuda-app","backend":"gpu","status":"running"}),
            serde_json::json!({"id":"s-1","name":"web","backend":"shared","status":"running"}),
            serde_json::json!({"id":"o-1","name":"iso","backend":"openvmm","status":"stopped"}),
        ];
        let filtered = filter_gpu_container_rows(rows);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "g-1");
        assert_eq!(filtered[0].backend, "gpu");
    }

    #[test]
    fn formats_probe_and_fetch_kernel_summaries() {
        assert_eq!(
            format_probe_summary(r#"{"detail":"RTX attached"}"#),
            "GPU probe succeeded: RTX attached"
        );
        assert_eq!(format_probe_summary("not-json"), "GPU probe completed");
        assert_eq!(
            format_fetch_kernel_summary(
                r#"{"profile":"gpu-x64","inspection":{"path":"D:\\k.bin"}}"#
            ),
            "Fetched GPU kernel (gpu-x64): D:\\k.bin"
        );
    }

    #[test]
    fn controller_drains_poll_and_action_events() {
        let mut ctrl = GpuUiController {
            busy: true,
            ..GpuUiController::default()
        };
        ctrl.sender()
            .send(GpuWorkerEvent::Polled {
                status: GpuStatusView {
                    broker_pipe_live: true,
                    ..GpuStatusView::default()
                },
                containers: vec![GpuContainerView {
                    id: "g-9".to_owned(),
                    backend: "gpu".to_owned(),
                    ..GpuContainerView::default()
                }],
            })
            .unwrap();
        ctrl.sender()
            .send(GpuWorkerEvent::ActionFinished {
                text: "ok".to_owned(),
                is_error: false,
                status: None,
                refresh: true,
            })
            .unwrap();
        let (toasts, refresh) = ctrl.drain_events();
        assert!(!ctrl.busy);
        assert!(ctrl.status.broker_pipe_live);
        assert_eq!(ctrl.containers.len(), 1);
        assert_eq!(toasts, vec![("ok".to_owned(), false)]);
        assert!(refresh);
    }
}
