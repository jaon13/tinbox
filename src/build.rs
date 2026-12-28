//! Pure-Rust Dockerfile image builder (`tinbox build`).
//!
//! Supports `ARG` (global & per-stage + `--build-arg`), variable expansion (`$VAR`, `${VAR}`,
//! `${VAR:-default}`), `USER` (OCI `config.json` + `whpx.user=` for subsequent `RUN` steps),
//! multi-stage builds (`FROM <img|stage> [AS <alias>]` + `COPY --from=<stage|index>`),
//! content-addressed layer caching (`.cache/build-cache/<sha256>.tar`, `--no-cache`),
//! `WORKDIR`, `ENV`, `COPY`, `RUN`, `EXPOSE`, `CMD`, and `ENTRYPOINT`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use flate2::write::GzEncoder;
use flate2::Compression;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::kernel::resolve_kernel_path;
use crate::oci::base64::encode_url_nopad;
use crate::oci::erofs_writer::{ErofsBuilder, ExtractedEntryKind, ExtractedVfsEntry};
use crate::oci::pull::ImageRef;
use crate::oci::store::{ImageStore, LocalImageRecord};
use crate::vmm::openvmm_backend::{resolve_openvmm_bin, run_openvmm, OpenVmmConfig};
use crate::vmm::runner::{run_microvm, VmConfig};
use crate::vmm::VmmBackend;

static BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

/// Shell-form or JSON exec-form command in `RUN`, `CMD`, or `ENTRYPOINT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandSpec {
    Shell(String),
    Exec(Vec<String>),
}

/// Parsed Dockerfile instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerfileInstruction {
    Arg {
        name: String,
        default: Option<String>,
    },
    From {
        image: String,
        alias: Option<String>,
    },
    Workdir(String),
    Env(Vec<(String, String)>),
    User(String),
    Copy {
        from: Option<String>,
        srcs: Vec<String>,
        dst: String,
    },
    Run(CommandSpec),
    Expose(String),
    Cmd(CommandSpec),
    Entrypoint(CommandSpec),
}

/// Build execution options for `tinbox build`.
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub tag: String,
    pub dockerfile: Option<PathBuf>,
    pub context_dir: PathBuf,
    pub backend: VmmBackend,
    pub cpus: u32,
    pub memory_mib: u64,
    pub kernel_override: Option<PathBuf>,
    pub openvmm_bin: Option<PathBuf>,
    pub timeout_ms: u64,
    pub enable_net: bool,
    pub quiet: bool,
    pub build_args: Vec<(String, String)>,
    pub no_cache: bool,
}

/// Structured report returned after a successful image build.
#[derive(Debug, Clone, Serialize)]
pub struct BuildReport {
    pub succeeded: bool,
    pub tag: String,
    pub base_image: String,
    pub backend: String,
    pub stages_built: usize,
    pub steps_executed: usize,
    pub run_steps: usize,
    pub copy_steps: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub stage_timings_ms: BTreeMap<String, f64>,
    pub erofs_path: String,
    pub erofs_size_bytes: u64,
    pub erofs_sha256: String,
    pub inode_count: u64,
    pub block_count: u32,
    pub total_ms: f64,
}

#[derive(Debug, Clone)]
struct StagePlan {
    image: String,
    alias: Option<String>,
    instructions: Vec<DockerfileInstruction>,
}

#[derive(Debug, Clone)]
struct CompletedStage {
    alias: Option<String>,
    base_ref: String,
    base_layer_digests: Vec<String>,
    builder: ErofsBuilder,
    parent_digest: String,
    workdir: String,
    user: String,
    env: Vec<String>,
    entrypoint: Vec<String>,
    cmd: Vec<String>,
    exposed_ports: Vec<String>,
    diff_tars: Vec<Vec<u8>>,
}

#[derive(Debug, Default)]
struct BuildCounters {
    steps_executed: usize,
    run_steps: usize,
    copy_steps: usize,
    cache_hits: usize,
    cache_misses: usize,
}

/// Parses a Dockerfile string into an ordered list of [`DockerfileInstruction`]s.
pub fn parse_dockerfile(text: &str) -> Result<Vec<DockerfileInstruction>, String> {
    let logical_lines = collect_logical_lines(text);
    let mut out = Vec::new();
    for (line_no, line) in logical_lines {
        let (kw, rest) = split_instruction(&line);
        let rest = rest.trim();
        if rest.is_empty() {
            return Err(format!(
                "Dockerfile line {line_no}: missing arguments for {kw}"
            ));
        }
        match kw.to_ascii_uppercase().as_str() {
            "ARG" => out.extend(parse_arg_instruction(rest, line_no)?),
            "FROM" => out.push(parse_from_instruction(rest, line_no)?),
            "WORKDIR" => out.push(DockerfileInstruction::Workdir(unquote_token(rest))),
            "ENV" => out.push(DockerfileInstruction::Env(parse_env_args(rest, line_no)?)),
            "USER" => out.push(DockerfileInstruction::User(unquote_token(rest))),
            "COPY" => out.push(parse_copy_args(rest, line_no)?),
            "RUN" => out.push(DockerfileInstruction::Run(parse_command_spec(rest)?)),
            "EXPOSE" => out.push(DockerfileInstruction::Expose(rest.to_owned())),
            "CMD" => out.push(DockerfileInstruction::Cmd(parse_command_spec(rest)?)),
            "ENTRYPOINT" => out.push(DockerfileInstruction::Entrypoint(parse_command_spec(rest)?)),
            "LABEL" | "VOLUME" | "STOPSIGNAL" => {}
            other => {
                return Err(format!(
                    "Dockerfile line {line_no}: unsupported instruction '{other}'"
                ));
            }
        }
    }
    Ok(out)
}

