//! External Linux kernel (`GPL-2.0-only`) management and separation from the MIT `tinbox` core.
//!
//! No Linux kernel binary is bundled in the `tinbox` source repository. Users configure an
//! external `vmlinux` ELF64 kernel via `--kernel <path>`, `tinbox kernel set <path>`, or
//! signed `tinbox kernel fetch --manifest <url> --profile whpx|openvmm`.

mod config;
mod fetch;
mod gpu_fetch;

pub use config::{
    inspect_kernel_file, kernel_config_path, kernel_set, kernel_status, load_kernel_config,
    resolve_kernel_path, save_kernel_config,
};
pub use fetch::{kernel_fetch, resolve_pubkey, verify_and_parse_manifest};
pub use gpu_fetch::fetch_gpu_kernel;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::vmm::VmmBackend;

/// Clear license boundary notice for external Linux kernel binaries.
pub const KERNEL_LICENSE_NOTICE: &str =
    "Linux vmlinux is an external GPL-2.0-only runtime dependency and is NOT bundled in the MIT OR Apache-2.0 tinbox repository.";

/// Default pinned Ed25519 release verification public key (32-byte lowercase hex) for
/// `jaon13/tinbox-kernels` official releases.
pub const DEFAULT_KERNEL_RELEASE_PUBKEY_HEX: &str =
    "ae0c25155b7d24e235d5c1586f68c478767b3e4a554095a9e034e227234b5f3e";

/// Default signed GPU-PV kernel release manifest URL (`jaon13/tinbox-kernels`).
pub const DEFAULT_GPU_KERNEL_MANIFEST_URL: &str =
    "https://github.com/jaon13/tinbox-kernels/releases/download/gpu-kernels-v6.18.68.2-r1/kernels-manifest.json";

/// Known SHA-256 of the reference Stage 7 `vmlinux-engine.elf` (Linux 6.12.123).
pub const KNOWN_WHPX_KERNEL_SHA256: &str =
    "17d410fd51d9c9d8e4e671838de3156628f6e841521e8cee352b6230f8fc043e";

/// Known SHA-256 of the reference Stage 8 `vmlinux-openvmm.elf` (Linux 6.12.123, SMP+ACPI+PCI+Hyper-V).
pub const KNOWN_OPENVMM_KERNEL_SHA256: &str =
    "543375ab1bb5c34b9e04ed26af924acd69de667de14a04b72c615c641f2b1e5c";

/// Known SHA-256 of the Stage 11 `vmlinux-engine-v1.elf` (Linux 6.12.123 WHPX + `CONFIG_POSIX_TIMERS=y`).
pub const KNOWN_WHPX_KERNEL_V1_SHA256: &str =
    "a7ede335dd218e1ce0a14bd26fbb7d54f2d77be3412b09106ae9c0e21e57f58c";

/// Known SHA-256 of the Stage 11 `vmlinux-openvmm-v1.elf` (Linux 6.12.123 OpenVMM + `CONFIG_POSIX_TIMERS=y`).
pub const KNOWN_OPENVMM_KERNEL_V1_SHA256: &str =
    "bf6743f03bf1a572a72be34f56f530d8da2add0fcfe0afc4b180034f2260c511";

pub(super) const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
pub(super) const ELF_CLASS_64: u8 = 2;
pub(super) const ELF_MACHINE_X86_64: u16 = 62;
pub(super) const ELF_MACHINE_AARCH64: u16 = 183;

/// Persisted external kernel configuration under `.cache/kernel.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whpx_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openvmm_kernel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
}

/// Entry for a single kernel profile inside `kernels-manifest.json` (`schema_version = 1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelManifestEntry {
    pub filename: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub config_sha256: Option<String>,
}

/// Signed kernel release manifest (`kernels-manifest.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelReleaseManifest {
    pub schema_version: u32,
    pub release_tag: String,
    pub created_at_utc: String,
    pub license: String,
    pub source_url: String,
    pub source_sha256: String,
    pub kernels: BTreeMap<String, KernelManifestEntry>,
}

/// Options for `tinbox kernel fetch`.
#[derive(Debug, Clone, Default)]
pub struct KernelFetchOptions {
    pub manifest_url: Option<String>,
    pub profile: Option<VmmBackend>,
    pub pubkey: Option<String>,
    pub base_url: Option<String>,
    pub direct_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub out_path: Option<PathBuf>,
    pub allow_unsigned: bool,
}

/// Validation result for an external ELF64 `vmlinux` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KernelInspection {
    pub path: String,
    pub exists: bool,
    pub size_bytes: u64,
    pub elf64_x86_64: bool,
    pub sha256: String,
    pub known_profile: String,
    pub sha256_verified: bool,
    pub license_notice: String,
}

/// Resolved kernel path and provenance for a given VMM backend.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvedKernel {
    pub backend: VmmBackend,
    pub source: String,
    pub path: PathBuf,
}

