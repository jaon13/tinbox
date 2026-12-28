# Third-Party Notices & License Boundary

`tinbox` and `tinbox-ui` are dual-licensed under **`MIT OR Apache-2.0`** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

## 1. First-Party Workspace Components

| Component | Path | License | Notes |
|---|---|---|---|
| `tinbox` (core library, CLI & TUI) | `.` | `MIT OR Apache-2.0` | Matches `Cargo.toml` SPDX expression |
| `tinbox-ui` (native desktop GUI) | `crates/tinbox-ui` | `MIT OR Apache-2.0` | Matches `crates/tinbox-ui/Cargo.toml` SPDX expression |

## 2. Bundled Assets & Rust Crate Dependencies

| Component | Version | License | Source / Notice |
|---|---|---|---|
| **Phosphor Icons Regular** | `v2.1.1` | `MIT` | `crates/tinbox-ui/assets/fonts/Phosphor.ttf` ([LICENSE-PHOSPHOR-MIT.txt](crates/tinbox-ui/assets/fonts/LICENSE-PHOSPHOR-MIT.txt)) |
| **Rust crate dependencies** | locked in `Cargo.lock` | Permissive only (`cargo-deny` allowlist) | `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `CDLA-Permissive-2.0`, `Unicode-3.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `MPL-2.0`, `Zlib`, `Unlicense`, `0BSD`, `CC0-1.0`, `MIT-0` — **0 GPL/AGPL crates** (enforced by [deny.toml](deny.toml)) |

## 3. External Optional Runtime Dependencies (NOT Bundled in Repository)

| Component | Version | License | Separation & Distribution |
|---|---|---|---|
| **Microsoft OpenVMM** (`openvmm.exe`) | `v0.6.0` | `MIT` | External optional VMM backend binary executed as a separate process (`--backend openvmm`); excluded from Git via `.gitignore` |
| **Linux Guest Kernel** (`vmlinux`) | `6.12.123 LTS` | **`GPL-2.0-only`** | External runtime dependency across the hypervisor boundary. **NOT bundled in this repository** (excluded via `.gitignore`). Users configure or download it externally via `tinbox kernel set <path>` or `tinbox kernel fetch --manifest <url>` (Ed25519 + SHA-256 verified). Upstream source: <https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.123.tar.xz> |
