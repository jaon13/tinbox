//! MCP handlers for AI code-execution sandboxes (`tinbox_sandbox_list`, `tinbox_sandbox_run`).

use std::path::Path;

use serde_json::{json, Value};

use crate::sandbox::{
    list_templates, run_sandbox, SandboxNetwork, SandboxRunOptions, DEFAULT_TIMEOUT_MS,
};

/// Handles `tinbox_sandbox_list` (read-only; never cold-starts any VM).
pub fn handle_sandbox_list(engine_root: &Path) -> Result<Value, String> {
    let templates = list_templates(engine_root)?;
    Ok(json!({ "templates": templates }))
}

/// Handles `tinbox_sandbox_run` with strict timeout and network policy validation.
pub fn handle_sandbox_run(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let target = args
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Missing or empty string argument 'target'".to_owned())?;

    let network = match args.get("network").and_then(Value::as_str) {
        Some(raw) => SandboxNetwork::parse(raw)?,
        None => SandboxNetwork::None,
    };

    let timeout_ms = args
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS);

    let isolate = args
        .get("isolate")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let ro_mounts = optional_string_list(args, "ro_mounts")?;
    let cmd = optional_string_list(args, "cmd")?;

    let opts = SandboxRunOptions {
        target: target.to_owned(),
        network,
        timeout_ms,
        ro_mounts,
        isolate,
        cmd,
    };
    let result = run_sandbox(engine_root, &opts)?;
    serde_json::to_value(result).map_err(|e| format!("Serialize error: {e}"))
}

fn optional_string_list(args: &Value, field: &str) -> Result<Vec<String>, String> {
    let Some(val) = args.get(field) else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| format!("Argument '{field}' must be an array of strings"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("All entries in '{field}' must be strings"))?;
        out.push(s.to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::sandbox::templates::save_template_meta;
    use crate::sandbox::{template_snapshot_dir, SandboxTemplate};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn sandbox_list_reads_templates_without_vm_start() {
        let root = std::env::temp_dir().join(format!(
            "tinbox_mcp_sbx_list_{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();

        let empty = handle_sandbox_list(&root).unwrap();
        assert_eq!(empty["templates"].as_array().unwrap().len(), 0);

        let tpl = SandboxTemplate {
            name: "py312".to_owned(),
            image: "python:3.12-alpine".to_owned(),
            cpus: 1,
            memory_mib: 256,
            created_at_ms: 123,
            snapshot_dir: template_snapshot_dir(&root, "py312")
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        };
        save_template_meta(&root, &tpl).unwrap();

        let listed = handle_sandbox_list(&root).unwrap();
        assert_eq!(listed["templates"].as_array().unwrap().len(), 1);
        assert_eq!(listed["templates"][0]["name"], "py312");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn sandbox_run_validates_target_network_and_arrays() {
        let root = Path::new(".");
        assert!(handle_sandbox_run(root, &json!({})).is_err());
        assert!(handle_sandbox_run(root, &json!({ "target": "   " })).is_err());
        assert!(
            handle_sandbox_run(root, &json!({ "target": "alpine", "network": "bogus" })).is_err()
        );
        assert!(handle_sandbox_run(root, &json!({ "target": "alpine", "cmd": [123] })).is_err());
        assert!(handle_sandbox_run(
            root,
            &json!({ "target": "alpine", "ro_mounts": "not-array" })
        )
        .is_err());
    }
}
