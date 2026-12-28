//! Engine store readers and background worker tasks for non-blocking GUI actions.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use tinbox::build::{build_image, BuildOptions};
use tinbox::compose::{compose_down, compose_logs, StackStore};
use tinbox::container::{
    collect_container_stats, remove_container, stop_container, ContainerStore,
};
use tinbox::exec::{exec_in_container, ExecOptions};
use tinbox::kernel::{
    kernel_fetch, kernel_set, kernel_status, resolve_kernel_path, KernelFetchOptions,
};
use tinbox::oci::erofs_writer::ErofsBuilder;
use tinbox::oci::pull::{pull_oci_image, sha256_hex_file};
use tinbox::oci::store::{ImageStore, LocalImageRecord};
use tinbox::tui::types::sanitize_log_text;
use tinbox::vmm::openvmm_backend::resolve_openvmm_bin;
use tinbox::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotMetadata, SnapshotRestoreConfig,
    SnapshotRestoreReport, SnapshotSaveConfig, DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
    SNAPSHOT_META_FILENAME,
};
use tinbox::vmm::VmmBackend;

use crate::model::{
    BuildImageForm, EngineSnapshot, KernelForm, NewContainerForm, SelectedContainerDetails,
    SnapshotEntry,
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
    args.push(form.image.trim().to_owned());
    if !form.cmd.trim().is_empty() {
        args.push("--".to_owned());
        args.push("/bin/sh".to_owned());
        args.push("-c".to_owned());
        args.push(form.cmd.trim().to_owned());
    }

    let out = Command::new(&cli)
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
    let out = Command::new(&cli)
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

/// Saves a fresh OpenVMM snapshot template under `.cache/snapshots/`.
pub fn action_save_snapshot(
    engine_root: &Path,
    image_ref: &str,
    cpus: u32,
    memory_mib: u64,
) -> Result<String, String> {
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let rec = img_store
        .find_image(image_ref)?
        .ok_or_else(|| format!("Image '{image_ref}' not found in local EROFS store"))?;
    let kernel = resolve_kernel_path(engine_root, VmmBackend::OpenVmm, None)?;
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let clean: String = image_ref
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let out_dir = engine_root
        .join(".cache")
        .join("snapshots")
        .join(format!("{clean}-{ts}"));
    let cfg = SnapshotSaveConfig {
        openvmm_bin,
        kernel_path: kernel.path,
        rootfs_erofs_path: PathBuf::from(&rec.erofs_path),
        image_ref: image_ref.to_owned(),
        out_dir,
        cpus,
        memory_mib,
        ready_marker: DEFAULT_READY_MARKER.to_owned(),
        timeout_ms: 20_000,
        stream_console: false,
    };
    let rep = save_openvmm_snapshot(&cfg)?;
    Ok(format!(
        "Saved snapshot '{}' (save {:.1} ms, boot {:.1} ms)",
        rep.snapshot_id, rep.save_ms, rep.boot_to_ready_ms
    ))
}

/// Restores an immutable OpenVMM snapshot template and returns its detailed timing report.
pub fn action_restore_snapshot(
    engine_root: &Path,
    snapshot_dir: &Path,
) -> Result<SnapshotRestoreReport, String> {
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let cfg = SnapshotRestoreConfig {
        openvmm_bin,
        snapshot_dir: snapshot_dir.to_path_buf(),
        keep_inplace: false,
        send_line: DEFAULT_RESTORE_SEND_LINE.to_owned(),
        timeout_ms: 15_000,
        stream_console: false,
    };
    restore_openvmm_snapshot(&cfg)
}

/// Pulls an OCI image and compiles its pure-Rust EROFS rootfs into `.cache/images/`.
pub fn action_pull_image(engine_root: &Path, reference: &str) -> Result<String, String> {
    let store = ImageStore::new(engine_root.join(".cache"));
    let pulled = pull_oci_image(reference, &store)?;
    let init_path = engine_root.join("artifacts").join("whpx-ctr-init");
    let init_bytes = fs::read(&init_path)
        .map_err(|e| format!("Failed reading guest init '{}': {e}", init_path.display()))?;

    let mut builder = ErofsBuilder::new();
    builder.apply_tar_gz_files_parallel(&pulled.layer_paths)?;
    builder.ensure_standard_dirs();
    builder.inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes)?;

    let erofs_path = store.erofs_path_for_ref(&pulled.image_ref.original);
    let (stats, erofs_sha256) = builder.write_erofs_file_with_sha256(&erofs_path)?;
    let init_sha256 = sha256_hex_file(&init_path).ok();

    let rec = LocalImageRecord {
        reference: pulled.image_ref.original.clone(),
        resolved_registry: pulled.image_ref.registry,
        resolved_repository: pulled.image_ref.repository,
        tag_or_digest: pulled.image_ref.reference,
        manifest_digest: pulled.manifest_digest,
        config_digest: pulled.config_digest,
        layer_digests: pulled.layer_digests,
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: stats.image_size_bytes,
        erofs_sha256,
        inode_count: stats.inode_count,
        block_count: stats.total_blocks,
        init_injected: true,
        init_sha256,
        default_entrypoint: pulled.runtime_config.entrypoint.unwrap_or_default(),
        default_cmd: pulled.runtime_config.cmd.unwrap_or_default(),
        default_env: pulled.runtime_config.env.unwrap_or_default(),
        working_dir: pulled.runtime_config.working_dir.unwrap_or_default(),
    };
    store.save_image(rec)?;
    Ok(format!(
        "Pulled '{}' ({} KiB EROFS, {} inodes)",
        pulled.image_ref.original,
        stats.image_size_bytes / 1024,
        stats.inode_count
    ))
}

