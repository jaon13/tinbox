//! Pure-Rust YAML subset parser for `compose.yaml` service and volume definitions.

mod build_health;
mod deploy;
#[cfg(test)]
mod tests;
mod yaml;

use std::path::Path;

use crate::restart::RestartPolicy;
use crate::vmm::VmmBackend;

use self::build_health::{
    apply_build_inline, apply_build_nested, apply_depends_on_nested, apply_healthcheck_nested,
    resolve_relative_path, BuildParseState, DependsOnParseState, HealthcheckParseState,
};
pub(super) use self::yaml::unquote_yaml_scalar;
use self::yaml::{
    parse_expose_port, parse_inline_yaml_list, parse_port_mapping, parse_volume_mapping,
    push_unique_string, push_unique_u16, split_yaml_kv, strip_yaml_comment,
};
use super::types::{parse_mem_limit_mib, ComposeFile, ComposeService};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopSection {
    None,
    Services,
    Volumes,
}

#[derive(Default)]
struct NestedFieldState {
    depends_on: DependsOnParseState,
    build: BuildParseState,
    healthcheck: HealthcheckParseState,
    deploy_path: Vec<(usize, String)>,
}

impl NestedFieldState {
    fn finalize_and_reset(&mut self, svc: Option<&mut ComposeService>) -> Result<(), String> {
        if let Some(s) = svc {
            self.healthcheck.finalize(s)?;
        }
        self.depends_on = DependsOnParseState::default();
        self.build = BuildParseState::default();
        self.healthcheck = HealthcheckParseState::default();
        self.deploy_path.clear();
        Ok(())
    }
}

fn apply_service_field(
    svc: &mut ComposeService,
    key: &str,
    val: &str,
    base_dir: &Path,
) -> Result<(), String> {
    match key {
        "image" => svc.image = unquote_yaml_scalar(val),
        "build" => apply_build_inline(svc, val, base_dir)?,
        "working_dir" => svc.working_dir = Some(unquote_yaml_scalar(val)),
        "command" => {
            if val.starts_with('[') {
                svc.command = parse_inline_yaml_list(val)?;
            } else if !val.is_empty() {
                svc.command = vec![
                    "/bin/sh".to_owned(),
                    "-c".to_owned(),
                    unquote_yaml_scalar(val),
                ];
            }
        }
        "ports" if val.starts_with('[') => {
            for item in parse_inline_yaml_list(val)? {
                svc.ports.push(parse_port_mapping(&item)?);
            }
        }
        "expose" => {
            let items = if val.starts_with('[') {
                parse_inline_yaml_list(val)?
            } else if !val.is_empty() {
                vec![val.to_owned()]
            } else {
                Vec::new()
            };
            for item in items {
                push_unique_u16(&mut svc.expose, parse_expose_port(&item)?);
            }
        }
        "depends_on" => {
            let items = if val.starts_with('[') {
                parse_inline_yaml_list(val)?
            } else if !val.is_empty() {
                vec![unquote_yaml_scalar(val)]
            } else {
                Vec::new()
            };
            for item in items {
                push_unique_string(&mut svc.depends_on, item);
            }
        }
        "volumes" if val.starts_with('[') => {
            for item in parse_inline_yaml_list(val)? {
                svc.volumes.push(parse_volume_mapping(&item, base_dir)?);
            }
        }
        "environment" if val.starts_with('[') => {
            svc.environment.extend(parse_inline_yaml_list(val)?);
        }
        "env_file" => {
            let items = if val.starts_with('[') {
                parse_inline_yaml_list(val)?
            } else if !val.is_empty() {
                vec![val.to_owned()]
            } else {
                Vec::new()
            };
            for item in items {
                svc.env_files.push(resolve_relative_path(&item, base_dir));
            }
        }
        "profiles" => {
            let items = if val.starts_with('[') {
                parse_inline_yaml_list(val)?
            } else if !val.is_empty() {
                vec![unquote_yaml_scalar(val)]
            } else {
                Vec::new()
            };
            for item in items {
                push_unique_string(&mut svc.profiles, item);
            }
        }
        "cpus" => {
            let cleaned = unquote_yaml_scalar(val);
            let parsed = cleaned
                .parse::<f64>()
                .map_err(|_| format!("Invalid cpus '{val}' in service '{}'", svc.name))?;
            svc.cpus = Some(parsed.ceil().clamp(1.0, 64.0) as u32);
        }
        "mem_limit" => svc.memory_mib = Some(parse_mem_limit_mib(val)?),
        "x-backend" | "backend" => {
            let cleaned = unquote_yaml_scalar(val);
            if cleaned.trim().eq_ignore_ascii_case("shared") {
                svc.backend = None;
                svc.shared_explicit = true;
            } else {
                let b = VmmBackend::parse(&cleaned).ok_or_else(|| {
                    format!(
                        "Invalid backend '{cleaned}' in service '{}' (expected: shared | whpx | openvmm)",
                        svc.name
                    )
                })?;
                svc.backend = Some(b);
                svc.shared_explicit = false;
            }
        }
        "net" | "x-net" => {
            let cleaned = unquote_yaml_scalar(val).to_ascii_lowercase();
            svc.enable_net = matches!(cleaned.as_str(), "true" | "1" | "yes");
        }
        "gpu" => svc.gpu = deploy::parse_gpu_bool(val),
        "gpus" => svc.gpu = deploy::parse_gpus_value(&svc.name, val)?,
        "restart" => {
            let cleaned = unquote_yaml_scalar(val);
            let policy = RestartPolicy::parse(&cleaned)
                .map_err(|e| format!("Invalid restart policy in service '{}': {e}", svc.name))?;
            svc.restart = policy.as_str();
        }
        _ => {}
    }
    Ok(())
}

