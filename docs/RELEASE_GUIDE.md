# Release Guide (`jaon13/tinbox`)

This guide walks through publishing `tinbox` `v0.1.0` cleanly with full license separation (`MIT OR Apache-2.0` vs external `GPL-2.0-only` Linux kernels), reproducible GitHub Releases, optional SignPath Foundation code signing, `crates.io`, and `winget`.

---

## 1. Push Source Repository (`jaon13/tinbox`)

1. Confirm local commit is clean and excludes `*.elf`, `openvmm.exe`, `whpx-ctr-init`, `dist/`, and `*.priv`:
   ```powershell
   git status --short
   git ls-files | Select-String '\.elf$|openvmm\.exe|whpx-ctr-init$|\.priv$|^dist/'
   ```
   (The second command must return nothing.)
2. Create public GitHub repo `jaon13/tinbox` and push `main`:
   ```powershell
   gh repo create jaon13/tinbox --public --source . --remote origin --push
   ```
3. Verify `.github/workflows/ci.yml` passes on `windows-latest`.

## 2. Publish External Kernel Release (`jaon13/tinbox-kernels`)

Linux guest kernels (`GPL-2.0-only`) are hosted separately from `jaon13/tinbox`:

1. Create a public GitHub repo `jaon13/tinbox-kernels` containing:
   - `configs/engine.config` (copy from `artifacts/engine-v1.config`)
   - `configs/openvmm.config` (copy from `artifacts/openvmm-v1.config`)
   - `scripts/sign_release.py` (copy from `scripts/kernel-release/sign_release.py`)
   - `.github/workflows/release-kernels.yml` (copy from `scripts/kernel-release/release-kernels.yml`)
2. Generate an **offline production Ed25519 keypair** (never reuse `dev-only-key.priv`!):
   ```powershell
   python scripts/kernel-release/sign_release.py --keygen --priv-out prod-kernel.priv --pub-out prod-kernel.pub
   ```
3. Add `prod-kernel.priv` content (64 lowercase hex chars) to `jaon13/tinbox-kernels` GitHub Secret `KERNEL_SIGNING_PRIVATE_KEY`, then store the offline key safely outside any repo.
4. Push tag `kernels-v6.12.123-r1` on `jaon13/tinbox-kernels` (or run workflow dispatch) to build, sign, and publish the 8 release assets.
5. Update `DEFAULT_KERNEL_RELEASE_PUBKEY_HEX` in [src/kernel.rs](../src/kernel.rs) with the production `prod-kernel.pub` hex and commit before tagging `v0.1.0`.

Detailed schema and key rotation steps: [scripts/kernel-release/HOSTING_GUIDE.md](../scripts/kernel-release/HOSTING_GUIDE.md).

## 3. Publish `v0.1.0` GitHub Release (`jaon13/tinbox`)

1. Tag and push `v0.1.0`:
   ```powershell
   git tag v0.1.0
   git push origin v0.1.0
   ```
2. `.github/workflows/release.yml` automatically:
   - Builds static `musl` guest init (`whpx-ctr-init`) on `ubuntu-24.04`
   - Runs `cargo fmt --all --check`, `clippy -D warnings`, `cargo test --workspace`, and `cargo build --release --workspace` on `windows-latest`
   - Runs `scripts/build-release.ps1` to generate `dist/tinbox-v0.1.0-x86_64-pc-windows-msvc.zip` + `dist/SHA256SUMS`
   - Uploads `tinbox-release-unsigned` workflow artifact (for SignPath handoff)
   - Publishes GitHub Release `v0.1.0`

## 4. Free OSS Authenticode Code Signing (SignPath Foundation)

1. Once `jaon13/tinbox` is public with MFA enabled and at least one public release, apply at `https://signpath.org/terms` (Open Source program — free for OSI-licensed `MIT OR Apache-2.0` repos).
2. After approval, configure SignPath project + GitHub Actions connector to consume the `tinbox-release-unsigned` artifact from `.github/workflows/release.yml` and attach the signed ZIP + updated `SHA256SUMS` to the GitHub Release.
3. Update `InstallerSha256` in `packaging/winget/jaon13.tinbox/jaon13.tinbox.installer.yaml` to match the final signed ZIP.

## 5. Publish to `crates.io`

Publish in dependency order (library/CLI first, GUI second):

```powershell
cargo login
cargo publish -p tinbox
# Wait until crates.io indexes tinbox 0.1.0 (~1-2 min)
cargo publish -p tinbox-ui
```

Local dry-run verification (before publishing):

```powershell
cargo package -p tinbox --list --allow-dirty
cargo package -p tinbox --allow-dirty
cargo package -p tinbox-ui --list --allow-dirty
# Note: `cargo package -p tinbox-ui` succeeds once `tinbox 0.1.0` is indexed on crates.io.
```

## 6. Submit WinGet Package (`winget-pkgs`)

1. Update `InstallerSha256` in [jaon13.tinbox.installer.yaml](../packaging/winget/jaon13.tinbox/jaon13.tinbox.installer.yaml) to match the published GitHub Release ZIP (uppercase hex).
2. Validate manifests locally:
   ```powershell
   winget validate --manifest packaging\winget\jaon13.tinbox
   ```
3. Copy `packaging/winget/jaon13.tinbox/*.yaml` into `manifests/j/jaon13/tinbox/0.1.0/` in a fork of `microsoft/winget-pkgs` and open a PR.
