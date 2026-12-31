//! Pure-Rust standard Model Context Protocol (MCP) stdio JSON-RPC 2.0 server.
//! Compatible with Antigravity, Cursor, Claude Desktop, Claude Code, VS Code, Windsurf, and Codex.

pub mod handlers;
pub mod prompts;
pub mod sandbox_handlers;
pub mod schema;

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{json, Value};

use crate::oci::store::ImageStore;

const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2025-03-26", "2024-11-05"];

/// CLI entrypoint for `tinbox mcp [--engine-root <dir>] [--print-config] [--help]`.
pub fn cmd_mcp(args: &[String]) -> ExitCode {
    let mut engine_root: Option<PathBuf> = None;
    let mut print_config = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_mcp_help();
                return ExitCode::SUCCESS;
            }
            "--print-config" => {
                print_config = true;
                i += 1;
            }
            "--engine-root" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("Error: missing path after --engine-root");
                    return ExitCode::from(2);
                };
                engine_root = Some(PathBuf::from(val));
                i += 2;
            }
            other => {
                eprintln!("Unknown argument for `tinbox mcp`: '{other}'");
                print_mcp_help();
                return ExitCode::from(2);
            }
        }
    }

    let root = engine_root.unwrap_or_else(ImageStore::default_engine_root);
    if print_config {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "tinbox".to_owned());
        let cfg = json!({
            "mcpServers": {
                "tinbox": {
                    "command": exe,
                    "args": ["mcp", "--engine-root", root.to_string_lossy()]
                }
            }
        });
        match serde_json::to_string_pretty(&cfg) {
            Ok(s) => {
                println!("{s}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let lock_in = stdin.lock();
    let lock_out = stdout.lock();
    match serve_stdio(lock_in, lock_out, &root) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tinbox mcp error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_mcp_help() {
    println!("tinbox mcp — Standard MCP stdio (JSON-RPC 2.0) server");
    println!();
    println!("USAGE:");
    println!("  tinbox mcp [--engine-root <dir>]   Start stdio MCP server");
    println!("  tinbox mcp --print-config          Print standard mcpServers JSON snippet");
    println!("  tinbox mcp --help                  Show this help message");
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> Result<(), String> {
    let encoded =
        serde_json::to_string(value).map_err(|e| format!("Failed encoding JSON-RPC: {e}"))?;
    writer
        .write_all(encoded.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|e| format!("Failed writing JSON-RPC response: {e}"))
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_err(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn handle_request(engine_root: &Path, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    let params = msg.get("params").unwrap_or(&Value::Null);

    // Notifications omit `id` and expect zero response frame.
    let req_id = id?;

    let Some(method_name) = method else {
        return Some(jsonrpc_err(
            req_id,
            -32600,
            "Invalid Request: missing method",
        ));
    };

    match method_name {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = requested
                .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(DEFAULT_PROTOCOL_VERSION);
            Some(jsonrpc_ok(
                req_id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false },
                        "prompts": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "tinbox",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "Tinbox is a native Windows microVM container engine (Shared OpenVMM VM + isolated microVMs). Use tinbox_ps, tinbox_run, tinbox_exec, tinbox_logs, tinbox_images, tinbox_search_images, tinbox_sandbox_list, tinbox_sandbox_run, and tinbox_compose_* to inspect and manage containers and AI sandboxes. Built-in MCP workflow prompts (debug-container, deploy-compose, vm-health-check, choose-isolation-mode) and the companion Agent Skill (skills/tinbox/SKILL.md) document safe operating procedures."
                }),
            ))
        }
        "ping" => Some(jsonrpc_ok(req_id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            req_id,
            json!({ "tools": schema::tool_definitions() }),
        )),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_err(
                    req_id,
                    -32602,
                    "Invalid params: missing tool name",
                ));
            };
            let tool_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match handlers::dispatch_tool(engine_root, name, &tool_args) {
                Ok(payload) => {
                    let text = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string());
                    Some(jsonrpc_ok(
                        req_id,
                        json!({
                            "content": [{ "type": "text", "text": text }],
                            "isError": false
                        }),
                    ))
                }
                Err(err) => Some(jsonrpc_ok(
                    req_id,
                    json!({
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }),
                )),
            }
        }
        "resources/list" => Some(jsonrpc_ok(
            req_id,
            json!({ "resources": schema::resource_definitions() }),
        )),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(jsonrpc_err(req_id, -32602, "Invalid params: missing uri"));
            };
            match handlers::read_resource(engine_root, uri) {
                Ok(payload) => {
                    let text = serde_json::to_string_pretty(&payload)
                        .unwrap_or_else(|_| payload.to_string());
                    Some(jsonrpc_ok(
                        req_id,
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "application/json",
                                "text": text
                            }]
                        }),
                    ))
                }
                Err(err) => Some(jsonrpc_err(req_id, -32002, &err)),
            }
        }
        "prompts/list" => Some(jsonrpc_ok(
            req_id,
            json!({ "prompts": prompts::prompt_definitions() }),
        )),
        "prompts/get" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_err(
                    req_id,
                    -32602,
                    "Invalid params: missing prompt name",
                ));
            };
            let prompt_args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match prompts::get_prompt(name, &prompt_args) {
                Ok(payload) => Some(jsonrpc_ok(req_id, payload)),
                Err(err) => Some(jsonrpc_err(req_id, -32602, &err)),
            }
        }
        other => Some(jsonrpc_err(
            req_id,
            -32601,
            &format!("Method not found: '{other}'"),
        )),
    }
}

