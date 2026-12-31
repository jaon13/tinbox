//! Local OCI blob cache (`.cache/blobs/`) and built EROFS image store (`.cache/images/`).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[path = "store_df.rs"]
mod store_df;
#[path = "store_ops.rs"]
mod store_ops;

pub use store_df::{disk_usage_summary, recursive_dir_usage, DiskUsageBucket, DiskUsageSummary};

/// Persisted metadata for a locally pulled and EROFS-built OCI container image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalImageRecord {
    pub reference: String,
    pub resolved_registry: String,
    pub resolved_repository: String,
    pub tag_or_digest: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub layer_digests: Vec<String>,
    pub erofs_path: String,
    pub erofs_size_bytes: u64,
    pub erofs_sha256: String,
    pub inode_count: u64,
    pub block_count: u32,
    pub init_injected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init_sha256: Option<String>,
    pub default_entrypoint: Vec<String>,
    pub default_cmd: Vec<String>,
    pub default_env: Vec<String>,
    pub working_dir: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ImageIndex {
    images: Vec<LocalImageRecord>,
}

/// Manages `.cache/blobs/` and `.cache/images/` rooted at a base directory.
#[derive(Debug, Clone)]
pub struct ImageStore {
    cache_root: PathBuf,
}

impl ImageStore {
    /// Creates an [`ImageStore`] rooted at `cache_root` (e.g. `<repo>/.cache`).
    #[must_use]
    pub fn new(cache_root: PathBuf) -> Self {
        Self { cache_root }
    }

    /// Returns the blob cache directory (`.cache/blobs/sha256`).
    #[must_use]
    pub fn blobs_dir(&self) -> PathBuf {
        self.cache_root.join("blobs").join("sha256")
    }

    /// Returns the built image directory (`.cache/images`).
    #[must_use]
    pub fn images_dir(&self) -> PathBuf {
        self.cache_root.join("images")
    }

    /// Ensures `.cache/blobs/sha256` and `.cache/images` exist on disk.
    pub fn ensure_dirs(&self) -> Result<(), String> {
        fs::create_dir_all(self.blobs_dir())
            .map_err(|e| format!("Failed to create blobs cache dir: {e}"))?;
        fs::create_dir_all(self.images_dir())
            .map_err(|e| format!("Failed to create images cache dir: {e}"))?;
        Ok(())
    }

