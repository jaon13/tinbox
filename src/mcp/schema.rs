//! Standard Model Context Protocol (MCP `2025-03-26`) tool and resource definitions.

use serde_json::{json, Value};

fn tool_annotations(
    read_only: bool,
    destructive: bool,
    idempotent: bool,
    open_world: bool,
) -> Value {
    json!({
        "readOnlyHint": read_only,
        "destructiveHint": destructive,
        "idempotentHint": idempotent,
        "openWorldHint": open_world
    })
}

fn tool_def(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    annotations: Value,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        },
        "annotations": annotations
    })
}

/// Returns the 17 standard MCP tool definitions exposed by `tinbox mcp`.
#[must_use]
pub fn tool_definitions() -> Value {
    json!([
        tool_def(
            "tinbox_vm_status",
            "Get the status of the Shared OpenVMM Linux VM (state, memory, vCPUs, idle timer, kernel).",
            json!({}),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_gpu_status",
            "Get CUDA GPU-PV host readiness, TinboxGpuBroker status, and running GPU VM state without starting the VM.",
            json!({}),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_ps",
            "List containers across both the Shared VM and isolated standalone microVMs.",
            json!({
                "all": {
                    "type": "boolean",
                    "description": "Include stopped/exited containers (default: false)."
                }
            }),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_logs",
            "Fetch recent stdout/stderr logs for a container by ID or name.",
            json!({
                "container": {
                    "type": "string",
                    "description": "Container ID, unique ID prefix, or exact name."
                },
                "tail": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 2000,
                    "description": "Number of trailing log lines to return (default: 100)."
                }
            }),
            &["container"],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_images",
            "List locally cached OCI images compiled into EROFS rootfs files.",
            json!({}),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_search_images",
            "Search public OCI registries (docker.io or quay.io) for container images.",
            json!({
                "query": {
                    "type": "string",
                    "description": "Search keyword such as nginx, postgres, redis, or etcd."
                },
                "registry": {
                    "type": "string",
                    "enum": ["docker.io", "quay.io"],
                    "description": "Target registry to search (default: docker.io)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 25,
                    "description": "Maximum number of results (default: 10)."
                }
            }),
            &["query"],
            tool_annotations(true, false, true, true),
        ),
        tool_def(
            "tinbox_list_tags",
            "List available tags for an image via standard OCI Distribution v2.",
            json!({
                "image": {
                    "type": "string",
                    "description": "Repository or image reference, e.g. nginx, library/alpine, quay.io/coreos/etcd."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "description": "Maximum number of tags returned (default: 20)."
                }
            }),
            &["image"],
            tool_annotations(true, false, true, true),
        ),
        tool_def(
            "tinbox_compose_ps",
            "List deployed Compose stacks, or services inside a specific Compose project.",
            json!({
                "project": {
                    "type": "string",
                    "description": "Optional Compose project name. Omit to list all stacks."
                }
            }),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_vm_control",
            "Start, stop, or restart the persistent Shared OpenVMM Linux VM.",
            json!({
                "action": {
                    "type": "string",
                    "enum": ["start", "stop", "restart"],
                    "description": "Lifecycle action to perform on the Shared VM."
                }
            }),
            &["action"],
            tool_annotations(false, false, false, false),
        ),
        tool_def(
            "tinbox_pull",
            "Pull an OCI image from a registry and compile its EROFS rootfs locally.",
            json!({
                "image": {
                    "type": "string",
                    "description": "Image reference such as alpine:latest or ghcr.io/org/app:tag."
                },
                "rebuild": {
                    "type": "boolean",
                    "description": "Force re-pull and EROFS rebuild even if cached locally."
                }
            }),
            &["image"],
            tool_annotations(false, false, false, true),
        ),
        tool_def(
            "tinbox_run",
            "Run a container in the Shared VM (or isolated microVM). Auto-pulls missing images.",
            json!({
                "image": {
                    "type": "string",
                    "description": "Container image reference (e.g. alpine:latest)."
                },
                "name": {
                    "type": "string",
                    "description": "Optional container name."
                },
                "cmd": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional command argv executed inside the container."
                },
                "ports": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Port forward specs like [\"18090:80\"]."
                },
                "env": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Environment variables like [\"KEY=VAL\"]."
                },
                "volumes": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Volume or bind mount specs like [\"D:\\\\data:/data\"]."
                },
                "workdir": {
                    "type": "string",
                    "description": "Optional container working directory."
                },
                "detach": {
                    "type": "boolean",
                    "description": "Run in background and return container ID (default: false)."
                },
                "auto_remove": {
                    "type": "boolean",
                    "description": "Remove container on exit when not detached (default: true when !detach)."
                },
                "isolate": {
                    "type": "boolean",
                    "description": "Run in a dedicated isolated microVM instead of the Shared VM (default: false)."
                },
                "gpu": {
                    "type": "boolean",
                    "description": "Run inside the HCS GPU-PV UtilityVM with CUDA passthrough (--gpu, default: false)."
                }
            }),
            &["image"],
            tool_annotations(false, false, false, true),
        ),
        tool_def(
            "tinbox_exec",
            "Execute a non-interactive command inside a running container.",
            json!({
                "container": {
                    "type": "string",
                    "description": "Target container ID or name."
                },
                "cmd": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "description": "Command argv to run (e.g. [\"uname\", \"-a\"])."
                },
                "workdir": {
                    "type": "string",
                    "description": "Optional working directory inside the container."
                },
                "env": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional environment variables like [\"KEY=VAL\"]."
                }
            }),
            &["container", "cmd"],
            tool_annotations(false, false, false, false),
        ),
        tool_def(
            "tinbox_container_control",
            "Stop or remove a container by ID or name.",
            json!({
                "container": {
                    "type": "string",
                    "description": "Container ID, unique prefix, or exact name."
                },
                "action": {
                    "type": "string",
                    "enum": ["stop", "remove"],
                    "description": "Action to perform on the container."
                },
                "force": {
                    "type": "boolean",
                    "description": "Force removal if still running (only for action='remove')."
                }
            }),
            &["container", "action"],
            tool_annotations(false, true, false, false),
        ),
        tool_def(
            "tinbox_compose_up",
            "Deploy a Docker Compose stack from a local compose.yaml file.",
            json!({
                "file": {
                    "type": "string",
                    "description": "Path to compose.yaml file."
                },
                "project": {
                    "type": "string",
                    "description": "Optional Compose project name."
                }
            }),
            &["file"],
            tool_annotations(false, false, false, true),
        ),
        tool_def(
            "tinbox_compose_down",
            "Stop and remove all containers in a deployed Compose stack.",
            json!({
                "project": {
                    "type": "string",
                    "description": "Compose project name to tear down."
                }
            }),
            &["project"],
            tool_annotations(false, true, false, false),
        ),
        tool_def(
            "tinbox_sandbox_list",
            "List warmed AI code-execution sandbox templates under .cache/sandboxes without cold-starting any VM.",
            json!({}),
            &[],
            tool_annotations(true, false, true, false),
        ),
        tool_def(
            "tinbox_sandbox_run",
            "Execute an isolated ephemeral command in a warmed sandbox snapshot template or OCI image with strict timeout enforcement.",
            json!({
                "target": {
                    "type": "string",
                    "description": "Warmed sandbox template name or OCI image reference."
                },
                "cmd": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Command argv executed inside the sandbox."
                },
                "network": {
                    "type": "string",
                    "enum": ["none", "nat"],
                    "description": "Network policy: 'none' (default, air-gapped isolated microVM) or 'nat'."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 500,
                    "maximum": 300000,
                    "description": "Hard wall-clock timeout in milliseconds (default: 30000)."
                },
                "ro_mounts": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional read-only bind mounts like [\"D:\\\\src:/work\"]."
                },
                "isolate": {
                    "type": "boolean",
                    "description": "Force dedicated isolated microVM (default: false; always true when network='none')."
                }
            }),
            &["target"],
            tool_annotations(false, false, false, true),
        ),
    ])
}

