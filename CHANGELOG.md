# Changelog

All notable changes to `tinbox` and `tinbox-ui` are documented in this file.

## [0.5.0] - 2026-12-31

### Added
- **Unified GPU-PV Integration Across CLI, Compose, MCP & GUI (`src/gpu/cli_ops.rs`, `src/compose/`, `src/mcp/`, `crates/tinbox-ui/`)**:
  - Merged active GPU UtilityVM containers (`backend: "gpu"`) into `tinbox ps`, `logs` (incremental `offset` follow), `inspect`, `exec` (over `AF_HYPERV`), `stop`, and `rm` without cold-starting idle VMs.
  - Added Compose support for `gpu: true`, `gpus: all`, and `deploy.resources.reservations.devices` (`driver: nvidia` / `capabilities: [gpu]`) with full `up`/`ps`/`down`/`logs` lifecycle.
  - Added MCP tool `tinbox_gpu_status`, read-only resource `tinbox://gpu`, and optional `gpu` boolean parameter on `tinbox_run`.
  - Added the **GPU-PV (CUDA / HCS)** status & control card under `Settings -> Engine` (broker install/uninstall, GPU kernel fetch, probe, stop VM), `GPU` container badges, and 25 new i18n keys across all 5 locales.
- **Docker Engine API v1.45 Parity (`src/docker_api_handlers/`)**:
  - Added `exec` (`POST /containers/{id}/exec`, `POST /exec/{id}/start`, `GET /exec/{id}/json` with 8-byte multiplexed framing for `Tty: false`), `volumes` (`/volumes*`), `networks` (`/networks*` with built-in `bridge`/`tinbox`, Compose networks, and persisted custom networks), `events` (bounded 512-entry ring buffer with `since`/`until`), and `archive` (`GET`/`PUT /containers/{id}/archive` with pure-Rust `tar` and zip-slip rejection).
- **Production Compose Spec Expansion (`src/compose/`, `src/cli/compose_vol.rs`)**:
  - Added `build:` (shorthand & mapping with auto-build), `env_file:` (string/list merged under explicit `environment:`), `profiles:` (`--profile <name>`), top-level `volumes:` auto-creation, and `healthcheck:` + long-form `depends_on` (`condition: service_started | service_healthy`).
- **Local `*.tinbox.local` Reverse Proxy (`src/proxy/`, `src/cli/proxy.rs`, `src/settings.rs`, `src/daemon.rs`)**:
  - Pure-Rust HTTP/1.1 reverse proxy dispatching by `Host:` header (including WebSocket `Upgrade` bidirectional tunneling), 404 active-route listing / 502 upstream errors, dev CA helper (`openssl` / `New-SelfSignedCertificate` + `certutil`), and marker-delimited Windows `hosts` sync (dry-run default). Opt-in via `settings.proxy.enabled = false` default.
- **AI Agent Sandbox Service (`src/sandbox/`, `src/cli/sandbox.rs`, `src/mcp/sandbox_handlers.rs`)**:
  - Added `tinbox sandbox <warm|run|ls|rm>` with CoW snapshot template warm/restore, ephemeral isolated fallback, hard wall-clock timeouts, and structured JSON output.
  - Expanded MCP to **17 tools** and **5 read-only resources** by adding `tinbox_sandbox_list` and `tinbox_sandbox_run`.
- **Storage CLI, Offline Image Transfer, DPAPI Auth & Build Improvements (`src/cli/system_ops*.rs`, `src/oci/`, `src/build/`)**:
  - Added `tinbox system df` / `system prune`, `tinbox cp`, `tinbox tag`, `tinbox save`, and `tinbox load` (flat tar traversal checks and streaming SHA-256 verification).
  - Added Windows DPAPI encryption (`src/oci/dpapi.rs`, `crypt32.dll` + RAII `LocalFreeGuard`) storing new credentials as `"dpapi:<base64>"` while reading legacy base64 and `~/.docker/config.json` seamlessly.
  - Added `.dockerignore` filtering (`#`, `!` negation, `*`/`**`/`?`, trailing `/`) during `COPY` staging and recognized `SHELL`/`HEALTHCHECK` Dockerfile instructions.