fn collect_logical_lines(text: &str) -> Vec<(usize, String)> {
    let mut logical_lines: Vec<(usize, String)> = Vec::new();
    let mut acc = String::new();
    let mut start_line = 0usize;

    for (idx, raw) in text.lines().enumerate() {
        let trimmed_end = raw.trim_end_matches('\r');
        let trimmed = trimmed_end.trim();
        if acc.is_empty() {
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            start_line = idx + 1;
        } else if trimmed.starts_with('#') {
            continue;
        }
        if let Some(without_bs) = trimmed_end.strip_suffix('\\') {
            acc.push_str(without_bs.trim_end());
            acc.push(' ');
        } else {
            acc.push_str(trimmed);
            logical_lines.push((start_line, std::mem::take(&mut acc)));
        }
    }
    if !acc.trim().is_empty() {
        logical_lines.push((start_line, acc));
    }
    logical_lines
}

fn parse_arg_instruction(rest: &str, line_no: usize) -> Result<Vec<DockerfileInstruction>, String> {
    let words = tokenize_shell_words(rest);
    if words.is_empty() {
        return Err(format!("Dockerfile line {line_no}: empty ARG"));
    }
    let mut out = Vec::with_capacity(words.len());
    for word in words {
        let (name, default) = match word.split_once('=') {
            Some((k, v)) => (k.to_owned(), Some(v.to_owned())),
            None => (word, None),
        };
        if name.is_empty() || !is_valid_var_name(&name) {
            return Err(format!(
                "Dockerfile line {line_no}: invalid ARG name '{name}'"
            ));
        }
        out.push(DockerfileInstruction::Arg { name, default });
    }
    Ok(out)
}

fn parse_from_instruction(rest: &str, line_no: usize) -> Result<DockerfileInstruction, String> {
    let tokens: Vec<&str> = rest
        .split_whitespace()
        .filter(|tok| !tok.starts_with("--"))
        .collect();
    let Some(&image) = tokens.first() else {
        return Err(format!("Dockerfile line {line_no}: missing FROM image"));
    };
    let alias = match tokens.get(1) {
        None => None,
        Some(kw) if kw.eq_ignore_ascii_case("as") => {
            let Some(&name) = tokens.get(2) else {
                return Err(format!(
                    "Dockerfile line {line_no}: missing stage alias after AS"
                ));
            };
            if tokens.len() > 3 {
                return Err(format!(
                    "Dockerfile line {line_no}: unexpected trailing tokens in FROM"
                ));
            }
            Some(name.to_owned())
        }
        Some(other) => {
            return Err(format!(
                "Dockerfile line {line_no}: expected 'AS <stage>' in FROM, got '{other}'"
            ));
        }
    };
    Ok(DockerfileInstruction::From {
        image: image.to_owned(),
        alias,
    })
}

fn split_instruction(line: &str) -> (&str, &str) {
    match line.find(char::is_whitespace) {
        Some(pos) => (&line[..pos], &line[pos..]),
        None => (line, ""),
    }
}

fn unquote_token(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_owned()
    } else {
        t.to_owned()
    }
}

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_command_spec(rest: &str) -> Result<CommandSpec, String> {
    let t = rest.trim();
    if t.starts_with('[') {
        let vec: Vec<String> = serde_json::from_str(t)
            .map_err(|e| format!("Invalid JSON exec-form command '{t}': {e}"))?;
        if vec.is_empty() {
            return Err("JSON exec-form command array cannot be empty".to_owned());
        }
        Ok(CommandSpec::Exec(vec))
    } else {
        Ok(CommandSpec::Shell(t.to_owned()))
    }
}

fn tokenize_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\'' && !in_double {
            in_single = !in_single;
        } else if c == '"' && !in_single {
            in_double = !in_double;
        } else if c == '\\' && !in_single {
            if let Some(next) = chars.next() {
                cur.push(next);
            }
        } else if c.is_whitespace() && !in_single && !in_double {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn parse_env_args(rest: &str, line_no: usize) -> Result<Vec<(String, String)>, String> {
    let words = tokenize_shell_words(rest);
    if words.is_empty() {
        return Err(format!("Dockerfile line {line_no}: empty ENV"));
    }
    if words[0].contains('=') {
        let mut pairs = Vec::new();
        for w in words {
            let Some((k, v)) = w.split_once('=') else {
                return Err(format!(
                    "Dockerfile line {line_no}: expected KEY=VAL in ENV, got '{w}'"
                ));
            };
            if k.is_empty() {
                return Err(format!("Dockerfile line {line_no}: empty ENV key"));
            }
            pairs.push((k.to_owned(), v.to_owned()));
        }
        return Ok(pairs);
    }
    let (key, val) = split_instruction(rest);
    Ok(vec![(key.to_owned(), unquote_token(val.trim()))])
}

fn parse_copy_args(rest: &str, line_no: usize) -> Result<DockerfileInstruction, String> {
    let words: Vec<String> = if rest.trim().starts_with('[') {
        serde_json::from_str(rest.trim())
            .map_err(|e| format!("Dockerfile line {line_no}: invalid COPY JSON: {e}"))?
    } else {
        tokenize_shell_words(rest)
    };
    let mut from: Option<String> = None;
    let mut filtered: Vec<String> = Vec::new();
    for w in words {
        if let Some(val) = w.strip_prefix("--from=") {
            if val.is_empty() {
                return Err(format!(
                    "Dockerfile line {line_no}: empty --from= value in COPY"
                ));
            }
            from = Some(val.to_owned());
        } else if !w.starts_with("--") {
            filtered.push(w);
        }
    }
    if filtered.len() < 2 {
        return Err(format!(
            "Dockerfile line {line_no}: COPY requires at least <src> <dst>"
        ));
    }
    let Some((dst, srcs)) = filtered.split_last() else {
        return Err(format!("Dockerfile line {line_no}: invalid COPY"));
    };
    Ok(DockerfileInstruction::Copy {
        from,
        srcs: srcs.to_vec(),
        dst: dst.clone(),
    })
}

/// Expands `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`, and `${VAR:+alt}` using `vars`.
///
/// When `preserve_unknown` is `true` (used for `RUN` shell scripts), undefined `$VAR` / `${VAR}`
/// without a default are left intact so shell-local variables continue to work.
pub fn expand_vars(input: &str, vars: &BTreeMap<String, String>, preserve_unknown: bool) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            out.push('$');
            i += 2;
            continue;
        }
        if bytes[i] != b'$' {
            if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some((expanded, next_idx)) = expand_braced_var(input, i, vars, preserve_unknown)
            {
                out.push_str(&expanded);
                i = next_idx;
                continue;
            }
        } else if i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let key = &input[start..end];
            if let Some(val) = vars.get(key) {
                out.push_str(val);
            } else if preserve_unknown {
                out.push_str(&input[i..end]);
            }
            i = end;
            continue;
        }
        out.push('$');
        i += 1;
    }
    out
}

