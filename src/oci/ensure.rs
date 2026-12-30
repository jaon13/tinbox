//! Single-source-of-truth helper to ensure an OCI image is pulled and built as EROFS.

use std::fs;
use std::path::Path;
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::oci::erofs_writer::{encode_cmd_txt, ErofsBuilder};
use crate::oci::pull::{default_oci_arch, pull_oci_image_for_arch, PulledImage};
use crate::oci::store::{ImageStore, LocalImageRecord};

/// Result returned by [`ensure_image_erofs`].
#[derive(Debug, Clone)]
pub struct EnsureImageOutcome {
    pub record: LocalImageRecord,
    pub pulled: bool,
    pub reused_cached_erofs: bool,
    pub pull_report: Option<PulledImage>,
    pub pull_ms: f64,
    pub erofs_build_ms: f64,
}

fn read_init_artifact(engine_root: &Path) -> Result<(Option<Vec<u8>>, Option<String>), String> {
    let init_path = engine_root.join("artifacts").join("whpx-ctr-init");
    if !init_path.exists() {
        return Ok((None, None));
    }
    let bytes = fs::read(&init_path)
        .map_err(|e| format!("Error reading '{}': {e}", init_path.display()))?;
    let hex = format!("{:x}", Sha256::digest(&bytes));
    Ok((Some(bytes), Some(hex)))
}

fn existing_erofs_valid(existing: &LocalImageRecord) -> bool {
    Path::new(&existing.erofs_path)
        .metadata()
        .map(|m| m.is_file() && m.len() == existing.erofs_size_bytes && m.len() > 0)
        .unwrap_or(false)
}

fn write_erofs_atomic(
    builder: &ErofsBuilder,
    target_path: &Path,
) -> Result<(crate::oci::erofs_writer::ErofsBuildSummary, String), String> {
    let file_name = target_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("image.erofs");
    let tmp_path = target_path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));
    let result = builder.write_erofs_file_with_sha256(&tmp_path)?;
    if let Err(err) = fs::rename(&tmp_path, target_path) {
        if let Err(rm_err) = fs::remove_file(&tmp_path) {
            eprintln!(
                "Warning: failed to remove temp EROFS file '{}': {rm_err}",
                tmp_path.display()
            );
        }
        return Err(format!(
            "Failed to finalize EROFS image '{}': {err}",
            target_path.display()
        ));
    }
    Ok(result)
}

/// Ensures `reference` is available as a local EROFS image under `engine_root/.cache`.
///
/// When `force_rebuild` is `false` and a local image record already points to an existing EROFS
/// file, this returns immediately without network I/O.
pub fn ensure_image_erofs(
    engine_root: &Path,
    reference: &str,
    force_rebuild: bool,
) -> Result<EnsureImageOutcome, String> {
    ensure_image_erofs_for_platform(engine_root, reference, force_rebuild, None)
}

/// Ensures `reference` is available as a local EROFS image for an explicit target arch
/// (`"amd64"` or `"arm64"`), defaulting to the compiled host architecture.
pub fn ensure_image_erofs_for_platform(
    engine_root: &Path,
    reference: &str,
    force_rebuild: bool,
    target_arch: Option<&str>,
) -> Result<EnsureImageOutcome, String> {
    let default_arch = default_oci_arch();
    let arch = target_arch.unwrap_or(default_arch);
    let store = ImageStore::new(engine_root.join(".cache"));
    if !force_rebuild && target_arch.is_none() {
        if let Some(existing) = store.find_image(reference)? {
            if Path::new(&existing.erofs_path).is_file() {
                return Ok(EnsureImageOutcome {
                    record: existing,
                    pulled: false,
                    reused_cached_erofs: true,
                    pull_report: None,
                    pull_ms: 0.0,
                    erofs_build_ms: 0.0,
                });
            }
        }
    }

    let t_pull = Instant::now();
    let pulled = pull_oci_image_for_arch(reference, &store, arch)?;
    let pull_ms = t_pull.elapsed().as_secs_f64() * 1000.0;

    let (init_bytes_opt, current_init_sha256) = read_init_artifact(engine_root)?;
    let init_injected = init_bytes_opt.is_some();
    let is_non_host = arch != default_arch;
    let record_key = if is_non_host {
        format!("{}@{arch}", pulled.image_ref.original)
    } else {
        pulled.image_ref.original.clone()
    };
    let erofs_path =
        store.erofs_path_for_ref_and_arch(&pulled.image_ref.original, arch, default_arch);

    if !force_rebuild {
        if let Some(existing) = store.find_image(&record_key)? {
            if existing.manifest_digest == pulled.manifest_digest
                && existing.config_digest == pulled.config_digest
                && existing.init_injected == init_injected
                && existing.init_sha256 == current_init_sha256
                && existing_erofs_valid(&existing)
            {
                return Ok(EnsureImageOutcome {
                    record: existing,
                    pulled: true,
                    reused_cached_erofs: true,
                    pull_report: Some(pulled),
                    pull_ms,
                    erofs_build_ms: 0.0,
                });
            }
        }
    }

    let t_build = Instant::now();
    let mut builder = ErofsBuilder::new();
    builder.apply_tar_gz_files_parallel(&pulled.layer_paths)?;
    builder.ensure_standard_dirs();

    if let Some(init_bytes) = init_bytes_opt {
        builder.inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes)?;
    } else {
        eprintln!(
            "Warning: '{}' not found; building EROFS without /sbin/whpx-ctr-init",
            engine_root
                .join("artifacts")
                .join("whpx-ctr-init")
                .display()
        );
    }

    let entrypoint = pulled.runtime_config.entrypoint.clone().unwrap_or_default();
    let default_cmd = pulled.runtime_config.cmd.clone().unwrap_or_default();
    let default_env = pulled.runtime_config.env.clone().unwrap_or_default();
    let working_dir = pulled
        .runtime_config
        .working_dir
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_owned());

    let cmd_txt = encode_cmd_txt(&entrypoint, &default_cmd);
    builder.inject_file(
        "/etc/whpx-ctr/config.json",
        0o644,
        pulled.config_raw_json.clone(),
    )?;
    builder.inject_file("/etc/whpx-ctr/cmd.txt", 0o644, cmd_txt)?;

    let (summary, erofs_sha256) = write_erofs_atomic(&builder, &erofs_path)?;
    let erofs_build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

    let record = LocalImageRecord {
        reference: record_key,
        resolved_registry: pulled.image_ref.registry.clone(),
        resolved_repository: pulled.image_ref.repository.clone(),
        tag_or_digest: pulled.image_ref.reference.clone(),
        manifest_digest: pulled.manifest_digest.clone(),
        config_digest: pulled.config_digest.clone(),
        layer_digests: pulled.layer_digests.clone(),
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: summary.image_size_bytes,
        erofs_sha256,
        inode_count: summary.inode_count,
        block_count: summary.total_blocks,
        init_injected,
        init_sha256: current_init_sha256,
        default_entrypoint: entrypoint,
        default_cmd,
        default_env,
        working_dir,
    };
    store.save_image(record.clone())?;

    Ok(EnsureImageOutcome {
        record,
        pulled: true,
        reused_cached_erofs: false,
        pull_report: Some(pulled),
        pull_ms,
        erofs_build_ms,
    })
}
