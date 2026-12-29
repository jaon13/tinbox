//! Multi-stage build planning, stage initialization, and instruction execution.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;
use std::time::Instant;

use crate::oci::erofs_writer::ErofsBuilder;
use crate::oci::store::ImageStore;

use super::copy_cache::{
    collect_host_copy_entries, collect_stage_copy_entries, compute_base_image_digest,
    compute_step_cache_key, hash_copy_entries, pack_copy_entries_to_tar, pack_single_dir_tar,
    read_cached_layer, write_cached_layer,
};
use super::runner::{build_oci_config_json, run_step_in_microvm, RunStepContext};
use super::types::{
    BuildCounters, BuildOptions, CommandSpec, CompletedStage, DockerfileInstruction, GlobalArgDecl,
    StagePlan,
};
use super::vars::{
    build_active_vars, build_run_env_list, expand_vars, resolve_posix_workdir, set_env_kv,
    validate_user_value,
};

pub(super) fn split_global_args_and_stages(
    instructions: Vec<DockerfileInstruction>,
) -> Result<(Vec<GlobalArgDecl>, Vec<StagePlan>), String> {
    let mut global_arg_decls: Vec<GlobalArgDecl> = Vec::new();
    let mut stages: Vec<StagePlan> = Vec::new();

    for instr in instructions {
        match instr {
            DockerfileInstruction::Arg { name, default } if stages.is_empty() => {
                global_arg_decls.push(GlobalArgDecl { name, default });
            }
            DockerfileInstruction::From { image, alias } => {
                stages.push(StagePlan {
                    image,
                    alias,
                    instructions: Vec::new(),
                });
            }
            other => {
                let Some(cur) = stages.last_mut() else {
                    return Err(format!(
                        "Dockerfile must begin with `FROM` (only `ARG` is allowed before first `FROM`; got {other:?})"
                    ));
                };
                cur.instructions.push(other);
            }
        }
    }

    if stages.is_empty() {
        return Err("Dockerfile must contain at least one `FROM <image>` instruction".to_owned());
    }
    Ok((global_arg_decls, stages))
}

pub(super) fn resolve_global_args(
    decls: &[GlobalArgDecl],
    cli_args: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut resolved = BTreeMap::new();
    for decl in decls {
        if let Some(cli_val) = cli_args.get(&decl.name) {
            resolved.insert(decl.name.clone(), cli_val.clone());
        } else if let Some(def) = &decl.default {
            let val = expand_vars(def, &resolved, false);
            resolved.insert(decl.name.clone(), val);
        }
    }
    resolved
}

fn init_stage_state(
    engine_root: &Path,
    raw_image: &str,
    alias: Option<String>,
    global_args: &BTreeMap<String, String>,
    completed_stages: &[CompletedStage],
    store: &ImageStore,
) -> Result<CompletedStage, String> {
    let resolved_image = expand_vars(raw_image, global_args, false);
    if let Some(prev) = completed_stages.iter().find(|s| {
        s.alias
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(&resolved_image))
    }) {
        let mut cloned = prev.clone();
        cloned.alias = alias;
        return Ok(cloned);
    }

    let base_rec = match store.find_image(&resolved_image)? {
        Some(r) => r,
        None if resolved_image.eq_ignore_ascii_case("scratch") => {
            return Err(format!(
                "Base image '{resolved_image}' not found locally. Run `tinbox pull {resolved_image}` first."
            ));
        }
        None => {
            eprintln!(
                "Unable to find base image '{resolved_image}' locally; pulling from OCI registry..."
            );
            crate::oci::ensure::ensure_image_erofs(engine_root, &resolved_image, false)?.record
        }
    };
    let mut builder = ErofsBuilder::new();
    for digest in &base_rec.layer_digests {
        let blob_path = store.blob_path(digest)?;
        builder.apply_tar_gz_file(&blob_path)?;
    }
    let workdir = if base_rec.working_dir.is_empty() {
        "/".to_owned()
    } else {
        base_rec.working_dir.clone()
    };
    let parent_digest = compute_base_image_digest(&base_rec);

    Ok(CompletedStage {
        alias,
        base_ref: base_rec.reference,
        base_layer_digests: base_rec.layer_digests,
        builder,
        parent_digest,
        workdir,
        user: String::new(),
        env: base_rec.default_env,
        entrypoint: base_rec.default_entrypoint,
        cmd: base_rec.default_cmd,
        exposed_ports: Vec::new(),
        diff_tars: Vec::new(),
    })
}

