//! Compose `build:`, `healthcheck:`, `depends_on:` long-form, `env_file:`, and `profiles:`
//! YAML parsing helpers.

use std::path::{Path, PathBuf};

use super::{parse_inline_yaml_list, push_unique_string, split_yaml_kv, unquote_yaml_scalar};
use crate::compose::health::{
    parse_depends_on_condition, parse_duration, parse_healthcheck_test_list,
    parse_healthcheck_test_scalar, HealthcheckConfig,
};
use crate::compose::types::{ComposeBuildConfig, ComposeService};

/// Tracks nested block indentation state while parsing a service's `depends_on:` mapping.
#[derive(Debug, Default)]
pub(super) struct DependsOnParseState {
    pub(super) map_indent: Option<usize>,
    pub(super) current_dep: Option<String>,
}

/// Tracks nested block indentation state while parsing a service's `build:` mapping.
#[derive(Debug, Default)]
pub(super) struct BuildParseState {
    pub(super) in_args_indent: Option<usize>,
    pub(super) raw_dockerfile: Option<String>,
}

/// Tracks nested block indentation state while parsing a service's `healthcheck:` mapping.
#[derive(Debug, Default)]
pub(super) struct HealthcheckParseState {
    pub(super) test_list_indent: Option<usize>,
    pub(super) test_items: Vec<String>,
}

impl HealthcheckParseState {
    pub(super) fn finalize(&mut self, svc: &mut ComposeService) -> Result<(), String> {
        if self.test_list_indent.take().is_some() {
            let items = std::mem::take(&mut self.test_items);
            if !items.is_empty() {
                let hc = svc
                    .healthcheck
                    .get_or_insert_with(HealthcheckConfig::default);
                hc.test = parse_healthcheck_test_list(&items)?;
            }
        }
        Ok(())
    }
}

pub(super) fn resolve_relative_path(raw: &str, base_dir: &Path) -> PathBuf {
    let cleaned = unquote_yaml_scalar(raw);
    let path = PathBuf::from(&cleaned);
    if path.is_absolute() {
        path
    } else {
        base_dir.join(path)
    }
}

pub(super) fn parse_inline_yaml_map(val: &str) -> Result<Vec<(String, String)>, String> {
    let trimmed = val.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return Err(format!("Expected inline YAML mapping, got '{trimmed}'"));
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut prev_bs = false;
    for ch in inner.chars() {
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cur.push(ch);
        } else if ch == '"' && !in_single && !prev_bs {
            in_double = !in_double;
            cur.push(ch);
        } else if !in_single && !in_double {
            match ch {
                '{' => {
                    brace_depth += 1;
                    cur.push(ch);
                }
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    cur.push(ch);
                }
                '[' => {
                    bracket_depth += 1;
                    cur.push(ch);
                }
                ']' => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    cur.push(ch);
                }
                ',' if brace_depth == 0 && bracket_depth == 0 => {
                    let item = cur.trim();
                    if let Some((k, v)) = split_yaml_kv(item) {
                        pairs.push((unquote_yaml_scalar(k), v.to_owned()));
                    } else if !item.is_empty() {
                        return Err(format!("Invalid inline mapping entry '{item}'"));
                    }
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        } else {
            cur.push(ch);
        }
        prev_bs = ch == '\\' && in_double && !prev_bs;
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        let Some((k, v)) = split_yaml_kv(tail) else {
            return Err(format!("Invalid inline mapping entry '{tail}'"));
        };
        pairs.push((unquote_yaml_scalar(k), v.to_owned()));
    }
    Ok(pairs)
}

fn parse_build_arg_entry(raw: &str) -> Result<(String, String), String> {
    let cleaned = unquote_yaml_scalar(raw);
    let Some((k, v)) = cleaned.split_once('=') else {
        return Err(format!("Invalid build arg '{cleaned}': expected KEY=VALUE"));
    };
    let key = k.trim();
    if key.is_empty() {
        return Err(format!(
            "Invalid build arg '{cleaned}': key cannot be empty"
        ));
    }
    Ok((key.to_owned(), v.to_owned()))
}

fn upsert_build_arg(args: &mut Vec<(String, String)>, key: String, val: String) {
    if let Some(existing) = args.iter_mut().find(|(k, _)| *k == key) {
        existing.1 = val;
    } else {
        args.push((key, val));
    }
}

