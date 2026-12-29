# Registry Credentials, Privacy & Brand Neutrality

`tinbox` connects directly to standard OCI registries over HTTPS (`docker.io`, `ghcr.io`, `quay.io`, and custom self-hosted registries) without any relay server, account system, telemetry, or bundled proprietary logos.

---

## How Credentials Are Stored

- **Primary store (`~/.tinbox/auth.json`)**:
  - Written only when you explicitly run `tinbox login` or save credentials in **Settings → Registry**.
  - Override path via the `TINBOX_AUTH_FILE` environment variable (useful for CI or isolated testing).
  - Format follows standard base64 `auths.<registry>.auth` entries (`username:secret`).
- **Read-only Docker compatibility fallback (`~/.docker/config.json`)**:
  - If no matching entry exists in `~/.tinbox/auth.json`, `tinbox` reads `~/.docker/config.json` strictly **read-only**.
  - `tinbox` never modifies, deletes, or overwrites your existing Docker configuration.
- **No secret leakage in logs or UI**:
  - `RegistryCredential` implements a custom redacted `Debug` formatter (`secret: "***"`) so tokens/passwords never appear in debug logs or error strings.
  - `RegistryAuthEntry` returned to the GUI and CLI contains only `{ registry, username, source }` — zero secret fields.

---

## Network Requests & Zero Telemetry

1. **Direct HTTPS only**: credentials are sent only to the canonical registry host you authenticate against (for example `registry-1.docker.io`, `ghcr.io`, `quay.io`, or your own private registry) using standard `Authorization: Basic ...` / Bearer token exchange.
2. **Explicit on-demand search**: registry search in both CLI (`tinbox search`) and GUI (**Images → OCI Registry Search**) executes only when you press Enter or click **Search** — never on background keystrokes or idle polling.
3. **Zero intermediary servers**: `tinbox` runs no cloud proxy and transmits zero analytics or usage telemetry.

---

## CLI Usage

```powershell
# Log in using stdin (recommended so secrets stay out of shell history)
$env:GHCR_TOKEN | tinbox login ghcr.io -u <username> --password-stdin

# Log in to Docker Hub (normalized to registry-1.docker.io)
$env:DOCKER_PAT | tinbox login docker.io -u <username> --password-stdin

# Remove saved credentials from ~/.tinbox/auth.json
tinbox logout ghcr.io
```

---

## Source Transparency (Audit Directly)

Every line of credential handling is open source (`MIT OR Apache-2.0`) and auditable in this repository:

- Credential storage, normalization, and redacted types: [src/oci/auth.rs](../src/oci/auth.rs)
- Authenticated HTTP & Bearer token challenge handling: [src/oci/pull/auth_http.rs](../src/oci/pull/auth_http.rs)
- Registry search & OCI v2 tag listing: [src/oci/search.rs](../src/oci/search.rs)
- Desktop GUI **Settings → Registry** security card: [crates/tinbox-ui/src/views/settings_registry.rs](../crates/tinbox-ui/src/views/settings_registry.rs)

---

## Trademark-Free Registry Badges

To avoid redistributing third-party trademarked logos, `tinbox-ui` renders neutral color-coded monogram badges:

| Badge | Registry |
|---|---|
| `D` | `docker.io` (Docker Hub) |
| `G` | `ghcr.io` (GitHub Container Registry) |
| `Q` | `quay.io` (Quay) |
| `R` | Any custom / private OCI registry |