fn resolve_copy_source_stage<'a>(
    from_ref: &str,
    completed_stages: &'a [CompletedStage],
    store: &ImageStore,
) -> Result<std::borrow::Cow<'a, ErofsBuilder>, String> {
    if let Some(stage) = completed_stages.iter().find(|s| {
        s.alias
            .as_deref()
            .is_some_and(|a| a.eq_ignore_ascii_case(from_ref))
    }) {
        return Ok(std::borrow::Cow::Borrowed(&stage.builder));
    }
    if let Ok(idx) = from_ref.parse::<usize>() {
        if let Some(stage) = completed_stages.get(idx) {
            return Ok(std::borrow::Cow::Borrowed(&stage.builder));
        }
    }
    if let Some(rec) = store.find_image(from_ref)? {
        let mut builder = ErofsBuilder::new();
        for digest in &rec.layer_digests {
            let blob_path = store.blob_path(digest)?;
            builder.apply_tar_gz_file(&blob_path)?;
        }
        return Ok(std::borrow::Cow::Owned(builder));
    }
    Err(format!(
        "COPY --from='{from_ref}': no prior build stage or local image matches '{from_ref}'"
    ))
}

pub(super) struct StageExecEnv<'a> {
    pub(super) engine_root: &'a Path,
    pub(super) context_canon: &'a Path,
    pub(super) cache_dir: &'a Path,
    pub(super) opts: &'a BuildOptions,
    pub(super) store: &'a ImageStore,
    pub(super) init_bytes: &'a [u8],
    pub(super) cli_args: &'a BTreeMap<String, String>,
    pub(super) global_args: &'a BTreeMap<String, String>,
}

fn apply_cached_or_computed_layer<F>(
    env: &StageExecEnv<'_>,
    stage: &mut CompletedStage,
    counters: &mut BuildCounters,
    cache_key: &str,
    compute_tar: F,
) -> Result<(), String>
where
    F: FnOnce(&mut CompletedStage) -> Result<Vec<u8>, String>,
{
    if !env.opts.no_cache {
        if let Some(cached_tar) = read_cached_layer(env.cache_dir, cache_key)? {
            counters.cache_hits += 1;
            if !cached_tar.is_empty() {
                stage.builder.apply_tar_reader(Cursor::new(&cached_tar))?;
                stage.diff_tars.push(cached_tar);
            }
            stage.parent_digest = cache_key.to_owned();
            return Ok(());
        }
    }

    counters.cache_misses += 1;
    let tar_bytes = compute_tar(stage)?;
    write_cached_layer(env.cache_dir, cache_key, &tar_bytes)?;
    if !tar_bytes.is_empty() {
        stage.builder.apply_tar_reader(Cursor::new(&tar_bytes))?;
        stage.diff_tars.push(tar_bytes);
    }
    stage.parent_digest = cache_key.to_owned();
    Ok(())
}

pub(super) fn execute_stage(
    env: &StageExecEnv<'_>,
    stage_idx: usize,
    plan: &StagePlan,
    completed_stages: &[CompletedStage],
    counters: &mut BuildCounters,
) -> Result<(CompletedStage, String, f64), String> {
    let t_stage = Instant::now();
    let mut stage = init_stage_state(
        env.engine_root,
        &plan.image,
        plan.alias.clone(),
        env.global_args,
        completed_stages,
        env.store,
    )?;
    let mut stage_args: BTreeMap<String, String> = BTreeMap::new();
    let stage_label = plan
        .alias
        .clone()
        .unwrap_or_else(|| format!("stage_{stage_idx}"));

    counters.steps_executed += 1; // FROM step
    for instr in &plan.instructions {
        counters.steps_executed += 1;
        execute_stage_instruction(
            env,
            &mut stage,
            &mut stage_args,
            instr,
            completed_stages,
            counters,
        )?;
    }

    let elapsed_ms = t_stage.elapsed().as_secs_f64() * 1000.0;
    Ok((stage, stage_label, elapsed_ms))
}

