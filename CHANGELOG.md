# Changelog

All notable changes to `tinbox` and `tinbox-ui` are documented in this file.

## [0.3.0] - 2026-12-29

### Added
- **System Tray & Windows Auto-Start (`tinbox-ui`)**:
  - Native Win32 system tray icon and popup menu (`Open Tinbox`, live container/API status line, `Stop All Containers`, `Quit Tinbox`) with hover tooltip on a dedicated message thread (`crates/tinbox-ui/src/tray.rs`, `crates/tinbox-ui/src/tray_ffi.rs`).
  - Per-user Windows startup integration via pure `advapi32` FFI writing `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tinbox` (`crates/tinbox-ui/src/autostart.rs`) plus `--minimized` launch support (`crates/tinbox-ui/src/main.rs`).
  - Persistent shared settings at `.cache/settings.json` (`src/settings.rs`) and a new **Settings** view (`crates/tinbox-ui/src/views/settings.rs`) managing tray behavior, auto-start, restart watchdog, and Named Pipe API toggles.
- **Multi-Language Desktop UI & Dynamic CJK/Latin Fonts (`tinbox-ui`)**:
  - Added built-in **English (`en`)**, **Korean (`ko`)**, **Spanish (`es`)**, **Simplified Chinese (`zh-CN`)**, and **Japanese (`ja`)** translations under `crates/tinbox-ui/assets/locales/*.json` with compile-time auto-discovery (`crates/tinbox-ui/build.rs`), automatic OS language detection (`GetUserDefaultUILanguage`), and automatic English fallback (`crates/tinbox-ui/src/i18n.rs`).
  - Dynamic Windows system font loading (`segoeui.ttf`, `malgun.ttf`, `YuGothM.ttc`, `msyh.ttc`) switched live without restarting or inflating binary size, plus `--lang <code>` CLI override.
- **No-Console Windows GUI Launch (`tinbox-ui`, `tinbox`)**:
  - Linked `tinbox-ui.exe` with `windows_subsystem = "windows"` and applied `CREATE_NO_WINDOW` when spawning `tinbox.exe` and `openvmm.exe` from the GUI.
- **Optional Network Performance Tuning (`src/settings.rs`, `src/vsock_fwd.rs`, `src/virtio/net.rs`, `src/virtio/vsock.rs`)**:
  - Added `NetTuningConfig` (persisted in `.cache/settings.json`, overridable via `TINBOX_NET_*` env vars) and a **Network Performance** card in **Settings** covering OpenVMM direct `virtio-vsock` port forwards + 128 KiB mesh relay, WHPX `VirtioNet` fast-path (batch TX poll, 512 KiB TCP buffers, direct copy, throttled stats), WHPX `VirtioNet` jumbo MTU (9000) + `GUEST_CSUM` offload, WHPX `VirtioVsock` fast-path (1 MiB buffer, 64 KiB scratch), and OpenVMM NIC mode (`consomme`, `kernel-vmnic`, `dio`).
  - Defaults tuned by live release A/B benchmarks: `virtio_vsock_fast_path = true` (P95 RTT `-18.8%`: `1.529 -> 1.241 ms`, peak `154.9 MiB/s`), `openvmm_vsock_fwd = false` (`consomme` wins peak `560.1 vs 407.1 MiB/s` and RTT `0.189 vs 0.280 ms`), `virtio_net_jumbo_mtu = false` (experimental), `openvmm_net_mode = consomme`.
- **Network Port Topology View (`tinbox-ui`)**:
  - Upgraded **Network** tab (`crates/tinbox-ui/src/views/network.rs`, `network_model.rs`, `network_remote.rs`, `network_canvas.rs`, `network_draw.rs`) with a 4-layer `egui::Painter` canvas (`bg -> lines -> blades -> container-edge dots -> pop-tip`): container-edge dots only (zero line/socket-side dots), hover pop-tips, port numbers drawn strictly below connection lines, visibly preserved dimmed container outlines, and support for both directed `depends_on`/Compose Mesh links and shared Docker bridge networks.
- **Read-Only Remote SSH Docker Hosts (`src/remote_docker.rs`, `tinbox-ui`)**:
  - Generic Settings-configured SSH host registry in `.cache/settings.json` (`remote_hosts`, strict validation against option/shell injection, `CREATE_NO_WINDOW` on Windows, zero hardcoded hosts).
  - Single-shot read-only `ssh` + `docker inspect` collector powering the **Network** tab host selector (`Local`, configured SSH hosts, `+ SSH`, `새로고침`) and the 4th **Settings** card (`crates/tinbox-ui/src/views/settings_remote.rs`) with `Test`, `Network`, and `Delete` actions.
- **Container Restart Policies & Watchdog**:
  - `--restart <policy>` support on `tinbox run` (`no`, `always`, `unless-stopped`, `on-failure[:max]`) with exponential backoff (`1s -> 2s -> 4s -> 8s -> 16s -> 30s` cap) and background watchdog (`src/restart.rs`).
  - New lifecycle commands `tinbox start <id|name>`, `tinbox restart [-t <sec>] [--json] <id|name>`, and foreground engine daemon `tinbox daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>] [--once-ms <ms>]` (`src/daemon.rs`, `src/main.rs`).
