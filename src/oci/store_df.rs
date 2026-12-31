//! Read-only `.cache/` disk usage accounting (never cold-starts any VM).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::container::is_pid_alive;

use super::LocalImageRecord;

/// Count and total byte size for a single `.cache/` storage bucket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsageBucket {
    pub count: usize,
    pub size_bytes: u64,
}

/// Read-only disk usage summary across `.cache/` subdirectories (never starts any VM).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsageSummary {
    pub images: DiskUsageBucket,
    pub blobs: DiskUsageBucket,
    pub volumes: DiskUsageBucket,
    pub gpu_volumes: DiskUsageBucket,
    pub containers_stopped: DiskUsageBucket,
    pub sandboxes: DiskUsageBucket,
    pub total_bytes: u64,
    pub reclaimable_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct MinimalContainerMeta {
    status: String,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    created_at_unix_ms: u64,
    #[serde(default)]
    block_volumes: Vec<MinimalBlockVolume>,
}

#[derive(Debug, Deserialize)]
struct MinimalBlockVolume {
    volume_name: String,
}

#[derive(Debug, Deserialize)]
struct MinimalImageIndex {
    #[serde(default)]
    images: Vec<LocalImageRecord>,
}

/// Computes total file count and byte size recursively under `dir`.
#[must_use]
pub fn recursive_dir_usage(dir: &Path) -> DiskUsageBucket {
    let mut bucket = DiskUsageBucket::default();
    accumulate_dir_usage(dir, &mut bucket);
    bucket
}

fn accumulate_dir_usage(dir: &Path, bucket: &mut DiskUsageBucket) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            accumulate_dir_usage(&path, bucket);
        } else if meta.is_file() {
            bucket.count += 1;
            bucket.size_bytes = bucket.size_bytes.saturating_add(meta.len());
        }
    }
}

fn ext_bucket(dir: &Path, ext: &str) -> DiskUsageBucket {
    let mut bucket = DiskUsageBucket::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return bucket;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some(ext) {
            if let Ok(meta) = fs::metadata(&path) {
                if meta.is_file() {
                    bucket.count += 1;
                    bucket.size_bytes = bucket.size_bytes.saturating_add(meta.len());
                }
            }
        }
    }
    bucket
}

fn referenced_blob_hexes(images_dir: &Path) -> BTreeSet<String> {
    let mut refs = BTreeSet::new();
    let Ok(text) = fs::read_to_string(images_dir.join("index.json")) else {
        return refs;
    };
    let Ok(index) = serde_json::from_str::<MinimalImageIndex>(&text) else {
        return refs;
    };
    for img in index.images {
        for d in img
            .layer_digests
            .iter()
            .chain(std::iter::once(&img.config_digest))
            .chain(std::iter::once(&img.manifest_digest))
        {
            if let Some(hex) = d.strip_prefix("sha256:") {
                refs.insert(hex.to_ascii_lowercase());
            }
        }
    }
    refs
}

fn is_container_stopped_readonly(meta: &MinimalContainerMeta) -> bool {
    let alive = meta.pid.is_some_and(is_pid_alive);
    if meta.status == "running" && alive {
        return false;
    }
    if meta.status == "created" && meta.pid.is_none() {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        if now_ms.saturating_sub(meta.created_at_unix_ms) < 5_000 {
            return false;
        }
    }
    !alive
}

/// Computes read-only disk usage across `.cache/` storage buckets without starting any VM.
#[must_use]
pub fn disk_usage_summary(engine_root: &Path) -> DiskUsageSummary {
    let cache = engine_root.join(".cache");
    let images_dir = cache.join("images");
    let blobs_dir = cache.join("blobs");
    let volumes_dir = cache.join("volumes");
    let gpu_volumes_dir = cache.join("gpu_volumes");
    let containers_dir = cache.join("containers");
    let sandboxes_dir = cache.join("sandboxes");

    let images = ext_bucket(&images_dir, "erofs");
    let blobs = recursive_dir_usage(&blobs_dir);
    let volumes = recursive_dir_usage(&volumes_dir);
    let gpu_volumes = ext_bucket(&gpu_volumes_dir, "vhdx");

    let mut containers_stopped = DiskUsageBucket::default();
    let mut used_volumes = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(&containers_dir) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(text) = fs::read_to_string(dir.join("meta.json")) else {
                continue;
            };
            let Ok(meta) = serde_json::from_str::<MinimalContainerMeta>(&text) else {
                continue;
            };
            if is_container_stopped_readonly(&meta) {
                containers_stopped.count += 1;
                containers_stopped.size_bytes = containers_stopped
                    .size_bytes
                    .saturating_add(recursive_dir_usage(&dir).size_bytes);
            } else {
                for bv in meta.block_volumes {
                    used_volumes.insert(bv.volume_name);
                }
            }
        }
    }

    let mut sandboxes = DiskUsageBucket::default();
    if let Ok(entries) = fs::read_dir(&sandboxes_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                sandboxes.count += 1;
                sandboxes.size_bytes = sandboxes
                    .size_bytes
                    .saturating_add(recursive_dir_usage(&path).size_bytes);
            }
        }
    }

    let used_blobs = referenced_blob_hexes(&images_dir);
    let mut reclaimable_bytes = containers_stopped.size_bytes;
    if let Ok(entries) = fs::read_dir(blobs_dir.join("sha256")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if !used_blobs.contains(&name.to_ascii_lowercase()) {
                        if let Ok(meta) = fs::metadata(&path) {
                            reclaimable_bytes = reclaimable_bytes.saturating_add(meta.len());
                        }
                    }
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(&volumes_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("img") {
                if let Some(stem) = path.file_stem().and_then(|n| n.to_str()) {
                    if !used_volumes.contains(stem) {
                        if let Ok(meta) = fs::metadata(&path) {
                            reclaimable_bytes = reclaimable_bytes.saturating_add(meta.len());
                        }
                    }
                }
            }
        }
    }

    let total_bytes = images
        .size_bytes
        .saturating_add(blobs.size_bytes)
        .saturating_add(volumes.size_bytes)
        .saturating_add(gpu_volumes.size_bytes)
        .saturating_add(containers_stopped.size_bytes)
        .saturating_add(sandboxes.size_bytes);

    DiskUsageSummary {
        images,
        blobs,
        volumes,
        gpu_volumes,
        containers_stopped,
        sandboxes,
        total_bytes,
        reclaimable_bytes,
    }
}