- **Desktop GUI `Volumes & Storage` View & Terminal Launch UX (`crates/tinbox-ui/`)**:
  - Added `NavView::Volumes` (`ops_storage`, `views/volumes.rs`) with 4 storage summary cards, ext2 + GPU `.vhdx` volume table, inline volume create/delete, and `Prune Unused`.
  - Added **Open in Terminal** button (`wt.exe` with `powershell.exe` fallback) in Containers → Exec tab, with 33 new i18n keys across all 5 locales.

### Fixed
- **Docker Engine API version parity (`src/docker_api.rs`, `src/docker_api_handlers/mod.rs`)**: Replaced hardcoded `"0.3.0"` server/API version strings with `env!("CARGO_PKG_VERSION")`.

## [0.4.1] - 2026-12-31

### Performance
- **Incremental GPU log streaming (`tinbox-proto`, `tinbox-guestd`, `src/gpu/run/stream.rs`)**: Added optional byte-offset fields (`GetLogs.offset` / `Logs.next_offset`) with backward-compatible `#[serde(default)]` decoding, replacing O(N²) full-log polling with O(N) chunked reads (up to 4 MiB per chunk).
- **Automatic GPU UtilityVM idle shutdown (`src/gpu/broker/`)**: Added a condition-variable-backed idle reaper matching Shared VM behavior (`shared_vm.idle_shutdown_secs`, overridable via `TINBOX_GPU_IDLE_SECS`; `0` disables).

### Fixed
- **Spurious `del_link vh-*` warnings (`crates/tinbox-guestd/src/oci.rs`, `oci_helpers.rs`)**: Stored `veth_host` as `Option<String>` so direct `eth0` fallback containers skip bridge veth deletion on removal.

### Changed
- **Zero-FAIL modularization (`src/gpu/{broker,hcn,run}/`, `crates/tinbox-guestd/src/{plan9,oci_helpers}.rs`)**: Split all 5 files exceeding 450 production lines into cohesive modules and replaced broker loopback test `thread::sleep` calls with `mpsc` readiness signaling (**CodeXray 0 FAIL** across the repository).

## [0.4.0] - 2026-12-31

