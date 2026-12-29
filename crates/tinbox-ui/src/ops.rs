//! Engine store readers and background worker tasks for non-blocking GUI actions.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use tinbox::compose::{compose_down, compose_logs, StackStore};
use tinbox::container::{
    collect_container_stats, remove_container, stop_container, ContainerStore,
};
use tinbox::exec::{exec_in_container, ExecOptions};
use tinbox::kernel::kernel_status;
use tinbox::oci::store::ImageStore;
use tinbox::remote_docker::{
    fetch_remote_snapshot, test_remote_host, RemoteDockerSnapshot, RemoteHostProbe,
};
use tinbox::settings::RemoteHostConfig;
use tinbox::tui::types::sanitize_log_text;
use tinbox::vmm::openvmm_backend::resolve_openvmm_bin;
use tinbox::vmm::openvmm_snapshot::{
    SnapshotMetadata, SnapshotRestoreReport, SNAPSHOT_META_FILENAME,
};

use crate::model::{EngineSnapshot, NewContainerForm, SelectedContainerDetails, SnapshotEntry};
pub use crate::ops_actions::{
    action_build_image, action_fetch_kernel, action_pull_image, action_remove_image,
    action_restore_snapshot, action_save_snapshot, action_set_kernel,
};

/// Result delivered asynchronously from a background engine worker thread to the GUI.
#[derive(Debug)]
pub enum WorkerEvent {
    Toast {
        text: String,
        is_error: bool,
        refresh: bool,
    },
    ExecFinished {
        container_id: String,
        output: String,
        exit_code: Option<i32>,
        rtt_ms: Option<f64>,
        error: Option<String>,
    },
    SnapshotRestored {
        report: Box<Result<SnapshotRestoreReport, String>>,
    },
    RemoteHostTested {
        name: String,
        result: Result<RemoteHostProbe, String>,
    },
    RemoteSnapshotLoaded {
        name: String,
        result: Result<RemoteDockerSnapshot, String>,
    },
}

/// Manages a channel for non-blocking worker operations.
pub struct AsyncWorker {
    tx: Sender<WorkerEvent>,
    rx: Receiver<WorkerEvent>,
}

impl Default for AsyncWorker {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx }
    }
}

impl AsyncWorker {
    #[must_use]
    pub fn sender(&self) -> Sender<WorkerEvent> {
        self.tx.clone()
    }

    pub fn drain_events(&self) -> Vec<WorkerEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn spawn_toast<F>(&self, work: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        let tx = self.tx.clone();
        thread::spawn(move || {
            let ev = match work() {
                Ok(msg) => WorkerEvent::Toast {
                    text: msg,
                    is_error: false,
                    refresh: true,
                },
                Err(err) => WorkerEvent::Toast {
                    text: err,
                    is_error: true,
                    refresh: true,
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI worker channel closed: {send_err}");
            }
        });
    }
}

/// Locates the sibling `tinbox.exe` CLI binary next to `tinbox-ui.exe` (or under `target/`).
#[must_use]
pub fn locate_cli_binary(engine_root: &Path) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("tinbox.exe");
            if sibling.is_file() {
                return sibling;
            }
        }
        if let Ok(canon) = std::fs::canonicalize(&exe) {
            if let Some(dir) = canon.parent() {
                let sibling = dir.join("tinbox.exe");
                if sibling.is_file() {
                    return sibling;
                }
            }
        }
    }
    let root_bin = engine_root.join("tinbox.exe");
    if root_bin.is_file() {
        return root_bin;
    }
    let release = engine_root
        .join("target")
        .join("release")
        .join("tinbox.exe");
    if release.is_file() {
        return release;
    }
    engine_root.join("target").join("debug").join("tinbox.exe")
}

/// Refreshes all live engine state from `.cache/` stores.
#[must_use]
pub fn load_engine_snapshot(engine_root: &Path) -> EngineSnapshot {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let stack_store = StackStore::from_engine_root(engine_root);
    let img_store = ImageStore::new(engine_root.join(".cache"));

    let containers = ctr_store.list_reconciled().unwrap_or_default();
    let stacks = stack_store.list().unwrap_or_default();
    let images = img_store.list_images().unwrap_or_default();
    let snapshots = scan_snapshot_entries(&engine_root.join(".cache").join("snapshots"));
    let kernel_report = kernel_status(engine_root).ok();
    let openvmm_available = resolve_openvmm_bin(engine_root, None).is_ok();

    EngineSnapshot {
        containers,
        stacks,
        images,
        snapshots,
        kernel_report,
        openvmm_available,
    }
}

