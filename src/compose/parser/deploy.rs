//! Compose `gpu:`, `gpus:`, and `deploy.resources.reservations.devices` parsing helpers.

use super::{parse_inline_yaml_list, split_yaml_kv, unquote_yaml_scalar};
use crate::compose::types::ComposeService;

const DEPLOY_DEVICES_PATH: &[&str] = &["resources", "reservations", "devices"];
const DEPLOY_CAPS_PATH: &[&str] = &["resources", "reservations", "devices", "capabilities"];

pub(super) fn parse_gpu_bool(val: &str) -> bool {
    matches!(
        unquote_yaml_scalar(val).to_ascii_lowercase().as_str(),
        "true" | "1" | "yes"
    )
}

pub(super) fn parse_gpus_value(service_name: &str, val: &str) -> Result<bool, String> {
    let cleaned = unquote_yaml_scalar(val).to_ascii_lowercase();
    match cleaned.as_str() {
        "all" => Ok(true),
        "none" => Ok(false),
        _ => Err(format!(
            "Invalid gpus '{cleaned}' in service '{service_name}' (expected: all | none)"
        )),
    }
}

fn path_matches(path: &[(usize, String)], expected: &[&str]) -> bool {
    path.len() == expected.len() && path.iter().zip(expected).all(|((_, a), b)| a == b)
}

fn apply_deploy_device_kv(
    svc: &mut ComposeService,
    k: &str,
    v: &str,
    indent: usize,
    path: &mut Vec<(usize, String)>,
) -> Result<(), String> {
    if k == "driver" && unquote_yaml_scalar(v).eq_ignore_ascii_case("nvidia") {
        svc.gpu = true;
    } else if k == "capabilities" {
        if v.is_empty() {
            path.push((indent, k.to_owned()));
        } else if v.starts_with('[') {
            svc.gpu |= parse_inline_yaml_list(v)?
                .iter()
                .any(|c| c.eq_ignore_ascii_case("gpu"));
        } else if unquote_yaml_scalar(v).eq_ignore_ascii_case("gpu") {
            svc.gpu = true;
        }
    }
    Ok(())
}

pub(super) fn apply_deploy_item(
    svc: &mut ComposeService,
    trimmed: &str,
    indent: usize,
    path: &mut Vec<(usize, String)>,
) -> Result<(), String> {
    if let Some(rest) = trimmed.strip_prefix('-') {
        let item = rest.trim();
        if let Some((k, v)) = split_yaml_kv(item) {
            while path
                .last()
                .is_some_and(|(i, key)| *i > indent || (*i == indent && key == "capabilities"))
            {
                path.pop();
            }
            if path_matches(path, DEPLOY_DEVICES_PATH) {
                apply_deploy_device_kv(svc, k, v, indent, path)?;
            }
        } else if path_matches(path, DEPLOY_CAPS_PATH)
            && unquote_yaml_scalar(item).eq_ignore_ascii_case("gpu")
        {
            svc.gpu = true;
        }
        return Ok(());
    }
    if let Some((k, v)) = split_yaml_kv(trimmed) {
        while path.last().is_some_and(|(i, _)| *i >= indent) {
            path.pop();
        }
        if v.is_empty() && !(k == "capabilities" && path_matches(path, DEPLOY_DEVICES_PATH)) {
            path.push((indent, k.to_owned()));
        } else if path_matches(path, DEPLOY_DEVICES_PATH) {
            apply_deploy_device_kv(svc, k, v, indent, path)?;
        }
    }
    Ok(())
}