    /// Returns the local path for a cached `sha256:<hex>` blob.
    pub fn blob_path(&self, digest: &str) -> Result<PathBuf, String> {
        let hex = digest
            .strip_prefix("sha256:")
            .ok_or_else(|| format!("Unsupported digest format '{digest}' (expected sha256:...)"))?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Invalid sha256 digest '{digest}'"));
        }
        Ok(self.blobs_dir().join(hex))
    }

    /// Computes a deterministic, Windows-safe `.erofs` filename for an image reference.
    #[must_use]
    pub fn erofs_path_for_ref(&self, reference: &str) -> PathBuf {
        let sanitized: String = reference
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.images_dir().join(format!("{sanitized}.erofs"))
    }

    /// Computes a platform-scoped `.erofs` filename, preserving the unsuffixed name for `default_arch`.
    #[must_use]
    pub fn erofs_path_for_ref_and_arch(
        &self,
        reference: &str,
        arch: &str,
        default_arch: &str,
    ) -> PathBuf {
        if arch == default_arch {
            return self.erofs_path_for_ref(reference);
        }
        let sanitized: String = reference
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let sanitized_arch: String = arch
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.images_dir()
            .join(format!("{sanitized}__{sanitized_arch}.erofs"))
    }

    fn index_path(&self) -> PathBuf {
        self.images_dir().join("index.json")
    }

    fn load_index(&self) -> Result<ImageIndex, String> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(ImageIndex::default());
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read image index '{}': {e}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed to parse image index '{}': {e}", path.display()))
    }

    fn write_index(&self, index: &ImageIndex) -> Result<(), String> {
        self.ensure_dirs()?;
        let path = self.index_path();
        let text = serde_json::to_string_pretty(index)
            .map_err(|e| format!("Failed to serialize image index: {e}"))?;
        fs::write(&path, text)
            .map_err(|e| format!("Failed to write image index '{}': {e}", path.display()))
    }

    /// Lists all locally stored OCI images.
    pub fn list_images(&self) -> Result<Vec<LocalImageRecord>, String> {
        Ok(self.load_index()?.images)
    }

    /// Finds a local image by exact reference or normalized short name (e.g. `alpine` -> `alpine:latest`).
    pub fn find_image(&self, query: &str) -> Result<Option<LocalImageRecord>, String> {
        let index = self.load_index()?;
        let normalized = normalize_image_query(query);
        for rec in index.images {
            if rec.reference == query || rec.reference == normalized {
                return Ok(Some(rec));
            }
        }
        Ok(None)
    }

    /// Inserts or replaces an image record in `.cache/images/index.json`.
    pub fn save_image(&self, record: LocalImageRecord) -> Result<(), String> {
        let mut index = self.load_index()?;
        if let Some(slot) = index
            .images
            .iter_mut()
            .find(|r| r.reference == record.reference)
        {
            *slot = record;
        } else {
            index.images.push(record);
        }
        self.write_index(&index)
    }

    /// Removes an image record from `.cache/images/index.json` and deletes its `.erofs` file.
    pub fn remove_image(&self, query: &str) -> Result<LocalImageRecord, String> {
        let mut index = self.load_index()?;
        let normalized = normalize_image_query(query);
        let Some(pos) = index
            .images
            .iter()
            .position(|r| r.reference == query || r.reference == normalized)
        else {
            return Err(format!("No such local image: '{query}'"));
        };
        let removed = index.images.remove(pos);
        self.write_index(&index)?;
        let still_used = index
            .images
            .iter()
            .any(|r| r.erofs_path == removed.erofs_path);
        if !still_used {
            let erofs = Path::new(&removed.erofs_path);
            if erofs.exists() {
                fs::remove_file(erofs).map_err(|e| {
                    format!("Failed to delete EROFS file '{}': {e}", erofs.display())
                })?;
            }
        }
        Ok(removed)
    }

    /// Resolves the `tinbox` engine base directory containing `artifacts/` and `.cache/`.
    #[must_use]
    pub fn default_engine_root() -> PathBuf {
        let cwd = std::env::current_dir().ok();
        let exe = std::env::current_exe().ok();
        resolve_engine_root_from(cwd.as_deref(), exe.as_deref())
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn resolve_engine_root_from(cwd: Option<&Path>, exe: Option<&Path>) -> PathBuf {
    if let Some(dir) = cwd {
        if dir.join("artifacts").join("whpx-ctr-init").is_file()
            || (dir.join("Cargo.toml").is_file() && dir.join("artifacts").is_dir())
        {
            return dir.to_path_buf();
        }
    }

    let mut exe_dir_fallback: Option<PathBuf> = None;
    if let Some(exe_path) = exe {
        let resolved_exe = strip_verbatim_prefix(
            fs::canonicalize(exe_path).unwrap_or_else(|_| exe_path.to_path_buf()),
        );
        if let Some(exe_dir) = resolved_exe.parent() {
            if exe_dir.join("artifacts").is_dir() {
                return exe_dir.to_path_buf();
            }
            for ancestor in exe_dir.ancestors().skip(1).take(4) {
                if ancestor.join("artifacts").is_dir()
                    || (ancestor.join("Cargo.toml").is_file()
                        && ancestor.join("artifacts").is_dir())
                {
                    return ancestor.to_path_buf();
                }
            }
            exe_dir_fallback = Some(exe_dir.to_path_buf());
        }
    }

    if let Some(dir) = cwd {
        if dir.join("artifacts").is_dir() {
            return dir.to_path_buf();
        }
    }

    exe_dir_fallback.unwrap_or_else(|| PathBuf::from("."))
}

/// Normalizes short image references (e.g. `alpine` -> `alpine:latest`).
#[must_use]
pub fn normalize_image_query(query: &str) -> String {
    if query.contains('@') {
        return query.to_owned();
    }
    let last_slash = query.rfind('/');
    let has_tag = match last_slash {
        Some(pos) => query[pos + 1..].contains(':'),
        None => query.contains(':'),
    };
    if has_tag {
        query.to_owned()
    } else {
        format!("{query}:latest")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_store_roundtrips_records_and_sanitizes_paths() {
        let mut root = std::env::temp_dir();
        root.push(format!("tinbox_store_test_{}", std::process::id()));
        let store = ImageStore::new(root.clone());
        let erofs = store.erofs_path_for_ref("alpine:latest");
        assert!(erofs.to_string_lossy().ends_with("alpine_latest.erofs"));

        let rec = LocalImageRecord {
            reference: "alpine:latest".to_owned(),
            resolved_registry: "registry-1.docker.io".to_owned(),
            resolved_repository: "library/alpine".to_owned(),
            tag_or_digest: "latest".to_owned(),
            manifest_digest: "sha256:0000".to_owned(),
            config_digest: "sha256:1111".to_owned(),
            layer_digests: vec!["sha256:2222".to_owned()],
            erofs_path: erofs.to_string_lossy().into_owned(),
            erofs_size_bytes: 8192,
            erofs_sha256: "abcd".to_owned(),
            inode_count: 10,
            block_count: 2,
            init_injected: true,
            init_sha256: Some("0123".to_owned()),
            default_entrypoint: vec![],
            default_cmd: vec!["/bin/sh".to_owned()],
            default_env: vec!["PATH=/bin".to_owned()],
            working_dir: "/".to_owned(),
        };
        store.save_image(rec).unwrap();
        let found = store.find_image("alpine").unwrap().unwrap();
        assert_eq!(found.reference, "alpine:latest");
        assert_eq!(store.list_images().unwrap().len(), 1);
        std::fs::write(&erofs, b"dummy").unwrap();
        let removed = store.remove_image("alpine").unwrap();
        assert_eq!(removed.reference, "alpine:latest");
        assert!(!erofs.exists());
        assert!(store.list_images().unwrap().is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resolves_portable_winget_and_dev_engine_roots() {
        let base = std::env::temp_dir().join(format!("tinbox_root_test_{}", std::process::id()));
        if base.exists() {
            fs::remove_dir_all(&base).unwrap();
        }

        let unrelated_cwd = base.join("other-rust-project");
        let pkg_dir = base.join("winget-pkg");
        let dev_repo = base.join("dev-repo");
        let dev_exe = dev_repo.join("target").join("release").join("tinbox.exe");

        fs::create_dir_all(&unrelated_cwd).unwrap();
        fs::write(unrelated_cwd.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();

        fs::create_dir_all(pkg_dir.join("artifacts")).unwrap();
        let pkg_exe = pkg_dir.join("tinbox.exe");
        fs::write(&pkg_exe, b"bin").unwrap();

        fs::create_dir_all(dev_repo.join("artifacts")).unwrap();
        fs::create_dir_all(dev_exe.parent().unwrap()).unwrap();
        fs::write(dev_repo.join("Cargo.toml"), "[package]\nname=\"tinbox\"\n").unwrap();
        fs::write(&dev_exe, b"bin").unwrap();

        // (a) Portable/WinGet exe invoked from unrelated Rust project cwd must resolve <pkg>.
        assert_eq!(
            resolve_engine_root_from(Some(&unrelated_cwd), Some(&pkg_exe)),
            strip_verbatim_prefix(fs::canonicalize(&pkg_dir).unwrap())
        );
        // (b) Dev exe under target/release invoked from unrelated cwd must resolve <dev-repo>.
        assert_eq!(
            resolve_engine_root_from(Some(&unrelated_cwd), Some(&dev_exe)),
            strip_verbatim_prefix(fs::canonicalize(&dev_repo).unwrap())
        );

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn erofs_path_separates_non_host_architecture() {
        let store = ImageStore::new(PathBuf::from("cache_root"));
        let host = store.erofs_path_for_ref_and_arch("alpine:latest", "amd64", "amd64");
        let foreign = store.erofs_path_for_ref_and_arch("alpine:latest", "arm64", "amd64");
        assert!(host.to_string_lossy().ends_with("alpine_latest.erofs"));
        assert!(foreign
            .to_string_lossy()
            .ends_with("alpine_latest__arm64.erofs"));
        assert_ne!(host, foreign);
    }

    #[test]
    fn tag_save_load_roundtrip_and_shared_erofs_rm_safety() {
        let base =
            std::env::temp_dir().join(format!("tinbox_store_ops_test_{}", std::process::id()));
        if base.exists() {
            fs::remove_dir_all(&base).unwrap();
        }
        let store = ImageStore::new(base.join(".cache"));
        store.ensure_dirs().unwrap();
        let erofs = store.erofs_path_for_ref("alpine:latest");
        fs::write(&erofs, b"erofs-payload-bytes").unwrap();
        let rec = LocalImageRecord {
            reference: "alpine:latest".to_owned(),
            resolved_registry: "registry-1.docker.io".to_owned(),
            resolved_repository: "library/alpine".to_owned(),
            tag_or_digest: "latest".to_owned(),
            manifest_digest: "sha256:0000".to_owned(),
            config_digest: "sha256:1111".to_owned(),
            layer_digests: vec!["sha256:2222".to_owned()],
            erofs_path: erofs.to_string_lossy().into_owned(),
            erofs_size_bytes: 19,
            erofs_sha256: "placeholder".to_owned(),
            inode_count: 3,
            block_count: 1,
            init_injected: true,
            init_sha256: None,
            default_entrypoint: vec![],
            default_cmd: vec!["/bin/sh".to_owned()],
            default_env: vec![],
            working_dir: "/".to_owned(),
        };
        store.save_image(rec).unwrap();

        let tagged = store.tag_image("alpine:latest", "myrepo/app:v1").unwrap();
        assert_eq!(tagged.reference, "myrepo/app:v1");
        assert_eq!(tagged.erofs_path, erofs.to_string_lossy().into_owned());
        assert_eq!(tagged.tag_or_digest, "v1");

        // Removing original tag keeps shared EROFS file intact for the second tag.
        store.remove_image("alpine:latest").unwrap();
        assert!(erofs.exists());

        let tar_path = base.join("exported.tar");
        store.save_image_tar("myrepo/app:v1", &tar_path).unwrap();
        assert!(tar_path.is_file());

        // Load into a separate clean store.
        let dst_store = ImageStore::new(base.join("dst").join(".cache"));
        let loaded = dst_store.load_image_tar(&tar_path).unwrap();
        assert_eq!(loaded.reference, "myrepo/app:v1");
        assert_eq!(loaded.erofs_size_bytes, 19);
        assert_eq!(
            fs::read(&loaded.erofs_path).unwrap(),
            b"erofs-payload-bytes"
        );

        // Disk usage summary across all buckets without touching any VM.
        let engine_root = base.join("df_root");
        fs::create_dir_all(engine_root.join(".cache/images")).unwrap();
        fs::write(engine_root.join(".cache/images/a.erofs"), b"12345").unwrap();
        fs::create_dir_all(engine_root.join(".cache/blobs/sha256")).unwrap();
        fs::write(engine_root.join(".cache/blobs/sha256/deadbeef"), b"1234").unwrap();
        fs::create_dir_all(engine_root.join(".cache/volumes")).unwrap();
        fs::write(engine_root.join(".cache/volumes/v1.img"), b"123").unwrap();
        fs::create_dir_all(engine_root.join(".cache/gpu_volumes")).unwrap();
        fs::write(engine_root.join(".cache/gpu_volumes/g1.vhdx"), b"12").unwrap();
        fs::create_dir_all(engine_root.join(".cache/sandboxes/sb1")).unwrap();
        fs::write(engine_root.join(".cache/sandboxes/sb1/t.json"), b"1").unwrap();
        let ctr_dir = engine_root.join(".cache/containers/abc123");
        fs::create_dir_all(&ctr_dir).unwrap();
        fs::write(
            ctr_dir.join("meta.json"),
            r#"{"status":"exited","created_at_unix_ms":1}"#,
        )
        .unwrap();

        let summary = disk_usage_summary(&engine_root);
        assert_eq!(summary.images.count, 1);
        assert_eq!(summary.images.size_bytes, 5);
        assert_eq!(summary.blobs.count, 1);
        assert_eq!(summary.blobs.size_bytes, 4);
        assert_eq!(summary.volumes.count, 1);
        assert_eq!(summary.volumes.size_bytes, 3);
        assert_eq!(summary.gpu_volumes.count, 1);
        assert_eq!(summary.gpu_volumes.size_bytes, 2);
        assert_eq!(summary.sandboxes.count, 1);
        assert_eq!(summary.sandboxes.size_bytes, 1);
        assert_eq!(summary.containers_stopped.count, 1);
        assert!(summary.total_bytes >= 15);
        assert!(summary.reclaimable_bytes >= 4 + 3 + summary.containers_stopped.size_bytes);

        fs::remove_dir_all(&base).unwrap();
    }
}
