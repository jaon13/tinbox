# tinbox

**Lightweight native Windows microVM container engine** — built in Rust on Windows Hypervisor Platform (`WHPX`) and Microsoft `OpenVMM`, with OCI Registry v2 pull, a pure-Rust `EROFS` image builder, Compose mesh networking, a Lazydocker-style TUI, and an OrbStack-style desktop GUI.

Dual-licensed under **`MIT OR Apache-2.0`** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

> **External Kernel Notice**: No `GPL-2.0-only` Linux kernel binary is bundled in this repository. `tinbox` runs Linux kernels across the hypervisor boundary as an external runtime dependency. See [External Runtime & License Boundary](#external-runtime--license-boundary) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

---

## Architecture

```mermaid
flowchart LR
    CLI["tinbox CLI"] --> CORE["tinbox core (Rust)"]
    TUI["tinbox tui (ratatui)"] --> CORE
    GUI["tinbox-ui (egui/eframe)"] --> CORE
    CORE --> OCI["OCI v2 Pull + Parallel zlib-rs EROFS"]
    CORE --> WHPX["WHPX Backend (1-vCPU fast boot)"]
    CORE --> OVMM["OpenVMM Backend (SMP, ttrpc snapshot, disk)"]
    WHPX --> GUEST["External Linux 6.12.123 LTS (GPL-2.0-only)"]
    OVMM --> GUEST
```

## Key Features

- **Dual native VMM backends**:
  - `--backend whpx`: minimal direct-boot WHPX engine with `virtio-blk`, `virtio-fs`, `virtio-vsock`, `virtio-net` (`smoltcp`), and pure-Rust `ext2` block volumes.
  - `--backend openvmm`: Microsoft `OpenVMM v0.6.0` (MIT) SMP backend with ACPI/PCI, VMBus `--disk`, `consomme` NAT, `ttrpc` `SaveVM`/`RestoreVM` snapshots, and 3-step graceful shutdown.
- **Fast OCI → EROFS pipeline**: parallel layer decompression with `flate2` (`zlib-rs` SIMD) and overlapped SHA-256 verification.
- **Docker-compatible workflow**: `pull`, `images`, `rmi`, `build` (multi-stage `Dockerfile` + `.cache/build-cache/`), `run` (`-it`, `-d`, `--name`, `-e`, `-w`, `-u`, `-v`, `-p`, `--net`, `--rm`), `exec`, `ps`, `logs`, `stop`, `rm`, `inspect`, `stats`, `volume`, `compose` (private mesh + DNS), `snapshot`, and `kernel`.
- **Two native UIs**:
  - `tinbox tui`: Lazydocker-style terminal dashboard (`ratatui 0.29` + `crossterm`).
  - `tinbox-ui`: OrbStack-style native Windows desktop app (`egui`/`eframe 0.31`, Phosphor Icons Regular MIT).
- **Verified compatibility**: tested with `alpine:latest`, `redis:7-alpine`, `python:3.12-slim` (Debian glibc 2.41), `node:22-alpine`, and `postgres:16-alpine` (non-root UID 70 + persistent volume).

## Measured Benchmarks (Windows 11, WHPX / OpenVMM)

| Metric | Result | Notes |
|---|---|---|
| Minimal WHPX cold boot (P50) | **115.78 ms** | Uncompressed ELF `vmlinux` + immutable `EROFS` |
| CoW VM snapshot restore (P50) | **22.86 ms** (WHPX) / **33.30 ms** (OpenVMM 1 vCPU) | Template SHA-256 unchanged |
| `EROFS` build (`redis:7-alpine`) | **118.35 ms** (1.95×) | Parallel `zlib-rs` SIMD layers |
| `EROFS` build (`python:3.12-slim`) | **476.79 ms** (1.35×) | Debian glibc 2.41 |
| `EROFS` build (`node:22-alpine`) | **807.49 ms** (1.32×) | Multi-layer image |
| `EROFS` build (`postgres:16-alpine`) | **1,351.41 ms** (1.24×) | Warm re-pull fast-path: `0.0 ms` |
| Compose DNS cold #1 (OpenVMM↔OpenVMM) | **30.41 ms** (33.74×) | Blocking `AF_UNIX` + readiness gate |
| Compose DNS P50 (`N=10`) | **13.21 ms** | Mixed DNS cold #1: **8.81 ms** |
| `exec` round-trip latency | **4.48–4.68 ms** | `WHPX-EXEC/1` loopback TCP |
| `OpenVMM` 4-vCPU scaling | **3.73×** | `consomme` RTT P50 **6.18 ms**, peak **49.27 MiB/s** |
| `OverlayFS/EROFS` (`1,000×64B`) | **20.09 ms** | vs WSL2 9P baseline |

## Desktop GUI Preview (`tinbox-ui`)

| Containers | Compose Stacks | Snapshots & Command Palette |
|---|---|---|
| ![Tinbox Containers](docs/screenshots/gui_containers.png) | ![Tinbox Compose](docs/screenshots/gui_compose_split.png) | ![Tinbox Snapshots](docs/screenshots/gui_snapshots_palette.png) |

## Quickstart

### Requirements

- Windows 10/11 (x64) with **Windows Hypervisor Platform** enabled
- Rust stable toolchain (`cargo`, `rustfmt`, `clippy`)
- External Linux guest kernels placed under `artifacts/` (or configured via `tinbox kernel set` / `fetch`):
  - `artifacts/vmlinux-engine-v1.elf` (WHPX backend)
  - `artifacts/vmlinux-openvmm-v1.elf` (OpenVMM backend)
  - `artifacts/whpx-ctr-init` (guest init binary)
- Optional: `bin/openvmm.exe` (Microsoft OpenVMM `v0.6.0`, MIT) for `--backend openvmm`

### Build

```powershell
cargo build --release --workspace
```

### Common Commands

```powershell
# Check external kernel configuration
.\target\release\tinbox.exe kernel status

# Pull an OCI image into local EROFS cache
.\target\release\tinbox.exe pull alpine:latest

# Run on default WHPX backend
.\target\release\tinbox.exe run --rm alpine:latest -- echo "hello from tinbox"

# Run on OpenVMM SMP backend
.\target\release\tinbox.exe run --rm --backend openvmm --cpus 2 alpine:latest -- nproc

# Detached container lifecycle
.\target\release\tinbox.exe run -d --name demo --backend openvmm -p 18094:8080 alpine:latest -- sh -c "sleep 60"
.\target\release\tinbox.exe ps
.\target\release\tinbox.exe logs demo
.\target\release\tinbox.exe exec demo -- uname -a
.\target\release\tinbox.exe stop demo
.\target\release\tinbox.exe rm demo

# Terminal UI (Lazydocker-style)
.\target\release\tinbox.exe tui

# Desktop GUI (OrbStack-style)
.\target\release\tinbox-ui.exe
```

## Release & Distribution

- **Changelog**: [CHANGELOG.md](CHANGELOG.md)
- **Release Guide** (GitHub Releases, `tinbox-kernels`, SignPath Foundation, `crates.io`, `winget`): [docs/RELEASE_GUIDE.md](docs/RELEASE_GUIDE.md)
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