fn expand_braced_var(
    input: &str,
    dollar_idx: usize,
    vars: &BTreeMap<String, String>,
    preserve_unknown: bool,
) -> Option<(String, usize)> {
    let inner_start = dollar_idx + 2;
    let bytes = input.as_bytes();
    let mut depth = 1usize;
    let mut pos = inner_start;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() {
            pos += 2;
            continue;
        }
        if bytes[pos] == b'{' {
            depth += 1;
        } else if bytes[pos] == b'}' {
            depth -= 1;
            if depth == 0 {
                let expr = &input[inner_start..pos];
                let expanded = eval_braced_expr(expr, vars, preserve_unknown);
                return Some((expanded, pos + 1));
            }
        }
        pos += 1;
    }
    None
}

fn eval_braced_expr(expr: &str, vars: &BTreeMap<String, String>, preserve_unknown: bool) -> String {
    if let Some((name, default)) = expr.split_once(":-") {
        if is_valid_var_name(name) {
            return match vars.get(name) {
                Some(v) if !v.is_empty() => v.clone(),
                _ => expand_vars(default, vars, preserve_unknown),
            };
        }
    }
    if let Some((name, alt)) = expr.split_once(":+") {
        if is_valid_var_name(name) {
            return match vars.get(name) {
                Some(v) if !v.is_empty() => expand_vars(alt, vars, preserve_unknown),
                _ => String::new(),
            };
        }
    }
    if let Some((name, default)) = expr.split_once('-') {
        if is_valid_var_name(name) {
            return match vars.get(name) {
                Some(v) => v.clone(),
                None => expand_vars(default, vars, preserve_unknown),
            };
        }
    }
    if is_valid_var_name(expr) {
        if let Some(val) = vars.get(expr) {
            return val.clone();
        }
        return if preserve_unknown {
            format!("${{{expr}}}")
        } else {
            String::new()
        };
    }
    format!("${{{expr}}}")
}

fn build_active_vars(
    stage_args: &BTreeMap<String, String>,
    env: &[String],
) -> BTreeMap<String, String> {
    let mut vars = stage_args.clone();
    for kv in env {
        if let Some((k, v)) = kv.split_once('=') {
            vars.insert(k.to_owned(), v.to_owned());
        }
    }
    vars
}

fn build_run_env_list(stage_args: &BTreeMap<String, String>, env: &[String]) -> Vec<String> {
    let mut merged = env.to_vec();
    for (k, v) in stage_args {
        let prefix = format!("{k}=");
        if !merged.iter().any(|e| e.starts_with(&prefix)) {
            merged.push(format!("{k}={v}"));
        }
    }
    merged
}

fn resolve_posix_workdir(cur: &str, next: &str) -> String {
    let raw = if next.starts_with('/') {
        next.to_owned()
    } else if cur == "/" {
        format!("/{next}")
    } else {
        format!("{cur}/{next}")
    };
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", stack.join("/"))
    }
}

fn set_env_kv(env: &mut Vec<String>, key: &str, val: &str) {
    let entry = format!("{key}={val}");
    let prefix = format!("{key}=");
    if let Some(slot) = env.iter_mut().find(|e| e.starts_with(&prefix)) {
        *slot = entry;
    } else {
        env.push(entry);
    }
}

fn validate_user_value(user: &str) -> Result<(), String> {
    if user.is_empty()
        || user.len() > 120
        || user.contains('\0')
        || user.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "Invalid USER '{user}': expected <user|uid>[:<group|gid>] without whitespace"
        ));
    }
    Ok(())
}

fn resolve_confined_context_path(context_canon: &Path, rel_src: &str) -> Result<PathBuf, String> {
    let rel = Path::new(rel_src.trim_start_matches("./"));
    if rel.is_absolute() {
        return Err(format!(
            "COPY source '{rel_src}' must be relative to build context"
        ));
    }
    for comp in rel.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(format!(
                "COPY source '{rel_src}' escapes build context directory"
            ));
        }
    }
    let candidate = if rel.as_os_str().is_empty() || rel_src == "." {
        context_canon.to_path_buf()
    } else {
        context_canon.join(rel)
    };
    let canon = fs::canonicalize(&candidate)
        .map_err(|e| format!("COPY source '{rel_src}' not found in context: {e}"))?;
    if !canon.starts_with(context_canon) {
        return Err(format!("COPY source '{rel_src}' escapes build context"));
    }
    Ok(canon)
}

fn guess_file_mode(path: &Path, data: &[u8]) -> u16 {
    if data.starts_with(b"#!") || path.extension().and_then(|e| e.to_str()) == Some("sh") {
        0o755
    } else {
        0o644
    }
}

fn join_guest_path(base: &str, rel: &str) -> String {
    if rel.is_empty() {
        return base.to_owned();
    }
    if base == "/" {
        format!("/{rel}")
    } else {
        format!("{}/{rel}", base.trim_end_matches('/'))
    }
}

