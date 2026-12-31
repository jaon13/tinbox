//! Read-only storage/volume inspection and lifecycle actions (`tinbox.exe system|volume ...`).

mod scan;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::Deserialize;

use crate::ops_vm::{hidden_command, locate_cli_binary};
pub use scan::{query_storage_summary, query_volumes};

/// Item count and byte total for one storage category.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StorageBucketView {
    pub count: usize,
    pub bytes: u64,
}

/// Aggregated disk usage summary shown on the `Volumes & Storage` view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StorageSummaryView {
    pub images: StorageBucketView,
    pub blobs: StorageBucketView,
    pub volumes: StorageBucketView,
    pub gpu_volumes: StorageBucketView,
    pub containers_stopped: StorageBucketView,
    pub sandboxes: StorageBucketView,
    pub total_bytes: u64,
    pub reclaimable_bytes: u64,
    pub from_cli: bool,
}

/// One volume row combining named `ext2` volumes and `.cache/gpu_volumes/*.vhdx` files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct VolumeItemView {
    pub name: String,
    pub kind: String,
    pub size_bytes: u64,
    pub size_mib: u64,
    pub path: String,
    pub status: String,
    pub removable: bool,
    pub in_use_by: Option<String>,
}

/// Background event emitted by storage polling and volume/prune actions.
#[derive(Debug)]
pub enum StorageWorkerEvent {
    Polled {
        summary: StorageSummaryView,
        volumes: Vec<VolumeItemView>,
    },
    ActionFinished {
        text: String,
        is_error: bool,
        refresh: bool,
    },
}

/// Self-contained state and event channel for non-blocking `Volumes & Storage` UI operations.
pub struct StorageUiController {
    pub summary: StorageSummaryView,
    pub volumes: Vec<VolumeItemView>,
    pub loaded: bool,
    pub busy: bool,
    pub create_name: String,
    pub create_size_mib: String,
    pub prune_include_volumes: bool,
    pub poll_inflight: Arc<AtomicBool>,
    tx: Sender<StorageWorkerEvent>,
    rx: Receiver<StorageWorkerEvent>,
}

impl Default for StorageUiController {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            summary: StorageSummaryView::default(),
            volumes: Vec::new(),
            loaded: false,
            busy: false,
            create_name: String::new(),
            create_size_mib: "128".to_owned(),
            prune_include_volumes: false,
            poll_inflight: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
        }
    }
}

impl StorageUiController {
    /// Returns a cloned channel sender for background worker threads.
    #[must_use]
    pub fn sender(&self) -> Sender<StorageWorkerEvent> {
        self.tx.clone()
    }

    /// Applies queued worker events and returns `(toasts, should_refresh)`.
    pub fn drain_events(&mut self) -> (Vec<(String, bool)>, bool) {
        let mut toasts = Vec::new();
        let mut refresh = false;
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                StorageWorkerEvent::Polled { summary, volumes } => {
                    self.summary = summary;
                    self.volumes = volumes;
                    self.loaded = true;
                }
                StorageWorkerEvent::ActionFinished {
                    text,
                    is_error,
                    refresh: ev_refresh,
                } => {
                    self.busy = false;
                    toasts.push((text, is_error));
                    refresh |= ev_refresh;
                }
            }
        }
        (toasts, refresh)
    }
}

fn storage_ui_mutex() -> &'static Mutex<StorageUiController> {
    static STATE: OnceLock<Mutex<StorageUiController>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(StorageUiController::default()))
}

/// Locks the singleton [`StorageUiController`], recovering cleanly from mutex poisoning.
pub fn lock_storage_ui() -> std::sync::MutexGuard<'static, StorageUiController> {
    storage_ui_mutex()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Returns the cached volume count for sidebar badges without blocking.
#[must_use]
pub fn cached_volume_count() -> usize {
    lock_storage_ui().volumes.len()
}

