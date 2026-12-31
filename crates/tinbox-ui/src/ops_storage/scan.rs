//! Read-only storage summary parsing, `.cache/` directory sizing, and volume discovery.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use super::{StorageBucketView, StorageSummaryView, VolumeItemView};
use crate::ops_vm::{hidden_command, locate_cli_binary};

/// Minimal `VolumeRecord` shape returned by `tinbox.exe volume ls --json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct CliVolumeRecord {
    name: String,
    path: String,
    size_mib: u64,
    fs_type: String,
}

/// Minimal container metadata shape used read-only to flag in-use volumes.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct MinimalContainerMeta {
    name: String,
    status: String,
    block_volumes: Vec<MinimalBlockMount>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct MinimalBlockMount {
    volume_name: String,
}

fn parse_bucket_from_value(val: &serde_json::Value, key: &str) -> StorageBucketView {
    if let Some(obj) = val.get(key).and_then(serde_json::Value::as_object) {
        let count = obj
            .get("count")
            .or_else(|| obj.get("item_count"))
            .and_then(serde_json::Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let bytes = obj
            .get("bytes")
            .or_else(|| obj.get("size_bytes"))
            .or_else(|| obj.get("total_bytes"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        return StorageBucketView { count, bytes };
    }
    let count = val
        .get(format!("{key}_count"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let bytes = val
        .get(format!("{key}_bytes"))
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    StorageBucketView { count, bytes }
}

/// Parses JSON returned by `tinbox.exe system df --json`, tolerating partial or flat shapes.
pub fn parse_storage_summary_json(raw: &str) -> Result<StorageSummaryView, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty output from system df".to_owned());
    }
    let val: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("Failed parsing system df JSON: {e}"))?;
    let mut summary = StorageSummaryView {
        images: parse_bucket_from_value(&val, "images"),
        blobs: parse_bucket_from_value(&val, "blobs"),
        volumes: parse_bucket_from_value(&val, "volumes"),
        gpu_volumes: parse_bucket_from_value(&val, "gpu_volumes"),
        containers_stopped: parse_bucket_from_value(&val, "containers_stopped"),
        sandboxes: parse_bucket_from_value(&val, "sandboxes"),
        total_bytes: val
            .get("total_bytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        reclaimable_bytes: val
            .get("reclaimable_bytes")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
        from_cli: true,
    };
    if summary.total_bytes == 0 {
        summary.total_bytes = summary
            .images
            .bytes
            .saturating_add(summary.blobs.bytes)
            .saturating_add(summary.volumes.bytes)
            .saturating_add(summary.gpu_volumes.bytes)
            .saturating_add(summary.containers_stopped.bytes)
            .saturating_add(summary.sandboxes.bytes);
    }
    if summary.reclaimable_bytes == 0 {
        summary.reclaimable_bytes = summary
            .blobs
            .bytes
            .saturating_add(summary.containers_stopped.bytes);
    }
    Ok(summary)
}

fn dir_size_recursive(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(dir_size_recursive(&p));
        }
    }
    total
}

fn scan_files_by_ext(dir: &Path, ext: &str) -> StorageBucketView {
    let Ok(entries) = fs::read_dir(dir) else {
        return StorageBucketView::default();
    };
    let mut bucket = StorageBucketView::default();
    for entry in entries.flatten() {
        let matches = entry
            .path()
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case(ext));
        if matches {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    bucket.count += 1;
                    bucket.bytes = bucket.bytes.saturating_add(meta.len());
                }
            }
        }
    }
    bucket
}

fn scan_child_dirs(dir: &Path) -> StorageBucketView {
    let Ok(entries) = fs::read_dir(dir) else {
        return StorageBucketView::default();
    };
    let mut bucket = StorageBucketView::default();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            bucket.count += 1;
            bucket.bytes = bucket.bytes.saturating_add(dir_size_recursive(&p));
        }
    }
    bucket
}

