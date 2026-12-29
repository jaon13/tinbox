//! Pure-Rust Dockerfile image builder (`tinbox build`).
//!
//! Supports `ARG` (global & per-stage + `--build-arg`), variable expansion (`$VAR`, `${VAR}`,
//! `${VAR:-default}`), `USER` (OCI `config.json` + `whpx.user=` for subsequent `RUN` steps),
//! multi-stage builds (`FROM <img|stage> [AS <alias>]` + `COPY --from=<stage|index>`),
//! content-addressed layer caching (`.cache/build-cache/<sha256>.tar`, `--no-cache`),
//! `WORKDIR`, `ENV`, `COPY`, `RUN`, `EXPOSE`, `CMD`, and `ENTRYPOINT`.

mod copy_cache;
mod parser;
mod runner;
mod stage;
mod types;
mod vars;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Instant;

use sha2::{Digest, Sha256};

use crate::oci::pull::ImageRef;
use crate::oci::store::{ImageStore, LocalImageRecord};

use copy_cache::build_cache_dir;
use runner::{build_oci_config_json, write_combined_diff_blob};
use stage::{execute_stage, resolve_global_args, split_global_args_and_stages, StageExecEnv};
use types::{BuildCounters, CompletedStage};

pub use parser::parse_dockerfile;
pub use types::{BuildOptions, BuildReport, CommandSpec, DockerfileInstruction};
pub use vars::expand_vars;

/// Builds a new local EROFS container image from a Dockerfile and registers it in [`ImageStore`].
pub fn build_image(engine_root: &Path, opts: &BuildOptions) -> Result<BuildReport, String> {
    let t_total = Instant::now();
    let context_canon = fs::canonicalize(&opts.context_dir).map_err(|e| {
        format!(
            "Build context '{}' does not exist: {e}",
            opts.context_dir.display()
        )
    })?;
    if !context_canon.is_dir() {
        return Err(format!(
            "Build context '{}' is not a directory",
            context_canon.display()
        ));
    }

    let dockerfile_path = opts
        .dockerfile
        .clone()
        .unwrap_or_else(|| context_canon.join("Dockerfile"));
    let df_text = fs::read_to_string(&dockerfile_path)
        .map_err(|e| format!("Failed reading '{}': {e}", dockerfile_path.display()))?;
    let instructions = parse_dockerfile(&df_text)?;
    let (global_arg_decls, stage_plans) = split_global_args_and_stages(instructions)?;

    let mut cli_args: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &opts.build_args {
        cli_args.insert(k.clone(), v.clone());
    }
    let global_args = resolve_global_args(&global_arg_decls, &cli_args);

    let store = ImageStore::new(engine_root.join(".cache"));
    let cache_dir = build_cache_dir(engine_root);
    let init_path = engine_root.join("artifacts").join("whpx-ctr-init");
    let init_bytes = fs::read(&init_path).map_err(|e| {
        format!(
            "Failed reading guest init binary '{}': {e}",
            init_path.display()
        )
    })?;

    let exec_env = StageExecEnv {
        engine_root,
        context_canon: &context_canon,
        cache_dir: &cache_dir,
        opts,
        store: &store,
        init_bytes: &init_bytes,
        cli_args: &cli_args,
        global_args: &global_args,
    };

    let mut completed_stages: Vec<CompletedStage> = Vec::with_capacity(stage_plans.len());
    let mut stage_timings_ms: BTreeMap<String, f64> = BTreeMap::new();
    let mut counters = BuildCounters::default();

    for (idx, plan) in stage_plans.iter().enumerate() {
        let (stage, label, elapsed_ms) =
            execute_stage(&exec_env, idx, plan, &completed_stages, &mut counters)?;
        let timing_key = if stage_timings_ms.contains_key(&label) {
            format!("{label}_{idx}")
        } else {
            label
        };
        stage_timings_ms.insert(timing_key, elapsed_ms);
        completed_stages.push(stage);
    }

    let stages_built = completed_stages.len();
    let Some(mut final_stage) = completed_stages.pop() else {
        return Err("No build stage produced".to_owned());
    };

    final_stage.builder.ensure_standard_dirs();
    let config_json = build_oci_config_json(
        &final_stage.entrypoint,
        &final_stage.cmd,
        &final_stage.env,
        &final_stage.workdir,
        &final_stage.user,
        &final_stage.exposed_ports,
    )?;
    let cmd_txt =
        crate::oci::erofs_writer::encode_cmd_txt(&final_stage.entrypoint, &final_stage.cmd);
    let init_sha256 = Some(format!("{:x}", Sha256::digest(&init_bytes)));
    final_stage
        .builder
        .inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes)?;
    final_stage
        .builder
        .inject_file("/etc/whpx-ctr/config.json", 0o644, config_json.clone())?;
    final_stage
        .builder
        .inject_file("/etc/whpx-ctr/cmd.txt", 0o644, cmd_txt)?;

    let parsed_tag = ImageRef::parse(&opts.tag)?;
    let erofs_path = store.erofs_path_for_ref(&parsed_tag.original);
    let (summary, erofs_sha256) = final_stage
        .builder
        .write_erofs_file_with_sha256(&erofs_path)?;

    let mut layer_digests = final_stage.base_layer_digests;
    if let Some(diff_digest) = write_combined_diff_blob(&store, &final_stage.diff_tars)? {
        layer_digests.push(diff_digest);
    }

    let config_digest = format!("sha256:{:x}", Sha256::digest(&config_json));
    let manifest_digest = format!("sha256:{erofs_sha256}");

    let record = LocalImageRecord {
        reference: parsed_tag.original.clone(),
        resolved_registry: "local".to_owned(),
        resolved_repository: parsed_tag.repository,
        tag_or_digest: parsed_tag.reference,
        manifest_digest,
        config_digest,
        layer_digests,
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: summary.image_size_bytes,
        erofs_sha256: erofs_sha256.clone(),
        inode_count: summary.inode_count,
        block_count: summary.total_blocks,
        init_injected: true,
        init_sha256,
        default_entrypoint: final_stage.entrypoint,
        default_cmd: final_stage.cmd,
        default_env: final_stage.env,
        working_dir: final_stage.workdir,
    };
    store.save_image(record)?;

    Ok(BuildReport {
        succeeded: true,
        tag: parsed_tag.original,
        base_image: final_stage.base_ref,
        backend: opts.backend.as_str().to_owned(),
        stages_built,
        steps_executed: counters.steps_executed,
        run_steps: counters.run_steps,
        copy_steps: counters.copy_steps,
        cache_hits: counters.cache_hits,
        cache_misses: counters.cache_misses,
        stage_timings_ms,
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: summary.image_size_bytes,
        erofs_sha256,
        inode_count: summary.inode_count,
        block_count: summary.total_blocks,
        total_ms: t_total.elapsed().as_secs_f64() * 1000.0,
    })
}
