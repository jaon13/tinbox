//! Snapshot, image, and external kernel background actions for `tinbox-ui`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tinbox::build::{build_image, BuildOptions};
use tinbox::container::ContainerStore;
use tinbox::kernel::{kernel_fetch, kernel_set, resolve_kernel_path, KernelFetchOptions};
use tinbox::oci::erofs_writer::{encode_cmd_txt, ErofsBuilder};
use tinbox::oci::pull::{pull_oci_image, sha256_hex_file};
use tinbox::oci::store::{ImageStore, LocalImageRecord};
use tinbox::vmm::openvmm_backend::resolve_openvmm_bin;
use tinbox::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotRestoreConfig, SnapshotRestoreReport,
    SnapshotSaveConfig, DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
};
use tinbox::vmm::VmmBackend;

use crate::model::{BuildImageForm, KernelForm};

/// Saves a fresh OpenVMM snapshot template under `.cache/snapshots/`.
pub fn action_save_snapshot(
    engine_root: &Path,
    image_ref: &str,
    cpus: u32,
    memory_mib: u64,
) -> Result<String, String> {
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let rec = img_store
        .find_image(image_ref)?
        .ok_or_else(|| format!("Image '{image_ref}' not found in local EROFS store"))?;
    let kernel = resolve_kernel_path(engine_root, VmmBackend::OpenVmm, None)?;
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let clean: String = image_ref
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let out_dir = engine_root
        .join(".cache")
        .join("snapshots")
        .join(format!("{clean}-{ts}"));
    let cfg = SnapshotSaveConfig {
        openvmm_bin,
        kernel_path: kernel.path,
        rootfs_erofs_path: PathBuf::from(&rec.erofs_path),
        image_ref: image_ref.to_owned(),
        out_dir,
        cpus,
        memory_mib,
        ready_marker: DEFAULT_READY_MARKER.to_owned(),
        timeout_ms: 20_000,
        stream_console: false,
    };
    let rep = save_openvmm_snapshot(&cfg)?;
    Ok(format!(
        "Saved snapshot '{}' (save {:.1} ms, boot {:.1} ms)",
        rep.snapshot_id, rep.save_ms, rep.boot_to_ready_ms
    ))
}

/// Restores an immutable OpenVMM snapshot template and returns its detailed timing report.
pub fn action_restore_snapshot(
    engine_root: &Path,
    snapshot_dir: &Path,
) -> Result<SnapshotRestoreReport, String> {
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let cfg = SnapshotRestoreConfig {
        openvmm_bin,
        snapshot_dir: snapshot_dir.to_path_buf(),
        keep_inplace: false,
        send_line: DEFAULT_RESTORE_SEND_LINE.to_owned(),
        timeout_ms: 15_000,
        stream_console: false,
    };
    restore_openvmm_snapshot(&cfg)
}

/// Pulls an OCI image and compiles its pure-Rust EROFS rootfs into `.cache/images/`.
pub fn action_pull_image(engine_root: &Path, reference: &str) -> Result<String, String> {
    let store = ImageStore::new(engine_root.join(".cache"));
    let pulled = pull_oci_image(reference, &store)?;
    let init_path = engine_root.join("artifacts").join("whpx-ctr-init");
    let init_bytes = fs::read(&init_path)
        .map_err(|e| format!("Failed reading guest init '{}': {e}", init_path.display()))?;

    let mut builder = ErofsBuilder::new();
    builder.apply_tar_gz_files_parallel(&pulled.layer_paths)?;
    builder.ensure_standard_dirs();
    builder.inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes)?;

    let entrypoint = pulled.runtime_config.entrypoint.unwrap_or_default();
    let default_cmd = pulled.runtime_config.cmd.unwrap_or_default();
    let default_env = pulled.runtime_config.env.unwrap_or_default();
    let working_dir = pulled.runtime_config.working_dir.unwrap_or_default();
    let cmd_txt = encode_cmd_txt(&entrypoint, &default_cmd);
    builder.inject_file(
        "/etc/whpx-ctr/config.json",
        0o644,
        pulled.config_raw_json.clone(),
    )?;
    builder.inject_file("/etc/whpx-ctr/cmd.txt", 0o644, cmd_txt)?;

    let erofs_path = store.erofs_path_for_ref(&pulled.image_ref.original);
    let (stats, erofs_sha256) = builder.write_erofs_file_with_sha256(&erofs_path)?;
    let init_sha256 = sha256_hex_file(&init_path).ok();

    let rec = LocalImageRecord {
        reference: pulled.image_ref.original.clone(),
        resolved_registry: pulled.image_ref.registry,
        resolved_repository: pulled.image_ref.repository,
        tag_or_digest: pulled.image_ref.reference,
        manifest_digest: pulled.manifest_digest,
        config_digest: pulled.config_digest,
        layer_digests: pulled.layer_digests,
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: stats.image_size_bytes,
        erofs_sha256,
        inode_count: stats.inode_count,
        block_count: stats.total_blocks,
        init_injected: true,
        init_sha256,
        default_entrypoint: entrypoint,
        default_cmd,
        default_env,
        working_dir,
    };
    store.save_image(rec)?;
    Ok(format!(
        "Pulled '{}' ({} KiB EROFS, {} inodes)",
        pulled.image_ref.original,
        stats.image_size_bytes / 1024,
        stats.inode_count
    ))
}

