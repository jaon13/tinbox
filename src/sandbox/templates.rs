//! Warmed AI sandbox template storage under `<engine_root>/.cache/sandboxes/<name>/`.
//!
//! All read operations (`list_templates`, `load_template`) are pure filesystem reads
//! and never cold-start the Shared VM or GPU-PV UtilityVM.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Subdirectory under `<engine_root>/.cache/` storing warmed sandbox templates.
pub const SANDBOX_CACHE_SUBDIR: &str = "sandboxes";
/// Metadata JSON filename stored inside each template directory.
pub const TEMPLATE_META_FILENAME: &str = "template.json";
/// Subdirectory inside each template directory holding the immutable OpenVMM snapshot.
pub const SNAPSHOT_SUBDIR: &str = "snapshot";

const MAX_TEMPLATE_NAME_LEN: usize = 64;

/// Metadata persisted for a warmed sandbox snapshot template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxTemplate {
    pub name: String,
    pub image: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub created_at_ms: u64,
    pub snapshot_dir: String,
}

/// Returns current UNIX epoch time in milliseconds.
#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Validates a sandbox template name (`[a-zA-Z0-9_.-]+`, no path traversal, no leading `-`).
pub fn validate_template_name(name: &str) -> Result<String, String> {
    if name.is_empty() || name.len() > MAX_TEMPLATE_NAME_LEN {
        return Err(format!(
            "Invalid sandbox template name '{name}': length must be 1..={MAX_TEMPLATE_NAME_LEN}"
        ));
    }
    if name == "." || name == ".." || name.contains("..") {
        return Err(format!(
            "Invalid sandbox template name '{name}': path traversal sequences are not allowed"
        ));
    }
    if name.starts_with('-') || name.starts_with('.') {
        return Err(format!(
            "Invalid sandbox template name '{name}': must not start with '-' or '.'"
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(format!(
            "Invalid sandbox template name '{name}': allowed characters are [a-zA-Z0-9_.-]"
        ));
    }
    Ok(name.to_owned())
}

/// Returns `<engine_root>/.cache/sandboxes`.
#[must_use]
pub fn sandboxes_root(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join(SANDBOX_CACHE_SUBDIR)
}

/// Returns `<engine_root>/.cache/sandboxes/<name>` after validating `name`.
pub fn template_dir(engine_root: &Path, name: &str) -> Result<PathBuf, String> {
    let valid = validate_template_name(name)?;
    Ok(sandboxes_root(engine_root).join(valid))
}

/// Returns `<engine_root>/.cache/sandboxes/<name>/snapshot` after validating `name`.
pub fn template_snapshot_dir(engine_root: &Path, name: &str) -> Result<PathBuf, String> {
    Ok(template_dir(engine_root, name)?.join(SNAPSHOT_SUBDIR))
}

/// Persists `template.json` inside `<engine_root>/.cache/sandboxes/<name>/`.
pub fn save_template_meta(engine_root: &Path, tpl: &SandboxTemplate) -> Result<PathBuf, String> {
    let dir = template_dir(engine_root, &tpl.name)?;
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "Failed creating sandbox template directory '{}': {e}",
            dir.display()
        )
    })?;
    let meta_path = dir.join(TEMPLATE_META_FILENAME);
    let tmp_path = dir.join(format!("{TEMPLATE_META_FILENAME}.tmp"));
    let json = serde_json::to_string_pretty(tpl)
        .map_err(|e| format!("Failed serializing sandbox template metadata: {e}"))?;
    fs::write(&tmp_path, json).map_err(|e| {
        format!(
            "Failed writing temporary metadata '{}': {e}",
            tmp_path.display()
        )
    })?;
    fs::rename(&tmp_path, &meta_path).map_err(|e| {
        format!(
            "Failed committing metadata '{}' -> '{}': {e}",
            tmp_path.display(),
            meta_path.display()
        )
    })?;
    Ok(meta_path)
}