/// Detailed status entry for one backend's resolved kernel.
#[derive(Debug, Clone, Serialize)]
pub struct BackendKernelStatus {
    pub backend: VmmBackend,
    pub source: String,
    pub configured_path: String,
    pub exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<KernelInspection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Output of `tinbox kernel status`.
#[derive(Debug, Clone, Serialize)]
pub struct KernelStatusReport {
    pub license_notice: String,
    pub config_path: String,
    pub config: KernelConfig,
    pub backends: Vec<BackendKernelStatus>,
}

/// Output of `tinbox kernel fetch`.
#[derive(Debug, Clone, Serialize)]
pub struct KernelFetchReport {
    pub fetched: bool,
    pub ed25519_verified: bool,
    pub sha256_verified: bool,
    pub elf64_x86_64: bool,
    pub license_notice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pubkey_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection: Option<KernelInspection>,
    pub guidance: Vec<String>,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::fetch::build_http_agent;
    use super::*;

    fn make_fake_elf64_x86_64(path: &Path) {
        let mut bytes = vec![0u8; 128];
        bytes[0..4].copy_from_slice(&ELF_MAGIC);
        bytes[4] = ELF_CLASS_64;
        bytes[18..20].copy_from_slice(&ELF_MACHINE_X86_64.to_le_bytes());
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn kernel_config_set_and_resolve_roundtrip() {
        let root = std::env::temp_dir().join(format!("tinbox_kern_test_{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();

        let fake_elf = root.join("vmlinux-test.elf");
        make_fake_elf64_x86_64(&fake_elf);

        let info = kernel_set(&root, &fake_elf, Some(VmmBackend::OpenVmm), None).unwrap();
        assert!(info.elf64_x86_64);
        assert_eq!(info.size_bytes, 128);
        assert!(info.license_notice.contains("GPL-2.0-only"));

        let resolved = resolve_kernel_path(&root, VmmBackend::OpenVmm, None).unwrap();
        assert_eq!(resolved.source, "config-backend");
        assert!(resolved.path.ends_with("vmlinux-test.elf"));

        // CLI override wins over config
        let cli_path = PathBuf::from("C:/override/vmlinux.elf");
        let cli_res = resolve_kernel_path(&root, VmmBackend::OpenVmm, Some(&cli_path)).unwrap();
        assert_eq!(cli_res.source, "cli");
        assert_eq!(cli_res.path, cli_path);

        // Fetch without URL explains GPLv2 separation cleanly
        let fetch_rep = kernel_fetch(&root, &KernelFetchOptions::default()).unwrap();
        assert!(!fetch_rep.fetched);
        assert!(!fetch_rep.guidance.is_empty());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rejects_non_elf_file_and_bad_sha256() {
        let root = std::env::temp_dir().join(format!("tinbox_kern_bad_{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();

        let bad = root.join("not_elf.bin");
        fs::write(&bad, vec![0xAAu8; 128]).unwrap();
        assert!(inspect_kernel_file(&bad, None).is_err());

        let good = root.join("good.elf");
        make_fake_elf64_x86_64(&good);
        assert!(inspect_kernel_file(&good, Some("0000000000000000")).is_err());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn verifies_wave1_sample_release_manifest_signature_and_rejects_tamper() {
        let sample_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("09-v1-readiness")
            .join("kernel-release")
            .join("sample-release");
        let manifest_path = sample_dir.join("kernels-manifest.json");
        let sig_path = sample_dir.join("kernels-manifest.json.sig");
        let pub_path = sample_dir.join("release-public-key.hex");
        if !manifest_path.is_file() || !sig_path.is_file() || !pub_path.is_file() {
            return;
        }

        let manifest_bytes = fs::read(&manifest_path).unwrap();
        let sig_text = fs::read_to_string(&sig_path).unwrap();
        let (pubkey_default, hex_default) = resolve_pubkey(None).unwrap();
        let (pubkey_file, hex_file) = resolve_pubkey(pub_path.to_str()).unwrap();
        assert_eq!(pubkey_default, pubkey_file);
        assert_eq!(hex_default, hex_file);

        let parsed =
            verify_and_parse_manifest(&manifest_bytes, &sig_text, &pubkey_default).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert!(parsed.kernels.contains_key("whpx"));
        assert!(parsed.kernels.contains_key("openvmm"));

        // Tamper manifest byte -> must fail
        let mut tampered_manifest = manifest_bytes.clone();
        tampered_manifest[10] ^= 0x01;
        assert!(verify_and_parse_manifest(&tampered_manifest, &sig_text, &pubkey_default).is_err());

        // Tamper signature hex -> must fail
        let mut tampered_sig = sig_text.trim().as_bytes().to_vec();
        tampered_sig[0] = if tampered_sig[0] == b'0' { b'1' } else { b'0' };
        let tampered_sig_str = String::from_utf8(tampered_sig).unwrap();
        assert!(
            verify_and_parse_manifest(&manifest_bytes, &tampered_sig_str, &pubkey_default).is_err()
        );
    }

    #[test]
    fn builds_https_capable_http_agent() {
        assert!(build_http_agent(15).is_ok());
    }
}
