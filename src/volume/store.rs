//! Named volume metadata index (`.cache/volumes/volumes.json`) and lifecycle store.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::ext2::mkfs_ext2_with_owner;
use super::{MAX_VOLUME_SIZE_MIB, MIN_VOLUME_SIZE_MIB};

/// Metadata record persisted in `.cache/volumes/volumes.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeRecord {
    pub name: String,
    pub path: String,
    pub size_mib: u64,
    pub fs_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub created_at_unix_ms: u64,
}

/// Parses a numeric `<uid>` or `<uid>:<gid>` ownership spec.
pub fn parse_uid_gid(spec: &str) -> Result<(u32, u32), String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Owner spec cannot be empty (expected <uid> or <uid>:<gid>)".to_owned());
    }
    if let Some((u, g)) = trimmed.split_once(':') {
        let uid: u32 = u
            .trim()
            .parse()
            .map_err(|_| format!("Invalid uid '{u}' in '--chown {spec}'"))?;
        let gid: u32 = g
            .trim()
            .parse()
            .map_err(|_| format!("Invalid gid '{g}' in '--chown {spec}'"))?;
        Ok((uid, gid))
    } else {
        let uid: u32 = trimmed
            .parse()
            .map_err(|_| format!("Invalid uid '{trimmed}' in '--chown {spec}'"))?;
        Ok((uid, uid))
    }
}

/// Runtime attachment specification for a writable VirtIO-blk named volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockVolumeMount {
    pub volume_name: String,
    pub image_path: PathBuf,
    pub guest_dir: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct VolumeIndex {
    volumes: Vec<VolumeRecord>,
}

/// Manages `.cache/volumes/<name>.img` and `.cache/volumes/volumes.json`.
#[derive(Debug, Clone)]
pub struct VolumeStore {
    root: PathBuf,
}

impl VolumeStore {
    /// Creates a store rooted at `<engine_root>/.cache/volumes`.
    #[must_use]
    pub fn from_engine_root(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(".cache").join("volumes"),
        }
    }

    /// Creates a store rooted at an explicit directory (useful for unit tests).
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Path to `<root>/volumes.json`.
    #[must_use]
    pub fn index_path(&self) -> PathBuf {
        self.root.join("volumes.json")
    }

    /// Path to `<root>/<name>.img`.
    #[must_use]
    pub fn image_path(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.img"))
    }

    /// Validates a volume name (`[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`).
    pub fn validate_name(name: &str) -> Result<(), String> {
        if name.is_empty() || name.len() > 64 {
            return Err("Volume name must be 1..=64 characters".to_owned());
        }
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Err("Volume name cannot be empty".to_owned());
        };
        if !first.is_ascii_alphanumeric() {
            return Err(format!(
                "Invalid volume name '{name}': must start with an ASCII letter or digit"
            ));
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')) {
            return Err(format!(
                "Invalid volume name '{name}': allowed characters are [A-Za-z0-9_.-]"
            ));
        }
        Ok(())
    }

    /// Returns `true` if `host_part` syntactically looks like a named volume rather than a
    /// host filesystem path (no `/`, `\`, `:`, and does not start with `.`).
    #[must_use]
    pub fn is_named_volume_token(host_part: &str) -> bool {
        !host_part.is_empty()
            && !host_part.starts_with('.')
            && !host_part.contains('/')
            && !host_part.contains('\\')
            && !host_part.contains(':')
    }

    fn load_index(&self) -> Result<VolumeIndex, String> {
        let path = self.index_path();
        if !path.exists() {
            return Ok(VolumeIndex::default());
        }
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read volume index '{}': {e}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|e| format!("Failed to parse volume index '{}': {e}", path.display()))
    }

    fn save_index(&self, index: &VolumeIndex) -> Result<(), String> {
        fs::create_dir_all(&self.root).map_err(|e| {
            format!(
                "Failed to create volumes dir '{}': {e}",
                self.root.display()
            )
        })?;
        let text = serde_json::to_string_pretty(index)
            .map_err(|e| format!("Failed to serialize volume index: {e}"))?;
        let path = self.index_path();
        fs::write(&path, text)
            .map_err(|e| format!("Failed to write volume index '{}': {e}", path.display()))
    }

    /// Lists all named volumes sorted alphabetically by name.
    pub fn list(&self) -> Result<Vec<VolumeRecord>, String> {
        let mut vols = self.load_index()?.volumes;
        vols.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(vols)
    }

    /// Finds a named volume by exact name.
    pub fn find(&self, name: &str) -> Result<Option<VolumeRecord>, String> {
        let index = self.load_index()?;
        Ok(index.volumes.into_iter().find(|v| v.name == name))
    }

    /// Creates a new ext2-formatted named block volume of `size_mib` MiB owned by `0:0`.
    pub fn create(&self, name: &str, size_mib: u64) -> Result<VolumeRecord, String> {
        self.create_with_owner(name, size_mib, None)
    }

    /// Creates a new ext2-formatted named block volume with optional numeric `<uid[:gid]>` root owner.
    pub fn create_with_owner(
        &self,
        name: &str,
        size_mib: u64,
        owner: Option<&str>,
    ) -> Result<VolumeRecord, String> {
        Self::validate_name(name)?;
        if !(MIN_VOLUME_SIZE_MIB..=MAX_VOLUME_SIZE_MIB).contains(&size_mib) {
            return Err(format!(
                "Invalid volume size {size_mib} MiB: expected {MIN_VOLUME_SIZE_MIB}..={MAX_VOLUME_SIZE_MIB} MiB"
            ));
        }
        let (uid, gid, owner_str) = match owner {
            Some(spec) => {
                let (u, g) = parse_uid_gid(spec)?;
                (u, g, Some(format!("{u}:{g}")))
            }
            None => (0, 0, None),
        };
        let mut index = self.load_index()?;
        if index.volumes.iter().any(|v| v.name == name) {
            return Err(format!("Volume '{name}' already exists"));
        }
        fs::create_dir_all(&self.root).map_err(|e| {
            format!(
                "Failed to create volumes dir '{}': {e}",
                self.root.display()
            )
        })?;
        let img_path = self.image_path(name);
        mkfs_ext2_with_owner(&img_path, size_mib, name, uid, gid)?;

        let rec = VolumeRecord {
            name: name.to_owned(),
            path: img_path.to_string_lossy().into_owned(),
            size_mib,
            fs_type: "ext2".to_owned(),
            owner: owner_str,
            created_at_unix_ms: now_unix_ms(),
        };
        index.volumes.push(rec.clone());
        self.save_index(&index)?;
        Ok(rec)
    }

    /// Removes a named volume from `volumes.json` and deletes its backing `.img` file.
    pub fn remove(&self, name: &str) -> Result<VolumeRecord, String> {
        let mut index = self.load_index()?;
        let Some(pos) = index.volumes.iter().position(|v| v.name == name) else {
            return Err(format!("No such volume: '{name}'"));
        };
        let removed = index.volumes.remove(pos);
        self.save_index(&index)?;
        let img_path = Path::new(&removed.path);
        if img_path.exists() {
            fs::remove_file(img_path).map_err(|e| {
                format!(
                    "Failed to delete volume image '{}': {e}",
                    img_path.display()
                )
            })?;
        }
        Ok(removed)
    }
}

pub(super) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