fn scan_stopped_containers(containers_dir: &Path) -> StorageBucketView {
    let Ok(entries) = fs::read_dir(containers_dir) else {
        return StorageBucketView::default();
    };
    let mut bucket = StorageBucketView::default();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let is_running = fs::read_to_string(p.join("meta.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<MinimalContainerMeta>(&s).ok())
            .is_some_and(|m| m.status == "running");
        if !is_running {
            bucket.count += 1;
            bucket.bytes = bucket.bytes.saturating_add(dir_size_recursive(&p));
        }
    }
    bucket
}

/// Computes read-only `.cache/` storage metrics directly from disk without invoking any VM.
#[must_use]
pub fn scan_local_storage_summary(engine_root: &Path) -> StorageSummaryView {
    let cache = engine_root.join(".cache");
    let images = scan_files_by_ext(&cache.join("images"), "erofs");
    let blobs = scan_child_dirs(&cache.join("blobs"));
    let volumes = scan_files_by_ext(&cache.join("volumes"), "img");
    let gpu_volumes = scan_files_by_ext(&cache.join("gpu_volumes"), "vhdx");
    let containers_stopped = scan_stopped_containers(&cache.join("containers"));
    let sandboxes = scan_child_dirs(&cache.join("sandboxes"));
    let total_bytes = images
        .bytes
        .saturating_add(blobs.bytes)
        .saturating_add(volumes.bytes)
        .saturating_add(gpu_volumes.bytes)
        .saturating_add(containers_stopped.bytes)
        .saturating_add(sandboxes.bytes);
    let reclaimable_bytes = blobs.bytes.saturating_add(containers_stopped.bytes);
    StorageSummaryView {
        images,
        blobs,
        volumes,
        gpu_volumes,
        containers_stopped,
        sandboxes,
        total_bytes,
        reclaimable_bytes,
        from_cli: false,
    }
}

/// Queries `tinbox.exe system df --json`, falling back to read-only `.cache/` size scanning.
#[must_use]
pub fn query_storage_summary(engine_root: &Path) -> StorageSummaryView {
    let cli = locate_cli_binary(engine_root);
    if cli.is_file() {
        if let Ok(out) = hidden_command(&cli)
            .current_dir(engine_root)
            .args(["system", "df", "--json"])
            .output()
        {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Ok(parsed) = parse_storage_summary_json(&stdout) {
                    return parsed;
                }
            }
        }
    }
    scan_local_storage_summary(engine_root)
}

fn active_volume_users(engine_root: &Path) -> HashMap<String, String> {
    let mut users = HashMap::new();
    let Ok(entries) = fs::read_dir(engine_root.join(".cache").join("containers")) else {
        return users;
    };
    for entry in entries.flatten() {
        let Ok(raw) = fs::read_to_string(entry.path().join("meta.json")) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<MinimalContainerMeta>(&raw) else {
            continue;
        };
        if meta.status != "running" {
            continue;
        }
        for mnt in meta.block_volumes {
            if !mnt.volume_name.is_empty() {
                users
                    .entry(mnt.volume_name)
                    .or_insert_with(|| meta.name.clone());
            }
        }
    }
    users
}