/// Returns the 5 read-only MCP resource definitions exposed by `tinbox mcp`.
#[must_use]
pub fn resource_definitions() -> Value {
    json!([
        {
            "uri": "tinbox://status",
            "name": "Shared VM Status",
            "description": "Live Shared OpenVMM VM status (state, memory, vCPUs, idle timer).",
            "mimeType": "application/json"
        },
        {
            "uri": "tinbox://gpu",
            "name": "GPU-PV Status",
            "description": "CUDA GPU-PV host readiness, TinboxGpuBroker state, and running GPU VM info.",
            "mimeType": "application/json"
        },
        {
            "uri": "tinbox://containers",
            "name": "Containers",
            "description": "All containers across Shared VM and isolated microVMs.",
            "mimeType": "application/json"
        },
        {
            "uri": "tinbox://images",
            "name": "Local EROFS Images",
            "description": "Locally cached OCI images compiled into EROFS rootfs files.",
            "mimeType": "application/json"
        },
        {
            "uri": "tinbox://stacks",
            "name": "Compose Stacks",
            "description": "Deployed Compose stacks tracked in the engine store.",
            "mimeType": "application/json"
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn exposes_17_unique_valid_tools_and_5_resources() {
        let tools = tool_definitions();
        let arr = tools.as_array().unwrap();
        assert_eq!(arr.len(), 17);
        let mut names = HashSet::new();
        for tool in arr {
            let name = tool["name"].as_str().unwrap();
            assert!(names.insert(name), "duplicate tool name {name}");
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert!(tool["annotations"]["readOnlyHint"].is_boolean());
        }
        assert!(names.contains("tinbox_gpu_status"));
        assert!(names.contains("tinbox_sandbox_list"));
        assert!(names.contains("tinbox_sandbox_run"));
        let run_tool = arr.iter().find(|t| t["name"] == "tinbox_run").unwrap();
        assert_eq!(
            run_tool["inputSchema"]["properties"]["gpu"]["type"],
            "boolean"
        );
        let sbx_list = arr
            .iter()
            .find(|t| t["name"] == "tinbox_sandbox_list")
            .unwrap();
        assert_eq!(sbx_list["annotations"]["readOnlyHint"], true);
        assert_eq!(sbx_list["annotations"]["idempotentHint"], true);
        let sbx_run = arr
            .iter()
            .find(|t| t["name"] == "tinbox_sandbox_run")
            .unwrap();
        assert_eq!(sbx_run["annotations"]["readOnlyHint"], false);
        assert_eq!(
            sbx_run["inputSchema"]["properties"]["network"]["enum"],
            json!(["none", "nat"])
        );
        assert_eq!(sbx_run["inputSchema"]["required"], json!(["target"]));

        let resources = resource_definitions();
        let res_arr = resources.as_array().unwrap();
        assert_eq!(res_arr.len(), 5);
        assert!(res_arr.iter().any(|r| r["uri"] == "tinbox://gpu"));
    }
}
