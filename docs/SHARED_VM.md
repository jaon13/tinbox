# Shared OpenVMM VM Guide

Starting in `v0.3.0`, `tinbox` uses a persistent **Shared OpenVMM VM** as the default container execution model — combining Docker-like low RAM footprint and fast container-to-container networking with a native Windows hypervisor boundary (`WHPX` via Microsoft `OpenVMM`).

When strict per-container kernel isolation or CoW VM snapshots are needed, pass `--isolate` to launch a standalone microVM on `--backend whpx` or `--backend openvmm`.

---

## Architecture Overview

```text
Windows Host
├── tinbox CLI / tinbox-ui / tinbox mcp / Docker Pipe API
│       │
│       └── \\.\pipe\tinbox_shared_vm  (DaemonRequest / DaemonResponse)
│               │
│               └── tinbox __vm-daemon  (SingleInstanceGuard mutex)
│                       │
│                       ├── DynamicPortManager (host -p listeners)
│                       └── Hybrid AF_UNIX vsock (%TEMP%\tinbox_svm_vsock)
│                               │
OpenVMM Linux Guest (vmlinux-openvmm-v2.elf, external GPL-2.0-only)
└── tinbox-guestd (static musl)
        ├── Linux bridge br0 + per-container veth pairs
        ├── Isolated Linux namespaces + EROFS / OverlayFS rootfs
        └── Persistent volume & bind mount forwarding
```

### Key Components

| Component | Role |
|---|---|
| `tinbox __vm-daemon` | Host-side daemon owning the OpenVMM VM lifecycle, `DynamicPortManager`, and RPC multiplexing. Protected against duplicate cold-start races by the Win32 Named Mutex `Local\TinboxSharedVmDaemonSingleInstance` (`src/win_pipe.rs`). |
| `\\.\pipe\tinbox_shared_vm` | Named pipe accepting `DaemonRequest` (`Status`, `StopVm`, `ListPorts`, `Guest`) from CLI, GUI, MCP, and Docker API handlers. |
| `tinbox-guestd` | Static musl guest daemon bundled inside the Shared VM rootfs EROFS. Creates containers, attaches `veth` interfaces to `br0`, runs `exec`, streams logs, and enforces lifecycle cleanup. |
| `vmlinux-openvmm-v2.elf` | External Linux guest kernel configured for OpenVMM Shared VM (`tinbox-kernels` `r2`, Ed25519 + SHA-256 verified). |

---

## Shared VM vs `--isolate`

| Property | Shared OpenVMM VM (default) | Isolated MicroVM (`--isolate`) |
|---|---|---|
| Kernel sharing | Shared Linux kernel across containers | Dedicated Linux kernel per container |
| Isolation boundary | Linux namespaces + cgroups + VM boundary | Full hypervisor boundary per container |
| Memory for 5 containers | **139.34 MB** total host RAM | Multiplied per VM instance |
| Container↔Container networking | Linux `br0/veth` (**12.88 GiB/s** peak) | User-space mesh relay / `AF_UNIX` |
| Dynamic `-p` host forwarding | Handled by `DynamicPortManager` | Per-VM forward rule |
| CoW VM snapshots (`ttrpc`) | Use `--isolate` | Supported (`WHPX` & `OpenVMM`) |
| Best suited for | Daily dev stacks, CI services, multi-container apps | Untrusted workloads, custom kernels, instant snapshot templates |

---

## Lifecycle & CLI Usage

```powershell
# Check Shared VM status (JSON supported)
tinbox vm status
tinbox vm status --json

# Explicitly start, restart, or stop the Shared VM
tinbox vm start
tinbox vm restart
tinbox vm stop

# Run a container inside the Shared VM (auto-starts VM & auto-pulls missing images)
tinbox run -d --name api -p 18090:8080 alpine:latest -- sh -c "sleep 300"

# Run a container in a dedicated isolated microVM
tinbox run --rm --isolate --backend whpx alpine:latest -- echo "isolated whpx"
tinbox run --rm --isolate --backend openvmm --cpus 2 alpine:latest -- nproc
```

The Shared VM tracks an idle timer (`idle_secs` / `idle_shutdown_secs`) and automatically powers down when idle with zero running containers. `tinbox vm stop` tears down the VM cleanly in **~12.5 ms**.

---

## Benchmarks vs WSL2 (`6.18.58.1`)

Measured on Windows 11 at idle host CPU (`3% → 12%`) using `target\release\tinbox.exe`:

| Benchmark | `tinbox v0.3.0` (Shared VM) | WSL2 (`6.18.58.1`) |
|---|---:|---:|
| Guest loopback `lo` 64 MiB (peak / med) | **14,380.7 / 12,030.5 MiB/s** | — |
| Guest loopback `lo` 256 MiB (peak / med) | **13,278.0 / 12,817.1 MiB/s** | — |
| Container↔Container `br0/veth` 64 MiB (10×) | **12,883.2 / 10,796.9 MiB/s** | 9,894.5 / 8,724.0 MiB/s |
| Container↔Container `br0/veth` 256 MiB (10×) | **11,851.0 / 10,029.6 MiB/s** | 9,847.1 / 9,527.4 MiB/s |
| Container↔Container `br0/veth` RTT (`p50` / `p95`) | **0.040 / 0.138 ms** | 0.045 / 0.128 ms |
| Host dynamic `-p` 64 MiB (5×) | **379.2 / 343.3 MiB/s** | 265.0 / 250.0 MiB/s |
| 5 running containers total host RAM | **139.34 MB** (guest `74/2048 MiB`) | WSL2 VM |
| `exec` (`echo`, 10×) | **18.5 ms avg** (`18.1 ms` med) | — |
| `tinbox vm stop` | **12.5 ms** | — |
