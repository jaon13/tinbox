# Release Guide (`jaon13/tinbox`)

This guide walks through publishing `tinbox` `v0.3.0` cleanly with full license separation (`MIT OR Apache-2.0` vs external `GPL-2.0-only` Linux kernels), reproducible GitHub Releases, GitHub Pages deployment, optional SignPath Foundation code signing, `crates.io`, and `winget`.

---

## 1. Verify & Push Source Repository (`jaon13/tinbox`)

1. Confirm local checks pass and forbidden artifacts are excluded (`*.elf`, `*.erofs`, `*.img`, `openvmm.exe`, `whpx-ctr-init`, `tinbox-guestd`, `dist/`, `.cache/`, `target/`, `*.priv`):
   ```powershell
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo deny check
   git ls-files | Select-String '\.elf$|\.erofs$|openvmm\.exe|whpx-ctr-init$|tinbox-guestd$|\.priv$|^dist/'
   ```
   (The `git ls-files` command must return nothing.)
2. Push `main`:
   ```powershell
   git push origin main
   ```
3. Verify `.github/workflows/ci.yml` passes on `windows-latest`.

## 2. Publish GitHub Pages (`https://jaon13.github.io/tinbox/`)

1. In GitHub repository settings: **Settings → Pages → Build and deployment → Source: `GitHub Actions`**.
2. Pushing changes under `site/**` or `.github/workflows/pages.yml` automatically deploys the pure-static site via `.github/workflows/pages.yml` (`actions/deploy-pages@v4`).
3. You can also trigger a manual deploy from **Actions → Deploy GitHub Pages → Run workflow**.

## 3. Publish External Kernel Release (`jaon13/tinbox-kernels`)

Linux guest kernels (`GPL-2.0-only`) are hosted separately from `jaon13/tinbox`:

- **`r1` (`kernels-v6.12.123-r1`)**: `vmlinux-engine-v1.elf` (WHPX) and `vmlinux-openvmm-v1.elf` (isolated OpenVMM).
- **`r2` (`kernels-v6.12.123-r2`)**: adds **`vmlinux-openvmm-v2.elf`** (Shared OpenVMM VM default) + Ed25519 signature and SHA-256 manifest.

Steps for publishing a new kernel release:

1. Ensure `jaon13/tinbox-kernels` contains the matching kernel configs, `scripts/sign_release.py`, and `.github/workflows/release-kernels.yml`.
2. Ensure the offline production Ed25519 private key is stored only in the `KERNEL_SIGNING_PRIVATE_KEY` GitHub Secret (never reuse `dev-only-key.priv`!).
3. Push tag `kernels-v6.12.123-r2` on `jaon13/tinbox-kernels` (or run workflow dispatch) to build, sign, and publish release assets.
4. Confirm `DEFAULT_KERNEL_RELEASE_PUBKEY_HEX` in `src/kernel/` matches the production public key before tagging `v0.3.0`.

Detailed schema and key rotation steps: [scripts/kernel-release/HOSTING_GUIDE.md](../scripts/kernel-release/HOSTING_GUIDE.md).

## 4. Publish `v0.3.0` GitHub Release (`jaon13/tinbox`)

> **Pre-tag CI note**: Before tagging `v0.3.0`, ensure `.github/workflows/release.yml` builds **both** static musl guest binaries inside `build-init` and packages them into the Windows release ZIP:
> - `artifacts/whpx-ctr-init` (from `artifacts/whpx_ctr_init.c`, Alpine 3.21 musl)
> - `artifacts/tinbox-guestd` (static musl Rust build for the Shared OpenVMM VM)

1. Tag and push `v0.3.0`:
   ```powershell
   git tag v0.3.0
   git push origin v0.3.0
   ```
