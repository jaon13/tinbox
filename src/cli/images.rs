use std::process::ExitCode;
use std::time::Instant;

use serde::Serialize;

use tinbox::container::ContainerStore;
use tinbox::oci::ensure::ensure_image_erofs_for_platform;
use tinbox::oci::pull::parse_oci_platform_arch;
use tinbox::oci::store::{normalize_image_query, ImageStore};

use super::spec_parse::print_json;

#[derive(Debug, Serialize)]
struct PullJsonReport {
    succeeded: bool,
    reference: String,
    resolved_registry: String,
    resolved_repository: String,
    tag_or_digest: String,
    used_fallback: bool,
    manifest_digest: String,
    config_digest: String,
    layer_digests: Vec<String>,
    layer_count: usize,
    cache_hits: usize,
    bytes_downloaded: u64,
    erofs_path: String,
    erofs_size_bytes: u64,
    erofs_sha256: String,
    inode_count: u64,
    block_count: u32,
    meta_blocks: u32,
    data_blocks: u32,
    init_injected: bool,
    reused_cached_erofs: bool,
    pull_ms: f64,
    erofs_build_ms: f64,
    total_ms: f64,
}

pub(crate) fn cmd_pull(args: &[String]) -> ExitCode {
    let mut image_ref: Option<String> = None;
    let mut platform_arch: Option<&'static str> = None;
    let mut json_mode = false;
    let mut rebuild = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--rebuild" => rebuild = true,
            "--platform" => {
                let Some(val) = args.get(i + 1) else {
                    eprintln!("Missing value for --platform (expected linux/amd64 or linux/arm64)");
                    return ExitCode::FAILURE;
                };
                match parse_oci_platform_arch(val) {
                    Ok(arch) => platform_arch = Some(arch),
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            a if !a.starts_with("--") && image_ref.is_none() => image_ref = Some(a.to_owned()),
            other => {
                eprintln!("Unknown pull argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(image_ref) = image_ref else {
        eprintln!(
            "Usage: tinbox pull <image> [--platform linux/amd64|linux/arm64] [--rebuild] [--json]"
        );
        return ExitCode::FAILURE;
    };

    let engine_root = ImageStore::default_engine_root();

    let t_total = Instant::now();
    let outcome =
        match ensure_image_erofs_for_platform(&engine_root, &image_ref, rebuild, platform_arch) {
            Ok(o) => o,
            Err(err) => {
                eprintln!("Error pulling '{image_ref}': {err}");
                return ExitCode::FAILURE;
            }
        };
    let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
    let rec = outcome.record;
    let used_fallback = outcome
        .pull_report
        .as_ref()
        .is_some_and(|p| p.used_fallback);
    let cache_hits = outcome
        .pull_report
        .as_ref()
        .map_or(rec.layer_digests.len(), |p| p.cache_hits);
    let bytes_downloaded = outcome
        .pull_report
        .as_ref()
        .map_or(0, |p| p.bytes_downloaded);

    if json_mode {
        let report = PullJsonReport {
            succeeded: true,
            reference: rec.reference,
            resolved_registry: rec.resolved_registry,
            resolved_repository: rec.resolved_repository,
            tag_or_digest: rec.tag_or_digest,
            used_fallback,
            manifest_digest: rec.manifest_digest,
            config_digest: rec.config_digest,
            layer_count: rec.layer_digests.len(),
            layer_digests: rec.layer_digests,
            cache_hits,
            bytes_downloaded,
            erofs_path: rec.erofs_path,
            erofs_size_bytes: rec.erofs_size_bytes,
            erofs_sha256: rec.erofs_sha256,
            inode_count: rec.inode_count,
            block_count: rec.block_count,
            meta_blocks: 0,
            data_blocks: 0,
            init_injected: rec.init_injected,
            reused_cached_erofs: outcome.reused_cached_erofs,
            pull_ms: outcome.pull_ms,
            erofs_build_ms: outcome.erofs_build_ms,
            total_ms,
        };
        return print_json(&report);
    }
    if outcome.reused_cached_erofs {
        println!(
            "Image {} is up to date (reused cached EROFS: {} B, {} blocks, {} inodes)",
            rec.reference, rec.erofs_size_bytes, rec.block_count, rec.inode_count
        );
        println!(
            "Timings: pull={:.2} ms, erofs_build=0.00 ms (cached), total={total_ms:.2} ms",
            outcome.pull_ms
        );
    } else {
        println!(
            "Pulled {} from {}/{} ({} layer(s), {} B downloaded, {} cache hit(s))",
            rec.reference,
            rec.resolved_registry,
            rec.resolved_repository,
            rec.layer_digests.len(),
            bytes_downloaded,
            cache_hits
        );
        println!(
            "Built pure-Rust EROFS: {} ({} B, {} blocks, {} inodes, init_injected={})",
            rec.erofs_path,
            rec.erofs_size_bytes,
            rec.block_count,
            rec.inode_count,
            rec.init_injected
        );
        println!(
            "Timings: pull={:.2} ms, erofs_build={:.2} ms, total={total_ms:.2} ms",
            outcome.pull_ms, outcome.erofs_build_ms
        );
    }
    ExitCode::SUCCESS
}

pub(crate) fn cmd_images(args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let engine_root = ImageStore::default_engine_root();
    let store = ImageStore::new(engine_root.join(".cache"));
    let images = match store.list_images() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Error listing local images: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&images);
    }
    if images.is_empty() {
        println!("No local images cached. Run `tinbox pull alpine:latest` first.");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<24} {:<24} {:>10} {:>8} {:>6}  DIGEST",
        "IMAGE", "REGISTRY", "EROFS(KiB)", "INODES", "INIT"
    );
    for img in &images {
        let short_digest: String = img.manifest_digest.chars().take(19).collect();
        println!(
            "{:<24} {:<24} {:>10} {:>8} {:>6}  {}",
            img.reference,
            img.resolved_registry,
            img.erofs_size_bytes / 1024,
            img.inode_count,
            img.init_injected,
            short_digest
        );
    }
    ExitCode::SUCCESS
}

pub(crate) fn cmd_rmi(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-f" | "--force" => force = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown rmi argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox rmi [-f] [--json] <image>");
        return ExitCode::FAILURE;
    };

    let engine_root = ImageStore::default_engine_root();
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let ctr_store = ContainerStore::from_engine_root(&engine_root);

    let target_norm = normalize_image_query(&query);
    if !force {
        if let Ok(containers) = ctr_store.list_reconciled() {
            if let Some(in_use) = containers.iter().find(|c| {
                c.status == "running"
                    && (c.image == query || normalize_image_query(&c.image) == target_norm)
            }) {
                eprintln!(
                    "Error: image '{query}' is in use by running container '{}' ({}). Stop it first or pass `-f`.",
                    in_use.name, in_use.id
                );
                return ExitCode::FAILURE;
            }
        }
    }

    let removed = match img_store.remove_image(&query) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error removing image '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&removed);
    }
    println!(
        "Untagged & deleted: {} ({})",
        removed.reference, removed.erofs_path
    );
    ExitCode::SUCCESS
}