fn scan_gpu_vhdx_volumes(engine_root: &Path) -> Vec<VolumeItemView> {
    let dir = engine_root.join(".cache").join("gpu_volumes");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let is_vhdx = p
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case("vhdx"));
        if !is_vhdx {
            continue;
        }
        let size_bytes = entry.metadata().map_or(0, |m| m.len());
        let name = p
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("gpu-volume")
            .to_owned();
        out.push(VolumeItemView {
            name,
            kind: "vhdx".to_owned(),
            size_bytes,
            size_mib: size_bytes / (1024 * 1024),
            path: p.to_string_lossy().into_owned(),
            status: "vhdx".to_owned(),
            removable: false,
            in_use_by: None,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Combines `tinbox.exe volume ls --json` (`ext2`) with read-only `.cache/gpu_volumes/*.vhdx`.
#[must_use]
pub fn query_volumes(engine_root: &Path) -> Vec<VolumeItemView> {
    let users = active_volume_users(engine_root);
    let mut items = Vec::new();
    let cli = locate_cli_binary(engine_root);
    if cli.is_file() {
        if let Ok(out) = hidden_command(&cli)
            .current_dir(engine_root)
            .args(["volume", "ls", "--json"])
            .output()
        {
            if out.status.success() {
                if let Ok(recs) = serde_json::from_slice::<Vec<CliVolumeRecord>>(&out.stdout) {
                    for rec in recs {
                        let in_use_by = users.get(&rec.name).cloned();
                        let file_bytes = fs::metadata(&rec.path).map_or(0, |m| m.len());
                        let size_bytes = if file_bytes > 0 {
                            file_bytes
                        } else {
                            rec.size_mib.saturating_mul(1024 * 1024)
                        };
                        let kind = if rec.fs_type.is_empty() {
                            "ext2".to_owned()
                        } else {
                            rec.fs_type
                        };
                        let status = if in_use_by.is_some() {
                            "in_use".to_owned()
                        } else {
                            "ready".to_owned()
                        };
                        items.push(VolumeItemView {
                            name: rec.name,
                            kind,
                            size_bytes,
                            size_mib: rec.size_mib,
                            path: rec.path,
                            status,
                            removable: true,
                            in_use_by,
                        });
                    }
                }
            }
        }
    }
    items.extend(scan_gpu_vhdx_volumes(engine_root));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_nested_and_partial_storage_df_json() {
        let nested = r#"{
            "images": {"count": 2, "bytes": 4096},
            "volumes": {"count": 1, "size_bytes": 1024},
            "gpu_volumes": {"count": 1, "bytes": 8192},
            "containers_stopped": {"count": 3, "bytes": 512}
        }"#;
        let parsed = parse_storage_summary_json(nested).unwrap();
        assert_eq!(parsed.images.count, 2);
        assert_eq!(parsed.images.bytes, 4096);
        assert_eq!(parsed.volumes.bytes, 1024);
        assert_eq!(parsed.gpu_volumes.bytes, 8192);
        assert_eq!(parsed.containers_stopped.count, 3);
        assert_eq!(parsed.total_bytes, 4096 + 1024 + 8192 + 512);
        assert_eq!(parsed.reclaimable_bytes, 512);
        assert!(parsed.from_cli);

        let partial = r#"{"images_count": 4, "images_bytes": 2048, "total_bytes": 9999}"#;
        let p2 = parse_storage_summary_json(partial).unwrap();
        assert_eq!(p2.images.count, 4);
        assert_eq!(p2.images.bytes, 2048);
        assert_eq!(p2.total_bytes, 9999);
    }

    #[test]
    fn scans_local_cache_and_gpu_vhdx_read_only() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("tinbox_ui_storage_test_{ts}"));
        fs::create_dir_all(root.join(".cache/images")).unwrap();
        fs::create_dir_all(root.join(".cache/gpu_volumes")).unwrap();
        fs::create_dir_all(root.join(".cache/volumes")).unwrap();
        fs::create_dir_all(root.join(".cache/containers/c-stopped")).unwrap();
        fs::create_dir_all(root.join(".cache/containers/c-running")).unwrap();
        fs::write(root.join(".cache/images/a.erofs"), vec![0_u8; 100]).unwrap();
        fs::write(root.join(".cache/gpu_volumes/cache.vhdx"), vec![0_u8; 256]).unwrap();
        fs::write(root.join(".cache/volumes/data.img"), vec![0_u8; 512]).unwrap();
        fs::write(
            root.join(".cache/containers/c-stopped/meta.json"),
            r#"{"name":"s1","status":"stopped"}"#,
        )
        .unwrap();
        fs::write(
            root.join(".cache/containers/c-running/meta.json"),
            r#"{"name":"r1","status":"running","block_volumes":[{"volume_name":"data"}]}"#,
        )
        .unwrap();

        let summary = scan_local_storage_summary(&root);
        assert!(!summary.from_cli);
        assert_eq!(summary.images.count, 1);
        assert_eq!(summary.images.bytes, 100);
        assert_eq!(summary.gpu_volumes.count, 1);
        assert_eq!(summary.gpu_volumes.bytes, 256);
        assert_eq!(summary.volumes.count, 1);
        assert_eq!(summary.volumes.bytes, 512);
        assert_eq!(summary.containers_stopped.count, 1);

        let vhdx = scan_gpu_vhdx_volumes(&root);
        assert_eq!(vhdx.len(), 1);
        assert_eq!(vhdx[0].name, "cache");
        assert_eq!(vhdx[0].kind, "vhdx");
        assert!(!vhdx[0].removable);

        let users = active_volume_users(&root);
        assert_eq!(users.get("data").map(String::as_str), Some("r1"));

        fs::remove_dir_all(&root).unwrap();
    }
}