/// Attempts to start a non-blocking read-only storage & volume poll (never wakes VMs).
pub fn spawn_storage_poll(engine_root: &Path) {
    let (flag, tx) = {
        let ctrl = lock_storage_ui();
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
        let summary = query_storage_summary(&root);
        let volumes = query_volumes(&root);
        flag.store(false, Ordering::Release);
        if let Err(err) = tx.send(StorageWorkerEvent::Polled { summary, volumes }) {
            eprintln!("GUI storage poll channel closed: {err}");
        }
    });
}

fn run_storage_cli(engine_root: &Path, args: &[String], label: &str) -> Result<String, String> {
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

/// Creates a named `ext2` volume via `tinbox.exe volume create`.
pub fn action_create_volume(
    engine_root: &Path,
    name: &str,
    size_mib: u64,
) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Volume name cannot be empty".to_owned());
    }
    if size_mib == 0 {
        return Err("Volume size (MiB) must be greater than 0".to_owned());
    }
    let args = vec![
        "volume".to_owned(),
        "create".to_owned(),
        trimmed.to_owned(),
        "--size".to_owned(),
        size_mib.to_string(),
        "--json".to_owned(),
    ];
    let _out = run_storage_cli(engine_root, &args, "Volume create")?;
    Ok(format!("Created volume '{trimmed}' ({size_mib} MiB)"))
}

/// Removes a named `ext2` volume via `tinbox.exe volume rm`.
pub fn action_remove_volume(engine_root: &Path, name: &str, force: bool) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Volume name cannot be empty".to_owned());
    }
    let mut args = vec!["volume".to_owned(), "rm".to_owned()];
    if force {
        args.push("-f".to_owned());
    }
    args.push("--json".to_owned());
    args.push(trimmed.to_owned());
    let _out = run_storage_cli(engine_root, &args, "Volume remove")?;
    Ok(format!("Removed volume '{trimmed}'"))
}

/// Reclaims unused resources via `tinbox.exe system prune -f [--volumes] --json`.
pub fn action_prune_system(engine_root: &Path, include_volumes: bool) -> Result<String, String> {
    let mut args = vec!["system".to_owned(), "prune".to_owned(), "-f".to_owned()];
    if include_volumes {
        args.push("--volumes".to_owned());
    }
    args.push("--json".to_owned());
    let stdout = run_storage_cli(engine_root, &args, "System prune")?;
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&stdout) {
        let bytes = val
            .get("reclaimed_bytes")
            .or_else(|| val.get("freed_bytes"))
            .and_then(serde_json::Value::as_u64);
        if let Some(b) = bytes {
            return Ok(format!(
                "Prune complete (reclaimed {})",
                crate::model::format_bytes(b)
            ));
        }
    }
    Ok("System prune completed".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_drains_events_and_clears_busy() {
        let mut ctrl = StorageUiController {
            busy: true,
            ..StorageUiController::default()
        };
        ctrl.sender()
            .send(StorageWorkerEvent::Polled {
                summary: StorageSummaryView {
                    total_bytes: 4096,
                    ..StorageSummaryView::default()
                },
                volumes: vec![VolumeItemView {
                    name: "pgdata".to_owned(),
                    kind: "ext2".to_owned(),
                    ..VolumeItemView::default()
                }],
            })
            .unwrap();
        ctrl.sender()
            .send(StorageWorkerEvent::ActionFinished {
                text: "done".to_owned(),
                is_error: false,
                refresh: true,
            })
            .unwrap();
        let (toasts, refresh) = ctrl.drain_events();
        assert!(ctrl.loaded);
        assert!(!ctrl.busy);
        assert_eq!(ctrl.summary.total_bytes, 4096);
        assert_eq!(ctrl.volumes.len(), 1);
        assert_eq!(toasts, vec![("done".to_owned(), false)]);
        assert!(refresh);
    }

    #[test]
    fn validates_create_volume_inputs() {
        let root = std::env::temp_dir();
        assert!(action_create_volume(&root, "   ", 64).is_err());
        assert!(action_create_volume(&root, "vol", 0).is_err());
    }
}