pub(super) fn apply_build_inline(
    svc: &mut ComposeService,
    val: &str,
    base_dir: &Path,
) -> Result<(), String> {
    let trimmed = val.trim();
    if !trimmed.starts_with('{') {
        svc.build = Some(ComposeBuildConfig {
            context: resolve_relative_path(trimmed, base_dir),
            dockerfile: None,
            args: Vec::new(),
        });
        return Ok(());
    }
    let mut cfg = ComposeBuildConfig {
        context: base_dir.to_path_buf(),
        dockerfile: None,
        args: Vec::new(),
    };
    let mut raw_dockerfile: Option<String> = None;
    for (k, v) in parse_inline_yaml_map(trimmed)? {
        match k.as_str() {
            "context" => cfg.context = resolve_relative_path(&v, base_dir),
            "dockerfile" => raw_dockerfile = Some(unquote_yaml_scalar(&v)),
            "args" => {
                if v.starts_with('[') {
                    for item in parse_inline_yaml_list(&v)? {
                        let (ak, av) = parse_build_arg_entry(&item)?;
                        upsert_build_arg(&mut cfg.args, ak, av);
                    }
                } else if v.starts_with('{') {
                    for (ak, av) in parse_inline_yaml_map(&v)? {
                        upsert_build_arg(&mut cfg.args, ak, unquote_yaml_scalar(&av));
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(df) = raw_dockerfile {
        cfg.dockerfile = Some(resolve_relative_path(&df, &cfg.context));
    }
    svc.build = Some(cfg);
    Ok(())
}

pub(super) fn apply_build_nested(
    svc: &mut ComposeService,
    trimmed: &str,
    indent: usize,
    state: &mut BuildParseState,
    base_dir: &Path,
) -> Result<(), String> {
    let cfg = svc.build.get_or_insert_with(|| ComposeBuildConfig {
        context: base_dir.to_path_buf(),
        dockerfile: None,
        args: Vec::new(),
    });
    if let Some(args_indent) = state.in_args_indent {
        if indent > args_indent || (indent == args_indent && trimmed.starts_with('-')) {
            if let Some(rest) = trimmed.strip_prefix('-') {
                let (ak, av) = parse_build_arg_entry(rest.trim())?;
                upsert_build_arg(&mut cfg.args, ak, av);
            } else if let Some((k, v)) = split_yaml_kv(trimmed) {
                upsert_build_arg(
                    &mut cfg.args,
                    unquote_yaml_scalar(k),
                    unquote_yaml_scalar(v),
                );
            }
            return Ok(());
        }
        state.in_args_indent = None;
    }
    if let Some((k, v)) = split_yaml_kv(trimmed) {
        match k {
            "context" => {
                cfg.context = resolve_relative_path(v, base_dir);
                if let Some(df) = state.raw_dockerfile.as_deref() {
                    cfg.dockerfile = Some(resolve_relative_path(df, &cfg.context));
                }
            }
            "dockerfile" => {
                let raw_df = unquote_yaml_scalar(v);
                cfg.dockerfile = Some(resolve_relative_path(&raw_df, &cfg.context));
                state.raw_dockerfile = Some(raw_df);
            }
            "args" => {
                if v.is_empty() {
                    state.in_args_indent = Some(indent);
                } else if v.starts_with('[') {
                    for item in parse_inline_yaml_list(v)? {
                        let (ak, av) = parse_build_arg_entry(&item)?;
                        upsert_build_arg(&mut cfg.args, ak, av);
                    }
                } else if v.starts_with('{') {
                    for (ak, av) in parse_inline_yaml_map(v)? {
                        upsert_build_arg(&mut cfg.args, ak, unquote_yaml_scalar(&av));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn apply_healthcheck_nested(
    svc: &mut ComposeService,
    trimmed: &str,
    indent: usize,
    state: &mut HealthcheckParseState,
) -> Result<(), String> {
    if let Some(list_indent) = state.test_list_indent {
        if let Some(rest) = trimmed.strip_prefix('-') {
            if indent >= list_indent {
                state.test_items.push(unquote_yaml_scalar(rest.trim()));
                return Ok(());
            }
        }
        state.finalize(svc)?;
    }
    let hc = svc
        .healthcheck
        .get_or_insert_with(HealthcheckConfig::default);
    if let Some((k, v)) = split_yaml_kv(trimmed) {
        match k {
            "test" => {
                if v.is_empty() {
                    state.test_list_indent = Some(indent);
                    state.test_items.clear();
                } else if v.starts_with('[') {
                    let items = parse_inline_yaml_list(v)?;
                    hc.test = parse_healthcheck_test_list(&items)?;
                } else {
                    hc.test = parse_healthcheck_test_scalar(v);
                }
            }
            "interval" => hc.interval = parse_duration(v)?,
            "timeout" => hc.timeout = parse_duration(v)?,
            "start_period" => hc.start_period = parse_duration(v)?,
            "retries" => {
                let cleaned = unquote_yaml_scalar(v);
                hc.retries = cleaned.parse::<u32>().map_err(|_| {
                    format!(
                        "Invalid healthcheck.retries '{cleaned}' in service '{}'",
                        svc.name
                    )
                })?;
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn apply_depends_on_nested(
    svc: &mut ComposeService,
    trimmed: &str,
    indent: usize,
    state: &mut DependsOnParseState,
) -> Result<(), String> {
    if let Some(rest) = trimmed.strip_prefix('-') {
        push_unique_string(&mut svc.depends_on, unquote_yaml_scalar(rest.trim()));
        return Ok(());
    }
    let Some((dk, dv)) = split_yaml_kv(trimmed) else {
        return Ok(());
    };
    let expected_indent = *state.map_indent.get_or_insert(indent);
    if indent == expected_indent {
        let dep_name = unquote_yaml_scalar(dk);
        push_unique_string(&mut svc.depends_on, dep_name.clone());
        state.current_dep = Some(dep_name.clone());
        if !dv.is_empty() && dv.trim().starts_with('{') {
            for (ck, cv) in parse_inline_yaml_map(dv)? {
                if ck == "condition" {
                    let cond = parse_depends_on_condition(&cv)?;
                    svc.depends_on_conditions.insert(dep_name.clone(), cond);
                }
            }
        }
    } else if indent > expected_indent && dk == "condition" {
        if let Some(dep_name) = state.current_dep.as_ref() {
            let cond = parse_depends_on_condition(dv)?;
            svc.depends_on_conditions.insert(dep_name.clone(), cond);
        }
    }
    Ok(())
}
