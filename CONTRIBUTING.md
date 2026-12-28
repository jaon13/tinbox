# Contributing to tinbox

Thank you for contributing to `tinbox`!

## Licensing

`tinbox` and `tinbox-ui` are dual-licensed under **`MIT OR Apache-2.0`** ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)). Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this repository shall be dual-licensed as above, without additional terms or conditions.

## Hard Policy Rules

- **Zero `GPL` binaries or crates in Git**: Never commit `vmlinux*.elf`, `bin/openvmm.exe`, `artifacts/whpx-ctr-init`, `dist/`, `*.priv`, or copyleft Rust crates. All external kernel binaries are distributed separately (see [scripts/kernel-release/HOSTING_GUIDE.md](scripts/kernel-release/HOSTING_GUIDE.md)).
- **Preserve guest protocol compatibility**: Keep internal guest tokens (`whpx.*`, `/sbin/whpx-ctr-init`, `/etc/whpx-ctr/*`, `[WHPX-CTR-EXIT]`) intact unless coordinating a matching guest init rebuild.
- **Rust safety & lints**:
  - No `.unwrap()`, `.expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or `dbg!()` in production code.
  - Every `unsafe` block requires an adjacent `// SAFETY:` comment; every `unsafe fn` requires `# Safety` documentation.

## Development Workflow

```powershell
# Format check
cargo fmt --all --check

# Clippy (warnings as errors)
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit tests
cargo test --workspace

# Dependency & license policy check
cargo deny check

# Release build
cargo build --release --workspace
```

## Pull Requests

1. Fork `https://github.com/jaon13/tinbox` and create a feature branch.
2. Keep changes focused and add unit tests for new behavior.
3. Ensure all checks above pass locally and CI stays green.
4. For release instructions, see [docs/RELEASE_GUIDE.md](docs/RELEASE_GUIDE.md).