/// Scans `.cache/snapshots/*` and inspects manifest/state/memory file sizes + metadata.
#[must_use]
pub fn scan_snapshot_entries(snapshots_dir: &Path) -> Vec<SnapshotEntry> {
    let Ok(entries) = fs::read_dir(snapshots_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta_path = dir.join(SNAPSHOT_META_FILENAME);
        let meta = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|s| serde_json::from_str::<SnapshotMetadata>(&s).ok());
        let manifest_bytes = fs::metadata(dir.join("manifest.bin"))
            .map(|m| m.len())
            .unwrap_or_else(|_| meta.as_ref().map_or(0, |m| m.manifest_bytes));
        let state_bytes = fs::metadata(dir.join("state.bin"))
            .map(|m| m.len())
            .unwrap_or_else(|_| meta.as_ref().map_or(0, |m| m.state_bytes));
        let memory_bytes = fs::metadata(dir.join("memory.bin"))
            .map(|m| m.len())
            .unwrap_or_else(|_| meta.as_ref().map_or(0, |m| m.memory_bytes));
        let total_bytes = manifest_bytes + state_bytes + memory_bytes;
        let sha256_present = meta.as_ref().is_some_and(|m| m.memory_sha256.len() == 64);

        out.push(SnapshotEntry {
            name,
            dir,
            meta,
            manifest_bytes,
            state_bytes,
            memory_bytes,
            total_bytes,
            sha256_present,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Reads stats and tailed console logs for a selected container.
#[must_use]
pub fn load_container_details(engine_root: &Path, id: &str) -> SelectedContainerDetails {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let Ok(meta) = ctr_store.resolve(id) else {
        return SelectedContainerDetails::default();
    };
    let stats = Some(collect_container_stats(&meta));
    let log_path = ctr_store.log_path(&meta.id);
    let log_lines = fs::read_to_string(&log_path)
        .map(|raw| {
            let cleaned = sanitize_log_text(&raw);
            let all: Vec<String> = cleaned.lines().map(ToOwned::to_owned).collect();
            let start = all.len().saturating_sub(150);
            all[start..].to_vec()
        })
        .unwrap_or_default();

    SelectedContainerDetails { stats, log_lines }
}

/// Reads aggregated logs for a compose stack.
#[must_use]
pub fn load_stack_logs(engine_root: &Path, project: &str) -> String {
    let mut buf = Vec::new();
    match compose_logs(engine_root, project, None, Some(60), false, &mut buf) {
        Ok(()) => sanitize_log_text(&String::from_utf8_lossy(&buf)),
        Err(err) => format!("[log unavailable] {err}"),
    }
}

/// Launches a detached container using the sibling `tinbox.exe` CLI so the background
/// supervisor remains lightweight and free of GUI DLLs.
pub fn launch_detached_via_cli(
    engine_root: &Path,
    form: &NewContainerForm,
) -> Result<String, String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Err(format!("tinbox.exe not found at '{}'", cli.display()));
    }
    let mut args: Vec<String> = vec![
        "run".to_owned(),
        "-d".to_owned(),
        "--backend".to_owned(),
        form.backend.as_str().to_owned(),
        "--cpus".to_owned(),
        form.cpus.to_string(),
        "--memory".to_owned(),
        form.memory_mib.to_string(),
    ];
    if !form.name.trim().is_empty() {
        args.push("--name".to_owned());
        args.push(form.name.trim().to_owned());
    }
    if form.enable_net {
        args.push("--net".to_owned());
    }
    for port in form
        .ports
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("-p".to_owned());
        args.push(port.to_owned());
    }
    for vol in form
        .volumes
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        args.push("-v".to_owned());
        args.push(vol.to_owned());
    }
    for env in form.env.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-e".to_owned());
        args.push(env.to_owned());
    }
    if !form.workdir.trim().is_empty() {
        args.push("-w".to_owned());
        args.push(form.workdir.trim().to_owned());
    }
    let restart = form.restart_policy.trim();
    if !restart.is_empty() && !restart.eq_ignore_ascii_case("no") {
        args.push("--restart".to_owned());
        args.push(restart.to_owned());
    }
    args.push(form.image.trim().to_owned());
    if !form.cmd.trim().is_empty() {
        args.push("--".to_owned());
        args.push("/bin/sh".to_owned());
        args.push("-c".to_owned());
        args.push(form.cmd.trim().to_owned());
    }

    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args(&args)
        .output()
        .map_err(|e| format!("Failed invoking tinbox.exe: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "Container launch failed: {} {}",
            stderr.trim(),
            stdout.trim()
        ));
    }
    let id = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok(format!("Started container {id}"))
}

fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Deploys a Compose stack via sibling `tinbox.exe compose up`.
pub fn deploy_compose_via_cli(
    engine_root: &Path,
    project: &str,
    compose_file: &Path,
) -> Result<String, String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Err(format!("tinbox.exe not found at '{}'", cli.display()));
    }
    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args([
            "compose",
            "-p",
            project,
            "-f",
            &compose_file.to_string_lossy(),
            "up",
            "-d",
        ])
        .output()
        .map_err(|e| format!("Failed invoking compose up: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Compose deploy failed: {}", err.trim()));
    }
    Ok(format!("Deployed stack '{project}'"))
}

/// Stops a running container.
pub fn action_stop_container(engine_root: &Path, id: &str) -> Result<String, String> {
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = stop_container(&store, id, 5)?;
    Ok(format!("Stopped container '{}'", meta.name))
}

/// Removes a container (forced).
pub fn action_remove_container(engine_root: &Path, id: &str) -> Result<String, String> {
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = remove_container(&store, id, true)?;
    Ok(format!("Removed container '{}'", meta.name))
}

/// Stops and removes a Compose stack.
pub fn action_stop_stack(engine_root: &Path, project: &str) -> Result<String, String> {
    compose_down(engine_root, project)?;
    Ok(format!("Stopped & removed stack '{project}'"))
}

/// Executes a shell command inside a running container over the authenticated exec agent.
pub fn run_exec_command(
    engine_root: &Path,
    container_id: &str,
    command: &str,
) -> Result<(String, i32, f64), String> {
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = store.resolve(container_id)?;
    let (Some(host_port), Some(token)) = (meta.exec_host_port, meta.exec_token) else {
        return Err(format!(
            "Container '{}' does not expose exec agent",
            meta.name
        ));
    };
    let opts = ExecOptions {
        host_port,
        token,
        cmd: vec!["/bin/sh".to_owned(), "-c".to_owned(), command.to_owned()],
        env: Vec::new(),
        workdir: None,
        interactive: false,
        tty: false,
        cols: 100,
        rows: 30,
        connect_timeout_ms: 5_000,
        stream_stdout: false,
    };
    let out = exec_in_container(&opts)?;
    Ok((sanitize_log_text(&out.output), out.exit_code, out.rtt_ms))
}

/// Probes SSH + Docker version on a remote host in the background.
pub fn action_test_remote_host(worker: &AsyncWorker, cfg: RemoteHostConfig) {
    let tx = worker.sender();
    let name = cfg.name.clone();
    thread::spawn(move || {
        let result = test_remote_host(&cfg);
        if let Err(err) = tx.send(WorkerEvent::RemoteHostTested { name, result }) {
            eprintln!("GUI worker channel closed: {err}");
        }
    });
}

/// Fetches a read-only remote Docker snapshot over SSH in the background.
pub fn action_fetch_remote_snapshot(worker: &AsyncWorker, cfg: RemoteHostConfig) {
    let tx = worker.sender();
    let name = cfg.name.clone();
    thread::spawn(move || {
        let result = fetch_remote_snapshot(&cfg);
        if let Err(err) = tx.send(WorkerEvent::RemoteSnapshotLoaded { name, result }) {
            eprintln!("GUI worker channel closed: {err}");
        }
    });
}
