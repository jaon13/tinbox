//! Dockerfile variable expansion, env merging, POSIX workdir resolution, and USER validation.

use std::collections::BTreeMap;

pub(super) fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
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

pub(super) fn build_active_vars(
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

pub(super) fn build_run_env_list(
    stage_args: &BTreeMap<String, String>,
    env: &[String],
) -> Vec<String> {
    let mut merged = env.to_vec();
    for (k, v) in stage_args {
        let prefix = format!("{k}=");
        if !merged.iter().any(|e| e.starts_with(&prefix)) {
            merged.push(format!("{k}={v}"));
        }
    }
    merged
}

pub(super) fn resolve_posix_workdir(cur: &str, next: &str) -> String {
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

pub(super) fn set_env_kv(env: &mut Vec<String>, key: &str, val: &str) {
    let entry = format!("{key}={val}");
    let prefix = format!("{key}=");
    if let Some(slot) = env.iter_mut().find(|e| e.starts_with(&prefix)) {
        *slot = entry;
    } else {
        env.push(entry);
    }
}

pub(super) fn validate_user_value(user: &str) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