2. `.github/workflows/release.yml` automatically:
   - Builds static `musl` guest binaries (`whpx-ctr-init` and `tinbox-guestd`) on `ubuntu-24.04`
   - Runs `cargo fmt --all --check`, `clippy -D warnings`, `cargo test --workspace`, and `cargo build --release --workspace` on `windows-latest`
   - Ensures Inno Setup 6 is installed and runs `python scripts/build_release.py --version <tag> --skip-build --installer` to generate `dist/tinbox-v0.3.0-x86_64-pc-windows-msvc.zip`, `dist/tinbox-v0.3.0-x86_64-pc-windows-msvc-setup.exe` (per-user default, `PATH` toggle, Start Menu & optional Desktop shortcut), and `dist/SHA256SUMS` (including `tinbox-guestd`, `whpx-ctr-init`, and `skills/tinbox/SKILL.md`, strictly excluding `*.elf`, `*.priv`, and `openvmm.exe`)
   - Uploads `tinbox-release-unsigned` workflow artifact (for SignPath handoff)
   - Publishes GitHub Release `v0.3.0`
   - Runs `publish-crates` job (`CARGO_REGISTRY_TOKEN` secret) to publish `tinbox-proto`, `tinbox`, and `tinbox-ui` to `crates.io` in strict dependency order

## 5. Free OSS Authenticode Code Signing (SignPath Foundation)

1. Configure the SignPath project + GitHub Actions connector to consume the `tinbox-release-unsigned` artifact from `.github/workflows/release.yml` and attach the signed ZIP + updated `SHA256SUMS` to the GitHub Release.
2. Update `InstallerSha256` in `packaging/winget/jaon13.tinbox/jaon13.tinbox.installer.yaml` to match the final signed ZIP.

## 6. Publish to `crates.io`

Publish in strict dependency order, waiting until `crates.io` indexes each crate (~1–2 min) before publishing the next:

```powershell
cargo login
cargo publish -p tinbox-proto
# Wait until crates.io indexes tinbox-proto 0.3.0
cargo publish -p tinbox
# Wait until crates.io indexes tinbox 0.3.0
cargo publish -p tinbox-ui
```

Local dry-run verification (before publishing):

```powershell
cargo package -p tinbox-proto --allow-dirty
cargo package -p tinbox --list --allow-dirty       # confirm skills/tinbox/SKILL.md is included
cargo package -p tinbox-ui --list --allow-dirty    # confirm build.rs and assets/locales/*.json are included
```

> **Note**: `crates.io` releases are immutable. Publish only from a clean, tagged `v0.3.0` commit after CI passes. `tinbox-guestd` is excluded from the workspace (`exclude = ["crates/tinbox-guestd"]`) and shipped as a static Linux musl binary in the GitHub Release ZIP instead.

## 7. Submit WinGet Package (`winget-pkgs`)

Once the initial package PR (`microsoft/winget-pkgs#519958`) is merged, `.github/workflows/release.yml` automatically submits version update PRs via the `publish-winget` job (`vedantmgoyal9/winget-releaser@v2` using the `WINGET_TOKEN` repository secret and matching `tinbox-<tag>-x86_64-pc-windows-msvc-setup.exe`).

- **Automatic**: runs on every `v*` tag release (skips gracefully with a notice if `jaon13.tinbox` is not yet merged in `microsoft/winget-pkgs`).
- **Manual**: run **Actions → Release → Run workflow** with `tag=v0.3.0` and `publish_winget=true` once `#519958` is merged.

For manual manifest fallback / validation:

1. Update `PackageVersion` and `InstallerSha256` in [jaon13.tinbox.installer.yaml](../packaging/winget/jaon13.tinbox/jaon13.tinbox.installer.yaml) to match the published GitHub Release asset (uppercase hex).
2. Validate manifests locally:
   ```powershell
   winget validate --manifest packaging\winget\jaon13.tinbox
   ```
3. Copy `packaging/winget/jaon13.tinbox/*.yaml` into `manifests/j/jaon13/tinbox/0.3.0/` in a fork of `microsoft/winget-pkgs` and open a PR.
