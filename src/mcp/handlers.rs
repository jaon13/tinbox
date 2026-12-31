//! Safe MCP tool and resource handlers for `tinbox mcp`.
//! Never reads or returns registry credentials/secrets.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};

use crate::compose::{compose_down, compose_ps, compose_up, sanitize_project_name, StackStore};
use crate::container::{remove_container, stop_container, ContainerStore};
use crate::gpu::cli_ops::{
    gpu_status_json, list_gpu_containers, try_gpu_mcp_control, try_gpu_mcp_logs,
};
use crate::oci::ensure::ensure_image_erofs;
use crate::oci::search::{list_registry_tags, search_registry};
use crate::oci::store::ImageStore;
use crate::shared_vm::client::SharedVmClient;

const MAX_OUTPUT_BYTES: usize = 128 * 1024;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Dispatches a single MCP `tools/call` invocation and returns JSON content or error message.
pub fn dispatch_tool(engine_root: &Path, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "tinbox_vm_status" => handle_vm_status(),
        "tinbox_gpu_status" => gpu_status_json(engine_root),
        "tinbox_vm_control" => handle_vm_control(engine_root, args),
        "tinbox_ps" => handle_ps(
            engine_root,
            args.get("all").and_then(Value::as_bool).unwrap_or(false),
        ),
        "tinbox_logs" => handle_logs(engine_root, args),
        "tinbox_images" => handle_images(engine_root),
        "tinbox_search_images" => handle_search_images(args),
        "tinbox_list_tags" => handle_list_tags(args),
        "tinbox_pull" => handle_pull(engine_root, args),
        "tinbox_run" => handle_run(engine_root, args),
        "tinbox_exec" => handle_exec(engine_root, args),
        "tinbox_container_control" => handle_container_control(engine_root, args),
        "tinbox_compose_ps" => handle_compose_ps(engine_root, args),
        "tinbox_compose_up" => handle_compose_up(engine_root, args),
        "tinbox_compose_down" => handle_compose_down(engine_root, args),
        "tinbox_sandbox_list" => super::sandbox_handlers::handle_sandbox_list(engine_root),
        "tinbox_sandbox_run" => super::sandbox_handlers::handle_sandbox_run(engine_root, args),
        other => Err(format!("Unknown MCP tool '{other}'")),
    }
}

/// Reads a read-only MCP resource URI as JSON.
pub fn read_resource(engine_root: &Path, uri: &str) -> Result<Value, String> {
    match uri {
        "tinbox://status" => handle_vm_status(),
        "tinbox://gpu" => gpu_status_json(engine_root),
        "tinbox://containers" => handle_ps(engine_root, true),
        "tinbox://images" => handle_images(engine_root),
        "tinbox://stacks" => handle_compose_ps(engine_root, &json!({})),
        other => Err(format!("Unknown MCP resource URI '{other}'")),
    }
}

fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
    args.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Missing or empty string argument '{field}'"))
}