/// Builds a new EROFS image from a Dockerfile using `tinbox::build::build_image`.
pub fn action_build_image(engine_root: &Path, form: &BuildImageForm) -> Result<String, String> {
    let opts = BuildOptions {
        tag: form.tag.trim().to_owned(),
        dockerfile: if form.dockerfile_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(form.dockerfile_path.trim()))
        },
        context_dir: PathBuf::from(form.context_dir.trim()),
        backend: form.backend,
        cpus: 1,
        memory_mib: 256,
        kernel_override: None,
        openvmm_bin: None,
        timeout_ms: 30_000,
        enable_net: false,
        quiet: true,
        build_args: Vec::new(),
        no_cache: false,
    };
    let rep = build_image(engine_root, &opts)?;
    Ok(format!(
        "Built '{}' ({} KiB EROFS, {:.0} ms)",
        rep.tag,
        rep.erofs_size_bytes / 1024,
        rep.total_ms
    ))
}

/// Removes a local EROFS image unless referenced by a running container.
pub fn action_remove_image(engine_root: &Path, reference: &str) -> Result<String, String> {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let active = ctr_store.list_reconciled().unwrap_or_default();
    if active
        .iter()
        .any(|c| c.status == "running" && c.image == reference)
    {
        return Err(format!(
            "Cannot remove image '{reference}': referenced by a running container"
        ));
    }
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let removed = img_store.remove_image(reference)?;
    Ok(format!("Removed EROFS image '{}'", removed.reference))
}

/// Configures a local external ELF64 `vmlinux` path for a backend.
pub fn action_set_kernel(engine_root: &Path, form: &KernelForm) -> Result<String, String> {
    let expected = if form.expected_sha256.trim().is_empty() {
        None
    } else {
        Some(form.expected_sha256.trim())
    };
    let info = kernel_set(
        engine_root,
        Path::new(form.local_path.trim()),
        Some(form.profile),
        expected,
    )?;
    Ok(format!(
        "Configured {} kernel: {} (SHA-256 verified={})",
        form.profile.as_str(),
        info.known_profile,
        info.sha256_verified
    ))
}

/// Fetches a signed external kernel from a `kernels-manifest.json` URL (Ed25519 + SHA-256).
pub fn action_fetch_kernel(engine_root: &Path, form: &KernelForm) -> Result<String, String> {
    let opts = KernelFetchOptions {
        manifest_url: if form.manifest_url.trim().is_empty() {
            None
        } else {
            Some(form.manifest_url.trim().to_owned())
        },
        profile: Some(form.profile),
        pubkey: if form.pubkey_hex.trim().is_empty() {
            None
        } else {
            Some(form.pubkey_hex.trim().to_owned())
        },
        ..KernelFetchOptions::default()
    };
    let rep = kernel_fetch(engine_root, &opts)?;
    if rep.fetched {
        Ok(format!(
            "Fetched signed {} kernel (Ed25519={}, SHA-256={})",
            form.profile.as_str(),
            rep.ed25519_verified,
            rep.sha256_verified
        ))
    } else {
        Ok(rep
            .guidance
            .first()
            .cloned()
            .unwrap_or_else(|| "Specify a signed manifest URL to fetch a kernel.".to_owned()))
    }
}