fn collect_host_tree_entries(
    host_src: &Path,
    guest_dst: &str,
    out: &mut Vec<(String, ExtractedVfsEntry)>,
) -> Result<(), String> {
    let meta = fs::metadata(host_src)
        .map_err(|e| format!("Failed reading metadata for '{}': {e}", host_src.display()))?;
    if meta.is_file() {
        let data = fs::read(host_src)
            .map_err(|e| format!("Failed reading '{}': {e}", host_src.display()))?;
        let perm = guess_file_mode(host_src, &data);
        out.push((
            guest_dst.trim_start_matches('/').to_owned(),
            ExtractedVfsEntry {
                rel_path: String::new(),
                perm,
                uid: 0,
                gid: 0,
                mtime: 0,
                kind: ExtractedEntryKind::File(data),
            },
        ));
        return Ok(());
    }
    if meta.is_dir() {
        let rel_dir = guest_dst.trim_start_matches('/').to_owned();
        if !rel_dir.is_empty() {
            out.push((
                rel_dir,
                ExtractedVfsEntry {
                    rel_path: String::new(),
                    perm: 0o755,
                    uid: 0,
                    gid: 0,
                    mtime: 0,
                    kind: ExtractedEntryKind::Dir,
                },
            ));
        }
        let entries = fs::read_dir(host_src)
            .map_err(|e| format!("Failed reading dir '{}': {e}", host_src.display()))?;
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let child_guest = join_guest_path(guest_dst, name);
            collect_host_tree_entries(&child, &child_guest, out)?;
        }
    }
    Ok(())
}

fn collect_host_copy_entries(
    context_canon: &Path,
    srcs: &[String],
    dst: &str,
    workdir: &str,
    dst_builder: &ErofsBuilder,
) -> Result<Vec<(String, ExtractedVfsEntry)>, String> {
    let resolved_dst = resolve_posix_workdir(workdir, dst);
    let dst_is_dir = dst.ends_with('/')
        || srcs.len() > 1
        || dst == "."
        || dst_builder.is_directory(&resolved_dst);
    let mut out = Vec::new();
    for src in srcs {
        let host_src = resolve_confined_context_path(context_canon, src)?;
        let target_guest = if host_src.is_file() && dst_is_dir {
            let fname = host_src
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("Invalid COPY filename '{src}'"))?;
            join_guest_path(&resolved_dst, fname)
        } else {
            resolved_dst.clone()
        };
        collect_host_tree_entries(&host_src, &target_guest, &mut out)?;
    }
    Ok(out)
}

fn collect_stage_copy_entries(
    src_builder: &ErofsBuilder,
    srcs: &[String],
    dst: &str,
    workdir: &str,
    dst_builder: &ErofsBuilder,
) -> Result<Vec<(String, ExtractedVfsEntry)>, String> {
    let resolved_dst = resolve_posix_workdir(workdir, dst);
    let dst_is_dir = dst.ends_with('/')
        || srcs.len() > 1
        || dst == "."
        || dst_builder.is_directory(&resolved_dst);
    let mut out = Vec::new();
    for src in srcs {
        let extracted = src_builder.extract_subtree(src)?;
        let Some(first) = extracted.first() else {
            continue;
        };
        let src_is_dir = matches!(first.kind, ExtractedEntryKind::Dir);
        let base_target = if !src_is_dir && dst_is_dir {
            let fname = src
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("Invalid COPY --from source path '{src}'"))?;
            join_guest_path(&resolved_dst, fname)
        } else {
            resolved_dst.clone()
        };
        for entry in extracted {
            let guest_full = join_guest_path(&base_target, &entry.rel_path);
            let guest_rel = guest_full.trim_start_matches('/').to_owned();
            if guest_rel.is_empty() && matches!(entry.kind, ExtractedEntryKind::Dir) {
                continue;
            }
            out.push((guest_rel, entry));
        }
    }
    Ok(out)
}