/// Loads a warmed sandbox template by name, returning `Ok(None)` if not present.
pub fn load_template(engine_root: &Path, name: &str) -> Result<Option<SandboxTemplate>, String> {
    let dir = template_dir(engine_root, name)?;
    let meta_path = dir.join(TEMPLATE_META_FILENAME);
    if !meta_path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&meta_path)
        .map_err(|e| format!("Failed reading '{}': {e}", meta_path.display()))?;
    let tpl: SandboxTemplate = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed parsing '{}': {e}", meta_path.display()))?;
    Ok(Some(tpl))
}

/// Lists all warmed sandbox templates under `<engine_root>/.cache/sandboxes/`.
/// Sorted by template name. Never starts any VM.
pub fn list_templates(engine_root: &Path) -> Result<Vec<SandboxTemplate>, String> {
    let root = sandboxes_root(engine_root);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(&root).map_err(|e| {
        format!(
            "Failed reading sandboxes directory '{}': {e}",
            root.display()
        )
    })?;
    let mut templates = Vec::new();
    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let meta_path = path.join(TEMPLATE_META_FILENAME);
        if !meta_path.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&meta_path) else {
            continue;
        };
        if let Ok(tpl) = serde_json::from_str::<SandboxTemplate>(&raw) {
            templates.push(tpl);
        }
    }
    templates.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(templates)
}

/// Removes a warmed sandbox template directory. Returns `Ok(true)` if removed, `Ok(false)` if absent.
pub fn remove_template(engine_root: &Path, name: &str) -> Result<bool, String> {
    let dir = template_dir(engine_root, name)?;
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir).map_err(|e| {
        format!(
            "Failed removing sandbox template directory '{}': {e}",
            dir.display()
        )
    })?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_engine_root(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tinbox_sbx_tpl_{label}_{}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_template_names_and_blocks_traversal() {
        assert_eq!(validate_template_name("py312").unwrap(), "py312");
        assert_eq!(
            validate_template_name("node_22.0-alpine").unwrap(),
            "node_22.0-alpine"
        );
        assert!(validate_template_name("").is_err());
        assert!(validate_template_name(".").is_err());
        assert!(validate_template_name("..").is_err());
        assert!(validate_template_name("a..b").is_err());
        assert!(validate_template_name("../escape").is_err());
        assert!(validate_template_name("sub/dir").is_err());
        assert!(validate_template_name(r"sub\dir").is_err());
        assert!(validate_template_name("-flag").is_err());
        assert!(validate_template_name(".hidden").is_err());
        assert!(validate_template_name("bad name").is_err());
        assert!(validate_template_name("a:b").is_err());
        let too_long = "a".repeat(MAX_TEMPLATE_NAME_LEN + 1);
        assert!(validate_template_name(&too_long).is_err());
    }

    #[test]
    fn crud_roundtrip_on_template_store() {
        let root = temp_engine_root("crud");
        assert!(list_templates(&root).unwrap().is_empty());
        assert!(load_template(&root, "py312").unwrap().is_none());
        assert!(!remove_template(&root, "py312").unwrap());

        let tpl_b = SandboxTemplate {
            name: "zeta".to_owned(),
            image: "alpine:latest".to_owned(),
            cpus: 2,
            memory_mib: 512,
            created_at_ms: 2_000,
            snapshot_dir: template_snapshot_dir(&root, "zeta")
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        };
        let tpl_a = SandboxTemplate {
            name: "alpha".to_owned(),
            image: "python:3.12-alpine".to_owned(),
            cpus: 1,
            memory_mib: 256,
            created_at_ms: 1_000,
            snapshot_dir: template_snapshot_dir(&root, "alpha")
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        };
        save_template_meta(&root, &tpl_b).unwrap();
        save_template_meta(&root, &tpl_a).unwrap();

        let listed = list_templates(&root).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].name, "alpha");
        assert_eq!(listed[1].name, "zeta");

        let loaded = load_template(&root, "alpha").unwrap().unwrap();
        assert_eq!(loaded, tpl_a);

        assert!(remove_template(&root, "alpha").unwrap());
        assert!(load_template(&root, "alpha").unwrap().is_none());
        assert_eq!(list_templates(&root).unwrap().len(), 1);

        fs::remove_dir_all(&root).unwrap();
    }
}
