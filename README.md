# tinbox

**Lightweight native Windows microVM container engine** — built in Rust on Windows Hypervisor Platform (`WHPX`), Microsoft `OpenVMM`, and Windows HCS (`computecore.dll`). Features a persistent **Shared OpenVMM VM** default (`br0/veth` faster than WSL2, **139 MB RAM** for 5 containers), optional-privilege **CUDA GPU-PV** (`--gpu` / `--gpus all`) with native-speed `libcuda.so.1` compute and **1.3–1.8 GB/s `fsync` SCSI VHDX** named volumes, **Windows on ARM64 Preview** (experimental / hardware-unverified), OCI Registry search & auto-pull, a pure-Rust `EROFS` image builder, a standard **MCP stdio server** (**15 tools · 5 resources · 4 prompts**), a Lazydocker-style TUI, and an OrbStack-style desktop GUI with Dark/Light themes and 5 languages.

Dual-licensed under **`MIT OR Apache-2.0`** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)) · **Windows 10/11 (x64 · ARM64 Preview)** · **MCP `2025-03-26`** · **[Official Site (GitHub Pages)](https://jaon13.github.io/tinbox/)** · **[Wiki (5 Languages)](https://github.com/jaon13/tinbox/wiki)**

<p align="center">
  <a href="https://youtu.be/TbDliL_o-EI">
    <img src="https://img.youtube.com/vi/TbDliL_o-EI/maxresdefault.jpg" width="720" alt="Watch tinbox 24s launch demo on YouTube" />
  </a>
  <br />
  <sub>🎬 <strong>24s Launch Teaser:</strong> <a href="https://youtu.be/TbDliL_o-EI"><strong>English</strong></a> · <a href="https://youtu.be/eE0p6ove6t8"><strong>한국어</strong></a></sub>
</p>

> **External Kernel Notice**: No `GPL-2.0-only` Linux kernel binary is bundled in this repository. `tinbox` runs Linux kernels across the hypervisor boundary as an external runtime dependency. See [External Runtime & License Boundary](#external-runtime--license-boundary) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## Architecture

```mermaid
flowchart LR
    CLI["tinbox CLI"] --> CORE["tinbox core (Rust)"]
    TUI["tinbox tui (ratatui)"] --> CORE
    GUI["tinbox-ui (egui/eframe)"] --> CORE
    MCP["tinbox mcp (JSON-RPC 2.0)"] --> CORE
    PIPE["Docker Pipe API v1.45"] --> CORE

    CORE --> OCI["OCI v2 Pull + Search + Auth<br/>Parallel zlib-rs EROFS Builder"]
    CORE --> SVM["Shared OpenVMM VM (default)<br/>\\.\pipe\tinbox_shared_vm"]
    CORE --> GPU["GPU-PV UtilityVM (--gpu / --gpus all)<br/>TinboxGpuBroker · \\.\pipe\tinbox_gpu_broker"]
    CORE --> ISO["Isolated MicroVM (--isolate)<br/>WHPX / OpenVMM"]

    SVM --> GUESTD["tinbox-guestd (musl) + Linux br0/veth<br/>vmlinux-openvmm-v2.elf (external)"]
    GPU --> GPUD["tinbox-guestd (musl) + /dev/dxg + SCSI VHDX<br/>dxgkrnl kernel (external) · HNS NAT/DHCPv4"]
    ISO --> INIT["whpx-ctr-init (musl)<br/>vmlinux-engine-v1 / openvmm-v1 (external)"]
```

- **Shared OpenVMM VM (default)**: boots one lightweight OpenVMM Linux VM managed by `tinbox __vm-daemon` (`SingleInstanceGuard` mutex prevents cold-start races). All containers share one Linux kernel with isolated namespaces, `br0/veth` bridge networking, dynamic `-p` host port forwards, and idle auto-stop. See [docs/SHARED_VM.md](docs/SHARED_VM.md).
- **GPU-PV UtilityVM (`--gpu` / `--gpus all`)**: runs CUDA workloads inside a persistent Windows HCS UtilityVM (`computecore.dll`) managed by the optional SID-secured `TinboxGpuBroker` Windows service (`\\.\pipe\tinbox_gpu_broker`), exposing `/dev/dxg`, `/usr/lib/wsl/lib` (+ packaged WSL overlay), `/usr/lib/wsl/drivers`, Plan9 `-v` bind mounts, `AF_HYPERV` `-p` port forwarding, and unprivileged **1.8 GB/s SCSI VHDX** named volumes. Normal `tinbox.exe` and `tinbox-ui.exe` stay strictly unprivileged.
- **Isolated MicroVM (`--isolate`)**: runs a dedicated per-container hypervisor sandbox on `--backend whpx` or `--backend openvmm` when strong kernel-level isolation or CoW VM snapshots are desired.

## Key Features

- **Optional-Privilege CUDA GPU-PV Runtime (`--gpu` / `--gpus all`, `v0.5.0`)**:
  - Persistent HCS UtilityVM (`computecore.dll`) managed by the optional SID-secured `TinboxGpuBroker` service (`tinbox gpu install-service`), exposing `/dev/dxg`, `/usr/lib/wsl/lib` (+ packaged WSL overlay), and `/usr/lib/wsl/drivers` inside containers with Plan9 `-v` bind mounts and `AF_HYPERV` `-p` port forwarding.
  - **Outbound HNS NAT/ICS + Pure-Rust DHCPv4**: automatic Windows HCN endpoint hot-attach (`HcsModifyComputeSystem`), deterministic FNV-1a fallback IP on `Default Switch` (`ICS`), RFC 2131 DHCPv4 DORA lease acquisition in `tinbox-guestd` with static cmdline fallback, and direct `eth0` fallback when legacy `iptable_nat` is absent.
  - **Incremental Log Streaming & Auto Idle Shutdown**: O(N) byte-offset chunked GPU log reads (`GetLogs.offset` / `Logs.next_offset`, up to 4 MiB per chunk), automatic idle UtilityVM shutdown (`shared_vm.idle_shutdown_secs`, overridable via `TINBOX_GPU_IDLE_SECS`; `0` disables), and dynamic idle memory resize up to 256 GiB unified memory (64-bit High MMIO window).
  - **Unified GPU Integration Across CLI, GUI, Compose & MCP**: `tinbox gpu <status|probe|stop-vm|fetch-kernel|install-service|uninstall-service>` plus GPU container merging in `ps`/`logs`/`inspect`/`exec`/`stop`/`rm`; Compose support for `gpu: true`, `gpus: all`, and `deploy.resources.reservations.devices`; a **GPU-PV (CUDA / HCS)** card under `Settings -> Engine` and `GPU` badges in `tinbox-ui`; and `tinbox_gpu_status`, `tinbox://gpu`, and `tinbox_run(gpu: true)` in MCP.
  - **Signed GPU-PV Kernel Fetch**: `tinbox gpu fetch-kernel` and `tinbox kernel fetch --profile gpu|gpu-x64|gpu-arm64` download Ed25519 + SHA-256 verified `dxgkrnl` + built-in `EROFS` kernels from `jaon13/tinbox-kernels`.
- **High-Speed HCS SCSI VHDX Named Volumes**:
  - Unprivileged `virtdisk.dll` dynamic 256 GiB `.vhdx` creation and hot-attach (up to 64 LUNs) with pure-Rust sparse `flex_bg` ext2 formatting and persistent `ext4` mounting — live-verified **`1.8 GB/s`** `fsync` write throughput.
- **Windows on ARM64 Preview (Experimental / Hardware-Unverified)**:
  - ARM64 UEFI `VmbFs` staged boot directory (`<cache_dir>\gpu_vm_boot\`), dual-arch OCI `linux/arm64` EROFS cache separation (`__arm64`), automatic HCS UtilityVM fallback for non-`--gpu` containers on `aarch64` when `openvmm.exe` is absent, and `windows-11-arm` CI packaging (CI-built, awaiting physical ARM64 GPU hardware validation).
- **Shared OpenVMM VM + Isolated MicroVM modes**:
  - `tinbox vm status|start|stop|restart [--json]` manages the persistent Shared VM.
  - `--isolate` runs standalone microVMs on `WHPX` (1-vCPU fast boot, `virtio-blk`, `virtio-fs`, `virtio-vsock`, `virtio-net` `smoltcp`, pure-Rust `ext2`) or Microsoft `OpenVMM` (SMP, ACPI/PCI, VMBus `--disk`, `consomme` NAT, `ttrpc` `SaveVM`/`RestoreVM` snapshots).
- **OCI Registry UX & Parallel `EROFS` Pipeline**:
  - Auto-pull (`--pull missing|always|never`) integrated across `run`, `compose up`, and `build FROM`.
  - Neutral on-demand search (`tinbox search` for `docker.io` and `quay.io`), OCI Distribution v2 tag listing, and local-only credentials (`tinbox login` / `logout` backed by `~/.tinbox/auth.json` with read-only `~/.docker/config.json` fallback). See [docs/REGISTRY_SECURITY.md](docs/REGISTRY_SECURITY.md).
  - Parallel layer decompression with `flate2` (`zlib-rs` SIMD) and overlapped SHA-256 verification.
- **Standard MCP stdio Server (`tinbox mcp`) + Agent Skill**:
  - Pure-Rust, zero-extra-dependency newline-delimited JSON-RPC 2.0 server supporting MCP `2025-03-26` and `2024-11-05`.
  - Exposes **17 tools** (including `tinbox_gpu_status`, `tinbox_sandbox_list`, `tinbox_sandbox_run`, and optional `gpu` boolean on `tinbox_run`, with read/write hints annotated), **5 read-only resources** (`tinbox://status`, `tinbox://gpu`, `tinbox://containers`, `tinbox://images`, `tinbox://stacks`), and **4 workflow prompts** (`debug-container`, `deploy-compose`, `vm-health-check`, `choose-isolation-mode`), plus the bundled Agent Skill ([skills/tinbox/SKILL.md](skills/tinbox/SKILL.md)) for Antigravity, Cursor, Claude Desktop, Claude Code, VS Code, Windsurf, and Codex. Run `tinbox mcp --print-config` for a ready-to-paste snippet. See [docs/MCP.md](docs/MCP.md).
- **Docker-Compatible CLI & Named Pipe API (`v1.45`)**:
  - `pull`, `search`, `login`, `logout`, `tag`, `save`, `load`, `images`, `rmi`, `build` (multi-stage `Dockerfile`, `.dockerignore`, `SHELL`/`HEALTHCHECK`), `run` (`-it`, `-d`, `--rm`, `--restart`, `--pull`, `--isolate`, `--gpu`, `--gpus all`, `-e`, `-w`, `-u`, `-v`, `-p`, `--net`), `start`, `restart`, `exec`, `cp`, `ps`, `logs`, `stop`, `rm`, `inspect`, `stats`, `system` (`df`, `prune`), `volume`, `compose` (`build`, `env_file`, `profiles`, `volumes`, `healthcheck`, `gpu`), `proxy` (`*.tinbox.local`), `sandbox`, `snapshot`, `gpu`, `daemon`, `vm`, `mcp`, `kernel`, and `tui`.
  - Point Docker clients/SDKs at `npipe:////./pipe/tinbox_engine` (current-user SDDL ACL, covering `exec`, `volumes`, `networks`, `events`, and `archive`), with optional `--docker-compat` mirroring on `\\.\pipe\docker_engine`.
- **Local `*.tinbox.local` Proxy, AI Sandbox & DPAPI Security (`v0.5.0`)**:
  - `tinbox proxy`: opt-in pure-Rust HTTP/1.1 reverse proxy with Host-header routing, WebSocket tunneling, dev CA helper, and marker-delimited `hosts` sync (`settings.proxy.enabled = false` default).
  - `tinbox sandbox`: fast CoW snapshot template warm/restore and isolated ephemeral command runner with wall-clock timeouts and structured JSON output.
  - Windows DPAPI credential encryption (`src/oci/dpapi.rs`, `"dpapi:<base64>"`) with seamless legacy base64 and read-only `~/.docker/config.json` fallback.
- **Two Native UIs**:
  - `tinbox tui`: Lazydocker-style terminal dashboard (`ratatui 0.29` + `crossterm`).
  - `tinbox-ui`: OrbStack-style native Windows desktop app (`egui`/`eframe 0.31`, `windows_subsystem = "windows"`, Win32 `SingleInstanceGuard`, Phosphor Icons Regular MIT) featuring live **Dark / Light / System** themes, **5 languages** (`en`, `ko`, `es`, `zh-CN`, `ja`), **Volumes & Storage** view (`ext2` + GPU `.vhdx`, create/delete, prune), **Open in Terminal** button (`wt.exe`/`powershell.exe`), **4-tab Settings** (`General`, `Engine` including the **GPU-PV (CUDA / HCS)** card, `Registry`, `Advanced`) with all-tabs search and source-transparency security card, `GPU` container badges, **Images** Quick Picks & registry search with neutral monogram badges (`D`, `G`, `Q`, `R`), a 4-layer container-edge-dot **Network** topology view (plus read-only SSH remote Docker host inspection), system tray (`Open Tinbox`, `Stop All`, `Quit Tinbox`), and `HKCU\...\Run` auto-start.

## Measured Benchmarks (Windows 11, Idle `v0.3.0` vs WSL2 `6.18.58.1`)

Measured with `target\release\tinbox.exe` (Shared OpenVMM VM) at idle host CPU (`3% -> 12%`):

| Metric | `tinbox v0.3.0` (Shared VM) | WSL2 (`6.18.58.1`) | Notes |
|---|---:|---:|---|
| Container↔Container `br0/veth` 64 MiB (10×) | **12,883.2 / 10,796.9 MiB/s** | 9,894.5 / 8,724.0 MiB/s | Peak / median |
| Container↔Container `br0/veth` 256 MiB (10×) | **11,851.0 / 10,029.6 MiB/s** | 9,847.1 / 9,527.4 MiB/s | Peak / median |
| Container↔Container `br0/veth` RTT (`p50` / `p95`) | **0.040 / 0.138 ms** | 0.045 / 0.128 ms | TCP loopback across bridge |
| Host Dynamic `-p` 64 MiB (5×) | **379.2 / 343.3 MiB/s** | 265.0 / 250.0 MiB/s | Peak / median |
| 5 Running Containers Total Host RAM | **139.34 MB** | WSL2 VM (~400+ MB+) | Guest reported `74 / 2048 MiB` |
| `exec` (`echo`, 10×) | **18.5 ms avg** (`18.1 ms` med) | — | `10/10` ok, `exit 42` `5/5` |
| `tinbox vm stop` | **12.5 ms** | — | Clean teardown, 0 new zombies |
| MCP stdio overhead | `init` **7.13 ms** · `tools/list` **0.37 ms** | — | `tinbox_ps` **2.34 ms** · `tinbox_exec` **35.25 ms** |

### CUDA GPU-PV Benchmarks & Quick One-Liner (`v0.4.1`)

Try it on Windows 10/11 x64 with an NVIDIA WDDM/WSL driver (full setup, troubleshooting, and methodology in [docs/GPU.md](docs/GPU.md)):

```powershell
tinbox run --rm --gpu nvidia/cuda:12.6.0-base-ubuntu24.04 -- nvidia-smi
```

Measured live on Windows 11 x64 (`NVIDIA GeForce MX570 A`, Driver `621.47`, CUDA UMD `13.5`, kernel `6.18.68.2-microsoft-standard-WSL2`; startup/RAM/VHDX measured on `560.94`, bare `nvidia-smi` & CUDA compute re-verified on `621.47`):

| Metric | `tinbox v0.4.1` (`--gpu`) | Baseline | Notes |
|---|---:|---:|---|
| Bare `nvidia-smi` (`nvidia/cuda:12.6.0`) | **Exit 0** (full table) | — | `KMD 621.47` / `CUDA UMD 13.5` |
| Cold VM boot → `nvidia-smi -L` (3×) | **2,501.7 ms** med | 4,971.5 ms (WSL2 `uname -r`) | `2,490.5–4,820.0 ms`; **~2× faster** |
| Warm container `nvidia-smi -L` (5×) | **183.4 ms** med | — | `190.2 ms` avg (`158.1–234.4 ms`) |
| Host RAM (`vmmem*` + `vmwp` WS) | **262.13 MB** | 1,041.66 MB (WSL2 idle) | Running CUDA 12.6 base; **~4× lighter** |
| PTX FMA compute (`34.36 GFLOP`, 10× med) | **6.450 ms** (`5,327.4 GFLOP/s`) | 6.522 ms (`5,268.1 GFLOP/s`, native Win) | **~0% compute overhead** |
| CUDA H2D / D2H (Pinned `512 MiB` async, 5× med) | **5.74 / 5.53 GiB/s** | 5.66 / 6.07 GiB/s (native Win) | **~0% H2D overhead** (`+1.4%`) · `-8.9%` D2H |
| CUDA H2D / D2H (Pageable `64 MiB` sync, 20× med) | 3.95 / 3.91 GiB/s | 5.29 / 5.61 GiB/s (native Win) | Driver staging copy; see [docs/GPU.md](docs/GPU.md) |
| HCS SCSI VHDX (512 MiB `dd`) | **1.3 GB/s** write · **2.8 GB/s** cold read | **9.5 GB/s** warm cached read | `conv=fsync` write (up to `1.8 GB/s` in `v0.4.0`) |

Additional isolated microVM & build highlights:

| Metric | Result | Notes |
|---|---|---|
| HCS SCSI VHDX named volume (`fsync` write) | **1.8 GB/s** | Dynamic 256 GiB `.vhdx`, sparse `flex_bg` ext2 → `ext4` (live-verified `v0.4.0`) |
| Minimal WHPX cold boot (P50) | **115.78 ms** | Uncompressed ELF `vmlinux` + immutable `EROFS` |
| CoW VM snapshot restore (P50) | **22.86 ms** (WHPX) / **33.30 ms** (OpenVMM) | Template SHA-256 unchanged |
| Parallel `EROFS` build (`redis:7-alpine`) | **118.35 ms** (1.95×) | `flate2` `zlib-rs` SIMD layers |
| Parallel `EROFS` build (`python:3.12-slim`) | **476.79 ms** (1.35×) | Debian glibc 2.41 |
| Compose DNS P50 (`N=10`, OpenVMM↔OpenVMM) | **13.21 ms** | Cold #1: `30.41 ms` |

## Desktop GUI Preview (`tinbox-ui`)

### Dark Theme (6 Views)

| Containers | Images & Registry Search | Compose Stacks |
|---|---|---|
| ![Tinbox Containers Dark](docs/screenshots/gui_containers.png) | ![Tinbox Images Dark](docs/screenshots/gui_images.png) | ![Tinbox Compose Dark](docs/screenshots/gui_compose_split.png) |
| **Network Topology** | **Snapshots & Command Palette** | **4-Tab Settings** |
| ![Tinbox Network Dark](docs/screenshots/gui_network.png) | ![Tinbox Snapshots Dark](docs/screenshots/gui_snapshots_palette.png) | ![Tinbox Settings Dark](docs/screenshots/gui_settings.png) |

### Light Theme

| Images & Registry Search (Light) | 4-Tab Settings (Light) |
|---|---|
| ![Tinbox Images Light](docs/screenshots/light/gui_images.png) | ![Tinbox Settings Light](docs/screenshots/light/gui_settings.png) |

## Quickstart

### Requirements

- Windows 10/11 (x64 · **ARM64 experimental preview**) with **Windows Hypervisor Platform** enabled
- Rust stable toolchain (`cargo`, `rustfmt`, `clippy`)
- External Linux guest kernels under `artifacts/` (or configured via `tinbox kernel set` / `fetch`):
  - `artifacts/vmlinux-openvmm-v2.elf` (default Shared OpenVMM VM)
  - `artifacts/vmlinux-openvmm-v1.elf` (isolated OpenVMM backend)
  - `artifacts/vmlinux-engine-v1.elf` (isolated WHPX backend)
  - `artifacts/kernel-gpu-x64.bin` / `kernel-gpu-arm64.bin` (optional GPU-PV `dxgkrnl` + `EROFS` kernel via `tinbox gpu fetch-kernel`)
  - `artifacts/tinbox-guestd` (Shared VM & GPU-PV guest daemon binary, static musl)
  - `artifacts/whpx-ctr-init` (isolated guest init binary, static musl)
- Optional: `bin/openvmm.exe` (Microsoft OpenVMM `v0.6.0`, MIT)
- Optional (CUDA GPU-PV only): `TinboxGpuBroker` Windows service (`tinbox gpu install-service`, 1 UAC prompt)

### Install (`GitHub Releases` Installer / `TinPack` / `crates.io`) or Build from Source

Download from [GitHub Releases](https://github.com/jaon13/tinbox/releases) (all x64 builds use static MSVC CRT linking — **zero `VCRUNTIME140.dll` dependency**):
- **Inno Setup Installer (no UAC)**: `tinbox-v0.5.0-x86_64-pc-windows-msvc-setup.exe`
- **TinPack Self-Extracting Installer**: `tinbox-v0.5.0-x86_64-pc-windows-msvc-tinpack-setup.exe` (`packaging/tinpack/tinpack.toml`)
- **Portable ZIP (x64)**: `tinbox-v0.5.0-x86_64-pc-windows-msvc.zip`
- **Windows on ARM64 Preview ZIP (experimental / hardware-unverified)**: `tinbox-v0.5.0-aarch64-pc-windows-msvc.zip`

```powershell
# Or install via Cargo (crates.io):
cargo install tinbox
cargo install tinbox-ui

# Or build locally from source:
cargo build --release --workspace
```

### Common Commands

```powershell
# Inspect external kernel configuration
.\target\release\tinbox.exe kernel status

# Search public OCI registries and optionally log in locally
.\target\release\tinbox.exe search --registry docker.io nginx
.\target\release\tinbox.exe search --registry quay.io etcd
.\target\release\tinbox.exe login ghcr.io -u <username> --password-stdin

# Pull an OCI image into local EROFS cache (run also auto-pulls when missing)
.\target\release\tinbox.exe pull alpine:latest

# Run in the default Shared OpenVMM VM (auto-pulls if missing)
.\target\release\tinbox.exe run --rm alpine:latest -- echo "hello from tinbox"
.\target\release\tinbox.exe run --rm --pull always alpine:latest -- uname -a

# Run in a dedicated isolated microVM (--isolate)
.\target\release\tinbox.exe run --rm --isolate --backend whpx alpine:latest -- echo "isolated"
.\target\release\tinbox.exe run --rm --isolate --backend openvmm --cpus 2 alpine:latest -- nproc

# Optional-privilege CUDA GPU-PV (HCS UtilityVM + TinboxGpuBroker)
.\target\release\tinbox.exe gpu status
.\target\release\tinbox.exe gpu fetch-kernel
.\target\release\tinbox.exe gpu install-service
.\target\release\tinbox.exe run --rm --gpu nvidia/cuda:12.6.0-base-ubuntu24.04 -- nvidia-smi

# Manage the persistent Shared VM
.\target\release\tinbox.exe vm status
.\target\release\tinbox.exe vm stop

# Detached container lifecycle with restart policy & dynamic port forward
.\target\release\tinbox.exe run -d --name demo --restart unless-stopped -p 18094:8080 alpine:latest -- sh -c "sleep 60"
.\target\release\tinbox.exe ps
.\target\release\tinbox.exe logs demo
.\target\release\tinbox.exe exec demo -- uname -a
.\target\release\tinbox.exe stop demo
.\target\release\tinbox.exe rm demo

# Print standard MCP config JSON for Antigravity / Cursor / Claude / VS Code / Codex
.\target\release\tinbox.exe mcp --print-config

# Engine daemon (restart watchdog + Docker-compatible Named Pipe API v1.45)
.\target\release\tinbox.exe daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>]
$env:DOCKER_HOST = "npipe:////./pipe/tinbox_engine"
docker version

# Terminal UI (Lazydocker-style)
.\target\release\tinbox.exe tui

# Desktop GUI (supports --theme dark|light|system, --lang <code>, --minimized)
.\target\release\tinbox-ui.exe --theme dark --lang en
```

### Adding a Language (`tinbox-ui`)

`tinbox-ui` ships with **English (`en`)**, **Korean (`ko`)**, **Spanish (`es`)**, **Simplified Chinese (`zh-CN`)**, and **Japanese (`ja`)**. Locales are auto-discovered at build time by `crates/tinbox-ui/build.rs` — **no Rust code changes are required** to contribute a new language:

1. Copy `crates/tinbox-ui/assets/locales/en.json` to `crates/tinbox-ui/assets/locales/<code>.json`.
2. Update `"_meta": { "code": "<code>", "name": "<Native Name>" }` and translate the string values (preserving `{placeholder}` tokens).
3. Run `cargo test -p tinbox-ui` to verify schema, key parity, and placeholder checks.

### Daemon, Restart Policies, Named Pipe API & System Tray

- **Restart policies (`--restart <policy>`)**: `no` (default), `always`, `unless-stopped`, and `on-failure[:max]`. The background watchdog restarts eligible containers with exponential backoff (`1s → 2s → 4s → 8s → 16s → 30s` cap).
- **Named Pipe API (`v1.45`)**: enabled automatically by `tinbox daemon` and `tinbox-ui` on `\\.\pipe\tinbox_engine` (`DOCKER_HOST=npipe:////./pipe/tinbox_engine`) with a current-user SDDL ACL. Pass `--docker-compat` (or toggle in **Settings**) to also listen on `\\.\pipe\docker_engine`.
- **System Tray & Settings (`tinbox-ui`)**: close-to-tray, live container count/API status menu (`Open Tinbox`, `Stop All Containers`, `Quit Tinbox`), optional Windows auto-start (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tinbox`), `--minimized` startup, live Dark/Light/System theme switching, and Win32 `SingleInstanceGuard` preventing duplicate instances.

## Documentation & Guides

- **CUDA GPU-PV Runtime (`--gpu`, SCSI VHDX, benchmarks & notes)**: [docs/GPU.md](docs/GPU.md)
- **Shared VM & Networking (`br0/veth`, `tinbox-guestd`, `--isolate`)**: [docs/SHARED_VM.md](docs/SHARED_VM.md)
- **MCP Server (`tinbox mcp`, 15 tools, 5 resources, 4 prompts)**: [docs/MCP.md](docs/MCP.md)
- **Official Agent Skill (`SKILL.md`)**: [skills/tinbox/SKILL.md](skills/tinbox/SKILL.md)
- **Registry Security & Credential Storage**: [docs/REGISTRY_SECURITY.md](docs/REGISTRY_SECURITY.md)
- **Release Guide** (GitHub Releases, `tinbox-kernels`, GitHub Pages, SignPath, `crates.io`, `winget`): [docs/RELEASE_GUIDE.md](docs/RELEASE_GUIDE.md)
- **Changelog**: [CHANGELOG.md](CHANGELOG.md)
- **Runtime setup helper** (fetch & verify external kernels): [scripts/setup-runtime.ps1](scripts/setup-runtime.ps1)
- **WinGet manifest draft**: [packaging/winget/jaon13.tinbox/](packaging/winget/jaon13.tinbox/jaon13.tinbox.yaml)
- **Security policy**: [SECURITY.md](SECURITY.md)
- **Contributing guide**: [CONTRIBUTING.md](CONTRIBUTING.md)

## Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

- **Committers and reviewers**: [jaon13](https://github.com/jaon13)
- **Approvers**: [jaon13](https://github.com/jaon13)
- **Privacy policy**: This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

## External Runtime & License Boundary

- **`tinbox` & `tinbox-ui`**: `MIT OR Apache-2.0` ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE), [LICENSE](LICENSE)).
- **Bundled assets & Rust crates**: Permissive licenses only, enforced by `cargo-deny` ([deny.toml](deny.toml)). Zero GPL/AGPL crates.
- **External Linux guest kernel (`GPL-2.0-only`)**: Excluded from Git via `.gitignore`. Configure locally with `tinbox kernel set <path>` or download reproducibly with Ed25519 + SHA-256 verification via `tinbox kernel fetch --manifest <url> --profile whpx|openvmm|gpu|gpu-x64|gpu-arm64` (or `tinbox gpu fetch-kernel`). Release workflow documentation: [scripts/kernel-release/HOSTING_GUIDE.md](scripts/kernel-release/HOSTING_GUIDE.md).
- Full attribution table: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