fn execute_stage_instruction(
    env: &StageExecEnv<'_>,
    stage: &mut CompletedStage,
    stage_args: &mut BTreeMap<String, String>,
    instr: &DockerfileInstruction,
    completed_stages: &[CompletedStage],
    counters: &mut BuildCounters,
) -> Result<(), String> {
    let active_vars = build_active_vars(stage_args, &stage.env);
    let cache_env = build_run_env_list(stage_args, &stage.env);

    match instr {
        DockerfileInstruction::From { .. } => {}
        DockerfileInstruction::Arg { name, default } => {
            if let Some(cli_val) = env.cli_args.get(name) {
                stage_args.insert(name.clone(), cli_val.clone());
            } else if let Some(def) = default {
                let val = expand_vars(def, &active_vars, false);
                stage_args.insert(name.clone(), val);
            } else if let Some(global_val) = env.global_args.get(name) {
                stage_args.insert(name.clone(), global_val.clone());
            }
        }
        DockerfileInstruction::Workdir(raw_dir) => {
            let expanded = expand_vars(raw_dir, &active_vars, false);
            let next_workdir = resolve_posix_workdir(&stage.workdir, &expanded);
            let canonical = format!("WORKDIR:{next_workdir}");
            let cache_key = compute_step_cache_key(
                &stage.parent_digest,
                &canonical,
                &cache_env,
                &stage.workdir,
                &stage.user,
                "",
            );
            let dir_for_tar = next_workdir.clone();
            apply_cached_or_computed_layer(env, stage, counters, &cache_key, |_st| {
                pack_single_dir_tar(&dir_for_tar, 0o755)
            })?;
            stage.workdir = next_workdir;
        }
        DockerfileInstruction::Env(pairs) => {
            let mut rolling = active_vars;
            for (k, raw_v) in pairs {
                let val = expand_vars(raw_v, &rolling, false);
                set_env_kv(&mut stage.env, k, &val);
                rolling.insert(k.clone(), val);
            }
        }
        DockerfileInstruction::User(raw_user) => {
            let resolved = expand_vars(raw_user, &active_vars, false);
            validate_user_value(&resolved)?;
            stage.user = resolved;
        }
        DockerfileInstruction::Copy { from, srcs, dst } => {
            counters.copy_steps += 1;
            let resolved_from = from.as_deref().map(|f| expand_vars(f, &active_vars, false));
            let resolved_srcs: Vec<String> = srcs
                .iter()
                .map(|s| expand_vars(s, &active_vars, false))
                .collect();
            let resolved_dst = expand_vars(dst, &active_vars, false);

            let copy_entries = match resolved_from.as_deref() {
                Some(from_ref) => {
                    let src_builder =
                        resolve_copy_source_stage(from_ref, completed_stages, env.store)?;
                    collect_stage_copy_entries(
                        &src_builder,
                        &resolved_srcs,
                        &resolved_dst,
                        &stage.workdir,
                        &stage.builder,
                    )?
                }
                None => collect_host_copy_entries(
                    env.context_canon,
                    &resolved_srcs,
                    &resolved_dst,
                    &stage.workdir,
                    &stage.builder,
                )?,
            };

            let inputs_sha = hash_copy_entries(&copy_entries);
            let canonical = format!(
                "COPY:from={:?}:srcs={:?}:dst={}",
                resolved_from, resolved_srcs, resolved_dst
            );
            let cache_key = compute_step_cache_key(
                &stage.parent_digest,
                &canonical,
                &cache_env,
                &stage.workdir,
                &stage.user,
                &inputs_sha,
            );
            apply_cached_or_computed_layer(env, stage, counters, &cache_key, |_st| {
                pack_copy_entries_to_tar(&copy_entries)
            })?;
        }
        DockerfileInstruction::Run(spec) => {
            counters.run_steps += 1;
            let expanded_spec = match spec {
                CommandSpec::Shell(s) => CommandSpec::Shell(expand_vars(s, &active_vars, true)),
                CommandSpec::Exec(argv) => CommandSpec::Exec(
                    argv.iter()
                        .map(|a| expand_vars(a, &active_vars, true))
                        .collect(),
                ),
            };
            let canonical = match &expanded_spec {
                CommandSpec::Shell(s) => format!("RUN:sh:{s}"),
                CommandSpec::Exec(v) => format!("RUN:exec:{v:?}"),
            };
            let cache_key = compute_step_cache_key(
                &stage.parent_digest,
                &canonical,
                &cache_env,
                &stage.workdir,
                &stage.user,
                "",
            );
            apply_cached_or_computed_layer(env, stage, counters, &cache_key, |st| {
                let cfg_json = build_oci_config_json(
                    &st.entrypoint,
                    &st.cmd,
                    &st.env,
                    &st.workdir,
                    &st.user,
                    &st.exposed_ports,
                )?;
                let cmd_txt = crate::oci::erofs_writer::encode_cmd_txt(&st.entrypoint, &st.cmd);
                let step_ctx = RunStepContext {
                    engine_root: env.engine_root,
                    opts: env.opts,
                    init_bytes: env.init_bytes,
                    config_json: &cfg_json,
                    cmd_txt: &cmd_txt,
                    env: &cache_env,
                    workdir: &st.workdir,
                    user: &st.user,
                };
                run_step_in_microvm(&step_ctx, &mut st.builder, &expanded_spec)
            })?;
        }
        DockerfileInstruction::Expose(spec) => {
            stage
                .exposed_ports
                .push(expand_vars(spec, &active_vars, false));
        }
        DockerfileInstruction::Cmd(spec) => {
            stage.cmd = match spec {
                CommandSpec::Shell(s) => vec!["/bin/sh".to_owned(), "-c".to_owned(), s.clone()],
                CommandSpec::Exec(v) => v.clone(),
            };
        }
        DockerfileInstruction::Entrypoint(spec) => {
            stage.entrypoint = match spec {
                CommandSpec::Shell(s) => vec!["/bin/sh".to_owned(), "-c".to_owned(), s.clone()],
                CommandSpec::Exec(v) => v.clone(),
            };
        }
    }
    Ok(())
}
