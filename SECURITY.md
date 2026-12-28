# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |

## Reporting a Vulnerability

Please report security issues privately via **GitHub Security Advisories** on `https://github.com/jaon13/tinbox/security/advisories/new` (do **not** open a public issue with exploit details).

Include:
1. Affected component (`tinbox` CLI/TUI, `tinbox-ui`, `whpx-ctr-init`, or kernel release tooling).
2. Version / commit SHA and Windows version.
3. Minimal reproduction steps and expected vs actual behavior.

## Security Model & Trust Boundaries

- **Hypervisor isolation**: Each container runs inside its own microVM via Windows Hypervisor Platform (`WHPX`) or Microsoft `OpenVMM` (MIT).
- **External kernel supply chain (`GPL-2.0-only`)**:
  - `tinbox` does not bundle Linux `vmlinux` binaries in its source repository or release ZIP.
  - `tinbox kernel fetch --manifest <url> --profile whpx|openvmm` verifies raw manifest bytes with strict pure-Rust RFC 8032 Ed25519 (`S < L`, valid curve points) and checks SHA-256 digests of downloaded kernels before use.
  - Never ship or trust `dev-only-key.priv` in production releases.
- **Permissive Rust dependencies**: Enforced via `cargo-deny` ([deny.toml](deny.toml)) and `cargo-audit` in CI.
- **In-guest exec agent**: Loopback TCP exec endpoints require per-container authentication tokens.
- **Unsigned binaries prior to SignPath onboarding**: Release artifacts generated before SignPath Foundation Authenticode signing should be verified against `SHA256SUMS` published on GitHub Releases.
