//! Standard Model Context Protocol (MCP `2025-03-26`) workflow prompt definitions.

use serde_json::{json, Value};

fn prompt_arg(name: &str, description: &str, required: bool) -> Value {
    json!({
        "name": name,
        "description": description,
        "required": required
    })
}

fn required_arg(args: &Value, key: &str, prompt_name: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("Prompt '{prompt_name}' requires non-empty argument '{key}'"))
}

fn optional_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// Returns the 4 built-in MCP workflow prompts exposed by `tinbox mcp`.
#[must_use]
pub fn prompt_definitions() -> Value {
    json!([
        {
            "name": "debug-container",
            "description": "Non-destructive step-by-step triage for a failing or unresponsive tinbox container.",
            "arguments": [
                prompt_arg("container", "Container ID, unique prefix, or exact name.", true),
                prompt_arg("symptom", "Optional observed symptom (e.g. crash loop, port unreachable, slow exec).", false)
            ]
        },
        {
            "name": "deploy-compose",
            "description": "Safely deploy and verify a Docker Compose stack on tinbox.",
            "arguments": [
                prompt_arg("file", "Path to compose.yaml file.", true),
                prompt_arg("project", "Optional Compose project name.", false)
            ]
        },
        {
            "name": "vm-health-check",
            "description": "Read-only health audit of the Shared OpenVMM VM, containers, cached images, and Compose stacks.",
            "arguments": []
        },
        {
            "name": "choose-isolation-mode",
            "description": "Recommend Shared OpenVMM VM (default) vs --isolate standalone microVM for a workload.",
            "arguments": [
                prompt_arg("workload", "Short description of the workload, trust level, and networking needs.", true)
            ]
        }
    ])
}

/// Expands a named MCP prompt with validated arguments into standard `messages`.
pub fn get_prompt(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "debug-container" => {
            let container = required_arg(args, "container", name)?;
            let symptom = optional_arg(args, "symptom")
                .map(|s| format!(" Observed symptom: {s}."))
                .unwrap_or_default();
            let text = format!(
                "Diagnose tinbox container '{container}' non-destructively.{symptom}\n\n\
                 Follow this exact sequence:\n\
                 1. Call `tinbox_vm_status` to confirm the Shared OpenVMM VM is healthy.\n\
                 2. Call `tinbox_ps` with `{{\"all\": true}}` to inspect container state, exit code, mode, and ports.\n\
                 3. Call `tinbox_logs` with `{{\"container\": \"{container}\", \"tail\": 200}}` to inspect recent stdout/stderr.\n\
                 4. If the container is running, use read-only `tinbox_exec` commands (e.g. `ps`, `ss -tlnp`, `df -h`, `env`) to verify internals.\n\
                 5. Report root cause and minimal fix options.\n\n\
                 Safety guardrail: do NOT call `tinbox_container_control(action=\"remove\")` or `tinbox_compose_down` without explicit user confirmation."
            );
            Ok(json!({
                "description": "Non-destructive step-by-step triage for a tinbox container.",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": text }
                }]
            }))
        }
        "deploy-compose" => {
            let file = required_arg(args, "file", name)?;
            let project_clause = optional_arg(args, "project")
                .map(|p| format!(" with project name '{p}'"))
                .unwrap_or_default();
            let text = format!(
                "Deploy and verify the Compose stack from '{file}'{project_clause} on tinbox:\n\n\
                 1. Call `tinbox_vm_status` to confirm the Shared OpenVMM VM is reachable.\n\
                 2. Call `tinbox_compose_ps` to check for existing stacks or naming/port conflicts.\n\
                 3. Call `tinbox_compose_up` pointing to `{file}` (missing images auto-pull automatically).\n\
                 4. Call `tinbox_compose_ps` again and fetch recent `tinbox_logs` for each started service.\n\
                 5. Summarize running services, exposed host ports, and any startup warnings."
            );
            Ok(json!({
                "description": "Deploy and verify a Docker Compose stack on tinbox.",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": text }
                }]
            }))
        }
        "vm-health-check" => Ok(json!({
            "description": "Read-only health audit of the tinbox Shared VM and local store.",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": "Run a read-only health audit of tinbox:\n\n\
                             1. Read MCP resources `tinbox://status`, `tinbox://containers`, `tinbox://images`, and `tinbox://stacks`.\n\
                             2. Summarize Shared VM state, vCPUs, host/guest memory usage, and idle shutdown timer.\n\
                             3. Flag any exited/unhealthy containers, unused cached EROFS images, or unexpected open ports.\n\
                             4. Suggest safe cleanup or tuning actions without mutating any state."
                }
            }]
        })),
        "choose-isolation-mode" => {
            let workload = required_arg(args, "workload", name)?;
            let text = format!(
                "Recommend the right tinbox execution mode for this workload: {workload}\n\n\
                 Compare the two options concisely:\n\
                 - **Shared OpenVMM VM (default)**: single shared Linux kernel with namespaces + cgroups inside an OpenVMM VM. Best for daily dev stacks, CI services, multi-container apps (Linux `br0/veth` up to 12.88 GiB/s peak, ~139 MB host RAM for 5 containers, dynamic `-p`).\n\
                 - **Isolated microVM (`--isolate` on `--backend whpx` or `openvmm`)**: dedicated kernel and hypervisor boundary per container. Best for untrusted code, custom kernel testing, or instant CoW VM snapshots (`ttrpc`).\n\n\
                 Conclude with one clear recommendation and the exact `tinbox run` command (or `tinbox_run` MCP arguments)."
            );
            Ok(json!({
                "description": "Recommend Shared OpenVMM VM vs --isolate microVM.",
                "messages": [{
                    "role": "user",
                    "content": { "type": "text", "text": text }
                }]
            }))
        }
        other => Err(format!("Unknown prompt: '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn exposes_4_unique_valid_prompts() {
        let defs = prompt_definitions();
        let arr = defs.as_array().unwrap();
        assert_eq!(arr.len(), 4);
        let mut names = HashSet::new();
        for p in arr {
            let name = p["name"].as_str().unwrap();
            assert!(names.insert(name), "duplicate prompt name {name}");
            assert!(!p["description"].as_str().unwrap().is_empty());
            assert!(p["arguments"].is_array());
        }
    }

    #[test]
    fn gets_each_prompt_and_validates_arguments() {
        assert!(get_prompt(
            "debug-container",
            &json!({ "container": "api", "symptom": "502 error" })
        )
        .unwrap()["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("502 error"));
        assert!(get_prompt("deploy-compose", &json!({ "file": "compose.yaml" })).is_ok());
        assert!(get_prompt("vm-health-check", &json!({})).is_ok());
        assert!(get_prompt(
            "choose-isolation-mode",
            &json!({ "workload": "untrusted plugin runner" })
        )
        .is_ok());

        assert!(get_prompt("debug-container", &json!({})).is_err());
        assert!(get_prompt("deploy-compose", &json!({ "file": "  " })).is_err());
        assert!(get_prompt("choose-isolation-mode", &json!({})).is_err());
        assert!(get_prompt("no-such-prompt", &json!({})).is_err());
    }
}
