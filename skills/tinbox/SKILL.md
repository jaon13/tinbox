---
name: tinbox
description: Operate the native Windows tinbox microVM container engine safely via MCP tools, read-only resources, MCP prompts, or CLI. Use when running, inspecting, debugging, or tearing down containers, GPU-PV CUDA containers, Compose stacks, OCI images, or the Shared OpenVMM VM on Windows.
---

# tinbox Operating Skill

Companion Agent Skill for the `tinbox` MCP stdio server (`tinbox mcp`), compatible with **Antigravity**, **Claude Code**, **Cursor**, and **Codex**.

## 1. Quick Decision Matrix: Shared VM vs GPU-PV vs `--isolate`

| Scenario | Recommended Mode | Reason |
|---|---|---|
| Daily dev stacks, CI services, databases, multi-container apps | **Shared OpenVMM VM** (default, `isolate: false`, `gpu: false`) | Single Linux kernel, `br0/veth` bridge (up to `12.88 GiB/s` peak), `~139 MB` total host RAM for 5 containers, dynamic `-p` host forwarding. |
| CUDA / ML / GPU-accelerated workloads | **GPU-PV UtilityVM** (`gpu: true` / `--gpu` / `--gpus all`) | Persistent Windows HCS UtilityVM managed by optional `TinboxGpuBroker`, `/dev/dxg` + WSL libs, Plan9 `-v`, `AF_HYPERV` `-p`, and `1.8 GB/s` SCSI VHDX named volumes. Check readiness with `tinbox_gpu_status` first. |
| Untrusted workloads, custom kernel tests, CoW VM snapshots (`ttrpc`) | **Isolated microVM** (`isolate: true` / `--isolate --backend whpx\|openvmm`) | Dedicated Linux kernel and hypervisor boundary per container. |

Default to the Shared VM unless the workload needs CUDA GPU-PV (`gpu: true`) or the user explicitly asks for per-container kernel isolation or VM snapshots.

## 2. Standard Workflows

### A. Run & Auto-Pull
- Missing images auto-pull automatically on `tinbox_run` and `tinbox_compose_up` (`--pull missing` default).
- For short-lived verification commands, set `detach: false` and `auto_remove: true` (or `--rm`) so no stray containers remain.
- When searching public registries first, use `tinbox_search_images` (`docker.io` or `quay.io`) and `tinbox_list_tags` before pulling.

### B. Non-Destructive Container Debugging
Always follow this sequence (matches MCP prompt `debug-container`):
1. `tinbox_vm_status` — confirm the Shared OpenVMM VM is healthy.
2. `tinbox_ps` with `{"all": true}` — inspect exit codes, mode, and mapped host ports.
3. `tinbox_logs` with `{"container": "<id|name>", "tail": 200}` — inspect stdout/stderr before restarting or deleting.
4. Read-only `tinbox_exec` (e.g. `ps`, `ss -tlnp`, `df -h`) if the container is still running.
5. Report root cause and propose minimal fixes.

### C. Compose Stack Rollout & Verification
Matches MCP prompt `deploy-compose`:
1. `tinbox_vm_status` and `tinbox_compose_ps` (check for existing stack/port conflicts).
2. `tinbox_compose_up` pointing at the `compose.yaml` path.
3. `tinbox_compose_ps` + `tinbox_logs` to confirm every service came up cleanly.

### D. Registry Authentication
- Credentials live locally in `~/.tinbox/auth.json` (`TINBOX_AUTH_FILE` override), with **read-only** fallback to `~/.docker/config.json`.
- **Never** ask the user to paste registry passwords or PATs into chat. Instruct them to run `tinbox login <registry> -u <user> --password-stdin` locally or use **tinbox-ui → Settings → Registry**.

## 3. Safety Guardrails

- **Confirm destructive actions**: ask before calling `tinbox_container_control(action="remove")`, `tinbox_compose_down`, or force-stopping containers that may hold user data.
- **Prefer read-only resources for snapshots**: use `tinbox://status`, `tinbox://gpu`, `tinbox://containers`, `tinbox://images`, and `tinbox://stacks` for quick status audits (matches MCP prompt `vm-health-check`). Read-only probes (`tinbox_gpu_status`, `tinbox://gpu`, `tinbox_vm_status`, `tinbox://status`) never cold-start idle VMs.
- **Clean up temporary test containers**: remove throwaway smoke-test containers you created (leave pre-existing user containers untouched).
- **Avoid port conflicts**: check `tinbox_ps(all=true)` before binding host ports with `-p`.

## 4. Reference Summary

### Tools (17)
| Category | Tool Names |
|---|---|
| Read-only (`readOnlyHint: true`) | `tinbox_vm_status`, `tinbox_gpu_status`, `tinbox_ps`, `tinbox_logs`, `tinbox_images`, `tinbox_search_images`, `tinbox_list_tags`, `tinbox_compose_ps`, `tinbox_sandbox_list` |
| Mutating | `tinbox_vm_control`, `tinbox_pull`, `tinbox_run` (optional `gpu: true`), `tinbox_exec`, `tinbox_compose_up`, `tinbox_sandbox_run` |
| Destructive (`destructiveHint: true`) | `tinbox_container_control`, `tinbox_compose_down` |

### Read-Only Resources (5)
`tinbox://status` · `tinbox://gpu` · `tinbox://containers` · `tinbox://images` · `tinbox://stacks`

### Workflow Prompts (4)
`debug-container` · `deploy-compose` · `vm-health-check` · `choose-isolation-mode`