fn string_list(args: &Value, field: &str) -> Result<Vec<String>, String> {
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

fn clamped_usize(args: &Value, field: &str, default: usize, min: usize, max: usize) -> usize {
    args.get(field)
        .and_then(Value::as_u64)
        .map_or(default, |v| (v as usize).clamp(min, max))
}

fn truncate_text(bytes: &[u8]) -> String {
    if bytes.len() <= MAX_OUTPUT_BYTES {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let prefix = String::from_utf8_lossy(&bytes[..MAX_OUTPUT_BYTES]);
    format!(
        "{prefix}\n... (truncated {} bytes)",
        bytes.len() - MAX_OUTPUT_BYTES
    )
}

fn run_tinbox_cli(engine_root: &Path, argv: &[String]) -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed resolving current executable path: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(engine_root)
        .args(argv)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Failed running tinbox subprocess: {e}"))?;
    Ok(json!({
        "exit_code": output.status.code(),
        "stdout": truncate_text(&output.stdout),
        "stderr": truncate_text(&output.stderr)
    }))
}

fn handle_vm_status() -> Result<Value, String> {
    if !SharedVmClient::is_running() {
        return Ok(json!({ "state": "stopped" }));
    }
    match SharedVmClient::status() {
        Ok(status) => serde_json::to_value(status).map_err(|e| format!("Serialize error: {e}")),
        Err(err) => Ok(json!({ "state": "stopped", "detail": err })),
    }
}

fn handle_vm_control(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let action = required_str(args, "action")?;
    match action {
        "start" => {
            let st = SharedVmClient::start(engine_root)?;
            serde_json::to_value(st).map_err(|e| format!("Serialize error: {e}"))
        }
        "stop" => {
            SharedVmClient::stop()?;
            Ok(json!({ "state": "stopped" }))
        }
        "restart" => {
            let st = SharedVmClient::restart(engine_root)?;
            serde_json::to_value(st).map_err(|e| format!("Serialize error: {e}"))
        }
        other => Err(format!(
            "Unsupported vm action '{other}' (expected start, stop, or restart)"
        )),
    }
}

fn handle_ps(engine_root: &Path, show_all: bool) -> Result<Value, String> {
    let mut shared = Vec::new();
    if SharedVmClient::is_running() {
        if let Ok(list) = SharedVmClient::list_containers() {
            for info in list {
                let running = info.status.eq_ignore_ascii_case("running");
                if show_all || running {
                    shared.push(info);
                }
            }
        }
    }
    let gpu = list_gpu_containers(show_all);
    let store = ContainerStore::from_engine_root(engine_root);
    let isolated: Vec<_> = store
        .list_reconciled()?
        .into_iter()
        .filter(|m| show_all || m.status.eq_ignore_ascii_case("running"))
        .collect();
    Ok(json!({ "shared_vm": shared, "gpu_vm": gpu, "isolated": isolated }))
}

fn tail_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn handle_logs(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let query = required_str(args, "container")?;
    let tail = clamped_usize(args, "tail", 100, 1, 2000);
    if SharedVmClient::is_running() {
        if let Ok(list) = SharedVmClient::list_containers() {
            if let Some(found) = list
                .iter()
                .find(|c| c.id == query || c.name == query || c.id.starts_with(query))
            {
                let (stdout, stderr) = SharedVmClient::get_logs(&found.id, tail)?;
                return Ok(json!({
                    "container": found.name,
                    "id": found.id,
                    "backend": "shared-vm",
                    "stdout": stdout,
                    "stderr": stderr
                }));
            }
        }
    }
    if let Some(res) = try_gpu_mcp_logs(query, tail) {
        return res;
    }
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = store.resolve(query)?;
    let log_file = store.log_path(&meta.id);
    let raw = fs::read_to_string(&log_file).unwrap_or_default();
    Ok(json!({
        "container": meta.name,
        "id": meta.id,
        "backend": meta.backend,
        "logs": tail_lines(&raw, tail)
    }))
}

fn handle_images(engine_root: &Path) -> Result<Value, String> {
    let store = ImageStore::new(engine_root.join(".cache"));
    let images = store.list_images()?;
    serde_json::to_value(images).map_err(|e| format!("Serialize error: {e}"))
}

fn handle_search_images(args: &Value) -> Result<Value, String> {
    let query = required_str(args, "query")?;
    let registry = args
        .get("registry")
        .and_then(Value::as_str)
        .unwrap_or("docker.io");
    let limit = clamped_usize(args, "limit", 10, 1, 25);
    let hits = search_registry(registry, query, limit)?;
    serde_json::to_value(hits).map_err(|e| format!("Serialize error: {e}"))
}

fn handle_list_tags(args: &Value) -> Result<Value, String> {
    let image = required_str(args, "image")?;
    let limit = clamped_usize(args, "limit", 20, 1, 50);
    let tags = list_registry_tags(image, limit)?;
    serde_json::to_value(tags).map_err(|e| format!("Serialize error: {e}"))
}

fn handle_pull(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let image = required_str(args, "image")?;
    let rebuild = args
        .get("rebuild")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let outcome = ensure_image_erofs(engine_root, image, rebuild)?;
    Ok(json!({
        "reference": outcome.record.reference,
        "pulled": outcome.pulled,
        "reused_cached_erofs": outcome.reused_cached_erofs,
        "erofs_size_bytes": outcome.record.erofs_size_bytes,
        "erofs_sha256": outcome.record.erofs_sha256,
        "pull_ms": outcome.pull_ms,
        "erofs_build_ms": outcome.erofs_build_ms
    }))
}

fn handle_run(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let image = required_str(args, "image")?;
    let detach = args.get("detach").and_then(Value::as_bool).unwrap_or(false);
    let auto_remove = args
        .get("auto_remove")
        .and_then(Value::as_bool)
        .unwrap_or(!detach);
    let isolate = args
        .get("isolate")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut argv = vec!["run".to_owned()];
    if detach {
        argv.push("-d".to_owned());
    } else if auto_remove {
        argv.push("--rm".to_owned());
    }
    if isolate {
        argv.push("--isolate".to_owned());
    }
    if args.get("gpu").and_then(Value::as_bool).unwrap_or(false) {
        argv.push("--gpu".to_owned());
    }
    if let Some(name) = args
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("--name".to_owned());
        argv.push(name.to_owned());
    }
    if let Some(wd) = args
        .get("workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("-w".to_owned());
        argv.push(wd.to_owned());
    }
    for port in string_list(args, "ports")? {
        argv.push("-p".to_owned());
        argv.push(port);
    }
    for env in string_list(args, "env")? {
        argv.push("-e".to_owned());
        argv.push(env);
    }
    for vol in string_list(args, "volumes")? {
        argv.push("-v".to_owned());
        argv.push(vol);
    }
    argv.push(image.to_owned());
    let cmd = string_list(args, "cmd")?;
    if !cmd.is_empty() {
        argv.push("--".to_owned());
        argv.extend(cmd);
    }
    run_tinbox_cli(engine_root, &argv)
}

