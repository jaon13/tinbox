# Changelog

All notable changes to `tinbox` and `tinbox-ui` are documented in this file.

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
