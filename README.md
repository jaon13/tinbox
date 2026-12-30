# tinbox

**Lightweight native Windows microVM container engine** — built in Rust on Windows Hypervisor Platform (`WHPX`) and Microsoft `OpenVMM`, featuring a persistent **Shared OpenVMM VM** default (`br0/veth` faster than WSL2, **139 MB RAM** for 5 containers), OCI Registry search & auto-pull, a pure-Rust `EROFS` image builder, a standard **MCP stdio server** (`tinbox mcp`), a Lazydocker-style TUI, and an OrbStack-style desktop GUI with Dark/Light themes and 5 languages.

Dual-licensed under **`MIT OR Apache-2.0`** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)) · **Windows 10/11 (x64)** · **MCP `2025-03-26`** · **[Official Site (GitHub Pages)](https://jaon13.github.io/tinbox/)** · **[Wiki (5 Languages)](https://github.com/jaon13/tinbox/wiki)**

<p align="center">
  <a href="https://youtu.be/TbDliL_o-EI">
    <img src="https://img.youtube.com/vi/TbDliL_o-EI/maxresdefault.jpg" width="720" alt="Watch tinbox v0.3.2 24s launch demo on YouTube" />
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
    CORE --> ISO["Isolated MicroVM (--isolate)<br/>WHPX / OpenVMM"]

    SVM --> GUESTD["tinbox-guestd (musl) + Linux br0/veth<br/>vmlinux-openvmm-v2.elf (external)"]
    ISO --> INIT["whpx-ctr-init (musl)<br/>vmlinux-engine-v1 / openvmm-v1 (external)"]
```

- **Shared OpenVMM VM (default)**: boots one lightweight OpenVMM Linux VM managed by `tinbox __vm-daemon` (`SingleInstanceGuard` mutex prevents cold-start races). All containers share one Linux kernel with isolated namespaces, `br0/veth` bridge networking, dynamic `-p` host port forwards, and idle auto-stop. See [docs/SHARED_VM.md](docs/SHARED_VM.md).
- **Isolated MicroVM (`--isolate`)**: runs a dedicated per-container hypervisor sandbox on `--backend whpx` or `--backend openvmm` when strong kernel-level isolation or CoW VM snapshots are desired.

## Key Features

- **Shared OpenVMM VM + Isolated MicroVM modes**:
  - `tinbox vm status|start|stop|restart [--json]` manages the persistent Shared VM.
  - `--isolate` runs standalone microVMs on `WHPX` (1-vCPU fast boot, `virtio-blk`, `virtio-fs`, `virtio-vsock`, `virtio-net` `smoltcp`, pure-Rust `ext2`) or Microsoft `OpenVMM` (SMP, ACPI/PCI, VMBus `--disk`, `consomme` NAT, `ttrpc` `SaveVM`/`RestoreVM` snapshots).
- **OCI Registry UX & Parallel `EROFS` Pipeline**:
  - Auto-pull (`--pull missing|always|never`) integrated across `run`, `compose up`, and `build FROM`.
  - Neutral on-demand search (`tinbox search` for `docker.io` and `quay.io`), OCI Distribution v2 tag listing, and local-only credentials (`tinbox login` / `logout` backed by `~/.tinbox/auth.json` with read-only `~/.docker/config.json` fallback). See [docs/REGISTRY_SECURITY.md](docs/REGISTRY_SECURITY.md).
  - Parallel layer decompression with `flate2` (`zlib-rs` SIMD) and overlapped SHA-256 verification.
- **Standard MCP stdio Server (`tinbox mcp`) + Agent Skill**:
  - Pure-Rust, zero-extra-dependency newline-delimited JSON-RPC 2.0 server supporting MCP `2025-03-26` and `2024-11-05`.
  - Exposes **14 tools** (read/write hints annotated), **4 read-only resources** (`tinbox://status`, `tinbox://containers`, `tinbox://images`, `tinbox://stacks`), and **4 workflow prompts** (`debug-container`, `deploy-compose`, `vm-health-check`, `choose-isolation-mode`), plus the bundled Agent Skill ([skills/tinbox/SKILL.md](skills/tinbox/SKILL.md)) for Antigravity, Cursor, Claude Desktop, Claude Code, VS Code, Windsurf, and Codex. Run `tinbox mcp --print-config` for a ready-to-paste snippet. See [docs/MCP.md](docs/MCP.md).
- **Docker-Compatible CLI & Named Pipe API (`v1.45`)**:
  - `pull`, `search`, `login`, `logout`, `images`, `rmi`, `build` (multi-stage `Dockerfile`), `run` (`-it`, `-d`, `--rm`, `--restart`, `--pull`, `--isolate`, `-e`, `-w`, `-u`, `-v`, `-p`, `--net`), `start`, `restart`, `exec`, `ps`, `logs`, `stop`, `rm`, `inspect`, `stats`, `volume`, `compose`, `snapshot`, `daemon`, `vm`, `mcp`, `kernel`, and `tui`.
  - Point Docker clients/SDKs at `npipe:////./pipe/tinbox_engine` (current-user SDDL ACL), with optional `--docker-compat` mirroring on `\\.\pipe\docker_engine`.
- **Two Native UIs**:
  - `tinbox tui`: Lazydocker-style terminal dashboard (`ratatui 0.29` + `crossterm`).
  - `tinbox-ui`: OrbStack-style native Windows desktop app (`egui`/`eframe 0.31`, `windows_subsystem = "windows"`, Win32 `SingleInstanceGuard`, Phosphor Icons Regular MIT) featuring live **Dark / Light / System** themes, **5 languages** (`en`, `ko`, `es`, `zh-CN`, `ja`), **4-tab Settings** (`General`, `Engine`, `Registry`, `Advanced`) with all-tabs search and source-transparency security card, **Images** Quick Picks & registry search with neutral monogram badges (`D`, `G`, `Q`, `R`), a 4-layer container-edge-dot **Network** topology view (plus read-only SSH remote Docker host inspection), system tray (`Open Tinbox`, `Stop All`, `Quit Tinbox`), and `HKCU\...\Run` auto-start.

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

Additional isolated microVM & build highlights:

| Metric | Result | Notes |
|---|---|---|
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

- Windows 10/11 (x64) with **Windows Hypervisor Platform** enabled
- Rust stable toolchain (`cargo`, `rustfmt`, `clippy`)
- External Linux guest kernels under `artifacts/` (or configured via `tinbox kernel set` / `fetch`):
  - `artifacts/vmlinux-openvmm-v2.elf` (default Shared OpenVMM VM)
  - `artifacts/vmlinux-openvmm-v1.elf` (isolated OpenVMM backend)
  - `artifacts/vmlinux-engine-v1.elf` (isolated WHPX backend)
  - `artifacts/tinbox-guestd` (Shared VM guest daemon binary, static musl)
  - `artifacts/whpx-ctr-init` (isolated guest init binary, static musl)
- Optional: `bin/openvmm.exe` (Microsoft OpenVMM `v0.6.0`, MIT)

### Install (`GitHub Releases` Installer / `crates.io`) or Build from Source

- **Windows Setup Installer (no UAC, zero VC++ runtime dependency)**: download `tinbox-v0.3.2-x86_64-pc-windows-msvc-setup.exe` (or the portable `.zip`) from [GitHub Releases](https://github.com/jaon13/tinbox/releases).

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

- **Shared VM & Networking (`br0/veth`, `tinbox-guestd`, `--isolate`)**: [docs/SHARED_VM.md](docs/SHARED_VM.md)
- **MCP Server (`tinbox mcp`, 14 tools, 4 resources, 4 prompts)**: [docs/MCP.md](docs/MCP.md)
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
- **External Linux guest kernel (`GPL-2.0-only`)**: Excluded from Git via `.gitignore`. Configure locally with `tinbox kernel set <path>` or download reproducibly with Ed25519 + SHA-256 verification via `tinbox kernel fetch --manifest <url> --profile whpx|openvmm`. Release workflow documentation: [scripts/kernel-release/HOSTING_GUIDE.md](scripts/kernel-release/HOSTING_GUIDE.md).
- Full attribution table: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