- **Docker-Compatible Named Pipe API (`v1.45`)**:
  - Pure Win32 Named Pipe HTTP/1.1 server secured with a current-user SDDL ACL (`D:(A;;GA;;;<USER_SID>)`) on default pipe `\\.\pipe\tinbox_engine` and optional Docker Desktop compatibility pipe `\\.\pipe\docker_engine` (`src/win_pipe.rs`, `src/docker_api.rs`).
  - Engine API handlers (`src/docker_api_handlers.rs`, reporting `Server: Tinbox/0.3.0`) covering `/_ping`, `/version`, `/info`, container create/list/inspect/start/stop/restart/delete/logs, and image list/create.

## [v0.2.0] - 2026-12-29

### Added
- **Zero-override official Docker image support** on writable `OverlayFS`:
  - Preserves image `/run` directories (e.g. `/run/postgresql` owned by `70:70`) by removing the blank `tmpfs` mount over `/run` in guest init (`artifacts/whpx_ctr_init.c`).
  - Automatic empty named-volume ownership synchronization from the mounted image directory owner or container `USER`.
  - `tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>]` support in pure-Rust `mkfs_ext2_with_owner` (`src/volume.rs`, `src/main.rs`).
- **NUL-delimited `encode_cmd_txt`** (`src/oci/erofs_writer.rs`) shared across CLI pull, Dockerfile build, and GUI pull (`crates/tinbox-ui/src/ops_actions.rs`) so multi-line shell entrypoints stay intact.
- **Verified zero-override live compatibility** (OpenVMM 2 vCPU): `caddy:2-alpine` (`1.15 s` HTTP 200), `ghcr.io/kellnr/kellnr:5` (`update-ca-certificates` + `/api/v1/health` `2.45 s`), and `postgres:18-alpine` (official `docker-entrypoint.sh`, `initdb`+SQL `3.46 s`, persistence restart `1.71 s`).

## [v0.1.1] - 2026-12-29

### Fixed
- **Portable & WinGet engine root resolution** (`src/oci/store.rs`, `crates/tinbox-ui/src/ops.rs`): canonicalizes `current_exe()` (stripping Windows `\\?\` verbatim prefixes) so WinGet portable symlinks and invocations from unrelated working directories (even other Rust repos containing `Cargo.toml`) locate the installed `artifacts/` and sibling `tinbox.exe`.
- **HTTPS kernel fetch TLS connector** (`src/kernel.rs`): configures `native-tls` on `ureq::AgentBuilder` so `tinbox kernel fetch` downloads and verifies Ed25519-signed kernels from GitHub Releases over HTTPS.

### Added
- **SignPath Foundation code signing policy** in [README.md](README.md#code-signing-policy) and release notes.

## [v0.1.0] - 2026-12-29

### Added
- **Standalone `tinbox` & `tinbox-ui` Cargo workspace** dual-licensed under `MIT OR Apache-2.0` ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).
- **Dual native Windows microVM backends**:
  - `--backend whpx`: direct-boot WHPX engine with `virtio-blk`, `virtio-fs`, `virtio-vsock`, `virtio-net` (`smoltcp`), and pure-Rust `ext2` named block volumes.
  - `--backend openvmm`: Microsoft `OpenVMM v0.6.0` (MIT) SMP backend with ACPI/PCI, VMBus `--disk`, `consomme` NAT, `ttrpc` `SaveVM`/`RestoreVM` snapshots, and 3-step graceful shutdown.
- **High-throughput OCI v2 → pure-Rust `EROFS` pipeline**: parallel layer decompression using `flate2` (`zlib-rs` SIMD) and overlapped SHA-256 verification.
- **Docker-compatible CLI**: `pull`, `images`, `rmi`, `build` (multi-stage `Dockerfile` + build cache), `run` (`-it`, `-d`, `--name`, `-e`, `-w`, `-u`, `-v`, `-p`, `--net`, `--rm`), `exec`, `ps`, `logs`, `stop`, `rm`, `inspect`, `stats`, `volume`, `compose` (private mesh + DNS), `snapshot`, and `kernel`.
- **Two native UIs**:
  - `tinbox tui`: Lazydocker-style terminal dashboard (`ratatui 0.29` + `crossterm`).
  - `tinbox-ui`: OrbStack-style Windows desktop app (`egui`/`eframe 0.31`, Phosphor Icons Regular MIT).
- **External `GPL-2.0-only` kernel boundary**: `tinbox kernel status|set|fetch` with pure-Rust RFC 8032 Ed25519 signature + SHA-256 verification.
- **Release & packaging automation**:
  - GitHub Actions CI ([.github/workflows/ci.yml](.github/workflows/ci.yml)) and Release workflow ([.github/workflows/release.yml](.github/workflows/release.yml))
  - Portable Windows release packager ([scripts/build-release.ps1](scripts/build-release.ps1)) and runtime setup helper ([scripts/setup-runtime.ps1](scripts/setup-runtime.ps1))
  - External kernel release packager & signer ([scripts/kernel-release/build_kernel_release.ps1](scripts/kernel-release/build_kernel_release.ps1), [scripts/kernel-release/sign_release.py](scripts/kernel-release/sign_release.py))
  - WinGet portable manifest drafts ([packaging/winget/jaon13.tinbox/](packaging/winget/jaon13.tinbox/jaon13.tinbox.yaml))