### Added
- **Optional-Privilege CUDA GPU-PV Runtime (`--gpu` / `--gpus all`, `src/gpu/`)**: Persistent Windows HCS UtilityVM (`computecore.dll`) managed by the optional SID-secured `TinboxGpuBroker` Windows service (`\\.\pipe\tinbox_gpu_broker`), exposing `/dev/dxg`, `/usr/lib/wsl/lib` (+ packaged WSL overlay), and `/usr/lib/wsl/drivers` inside containers with `-v` Plan9 bind mounts and `-p` `AF_HYPERV` port forwarding.
- **High-Speed HCS SCSI VHDX Named Volumes (`src/gpu/vhdx.rs`, `crates/tinbox-guestd/src/scsi_fs.rs`)**: Unprivileged `virtdisk.dll` dynamic 256 GiB `.vhdx` creation and hot-attach (up to 64 LUNs) with pure-Rust sparse `flex_bg` ext2 formatting and persistent `ext4` mounting (live-verified `1.8 GB/s` `fsync` write throughput).
- **Outbound HNS NAT/ICS Networking + Pure-Rust DHCPv4 Client (`src/gpu/hcn.rs`, `crates/tinbox-guestd/src/dhcp.rs`)**: Automatic Windows HCN endpoint creation and hot-attach via `HcsModifyComputeSystem`, deterministic FNV-1a hash-derived fallback IP on `Default Switch` (`ICS`), RFC 2131 DHCPv4 DORA lease acquisition in `tinbox-guestd` with automatic static cmdline fallback, and direct `eth0` fallback when legacy `iptable_nat` is absent.
- **Signed GPU-PV Kernel Fetch & Memory Scaling (`src/kernel/gpu_fetch.rs`, `src/cli/gpu.rs`, `src/cli/kernel.rs`)**: `tinbox gpu fetch-kernel` and `tinbox kernel fetch --profile gpu|gpu-x64|gpu-arm64` downloading Ed25519 + SHA-256 verified `dxgkrnl` + built-in `EROFS` kernels from `jaon13/tinbox-kernels`, plus automatic idle GPU VM memory resize up to 256 GiB unified memory (dynamic 64-bit High MMIO window).
- **Windows on ARM64 Preview (Experimental / Hardware-Unverified)** (`src/gpu/hcs_schema.rs`, `src/gpu/broker.rs`, `src/cli/run.rs`): ARM64 UEFI `VmbFs` staged boot directory (`<cache_dir>\gpu_vm_boot\`), dual-arch OCI `linux/arm64` EROFS cache separation (`__arm64`), automatic HCS UtilityVM fallback for non-`--gpu` containers on `aarch64` when `openvmm.exe` is absent, and `windows-11-arm` CI packaging.
- **TinPack Installer CI Integration (`.github/workflows/release.yml`, `packaging/tinpack/tinpack.toml`)**: Builds `tinbox-<tag>-x86_64-pc-windows-msvc-tinpack-setup.exe` alongside the Inno Setup installer and appends its SHA-256 to `SHA256SUMS`.

### Fixed
- **Named Pipe Zero-Instance Race (`src/gpu/broker.rs`)**: Pre-creates the next listening `NamedPipeServer` instance before handling the current request with client retry on transient `ERROR_FILE_NOT_FOUND` (2).

## [0.3.2] - 2026-12-30

### Added
- Brand Open Tin Box icons (`assets/icons/tinbox.ico`, GUI icons), 1280×640 Open Graph social preview banner, inline click-to-play EN/KO YouTube launch demo player on GitHub Pages (`site/`) and `README.md`, and initial TinPack installer manifest (`packaging/tinpack/tinpack.toml`).

## [0.3.1] - 2026-12-30

### Fixed
- **Static MSVC CRT linking (`.cargo/config.toml`)**: Enabled `-C target-feature=+crt-static` for `x86_64-pc-windows-msvc` so `tinbox.exe` and `tinbox-ui.exe` run standalone on clean Windows installations with **zero `VCRUNTIME140.dll` dependency** (resolves WinGet sandbox `--skip-dependencies` exit `-1073741515` / `0xC0000135` without requiring `Microsoft.VCRedist.2015+.x64`).

## [0.3.0] - 2026-12-29

### Added
- **Persistent Shared OpenVMM VM Default & `tinbox-guestd` (`src/shared_vm/`, `crates/tinbox-proto/`)**:
  - New default execution mode runs containers inside a single persistent OpenVMM Linux VM (`vmlinux-openvmm-v2.elf`) over a hybrid `AF_UNIX` vsock control channel (`\\.\pipe\tinbox_shared_vm`), with Linux `br0/veth` bridge networking, dynamic `-p` host port forwarding (`DynamicPortManager`), and automatic idle shutdown.
  - Added `tinbox vm <status|start|stop|restart> [--json]` and `--isolate` flag on `tinbox run` to preserve per-container microVM sandboxing (`WHPX` / `OpenVMM`) when desired.
  - Idle release benchmarks exceed WSL2 (`6.18.58.1`): `br0/veth` **12,883.2 / 10,796.9 MiB/s** (64 MiB), **11,851.0 / 10,029.6 MiB/s** (256 MiB), **0.040 ms** P50 RTT, Host dynamic `-p` **379.2 / 343.3 MiB/s**, and **139.34 MB** total host RAM for 5 running containers.
  - Protected `tinbox __vm-daemon` cold starts against concurrent races with Win32 Named Mutex `SingleInstanceGuard` (`Local\TinboxSharedVmDaemonSingleInstance`).
- **OCI Registry Search, Auto-Pull, Tag Listing & Local Auth (`src/oci/`)**:
  - Added `--pull missing|always|never` across `tinbox run`, `compose up`, and `build FROM`.
  - Added `tinbox search [--registry docker.io|quay.io] [--limit N] [--json] <query>`, OCI Distribution v2 tag listing (client-side sort/limit fix so `latest` is preserved), `tinbox login`, and `tinbox logout`.
  - Local-only credentials stored in `~/.tinbox/auth.json` (`TINBOX_AUTH_FILE` override) with read-only `~/.docker/config.json` fallback and redacted `Debug` output on `RegistryCredential`.
  - Upgraded the **Images** tab in `tinbox-ui` with 8 Quick Picks presets, explicit on-demand search, tag selector, and neutral color monogram registry badges (`D`, `G`, `Q`, `R` — zero trademarked logos).
- **Standard MCP stdio Server (`src/mcp/`) & Official Agent Skill (`skills/tinbox/SKILL.md`)**:
  - Pure-Rust, zero-extra-dependency newline-delimited JSON-RPC 2.0 server (`tinbox mcp`) supporting MCP `2025-03-26` and `2024-11-05`.
  - Exposes **14 tools** (with `readOnlyHint`/`destructiveHint`/`idempotentHint`/`openWorldHint` annotations), **4 read-only resources** (`tinbox://status`, `tinbox://containers`, `tinbox://images`, `tinbox://stacks`), and **4 workflow prompts** (`prompts/list`, `prompts/get`: `debug-container`, `deploy-compose`, `vm-health-check`, `choose-isolation-mode`), plus `tinbox mcp --print-config` for Antigravity, Cursor, Claude Desktop, Claude Code, VS Code, Windsurf, and Codex.
  - Added bundled companion Agent Skill ([skills/tinbox/SKILL.md](skills/tinbox/SKILL.md)) documenting Shared VM vs `--isolate` selection, non-destructive debugging order, and safety guardrails.
  - Tolerates leading UTF-8 BOM from PowerShell stdio pipelines.
- **`crates.io` Packaging Readiness**:
  - Aligned `tinbox-proto` to `0.3.0` with full crates.io metadata (`repository`, `homepage`, `readme`, `keywords`, `categories`, `include`).
  - Added `homepage` metadata across all 3 crates, bundled `skills/tinbox/SKILL.md` in `tinbox`, and added missing `build.rs` to `crates/tinbox-ui/Cargo.toml` `include` so `cargo install tinbox-ui` generates its locale table cleanly.
- **Desktop GUI Live Themes, 4-Tab Settings & Source Transparency (`crates/tinbox-ui/`)**:
  - Added live **Dark / Light / System** theme switching (`theme_palette.rs`, `TinboxSettings.theme`, `--theme` CLI flag) and fixed the Light-mode black panel seam (`clear_color`, `.resizable(false)`, duplicate `Frame::stroke` removal).
  - Reorganized **Settings** into **4 tabs** (`General`, `Engine`, `Registry`, `Advanced`) with a pinned all-tabs search bar, collapsible technical details, and a **Security & Source Transparency** card linking directly to `src/oci/auth.rs` on GitHub.
  - Added Win32 Named Mutex `SingleInstanceGuard` (`Local\TinboxDesktopGuiSingleInstance`) to prevent duplicate `tinbox-ui.exe` instances, and fixed tray **Quit Tinbox** when the window is hidden (`EnumWindows` PID+title match, `SW_SHOWNOACTIVATE` + `WM_CLOSE`, immediate `NIM_DELETE`).
- **System Tray & Windows Auto-Start (`tinbox-ui`)**:
  - Native Win32 system tray icon and popup menu (`Open Tinbox`, live container/API status line, `Stop All Containers`, `Quit Tinbox`) with hover tooltip on a dedicated message thread (`crates/tinbox-ui/src/tray.rs`, `crates/tinbox-ui/src/tray_ffi.rs`).
  - Per-user Windows startup integration via pure `advapi32` FFI writing `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tinbox` (`crates/tinbox-ui/src/autostart.rs`) plus `--minimized` launch support (`crates/tinbox-ui/src/main.rs`).
  - Persistent shared settings at `.cache/settings.json` (`src/settings.rs`).
- **Multi-Language Desktop UI & Dynamic CJK/Latin Fonts (`tinbox-ui`)**:
  - Added built-in **English (`en`)**, **Korean (`ko`)**, **Spanish (`es`)**, **Simplified Chinese (`zh-CN`)**, and **Japanese (`ja`)** translations under `crates/tinbox-ui/assets/locales/*.json` with compile-time auto-discovery (`crates/tinbox-ui/build.rs`), automatic OS language detection (`GetUserDefaultUILanguage`), and English fallback (`crates/tinbox-ui/src/i18n.rs`).
  - Dynamic Windows system font loading (`segoeui.ttf`, `malgun.ttf`, `YuGothM.ttc`, `msyh.ttc`) switched live without restarting or inflating binary size, plus `--lang <code>` CLI override.
- **No-Console Windows GUI Launch (`tinbox-ui`, `tinbox`)**:
  - Linked `tinbox-ui.exe` with `windows_subsystem = "windows"` and applied `CREATE_NO_WINDOW` when spawning `tinbox.exe` and `openvmm.exe` from the GUI.
- **Optional Network Performance Tuning (`src/settings.rs`, `src/vsock_fwd.rs`, `src/virtio/net/`, `src/virtio/vsock/`)**:
  - Added `NetTuningConfig` (persisted in `.cache/settings.json`, overridable via `TINBOX_NET_*` env vars) and a **Network Performance** card in **Settings**.
  - Defaults tuned by live release A/B benchmarks: `virtio_vsock_fast_path = true` (P95 RTT `-18.8%`: `1.529 -> 1.241 ms`, peak `154.9 MiB/s`), `openvmm_vsock_fwd = false` (`consomme` wins peak `560.1 vs 407.1 MiB/s` and RTT `0.189 vs 0.280 ms`), `virtio_net_jumbo_mtu = false` (experimental), `openvmm_net_mode = consomme`.
- **Network Port Topology View (`tinbox-ui`)**:
  - Upgraded **Network** tab (`crates/tinbox-ui/src/views/network*.rs`) with a 4-layer `egui::Painter` canvas (`bg -> lines -> blades -> container-edge dots -> pop-tip`): container-edge dots only, hover pop-tips, port numbers drawn below connection lines, dimmed container outlines, and support for directed Compose links and shared Docker bridge networks.
- **Read-Only Remote SSH Docker Hosts (`src/remote_docker.rs`, `tinbox-ui`)**:
  - Generic Settings-configured SSH host registry in `.cache/settings.json` (`remote_hosts`, strict validation against option/shell injection, `CREATE_NO_WINDOW` on Windows, zero hardcoded hosts).
  - Single-shot read-only `ssh` + `docker inspect` collector powering the **Network** tab host selector and remote host Settings card (`Test`, `Network`, `Delete`).
- **Container Restart Policies & Watchdog**:
  - `--restart <policy>` support on `tinbox run` (`no`, `always`, `unless-stopped`, `on-failure[:max]`) with exponential backoff (`1s -> 2s -> 4s -> 8s -> 16s -> 30s` cap) and background watchdog (`src/restart.rs`).
  - Lifecycle commands `tinbox start`, `tinbox restart`, and foreground engine daemon `tinbox daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>] [--once-ms <ms>]`.
- **Docker-Compatible Named Pipe API (`v1.45`)**:
  - Pure Win32 Named Pipe HTTP/1.1 server secured with a current-user SDDL ACL (`D:(A;;GA;;;<USER_SID>)`) on `\\.\pipe\tinbox_engine` and optional `\\.\pipe\docker_engine`.
  - Engine API handlers (`src/docker_api_handlers/`, reporting `Server: Tinbox/0.3.0`) covering `/_ping`, `/version`, `/info`, container create/list/inspect/start/stop/restart/delete/logs, and image list/create.
- **Documentation & GitHub Pages (`docs/`, `site/`, `.github/workflows/pages.yml`)**:
  - Added focused guides ([docs/SHARED_VM.md](docs/SHARED_VM.md), [docs/MCP.md](docs/MCP.md), [docs/REGISTRY_SECURITY.md](docs/REGISTRY_SECURITY.md)), refreshed Dark/Light English GUI screenshots, and built a zero-dependency static GitHub Pages site (`site/`) with `EN / KO` and `Dark / Light` toggles.

### Changed
- **Full Repository Modularization**: Split all 24 production Rust files exceeding 450 lines into cohesive directory modules (`src/cli/`, `src/build/`, `src/container/`, `src/compose/`, `src/docker_api_handlers/`, `src/oci/erofs_writer/`, `src/oci/pull/`, `src/kernel/`, `src/volume/`, `src/virtio/`, `src/vmm/`, `src/whpx/`, `crates/tinbox-ui/src/`). Result: **0 files > 450 production lines** across 233 `.rs` files, `cargo fmt` clean, `clippy -D warnings` clean, `cargo deny check` passing, and **183/183 workspace tests passing**.

## [v0.2.0] - 2026-12-29

### Added
- **Zero-override official Docker image support** on writable `OverlayFS`:
  - Preserves image `/run` directories (e.g. `/run/postgresql` owned by `70:70`) by removing the blank `tmpfs` mount over `/run` in guest init (`artifacts/whpx_ctr_init.c`).
  - Automatic empty named-volume ownership synchronization from the mounted image directory owner or container `USER`.
  - `tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>]` support in pure-Rust `mkfs_ext2_with_owner` (`src/volume/`, `src/cli/compose_vol.rs`).
- **NUL-delimited `encode_cmd_txt`** (`src/oci/erofs_writer/`) shared across CLI pull, Dockerfile build, and GUI pull (`crates/tinbox-ui/src/ops_actions.rs`) so multi-line shell entrypoints stay intact.
- **Verified zero-override live compatibility** (OpenVMM 2 vCPU): `caddy:2-alpine` (`1.15 s` HTTP 200), `ghcr.io/kellnr/kellnr:5` (`update-ca-certificates` + `/api/v1/health` `2.45 s`), and `postgres:18-alpine` (official `docker-entrypoint.sh`, `initdb`+SQL `3.46 s`, persistence restart `1.71 s`).

## [v0.1.1] - 2026-12-29

### Fixed
- **Portable & WinGet engine root resolution** (`src/oci/store.rs`, `crates/tinbox-ui/src/ops.rs`): canonicalizes `current_exe()` (stripping Windows `\\?\` verbatim prefixes) so WinGet portable symlinks and invocations from unrelated working directories locate the installed `artifacts/` and sibling `tinbox.exe`.
- **HTTPS kernel fetch TLS connector** (`src/kernel/`): configures `native-tls` on `ureq::AgentBuilder` so `tinbox kernel fetch` downloads and verifies Ed25519-signed kernels from GitHub Releases over HTTPS.

### Added
- **SignPath Foundation code signing policy** in [README.md](README.md#code-signing-policy) and release notes.

## [v0.1.0] - 2026-12-29

### Added
- **Standalone `tinbox` & `tinbox-ui` Cargo workspace** dual-licensed under `MIT OR Apache-2.0` ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
- **Dual native Windows microVM backends**:
  - `--backend whpx`: direct-boot WHPX engine with `virtio-blk`, `virtio-fs`, `virtio-vsock`, `virtio-net` (`smoltcp`), and pure-Rust `ext2` named block volumes.
  - `--backend openvmm`: Microsoft `OpenVMM v0.6.0` (MIT) SMP backend with ACPI/PCI, VMBus `--disk`, `consomme` NAT, `ttrpc` `SaveVM`/`RestoreVM` snapshots, and 3-step graceful shutdown.
- **High-throughput OCI v2 → pure-Rust `EROFS` pipeline**: parallel layer decompression using `flate2` (`zlib-rs` SIMD) and overlapped SHA-256 verification.
- **Docker-compatible CLI**: `pull`, `images`, `rmi`, `build` (multi-stage `Dockerfile` + build cache), `run`, `exec`, `ps`, `logs`, `stop`, `rm`, `inspect`, `stats`, `volume`, `compose`, `snapshot`, and `kernel`.
- **Two native UIs**: `tinbox tui` (`ratatui 0.29` + `crossterm`) and `tinbox-ui` (`egui`/`eframe 0.31`, Phosphor Icons Regular MIT).
- **External `GPL-2.0-only` kernel boundary**: `tinbox kernel status|set|fetch` with pure-Rust RFC 8032 Ed25519 signature + SHA-256 verification.
- **Release & packaging automation**: CI/release workflows, `packaging/inno/tinbox.iss` (per-user Inno Setup 6 Windows installer), `scripts/build_release.py`, `scripts/setup-runtime.ps1`, kernel release signer, and WinGet manifest drafts.
