# Model Context Protocol (MCP) Server Guide

`tinbox` includes a pure-Rust, zero-extra-dependency **MCP stdio server** (`tinbox mcp`) speaking newline-delimited JSON-RPC 2.0. It supports protocol versions **`2025-03-26`** and **`2024-11-05`**, and works out of the box with **Antigravity**, **Cursor**, **Claude Desktop**, **Claude Code**, **VS Code**, **Windsurf**, and **Codex**.

Implementation: [src/mcp/mod.rs](../src/mcp/mod.rs), [src/mcp/schema.rs](../src/mcp/schema.rs), [src/mcp/prompts.rs](../src/mcp/prompts.rs), [src/mcp/handlers.rs](../src/mcp/handlers.rs).

---

## Quick Setup

Generate a ready-to-paste `mcpServers` JSON block pointing to your installed `tinbox.exe` and engine root:

```powershell
.\target\release\tinbox.exe mcp --print-config
```

Example output:

```json
{
  "mcpServers": {
    "tinbox": {
      "command": "D:\\path\\to\\tinbox.exe",
      "args": ["mcp", "--engine-root", "D:\\path\\to\\tinbox"]
    }
  }
}
```

### Client Configuration Locations

| Client | Config File / Entry Point |
|---|---|
| **Antigravity** | `~/.gemini/antigravity/mcp_config.json` (`mcpServers.tinbox`) |
| **Cursor** | `.cursor/mcp.json` or global Cursor MCP settings (`mcpServers.tinbox`) |
| **Claude Desktop** | `%APPDATA%\Claude\claude_desktop_config.json` (`mcpServers.tinbox`) |
| **Claude Code** | `claude mcp add tinbox -- tinbox mcp --engine-root <dir>` |
| **VS Code (Copilot)** | `.vscode/mcp.json` (`servers.tinbox`) |
| **Windsurf** | `~/.codeium/windsurf/mcp_config.json` (`mcpServers.tinbox`) |
| **Codex CLI** | `~/.codex/config.toml` (`[mcp_servers.tinbox]`) |

> **PowerShell Tip**: `tinbox mcp` strips a leading UTF-8 BOM (`\u{feff}`) on stdin so piped JSON-RPC commands from Windows PowerShell 5.1 parse cleanly without `-32700` errors.

---

## Exposed Tools (14)

All tool schemas enforce `"additionalProperties": false` and expose standard MCP safety annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).

| Tool | Required Args | Optional Args | Hints | Description |
|---|---|---|---|---|
| `tinbox_vm_status` | — | — | `readOnly`, `idempotent` | Get Shared OpenVMM VM status (state, memory, vCPUs, idle timer, kernel). |
| `tinbox_ps` | — | `all` | `readOnly`, `idempotent` | List containers across Shared VM and isolated standalone microVMs. |
| `tinbox_logs` | `container` | `tail` (1–2000) | `readOnly`, `idempotent` | Fetch recent stdout/stderr logs for a container by ID or name. |
| `tinbox_images` | — | — | `readOnly`, `idempotent` | List locally cached OCI images compiled into EROFS rootfs files. |
| `tinbox_search_images` | `query` | `registry` (`docker.io`\|`quay.io`), `limit` (1–25) | `readOnly`, `idempotent`, `openWorld` | Search public OCI registries for container images. |
| `tinbox_list_tags` | `image` | `limit` (1–50) | `readOnly`, `idempotent`, `openWorld` | List available tags for an image via standard OCI Distribution v2. |
| `tinbox_compose_ps` | — | `project` | `readOnly`, `idempotent` | List deployed Compose stacks or services in a project. |
| `tinbox_vm_control` | `action` (`start`\|`stop`\|`restart`) | — | mutating | Start, stop, or restart the persistent Shared OpenVMM Linux VM. |
| `tinbox_pull` | `image` | `rebuild` | mutating, `openWorld` | Pull an OCI image from a registry and compile its EROFS rootfs. |
| `tinbox_run` | `image` | `name`, `cmd`, `ports`, `env`, `volumes`, `workdir`, `detach`, `auto_remove`, `isolate` | mutating, `openWorld` | Run a container in the Shared VM (or `--isolate` microVM). Auto-pulls missing images. |
| `tinbox_exec` | `container`, `cmd` | `workdir`, `env` | mutating | Execute a non-interactive command inside a running container. |
| `tinbox_container_control` | `container`, `action` (`stop`\|`remove`) | `force` | `destructive` | Stop or remove a container by ID or name. |
| `tinbox_compose_up` | `file` | `project` | mutating, `openWorld` | Deploy a Docker Compose stack from a local `compose.yaml`. |
| `tinbox_compose_down` | `project` | — | `destructive` | Stop and remove all containers in a deployed Compose stack. |