/// Builds a new EROFS image from a Dockerfile using `tinbox::build::build_image`.
pub fn action_build_image(engine_root: &Path, form: &BuildImageForm) -> Result<String, String> {
    let opts = BuildOptions {
        tag: form.tag.trim().to_owned(),
        dockerfile: if form.dockerfile_path.trim().is_empty() {
            None
        } else {
            Some(PathBuf::from(form.dockerfile_path.trim()))
        },
        context_dir: PathBuf::from(form.context_dir.trim()),
        backend: form.backend,
        cpus: 1,
        memory_mib: 256,
        kernel_override: None,
        openvmm_bin: None,
        timeout_ms: 30_000,
        enable_net: false,
        quiet: true,
        build_args: Vec::new(),
        no_cache: false,
    };
    let rep = build_image(engine_root, &opts)?;
    Ok(format!(
        "Built '{}' ({} KiB EROFS, {:.0} ms)",
        rep.tag,
        rep.erofs_size_bytes / 1024,
        rep.total_ms
    ))
}

/// Removes a local EROFS image unless referenced by a running container.
pub fn action_remove_image(engine_root: &Path, reference: &str) -> Result<String, String> {
    let ctr_store = ContainerStore::from_engine_root(engine_root);
    let active = ctr_store.list_reconciled().unwrap_or_default();
    if active
        .iter()
        .any(|c| c.status == "running" && c.image == reference)
    {
        return Err(format!(
            "Cannot remove image '{reference}': referenced by a running container"
        ));
    }
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let removed = img_store.remove_image(reference)?;
    Ok(format!("Removed EROFS image '{}'", removed.reference))
}

/// Configures a local external ELF64 `vmlinux` path for a backend.
pub fn action_set_kernel(engine_root: &Path, form: &KernelForm) -> Result<String, String> {
    let expected = if form.expected_sha256.trim().is_empty() {
        None
    } else {
        Some(form.expected_sha256.trim())
    };
    let info = kernel_set(
        engine_root,
        Path::new(form.local_path.trim()),
        Some(form.profile),
        expected,
    )?;
    Ok(format!(
        "Configured {} kernel: {} (SHA-256 verified={})",
        form.profile.as_str(),
        info.known_profile,
        info.sha256_verified
    ))
}

/// Fetches a signed external kernel from a `kernels-manifest.json` URL (Ed25519 + SHA-256).
pub fn action_fetch_kernel(engine_root: &Path, form: &KernelForm) -> Result<String, String> {
    let opts = KernelFetchOptions {
        manifest_url: if form.manifest_url.trim().is_empty() {
            None
        } else {
            Some(form.manifest_url.trim().to_owned())
        },
        profile: Some(form.profile),
        pubkey: if form.pubkey_hex.trim().is_empty() {
            None
        } else {
            Some(form.pubkey_hex.trim().to_owned())
        },
        ..KernelFetchOptions::default()
    };
    let rep = kernel_fetch(engine_root, &opts)?;
    if rep.fetched {
        Ok(format!(
            "Fetched signed {} kernel (Ed25519={}, SHA-256={})",
            form.profile.as_str(),
            rep.ed25519_verified,
            rep.sha256_verified
        ))
    } else {
        Ok(rep
            .guidance
            .first()
            .cloned()
            .unwrap_or_else(|| "Specify a signed manifest URL to fetch a kernel.".to_owned()))
    }
}
