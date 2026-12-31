//! CLI handlers for `tinbox system df|prune`, `tag`, `save`, `load`, and `cp`.

#[path = "system_ops_cp.rs"]
mod cp;
#[path = "system_ops_image.rs"]
mod image;

pub(crate) use cp::cmd_cp;
pub(crate) use image::{cmd_load, cmd_save, cmd_tag};

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};

use tinbox::container::{is_pid_alive, ContainerStore};
use tinbox::oci::store::{disk_usage_summary, recursive_dir_usage, ImageStore, LocalImageRecord};
use tinbox::shared_vm::client::SharedVmClient;
use tinbox::volume::VolumeStore;

use super::spec_parse::print_json;

const SYSTEM_USAGE: &str = "Usage: tinbox system <df|prune> [options]";
const PRUNE_USAGE: &str = "Usage: tinbox system prune [-f] [--all] [--volumes] [--json]";

#[derive(Debug, Clone, Default)]
pub(crate) struct PruneOptions {
    pub(crate) force: bool,
    pub(crate) all: bool,
    pub(crate) volumes: bool,
    pub(crate) json: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PruneResult {
    pub(crate) dry_run: bool,
    pub(crate) containers_removed: Vec<String>,
    pub(crate) images_removed: Vec<String>,
    pub(crate) blobs_removed: usize,
    pub(crate) volumes_removed: Vec<String>,
    pub(crate) reclaimed_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct MinimalIndex {
    #[serde(default)]
    images: Vec<LocalImageRecord>,
}

/// Dispatches `tinbox system <df|prune>`.
pub(crate) fn cmd_system(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("{SYSTEM_USAGE}");
        return ExitCode::FAILURE;
    };
    match sub.as_str() {
        "df" => cmd_system_df(rest),
        "prune" => cmd_system_prune(rest),
        "-h" | "--help" | "help" => {
            println!("{SYSTEM_USAGE}");
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown system subcommand: {other}");
            eprintln!("{SYSTEM_USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn cmd_system_df(args: &[String]) -> ExitCode {
    let mut json_mode = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox system df [--json]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("Unknown system df argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let engine_root = ImageStore::default_engine_root();
    let summary = disk_usage_summary(&engine_root);
    if json_mode {
        return print_json(&summary);
    }
    println!("{:<22} {:>8} {:>14}", "TYPE", "COUNT", "SIZE");
    println!(
        "{:<22} {:>8} {:>14}",
        "Images (.erofs)",
        summary.images.count,
        format_bytes(summary.images.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Blobs",
        summary.blobs.count,
        format_bytes(summary.blobs.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Volumes",
        summary.volumes.count,
        format_bytes(summary.volumes.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "GPU Volumes (.vhdx)",
        summary.gpu_volumes.count,
        format_bytes(summary.gpu_volumes.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Stopped Containers",
        summary.containers_stopped.count,
        format_bytes(summary.containers_stopped.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Sandboxes",
        summary.sandboxes.count,
        format_bytes(summary.sandboxes.size_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Total",
        "-",
        format_bytes(summary.total_bytes)
    );
    println!(
        "{:<22} {:>8} {:>14}",
        "Reclaimable",
        "-",
        format_bytes(summary.reclaimable_bytes)
    );
    ExitCode::SUCCESS
}

fn parse_prune_args(args: &[String]) -> Result<PruneOptions, String> {
    let mut opts = PruneOptions::default();
    for arg in args {
        match arg.as_str() {
            "-f" | "--force" => opts.force = true,
            "-a" | "--all" => opts.all = true,
            "--volumes" => opts.volumes = true,
            "--json" => opts.json = true,
            other => return Err(format!("Unknown system prune argument: {other}")),
        }
    }
    Ok(opts)
}

fn cmd_system_prune(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{PRUNE_USAGE}");
        return ExitCode::SUCCESS;
    }
    let opts = match parse_prune_args(args) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("{err}");
            eprintln!("{PRUNE_USAGE}");
            return ExitCode::FAILURE;
        }
    };
    let engine_root = ImageStore::default_engine_root();
    let res = match prune_engine(&engine_root, &opts) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("system prune failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if opts.json {
        return print_json(&res);
    }
    let verb = if res.dry_run {
        "Would reclaim"
    } else {
        "Reclaimed"
    };
    println!(
        "{verb}: {} ({} container(s), {} orphan image(s), {} blob(s), {} volume(s))",
        format_bytes(res.reclaimed_bytes),
        res.containers_removed.len(),
        res.images_removed.len(),
        res.blobs_removed,
        res.volumes_removed.len()
    );
    if res.dry_run {
        println!("Dry run only. Re-run with `-f` / `--force` to delete.");
    }
    ExitCode::SUCCESS
}

/// Removes stopped standalone containers and (optionally) unreferenced blobs, orphan images,
/// and unreferenced volumes. Never cold-starts Shared VM or GPU VM.
pub(crate) fn prune_engine(engine_root: &Path, opts: &PruneOptions) -> Result<PruneResult, String> {
    let mut result = PruneResult {
        dry_run: !opts.force,
        ..PruneResult::default()
    };
    let cache = engine_root.join(".cache");
    let cstore = ContainerStore::from_engine_root(engine_root);
    let mut used_volumes = BTreeSet::new();

    if let Ok(containers) = cstore.list_reconciled() {
        for ctr in containers {
            let alive = ctr.pid.is_some_and(is_pid_alive);
            if ctr.status == "running" && alive {
                for bv in &ctr.block_volumes {
                    used_volumes.insert(bv.volume_name.clone());
                }
                continue;
            }
            if ctr.status == "created" && ctr.pid.is_none() {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as u64);
                if now_ms.saturating_sub(ctr.created_at_unix_ms) < 5_000 {
                    for bv in &ctr.block_volumes {
                        used_volumes.insert(bv.volume_name.clone());
                    }
                    continue;
                }
            }
            let dir = cstore.container_dir(&ctr.id);
            let bytes = recursive_dir_usage(&dir).size_bytes;
            if opts.force && dir.exists() {
                fs::remove_dir_all(&dir)
                    .map_err(|e| format!("Failed removing container '{}': {e}", ctr.id))?;
            }
            result.containers_removed.push(ctr.id);
            result.reclaimed_bytes = result.reclaimed_bytes.saturating_add(bytes);
        }
    }

    if opts.all {
        let images_dir = cache.join("images");
        let (referenced_erofs, referenced_blobs) = collect_image_refs(&images_dir);
        if let Ok(entries) = fs::read_dir(&images_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("erofs") || !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if referenced_erofs.contains(&fname.to_ascii_lowercase()) {
                    continue;
                }
                let bytes = fs::metadata(&path).map_or(0, |m| m.len());
                if opts.force {
                    fs::remove_file(&path)
                        .map_err(|e| format!("Failed removing orphan image '{fname}': {e}"))?;
                }
                result.images_removed.push(fname.to_owned());
                result.reclaimed_bytes = result.reclaimed_bytes.saturating_add(bytes);
            }
        }
        let blobs_dir = cache.join("blobs").join("sha256");
        if let Ok(entries) = fs::read_dir(&blobs_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if referenced_blobs.contains(&fname.to_ascii_lowercase()) {
                    continue;
                }
                let bytes = fs::metadata(&path).map_or(0, |m| m.len());
                if opts.force {
                    fs::remove_file(&path)
                        .map_err(|e| format!("Failed removing blob '{fname}': {e}"))?;
                }
                result.blobs_removed += 1;
                result.reclaimed_bytes = result.reclaimed_bytes.saturating_add(bytes);
            }
        }
    }

    if opts.volumes {
        let shared_vm_busy = SharedVmClient::is_running()
            && SharedVmClient::list_containers()
                .map(|list| list.iter().any(|c| c.status == "running"))
                .unwrap_or(true);
        if shared_vm_busy {
            eprintln!(
                "Warning: skipping volume prune while Shared VM has running containers (volume attachments not exposed via guest RPC)"
            );
        } else {
            let vstore = VolumeStore::from_engine_root(engine_root);
            if let Ok(vols) = vstore.list() {
                for vol in vols {
                    if used_volumes.contains(&vol.name) {
                        continue;
                    }
                    let bytes = fs::metadata(&vol.path).map_or(0, |m| m.len());
                    if opts.force {
                        let _removed = vstore.remove(&vol.name)?;
                    }
                    result.volumes_removed.push(vol.name);
                    result.reclaimed_bytes = result.reclaimed_bytes.saturating_add(bytes);
                }
            }
        }
    }

    Ok(result)
}

fn collect_image_refs(images_dir: &Path) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut erofs_names = BTreeSet::new();
    let mut blob_hexes = BTreeSet::new();
    let Ok(text) = fs::read_to_string(images_dir.join("index.json")) else {
        return (erofs_names, blob_hexes);
    };
    let Ok(index) = serde_json::from_str::<MinimalIndex>(&text) else {
        return (erofs_names, blob_hexes);
    };
    for img in index.images {
        if let Some(name) = Path::new(&img.erofs_path)
            .file_name()
            .and_then(|n| n.to_str())
        {
            erofs_names.insert(name.to_ascii_lowercase());
        }
        for d in img
            .layer_digests
            .iter()
            .chain(std::iter::once(&img.config_digest))
            .chain(std::iter::once(&img.manifest_digest))
        {
            if let Some(hex) = d.strip_prefix("sha256:") {
                blob_hexes.insert(hex.to_ascii_lowercase());
            }
        }
    }
    (erofs_names, blob_hexes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_dry_run_preserves_and_force_deletes_stopped_and_unreferenced() {
        let root = std::env::temp_dir().join(format!("tinbox_prune_test_{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        let stopped_dir = root.join(".cache/containers/dead001");
        fs::create_dir_all(&stopped_dir).unwrap();
        fs::write(
            stopped_dir.join("meta.json"),
            r#"{
                "id":"dead001","name":"old","image":"alpine:latest","backend":"whpx",
                "cpus":1,"memory_mib":256,"status":"exited","created_at_unix_ms":1,
                "port_forwards":[],"enable_net":false,"cmd":[],"kernel_path":"k",
                "erofs_path":"e","timeout_ms":0
            }"#,
        )
        .unwrap();
        let images_dir = root.join(".cache/images");
        fs::create_dir_all(&images_dir).unwrap();
        fs::write(images_dir.join("keep.erofs"), b"keep").unwrap();
        fs::write(images_dir.join("orphan.erofs"), b"orphan!").unwrap();
        fs::write(
            images_dir.join("index.json"),
            r#"{"images":[{
                "reference":"alpine:latest","resolved_registry":"r","resolved_repository":"repo",
                "tag_or_digest":"latest","manifest_digest":"sha256:aa","config_digest":"sha256:bb",
                "layer_digests":["sha256:cc"],"erofs_path":"keep.erofs","erofs_size_bytes":4,
                "erofs_sha256":"00","inode_count":1,"block_count":1,"init_injected":true,
                "default_entrypoint":[],"default_cmd":[],"default_env":[],"working_dir":"/"
            }]}"#,
        )
        .unwrap();
        let blobs_dir = root.join(".cache/blobs/sha256");
        fs::create_dir_all(&blobs_dir).unwrap();
        fs::write(blobs_dir.join("cc"), b"referenced").unwrap();
        fs::write(blobs_dir.join("ff"), b"unused-blob").unwrap();

        let dry = prune_engine(
            &root,
            &PruneOptions {
                force: false,
                all: true,
                volumes: false,
                json: false,
            },
        )
        .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.containers_removed, vec!["dead001".to_owned()]);
        assert_eq!(dry.images_removed, vec!["orphan.erofs".to_owned()]);
        assert_eq!(dry.blobs_removed, 1);
        assert!(stopped_dir.exists());
        assert!(images_dir.join("orphan.erofs").exists());
        assert!(blobs_dir.join("ff").exists());

        let forced = prune_engine(
            &root,
            &PruneOptions {
                force: true,
                all: true,
                volumes: false,
                json: false,
            },
        )
        .unwrap();
        assert!(!forced.dry_run);
        assert!(!stopped_dir.exists());
        assert!(images_dir.join("keep.erofs").exists());
        assert!(!images_dir.join("orphan.erofs").exists());
        assert!(blobs_dir.join("cc").exists());
        assert!(!blobs_dir.join("ff").exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