---

## Exposed Resources (4, Read-Only)

| URI | Name | MIME Type | Description |
|---|---|---|---|
| `tinbox://status` | Shared VM Status | `application/json` | Live Shared OpenVMM VM status (state, memory, vCPUs, idle timer). |
| `tinbox://containers` | Containers | `application/json` | All containers across Shared VM and isolated microVMs. |
| `tinbox://images` | Local EROFS Images | `application/json` | Locally cached OCI images compiled into EROFS rootfs files. |
| `tinbox://stacks` | Compose Stacks | `application/json` | Deployed Compose stacks tracked in the engine store. |

---

## Exposed Prompts (4)

Built-in MCP workflow prompts (`prompts/list`, `prompts/get`) work even in clients that do not load `SKILL.md` files (such as Claude Desktop):

| Prompt | Required Args | Optional Args | Description |
|---|---|---|---|
| `debug-container` | `container` | `symptom` | Non-destructive triage (`vm_status` → `ps` → `logs` → read-only `exec`). |
| `deploy-compose` | `file` | `project` | Verify VM/conflicts, deploy `compose.yaml`, confirm service status and logs. |
| `vm-health-check` | — | — | Read-only audit across `tinbox://status`, `containers`, `images`, and `stacks`. |
| `choose-isolation-mode` | `workload` | — | Compare Shared OpenVMM VM (default) vs `--isolate` standalone microVM. |

---

## Official Agent Skill (`skills/tinbox/SKILL.md`)

To give AI coding agents consistent operational judgment alongside MCP tools, pair `tinbox mcp` with the bundled [skills/tinbox/SKILL.md](../skills/tinbox/SKILL.md):

| Client | Where to Place / Link `SKILL.md` |
|---|---|
| **Antigravity** | `~/.gemini/config/skills/tinbox/SKILL.md` (or workspace `.agents/skills/tinbox/SKILL.md`) |
| **Claude Code** | `~/.claude/skills/tinbox/SKILL.md` (or project `.claude/skills/tinbox/SKILL.md`) |
| **Cursor** | `.cursor/rules/` or project skills directory |
| **Codex CLI** | `~/.codex/skills/tinbox/SKILL.md` |

The skill covers Shared VM vs `--isolate` selection, non-destructive debugging order, Compose verification, local registry auth safety (no secrets in chat), and cleanup hygiene.

---

## Measured Overhead (Release Build)

| Operation | Latency |
|---|---:|
| `initialize` handshake | **7.13 ms** |
| `tools/list` (14 tool schemas) | **0.37 ms** |
| `tinbox_ps` | **2.34 ms** |
| `tinbox_exec` (`echo` inside Shared VM) | **35.25 ms** |

---

## Manual Smoke Test

```powershell
@(
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"smoke","version":"1.0"}}}',
  '{"jsonrpc":"2.0","method":"notifications/initialized"}',
  '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}',
  '{"jsonrpc":"2.0","id":3,"method":"resources/list","params":{}}',
  '{"jsonrpc":"2.0","id":4,"method":"prompts/list","params":{}}',
  '{"jsonrpc":"2.0","id":5,"method":"prompts/get","params":{"name":"debug-container","arguments":{"container":"demo"}}}'
) | .\target\release\tinbox.exe mcp
```