fn apply_service_nested_item(
    svc: &mut ComposeService,
    field: &str,
    trimmed: &str,
    indent: usize,
    nested: &mut NestedFieldState,
    base_dir: &Path,
) -> Result<(), String> {
    match field {
        "deploy" => {
            return deploy::apply_deploy_item(svc, trimmed, indent, &mut nested.deploy_path)
        }
        "build" => return apply_build_nested(svc, trimmed, indent, &mut nested.build, base_dir),
        "healthcheck" => {
            return apply_healthcheck_nested(svc, trimmed, indent, &mut nested.healthcheck);
        }
        "depends_on" => {
            return apply_depends_on_nested(svc, trimmed, indent, &mut nested.depends_on);
        }
        _ => {}
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let item = rest.trim();
        match field {
            "command" => svc.command.push(unquote_yaml_scalar(item)),
            "ports" => svc.ports.push(parse_port_mapping(item)?),
            "expose" => push_unique_u16(&mut svc.expose, parse_expose_port(item)?),
            "volumes" => svc.volumes.push(parse_volume_mapping(item, base_dir)?),
            "environment" => svc.environment.push(unquote_yaml_scalar(item)),
            "env_file" => svc.env_files.push(resolve_relative_path(item, base_dir)),
            "profiles" => push_unique_string(&mut svc.profiles, unquote_yaml_scalar(item)),
            _ => {}
        }
        return Ok(());
    }
    if field == "environment" {
        if let Some((ek, ev)) = split_yaml_kv(trimmed) {
            svc.environment.push(format!(
                "{}={}",
                unquote_yaml_scalar(ek),
                unquote_yaml_scalar(ev)
            ));
        }
    }
    Ok(())
}

/// Parses a `compose.yaml` string with relative paths resolved against `base_dir`.
pub fn parse_compose_yaml(text: &str, base_dir: &Path) -> Result<ComposeFile, String> {
    let mut doc = ComposeFile::default();
    let mut section = TopSection::None;
    let mut volume_key_indent: Option<usize> = None;
    let mut current_service: Option<(String, usize)> = None;
    let mut current_field: Option<(String, usize)> = None;
    let mut nested = NestedFieldState::default();

    for (line_no, raw_line) in text.lines().enumerate() {
        let no_comment = strip_yaml_comment(raw_line);
        let trimmed = no_comment.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = no_comment.len() - no_comment.trim_start_matches(' ').len();

        if indent == 0 {
            let prev_svc = current_service
                .as_ref()
                .and_then(|(n, _)| doc.services.get_mut(n));
            nested.finalize_and_reset(prev_svc)?;
            current_service = None;
            current_field = None;
            volume_key_indent = None;
            section = match split_yaml_kv(trimmed).map(|(k, _)| k) {
                Some("services") => TopSection::Services,
                Some("volumes") => TopSection::Volumes,
                _ => TopSection::None,
            };
            continue;
        }
        if section == TopSection::Volumes {
            let expected = *volume_key_indent.get_or_insert(indent);
            if indent == expected {
                if let Some((vol_name, _)) = split_yaml_kv(trimmed) {
                    push_unique_string(&mut doc.volumes, unquote_yaml_scalar(vol_name));
                }
            }
            continue;
        }
        if section != TopSection::Services {
            continue;
        }
        if current_service
            .as_ref()
            .is_some_and(|(_, si)| indent <= *si)
        {
            let prev_svc = current_service
                .as_ref()
                .and_then(|(n, _)| doc.services.get_mut(n));
            nested.finalize_and_reset(prev_svc)?;
            current_service = None;
            current_field = None;
        }
        if current_service.is_none() {
            let Some((svc_name, _)) = split_yaml_kv(trimmed) else {
                return Err(format!(
                    "compose.yaml line {}: expected service name mapping",
                    line_no + 1
                ));
            };
            let name = unquote_yaml_scalar(svc_name);
            doc.services
                .entry(name.clone())
                .or_insert_with(|| ComposeService {
                    name: name.clone(),
                    ..ComposeService::default()
                });
            current_service = Some((name, indent));
            current_field = None;
            nested.finalize_and_reset(None)?;
            continue;
        }
        let Some(svc) = current_service
            .as_ref()
            .and_then(|(n, _)| doc.services.get_mut(n))
        else {
            continue;
        };
        if let Some((field_name, field_indent)) = current_field.clone() {
            if indent > field_indent || (indent == field_indent && trimmed.starts_with('-')) {
                apply_service_nested_item(
                    svc,
                    &field_name,
                    trimmed,
                    indent,
                    &mut nested,
                    base_dir,
                )?;
                continue;
            }
            nested.finalize_and_reset(Some(svc))?;
            current_field = None;
        }
        if let Some((k, v)) = split_yaml_kv(trimmed) {
            if v.is_empty() {
                current_field = Some((k.to_owned(), indent));
                nested.finalize_and_reset(Some(svc))?;
            } else {
                apply_service_field(svc, k, v, base_dir)?;
            }
        }
    }

    if let Some((n, _)) = current_service {
        if let Some(svc) = doc.services.get_mut(&n) {
            nested.finalize_and_reset(Some(svc))?;
        }
    }
    if doc.services.is_empty() {
        return Err("No services defined under `services:` in compose file".to_owned());
    }
    for svc in doc.services.values() {
        if svc.image.is_empty() && svc.build.is_none() {
            return Err(format!(
                "Compose service '{}' is missing required `image:` or `build:` field",
                svc.name
            ));
        }
    }
    Ok(doc)
}