fn hash_copy_entries(entries: &[(String, ExtractedVfsEntry)]) -> String {
    let mut hasher = Sha256::new();
    for (guest_rel, entry) in entries {
        hasher.update((guest_rel.len() as u64).to_le_bytes());
        hasher.update(guest_rel.as_bytes());
        hasher.update(entry.perm.to_le_bytes());
        hasher.update(entry.uid.to_le_bytes());
        hasher.update(entry.gid.to_le_bytes());
        match &entry.kind {
            ExtractedEntryKind::Dir => hasher.update(b"D"),
            ExtractedEntryKind::File(data) => {
                hasher.update(b"F");
                hasher.update((data.len() as u64).to_le_bytes());
                hasher.update(data);
            }
            ExtractedEntryKind::Symlink(target) => {
                hasher.update(b"L");
                hasher.update((target.len() as u64).to_le_bytes());
                hasher.update(target);
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

fn pack_copy_entries_to_tar(entries: &[(String, ExtractedVfsEntry)]) -> Result<Vec<u8>, String> {
    let mut tar_out = Vec::<u8>::new();
    {
        let mut tar_builder = tar::Builder::new(&mut tar_out);
        for (guest_rel, entry) in entries {
            if guest_rel.is_empty() {
                continue;
            }
            let mut hdr = tar::Header::new_gnu();
            hdr.set_mode(u32::from(entry.perm));
            hdr.set_uid(u64::from(entry.uid));
            hdr.set_gid(u64::from(entry.gid));
            hdr.set_mtime(entry.mtime);
            match &entry.kind {
                ExtractedEntryKind::Dir => {
                    hdr.set_entry_type(tar::EntryType::Directory);
                    hdr.set_size(0);
                    hdr.set_cksum();
                    tar_builder
                        .append_data(&mut hdr, guest_rel, std::io::empty())
                        .map_err(|e| format!("Failed packing dir '{guest_rel}' to tar: {e}"))?;
                }
                ExtractedEntryKind::File(data) => {
                    hdr.set_entry_type(tar::EntryType::Regular);
                    hdr.set_size(data.len() as u64);
                    hdr.set_cksum();
                    tar_builder
                        .append_data(&mut hdr, guest_rel, Cursor::new(data))
                        .map_err(|e| format!("Failed packing file '{guest_rel}' to tar: {e}"))?;
                }
                ExtractedEntryKind::Symlink(target) => {
                    hdr.set_entry_type(tar::EntryType::Symlink);
                    hdr.set_size(0);
                    let target_str = String::from_utf8_lossy(target);
                    tar_builder
                        .append_link(&mut hdr, guest_rel, target_str.as_ref())
                        .map_err(|e| format!("Failed packing symlink '{guest_rel}' to tar: {e}"))?;
                }
            }
        }
        tar_builder
            .finish()
            .map_err(|e| format!("Failed finalizing copy tar: {e}"))?;
    }
    Ok(tar_out)
}

fn pack_single_dir_tar(posix_dir: &str, mode: u32) -> Result<Vec<u8>, String> {
    let rel = posix_dir.trim_start_matches('/');
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    let mut tar_out = Vec::<u8>::new();
    {
        let mut tar_builder = tar::Builder::new(&mut tar_out);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Directory);
        hdr.set_mode(mode);
        hdr.set_size(0);
        hdr.set_cksum();
        tar_builder
            .append_data(&mut hdr, rel, std::io::empty())
            .map_err(|e| format!("Failed packing workdir '{rel}' to tar: {e}"))?;
        tar_builder
            .finish()
            .map_err(|e| format!("Failed finalizing workdir tar: {e}"))?;
    }
    Ok(tar_out)
}

fn compute_step_cache_key(
    parent_digest: &str,
    canonical_instruction: &str,
    resolved_env: &[String],
    workdir: &str,
    user: &str,
    copy_inputs_sha256: &str,
) -> String {
    let mut hasher = Sha256::new();
    for (label, val) in [
        ("parent", parent_digest),
        ("instr", canonical_instruction),
        ("workdir", workdir),
        ("user", user),
        ("copy_inputs", copy_inputs_sha256),
    ] {
        hasher.update(label.as_bytes());
        hasher.update(b"=");
        hasher.update((val.len() as u64).to_le_bytes());
        hasher.update(val.as_bytes());
        hasher.update(b"\0");
    }
    let mut sorted_env = resolved_env.to_vec();
    sorted_env.sort();
    hasher.update(b"env=");
    hasher.update((sorted_env.len() as u64).to_le_bytes());
    for kv in &sorted_env {
        hasher.update((kv.len() as u64).to_le_bytes());
        hasher.update(kv.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

fn compute_base_image_digest(rec: &LocalImageRecord) -> String {
    let mut hasher = Sha256::new();
    hasher.update(rec.manifest_digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(rec.config_digest.as_bytes());
    hasher.update(b"\0");
    for d in &rec.layer_digests {
        hasher.update(d.as_bytes());
        hasher.update(b"\0");
    }
    format!("{:x}", hasher.finalize())
}

fn build_cache_dir(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("build-cache")
}

fn read_cached_layer(cache_dir: &Path, key: &str) -> Result<Option<Vec<u8>>, String> {
    let path = cache_dir.join(format!("{key}.tar"));
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path)
        .map_err(|e| format!("Failed reading build cache '{}': {e}", path.display()))?;
    Ok(Some(bytes))
}

fn write_cached_layer(cache_dir: &Path, key: &str, tar_bytes: &[u8]) -> Result<(), String> {
    fs::create_dir_all(cache_dir).map_err(|e| {
        format!(
            "Failed creating build cache dir '{}': {e}",
            cache_dir.display()
        )
    })?;
    let path = cache_dir.join(format!("{key}.tar"));
    let tmp_path = cache_dir.join(format!("{key}.{}.tmp", std::process::id()));
    fs::write(&tmp_path, tar_bytes)
        .map_err(|e| format!("Failed writing build cache '{}': {e}", tmp_path.display()))?;
    if path.exists() {
        if let Err(err) = fs::remove_file(&path) {
            eprintln!(
                "Warning: failed replacing existing cache entry '{}': {err}",
                path.display()
            );
        }
    }
    fs::rename(&tmp_path, &path).map_err(|e| {
        format!(
            "Failed committing build cache '{}' -> '{}': {e}",
            tmp_path.display(),
            path.display()
        )
    })
}

fn build_oci_config_json(
    entrypoint: &[String],
    cmd: &[String],
    env: &[String],
    workdir: &str,
    user: &str,
    exposed_ports: &[String],
) -> Result<Vec<u8>, String> {
    let mut exposed_map: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for p in exposed_ports {
        for tok in p.split_whitespace() {
            let key = if tok.contains('/') {
                tok.to_owned()
            } else {
                format!("{tok}/tcp")
            };
            exposed_map.insert(key, serde_json::json!({}));
        }
    }
    let doc = serde_json::json!({
        "architecture": "amd64",
        "os": "linux",
        "config": {
            "User": user,
            "Entrypoint": if entrypoint.is_empty() { serde_json::Value::Null } else { serde_json::json!(entrypoint) },
            "Cmd": if cmd.is_empty() { serde_json::Value::Null } else { serde_json::json!(cmd) },
            "Env": env,
            "WorkingDir": workdir,
            "ExposedPorts": exposed_map,
        }
    });
    serde_json::to_vec_pretty(&doc).map_err(|e| format!("Failed serializing OCI config JSON: {e}"))
}

fn format_cmd_txt(entrypoint: &[String], cmd: &[String]) -> String {
    let mut all: Vec<&str> = Vec::with_capacity(entrypoint.len() + cmd.len());
    for item in entrypoint {
        all.push(item.as_str());
    }
    for item in cmd {
        all.push(item.as_str());
    }
    if all.is_empty() {
        all.push("/bin/sh");
    }
    let mut out = all.join("\n");
    out.push('\n');
    out
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

struct RunStepContext<'a> {
    engine_root: &'a Path,
    opts: &'a BuildOptions,
    init_bytes: &'a [u8],
    config_json: &'a [u8],
    cmd_txt: &'a str,
    env: &'a [String],
    workdir: &'a str,
    user: &'a str,
}

fn build_run_extra_tokens(
    env: &[String],
    workdir: &str,
    user: &str,
    run_cmd: &CommandSpec,
) -> Vec<String> {
    let mut extra_tokens = Vec::new();
    for kv in env {
        extra_tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if !workdir.is_empty() && workdir != "/" {
        extra_tokens.push(format!(
            "whpx.workdir={}",
            encode_url_nopad(workdir.as_bytes())
        ));
    }
    if !user.is_empty() {
        extra_tokens.push(format!("whpx.user={user}"));
    }
    match run_cmd {
        CommandSpec::Shell(sh) => {
            extra_tokens.push(format!("whpx.sh={}", encode_url_nopad(sh.as_bytes())));
        }
        CommandSpec::Exec(argv) => {
            for arg in argv {
                extra_tokens.push(format!("whpx.arg={}", encode_hex(arg.as_bytes())));
            }
        }
    }
    extra_tokens
}

fn run_step_in_microvm(
    ctx: &RunStepContext<'_>,
    builder: &mut ErofsBuilder,
    run_cmd: &CommandSpec,
) -> Result<Vec<u8>, String> {
    builder.ensure_standard_dirs();
    builder.inject_file("/sbin/whpx-ctr-init", 0o755, ctx.init_bytes.to_vec())?;
    builder.inject_file("/etc/whpx-ctr/config.json", 0o644, ctx.config_json.to_vec())?;
    builder.inject_file(
        "/etc/whpx-ctr/cmd.txt",
        0o644,
        ctx.cmd_txt.as_bytes().to_vec(),
    )?;

    let seq = BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp_root = std::env::temp_dir().join(format!("tinbox_build_{pid}_{seq}"));
    let stage_dir = temp_root.join("stage");
    let erofs_tmp = temp_root.join("step.erofs");
    fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Failed creating build staging dir: {e}"))?;
    let _summary = builder.write_erofs_file(&erofs_tmp)?;

    let extra_tokens = build_run_extra_tokens(ctx.env, ctx.workdir, ctx.user, run_cmd);
    let kernel = resolve_kernel_path(
        ctx.engine_root,
        ctx.opts.backend,
        ctx.opts.kernel_override.as_deref(),
    )?;
    let (succeeded, exit_code, output, run_err) = match ctx.opts.backend {
        VmmBackend::Whpx => {
            let mut cfg = VmConfig::new(kernel.path, erofs_tmp.clone());
            cfg.timeout_ms = ctx.opts.timeout_ms;
            cfg.stream_console = !ctx.opts.quiet;
            cfg.enable_net = ctx.opts.enable_net;
            cfg.extra_cmdline_tokens = extra_tokens;
            cfg.export_tar_mount = Some((stage_dir.clone(), "buildout".to_owned()));
            let rep = run_microvm(&cfg, Vec::new())?;
            (
                rep.succeeded,
                rep.guest_exit_code,
                rep.console_output,
                rep.error,
            )
        }
        VmmBackend::OpenVmm => {
            let openvmm_bin =
                resolve_openvmm_bin(ctx.engine_root, ctx.opts.openvmm_bin.as_deref())?;
            let cfg = OpenVmmConfig {
                openvmm_bin,
                kernel_path: kernel.path,
                rootfs_erofs_path: erofs_tmp.clone(),
                cpus: ctx.opts.cpus,
                memory_mib: ctx.opts.memory_mib,
                init_path: "/sbin/whpx-ctr-init".to_owned(),
                extra_cmdline_tokens: extra_tokens,
                fs_mounts: Vec::new(),
                block_volumes: Vec::new(),
                export_tar_mount: Some((stage_dir.clone(), "buildout".to_owned())),
                port_forwards: Vec::new(),
                enable_net: ctx.opts.enable_net,
                vsock_base_path: None,
                stream_console: !ctx.opts.quiet,
                interactive: false,
                tty: false,
                cols: 80,
                rows: 24,
                console_log_path: None,
                stop_flag: None,
                child_pid_slot: None,
                timeout_ms: ctx.opts.timeout_ms,
                restore_snapshot: None,
            };
            let rep = run_openvmm(&cfg)?;
            (
                rep.succeeded,
                rep.guest_exit_code,
                rep.console_output,
                rep.error,
            )
        }
    };

    let layer_tar_path = stage_dir.join("layer.tar");
    let tar_bytes = if layer_tar_path.is_file() {
        fs::read(&layer_tar_path)
            .map_err(|e| format!("Failed reading exported build layer tar: {e}"))?
    } else {
        Vec::new()
    };

    if let Err(err) = fs::remove_dir_all(&temp_root) {
        eprintln!(
            "Warning: failed removing build temp dir '{}': {err}",
            temp_root.display()
        );
    }

    if !succeeded || exit_code != Some(0) {
        return Err(format!(
            "Dockerfile RUN failed (exit_code={exit_code:?}, error={run_err:?}):\n{output}"
        ));
    }
    Ok(tar_bytes)
}

fn write_combined_diff_blob(
    store: &ImageStore,
    diff_tars: &[Vec<u8>],
) -> Result<Option<String>, String> {
    let non_empty: Vec<&Vec<u8>> = diff_tars.iter().filter(|b| !b.is_empty()).collect();
    if non_empty.is_empty() {
        return Ok(None);
    }
    let mut tar_out = Vec::<u8>::new();
    {
        let mut tar_builder = tar::Builder::new(&mut tar_out);
        for raw_tar in non_empty {
            append_tar_blob(&mut tar_builder, raw_tar)?;
        }
        tar_builder
            .finish()
            .map_err(|e| format!("Failed finalizing diff tar: {e}"))?;
    }

    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar_out)
        .map_err(|e| format!("Failed gzipping diff layer: {e}"))?;
    let gz_bytes = gz
        .finish()
        .map_err(|e| format!("Failed finishing gzip diff layer: {e}"))?;

    let digest_hex = format!("{:x}", Sha256::digest(&gz_bytes));
    let digest = format!("sha256:{digest_hex}");
    store.ensure_dirs()?;
    let blob_path = store.blob_path(&digest)?;
    let mut f = File::create(&blob_path).map_err(|e| {
        format!(
            "Failed creating diff layer blob '{}': {e}",
            blob_path.display()
        )
    })?;
    f.write_all(&gz_bytes).map_err(|e| {
        format!(
            "Failed writing diff layer blob '{}': {e}",
            blob_path.display()
        )
    })?;
    Ok(Some(digest))
}

fn append_tar_blob<W: Write>(
    tar_builder: &mut tar::Builder<W>,
    raw_tar: &[u8],
) -> Result<(), String> {
    let mut archive = tar::Archive::new(Cursor::new(raw_tar));
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed iterating diff layer tar: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Failed reading diff layer entry: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("Invalid path in diff layer tar: {e}"))?
            .into_owned();
        let etype = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0o644);
        let uid = entry.header().uid().unwrap_or(0);
        let gid = entry.header().gid().unwrap_or(0);
        let mtime = entry.header().mtime().unwrap_or(0);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(etype);
        hdr.set_mode(mode);
        hdr.set_uid(uid);
        hdr.set_gid(gid);
        hdr.set_mtime(mtime);
        if etype == tar::EntryType::Symlink {
            let target = entry
                .link_name()
                .map_err(|e| format!("Invalid symlink in diff layer: {e}"))?
                .ok_or_else(|| "Missing symlink target in diff layer".to_owned())?
                .into_owned();
            hdr.set_size(0);
            tar_builder
                .append_link(&mut hdr, &path, &target)
                .map_err(|e| format!("Failed appending symlink to diff tar: {e}"))?;
        } else if etype == tar::EntryType::Directory {
            hdr.set_size(0);
            hdr.set_cksum();
            tar_builder
                .append_data(&mut hdr, &path, std::io::empty())
                .map_err(|e| format!("Failed appending dir to diff tar: {e}"))?;
        } else {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("Failed reading diff entry data: {e}"))?;
            hdr.set_size(buf.len() as u64);
            hdr.set_cksum();
            tar_builder
                .append_data(&mut hdr, &path, Cursor::new(buf))
                .map_err(|e| format!("Failed appending file to diff tar: {e}"))?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct GlobalArgDecl {
    name: String,
    default: Option<String>,
}

fn split_global_args_and_stages(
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

fn resolve_global_args(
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

    let base_rec = store.find_image(&resolved_image)?.ok_or_else(|| {
        format!(
            "Base image '{resolved_image}' not found locally. Run `tinbox pull {resolved_image}` first."
        )
    })?;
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

struct StageExecEnv<'a> {
    engine_root: &'a Path,
    context_canon: &'a Path,
    cache_dir: &'a Path,
    opts: &'a BuildOptions,
    store: &'a ImageStore,
    init_bytes: &'a [u8],
    cli_args: &'a BTreeMap<String, String>,
    global_args: &'a BTreeMap<String, String>,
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

fn execute_stage(
    env: &StageExecEnv<'_>,
    stage_idx: usize,
    plan: &StagePlan,
    completed_stages: &[CompletedStage],
    counters: &mut BuildCounters,
) -> Result<(CompletedStage, String, f64), String> {
    let t_stage = Instant::now();
    let mut stage = init_stage_state(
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
                let cmd_txt = format_cmd_txt(&st.entrypoint, &st.cmd);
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
    let cmd_txt = format_cmd_txt(&final_stage.entrypoint, &final_stage.cmd);
    let init_sha256 = Some(format!("{:x}", Sha256::digest(&init_bytes)));
    final_stage
        .builder
        .inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes)?;
    final_stage
        .builder
        .inject_file("/etc/whpx-ctr/config.json", 0o644, config_json.clone())?;
    final_stage
        .builder
        .inject_file("/etc/whpx-ctr/cmd.txt", 0o644, cmd_txt.into_bytes())?;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dockerfile_instructions_and_continuations() {
        let df = r#"
# Demo Dockerfile
ARG APP_VER=1.0.0
FROM alpine:latest AS builder
ARG APP_VER
WORKDIR /app
ENV APP_NAME=whpx-demo \
    APP_ENV=test
ENV LEGACY_VAR hello world
USER nobody
COPY --from=0 app.txt /app/
RUN echo "built" > /app/stamp.txt && \
    chmod 644 /app/stamp.txt
EXPOSE 8080
ENTRYPOINT ["/bin/sh", "-c"]
CMD ["cat /app/app.txt /app/stamp.txt"]
"#;
        let parsed = parse_dockerfile(df).unwrap();
        assert_eq!(parsed.len(), 12);
        assert_eq!(
            parsed[0],
            DockerfileInstruction::Arg {
                name: "APP_VER".to_owned(),
                default: Some("1.0.0".to_owned()),
            }
        );
        assert_eq!(
            parsed[1],
            DockerfileInstruction::From {
                image: "alpine:latest".to_owned(),
                alias: Some("builder".to_owned()),
            }
        );
        assert_eq!(
            parsed[2],
            DockerfileInstruction::Arg {
                name: "APP_VER".to_owned(),
                default: None,
            }
        );
        assert_eq!(parsed[3], DockerfileInstruction::Workdir("/app".to_owned()));
        assert_eq!(
            parsed[4],
            DockerfileInstruction::Env(vec![
                ("APP_NAME".to_owned(), "whpx-demo".to_owned()),
                ("APP_ENV".to_owned(), "test".to_owned())
            ])
        );
        assert_eq!(
            parsed[5],
            DockerfileInstruction::Env(vec![("LEGACY_VAR".to_owned(), "hello world".to_owned())])
        );
        assert_eq!(parsed[6], DockerfileInstruction::User("nobody".to_owned()));
        assert_eq!(
            parsed[7],
            DockerfileInstruction::Copy {
                from: Some("0".to_owned()),
                srcs: vec!["app.txt".to_owned()],
                dst: "/app/".to_owned(),
            }
        );
        assert!(matches!(
            parsed[8],
            DockerfileInstruction::Run(CommandSpec::Shell(_))
        ));
        assert_eq!(parsed[9], DockerfileInstruction::Expose("8080".to_owned()));
        assert_eq!(
            parsed[10],
            DockerfileInstruction::Entrypoint(CommandSpec::Exec(vec![
                "/bin/sh".to_owned(),
                "-c".to_owned()
            ]))
        );
        assert_eq!(
            parsed[11],
            DockerfileInstruction::Cmd(CommandSpec::Exec(vec![
                "cat /app/app.txt /app/stamp.txt".to_owned()
            ]))
        );
    }

    #[test]
    fn expands_vars_defaults_and_escapes() {
        let mut vars = BTreeMap::new();
        vars.insert("APP_VER".to_owned(), "2.0.0".to_owned());
        vars.insert("EMPTY".to_owned(), String::new());

        assert_eq!(
            expand_vars("v=$APP_VER/${APP_VER}", &vars, false),
            "v=2.0.0/2.0.0"
        );
        assert_eq!(
            expand_vars("${MISSING:-fallback}-${EMPTY:-def}", &vars, false),
            "fallback-def"
        );
        assert_eq!(
            expand_vars("${APP_VER:-ignored}-${APP_VER:+set}", &vars, false),
            "2.0.0-set"
        );
        assert_eq!(
            expand_vars(r"literal=\$APP_VER and $(id -u)", &vars, true),
            "literal=$APP_VER and $(id -u)"
        );
        // Undefined shell variable preserved in RUN mode, stripped in non-RUN mode
        assert_eq!(
            expand_vars("echo $LOCAL_SHELL $APP_VER", &vars, true),
            "echo $LOCAL_SHELL 2.0.0"
        );
        assert_eq!(expand_vars("/app/$UNDEF/bin", &vars, false), "/app//bin");
    }

    #[test]
    fn resolves_relative_and_parent_posix_workdirs() {
        assert_eq!(resolve_posix_workdir("/", "app"), "/app");
        assert_eq!(resolve_posix_workdir("/app", "sub/dir"), "/app/sub/dir");
        assert_eq!(resolve_posix_workdir("/app/sub", "../other"), "/app/other");
        assert_eq!(resolve_posix_workdir("/app", "/etc"), "/etc");
    }

    #[test]
    fn persists_user_in_oci_config_and_run_cmdline() {
        let cfg = build_oci_config_json(
            &[],
            &["/bin/sh".to_owned()],
            &["PATH=/bin".to_owned()],
            "/app",
            "nobody:nogroup",
            &["8080".to_owned()],
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&cfg).unwrap();
        assert_eq!(parsed["config"]["User"], "nobody:nogroup");
        assert_eq!(parsed["config"]["WorkingDir"], "/app");

        let tokens = build_run_extra_tokens(
            &["A=1".to_owned()],
            "/app",
            "nobody",
            &CommandSpec::Shell("id -u".to_owned()),
        );
        assert!(tokens.contains(&"whpx.user=nobody".to_owned()));
        assert!(tokens.iter().any(|t| t.starts_with("whpx.workdir=")));
        assert!(tokens.iter().any(|t| t.starts_with("whpx.sh=")));
    }

    #[test]
    fn multistage_copy_from_and_content_addressed_cache_replay() {
        let mut stage0 = ErofsBuilder::new();
        let mut tar_buf = tar::Builder::new(Vec::new());
        {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Directory);
            hdr.set_mode(0o755);
            hdr.set_uid(1000);
            hdr.set_gid(1000);
            hdr.set_size(0);
            hdr.set_cksum();
            tar_buf.append_data(&mut hdr, "out/", &[][..]).unwrap();
        }
        {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Regular);
            hdr.set_mode(0o755);
            hdr.set_uid(65534);
            hdr.set_gid(65534);
            hdr.set_size(16);
            hdr.set_cksum();
            tar_buf
                .append_data(&mut hdr, "out/app.txt", &b"BUILD_VER=1.0.0\n"[..])
                .unwrap();
        }
        {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Symlink);
            hdr.set_mode(0o777);
            hdr.set_size(0);
            tar_buf
                .append_link(&mut hdr, "out/latest", "app.txt")
                .unwrap();
        }
        let raw_tar = tar_buf.into_inner().unwrap();
        stage0.apply_tar_reader(Cursor::new(&raw_tar)).unwrap();

        let mut stage1 = ErofsBuilder::new();
        let entries =
            collect_stage_copy_entries(&stage0, &["/out".to_owned()], "/app", "/", &stage1)
                .unwrap();
        let h1 = hash_copy_entries(&entries);
        let packed = pack_copy_entries_to_tar(&entries).unwrap();
        stage1.apply_tar_reader(Cursor::new(&packed)).unwrap();

        let extracted = stage1.extract_subtree("/app").unwrap();
        assert_eq!(extracted.len(), 3);
        assert_eq!(extracted[1].rel_path, "app.txt");
        assert_eq!(extracted[1].perm, 0o755);
        assert_eq!(extracted[1].uid, 65534);
        assert_eq!(extracted[1].gid, 65534);
        assert_eq!(
            extracted[1].kind,
            ExtractedEntryKind::File(b"BUILD_VER=1.0.0\n".to_vec())
        );
        assert_eq!(extracted[2].rel_path, "latest");
        assert_eq!(
            extracted[2].kind,
            ExtractedEntryKind::Symlink(b"app.txt".to_vec())
        );

        // Cache key changes if any tuple component changes
        let k1 = compute_step_cache_key(
            "parent1",
            "COPY",
            &["A=1".to_owned()],
            "/app",
            "nobody",
            &h1,
        );
        let k2 = compute_step_cache_key(
            "parent1",
            "COPY",
            &["A=1".to_owned()],
            "/app",
            "nobody",
            &h1,
        );
        let k_user =
            compute_step_cache_key("parent1", "COPY", &["A=1".to_owned()], "/app", "root", &h1);
        let k_env = compute_step_cache_key(
            "parent1",
            "COPY",
            &["A=2".to_owned()],
            "/app",
            "nobody",
            &h1,
        );
        assert_eq!(k1, k2);
        assert_ne!(k1, k_user);
        assert_ne!(k1, k_env);
    }
}
