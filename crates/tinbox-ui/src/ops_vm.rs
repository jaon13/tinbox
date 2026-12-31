//! Shared OpenVMM VM lifecycle helpers and sibling CLI locator for `tinbox-ui`.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{is_vm_container_backend, SharedVmContainerView, SharedVmStatusView};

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

/// Builds a `Command` configured with `CREATE_NO_WINDOW` on Windows.
pub(crate) fn hidden_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Queries `tinbox.exe vm status --json` without waking a sleeping Shared VM.
pub fn query_shared_vm_status(engine_root: &Path) -> Result<SharedVmStatusView, String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Ok(SharedVmStatusView::default());
    }
    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args(["vm", "status", "--json"])
        .output()
        .map_err(|e| format!("Failed invoking tinbox.exe vm status: {e}"))?;
    if !out.status.success() {
        return Ok(SharedVmStatusView::default());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str::<SharedVmStatusView>(stdout.trim())
        .map_err(|e| format!("Failed parsing vm status JSON: {e}"))
}

/// Filters `tinbox.exe ps -a --json` rows to Shared VM and GPU-PV containers (`"shared"` | `"gpu"`).
#[must_use]
pub fn filter_vm_container_rows(rows: Vec<serde_json::Value>) -> Vec<SharedVmContainerView> {
    rows.into_iter()
        .filter(|row| {
            row.get("backend")
                .and_then(serde_json::Value::as_str)
                .is_some_and(is_vm_container_backend)
        })
        .filter_map(|row| serde_json::from_value::<SharedVmContainerView>(row).ok())
        .collect()
}

/// Queries `tinbox.exe ps -a --json` and extracts `backend == "shared" | "gpu"` containers.
/// Callers must only invoke this when the Shared VM or GPU-PV broker is already reported live.
#[must_use]
pub fn query_shared_vm_containers(engine_root: &Path) -> Vec<SharedVmContainerView> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Vec::new();
    }
    let Ok(out) = hidden_command(&cli)
        .current_dir(engine_root)
        .args(["ps", "-a", "--json"])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(rows) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) else {
        return Vec::new();
    };
    filter_vm_container_rows(rows)
}

fn run_vm_lifecycle_cmd(
    engine_root: &Path,
    subcmd: &str,
) -> Result<(String, Option<SharedVmStatusView>), String> {
    let cli = locate_cli_binary(engine_root);
    if !cli.is_file() {
        return Err(format!("tinbox.exe not found at '{}'", cli.display()));
    }
    let out = hidden_command(&cli)
        .current_dir(engine_root)
        .args(["vm", subcmd, "--json"])
        .output()
        .map_err(|e| format!("Failed invoking tinbox.exe vm {subcmd}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(format!("Shared VM {subcmd} failed: {detail}"));
    }
    let status = if subcmd == "stop" {
        Some(SharedVmStatusView::default())
    } else {
        serde_json::from_str::<SharedVmStatusView>(stdout.trim()).ok()
    };
    Ok((format!("Shared VM {subcmd} completed"), status))
}

/// Starts the Shared OpenVMM VM via `tinbox.exe vm start --json`.
pub fn action_vm_start(engine_root: &Path) -> Result<(String, Option<SharedVmStatusView>), String> {
    run_vm_lifecycle_cmd(engine_root, "start")
}

/// Stops the Shared OpenVMM VM via `tinbox.exe vm stop --json`.
pub fn action_vm_stop(engine_root: &Path) -> Result<(String, Option<SharedVmStatusView>), String> {
    run_vm_lifecycle_cmd(engine_root, "stop")
}

/// Restarts the Shared OpenVMM VM via `tinbox.exe vm restart --json`.
pub fn action_vm_restart(
    engine_root: &Path,
) -> Result<(String, Option<SharedVmStatusView>), String> {
    run_vm_lifecycle_cmd(engine_root, "restart")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_shared_and_gpu_container_rows() {
        let rows = vec![
            serde_json::json!({"id":"s-1","name":"web","backend":"shared","status":"running"}),
            serde_json::json!({"id":"g-1","name":"cuda","backend":"gpu","status":"running"}),
            serde_json::json!({"id":"o-1","name":"iso","backend":"openvmm","status":"stopped"}),
            serde_json::json!({"id":"w-1","name":"leg","backend":"whpx","status":"stopped"}),
        ];
        let out = filter_vm_container_rows(rows);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].id, "s-1");
        assert_eq!(out[1].id, "g-1");
    }
}