fn handle_exec(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let container = required_str(args, "container")?;
    let cmd = string_list(args, "cmd")?;
    if cmd.is_empty() {
        return Err("Argument 'cmd' must contain at least one element".to_owned());
    }
    let mut argv = vec!["exec".to_owned()];
    if let Some(wd) = args
        .get("workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        argv.push("-w".to_owned());
        argv.push(wd.to_owned());
    }
    for env in string_list(args, "env")? {
        argv.push("-e".to_owned());
        argv.push(env);
    }
    argv.push(container.to_owned());
    argv.push("--".to_owned());
    argv.extend(cmd);
    run_tinbox_cli(engine_root, &argv)
}

fn handle_container_control(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let query = required_str(args, "container")?;
    let action = required_str(args, "action")?;
    let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
    if SharedVmClient::is_running() {
        if let Ok(list) = SharedVmClient::list_containers() {
            if let Some(found) = list
                .iter()
                .find(|c| c.id == query || c.name == query || c.id.starts_with(query))
            {
                return match action {
                    "stop" => {
                        let info = SharedVmClient::stop_container(&found.id, 10)?;
                        serde_json::to_value(info).map_err(|e| format!("Serialize error: {e}"))
                    }
                    "remove" => {
                        SharedVmClient::remove_container(&found.id, force)?;
                        Ok(json!({ "removed": found.id, "backend": "shared-vm" }))
                    }
                    other => Err(format!("Unsupported container action '{other}'")),
                };
            }
        }
    }
    if let Some(res) = try_gpu_mcp_control(query, action, force) {
        return res;
    }
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = store.resolve(query)?;
    match action {
        "stop" => {
            let updated = stop_container(&store, &meta.id, 10)?;
            serde_json::to_value(updated).map_err(|e| format!("Serialize error: {e}"))
        }
        "remove" => {
            remove_container(&store, &meta.id, force)?;
            Ok(json!({ "removed": meta.id, "backend": meta.backend }))
        }
        other => Err(format!("Unsupported container action '{other}'")),
    }
}

fn handle_compose_ps(engine_root: &Path, args: &Value) -> Result<Value, String> {
    if let Some(project) = args
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let entries = compose_ps(engine_root, project)?;
        serde_json::to_value(entries).map_err(|e| format!("Serialize error: {e}"))
    } else {
        let store = StackStore::from_engine_root(engine_root);
        let stacks = store.list()?;
        serde_json::to_value(stacks).map_err(|e| format!("Serialize error: {e}"))
    }
}

fn handle_compose_up(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let file_str = required_str(args, "file")?;
    let file_path = Path::new(file_str);
    if !file_path.is_file() {
        return Err(format!("Compose file not found: '{file_str}'"));
    }
    let project = args
        .get("project")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_project_name)
        .unwrap_or_else(|| {
            let raw = file_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("default");
            sanitize_project_name(raw)
        });
    let state = compose_up(engine_root, file_path, &project)?;
    serde_json::to_value(state).map_err(|e| format!("Serialize error: {e}"))
}

fn handle_compose_down(engine_root: &Path, args: &Value) -> Result<Value, String> {
    let project = required_str(args, "project")?;
    let state = compose_down(engine_root, project)?;
    serde_json::to_value(state).map_err(|e| format!("Serialize error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_required_args_and_clamps_limits() {
        assert!(required_str(&json!({}), "image").is_err());
        assert!(required_str(&json!({ "image": "   " }), "image").is_err());
        assert_eq!(
            required_str(&json!({ "image": " alpine " }), "image").unwrap(),
            "alpine"
        );
        assert_eq!(clamped_usize(&json!({ "limit": 0 }), "limit", 10, 1, 25), 1);
        assert_eq!(
            clamped_usize(&json!({ "limit": 999 }), "limit", 10, 1, 25),
            25
        );
        assert_eq!(clamped_usize(&json!({}), "limit", 10, 1, 25), 10);
        assert!(handle_exec(Path::new("."), &json!({ "container": "x", "cmd": [] })).is_err());
    }

    #[test]
    fn lists_images_and_stacks_from_temp_engine_root() {
        let root = std::env::temp_dir().join(format!("tinbox_mcp_handlers_{}", std::process::id()));
        fs::create_dir_all(root.join(".cache")).unwrap();
        let imgs = handle_images(&root).unwrap();
        assert!(imgs.as_array().unwrap().is_empty());
        let stacks = handle_compose_ps(&root, &json!({})).unwrap();
        assert!(stacks.as_array().unwrap().is_empty());
        fs::remove_dir_all(&root).unwrap();
    }
}