/// Runs the newline-delimited JSON-RPC 2.0 MCP loop until EOF.
pub fn serve_stdio<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    engine_root: &Path,
) -> Result<(), String> {
    for line_res in reader.lines() {
        let line = line_res.map_err(|e| format!("Failed reading stdin: {e}"))?;
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_request(engine_root, &msg),
            Err(err) => Some(jsonrpc_err(
                Value::Null,
                -32700,
                &format!("Parse error: {err}"),
            )),
        };
        if let Some(resp) = response {
            write_json_line(&mut writer, &resp)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn handles_mcp_lifecycle_notifications_and_errors() {
        let root = std::env::temp_dir().join(format!("tinbox_mcp_srv_{}", std::process::id()));
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"resources/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"resources/read\",\"params\":{\"uri\":\"tinbox://images\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"prompts/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"prompts/get\",\"params\":{\"name\":\"debug-container\",\"arguments\":{\"container\":\"api\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"prompts/get\",\"params\":{\"name\":\"vm-health-check\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"prompts/get\",\"params\":{\"name\":\"debug-container\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":10,\"method\":\"unknown/method\"}\n",
            "{not-valid-json\n",
        );
        let mut out = Vec::new();
        serve_stdio(Cursor::new(input.as_bytes()), &mut out, &root).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // 11 responses: notification and blank line emit zero frames.
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[0]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(lines[0]["result"]["serverInfo"]["name"], "tinbox");
        assert_eq!(
            lines[0]["result"]["capabilities"]["prompts"]["listChanged"],
            false
        );
        assert_eq!(lines[1]["id"], 2);
        assert_eq!(lines[2]["result"]["tools"].as_array().unwrap().len(), 17);
        assert_eq!(lines[3]["result"]["resources"].as_array().unwrap().len(), 5);
        assert_eq!(lines[4]["result"]["contents"][0]["uri"], "tinbox://images");
        assert_eq!(lines[5]["result"]["prompts"].as_array().unwrap().len(), 4);
        assert!(lines[6]["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("api"));
        assert!(lines[7]["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("tinbox://status"));
        assert_eq!(lines[8]["error"]["code"], -32602);
        assert_eq!(lines[9]["error"]["code"], -32601);
        assert_eq!(lines[10]["error"]["code"], -32700);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
