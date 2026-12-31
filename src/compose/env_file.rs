//! Pure-Rust `.env` file parser and precedence merger for Compose `env_file:` support.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::types::ComposeService;

fn strip_matching_quotes(val: &str) -> String {
    let bytes = val.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let inner = &val[1..val.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        val[1..val.len() - 1].to_owned()
    } else {
        val.to_owned()
    }
}

/// Parses `.env` file text into `KEY=VALUE` strings.
///
/// Ignores blank lines and `#` comments, strips an optional leading `export `, and removes
/// matching outer single or double quotes around values.
#[must_use]
pub fn parse_env_file_content(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() {
            continue;
        }
        let val = strip_matching_quotes(raw_val.trim());
        entries.push(format!("{key}={val}"));
    }
    entries
}

/// Loads and parses a single `.env` file from `path`.
pub fn load_env_file(path: &Path) -> Result<Vec<String>, String> {
    let text = fs::read_to_string(path)
        .map_err(|e| format!("Failed reading env_file '{}': {e}", path.display()))?;
    Ok(parse_env_file_content(&text))
}

/// Merges `env_file` entries with explicit `environment:` entries so explicit values win on key
/// collision while preserving deterministic first-seen key ordering.
#[must_use]
pub fn merge_env_vars(env_file_entries: &[String], explicit_env: &[String]) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut passthrough: Vec<String> = Vec::new();

    for entry in env_file_entries.iter().chain(explicit_env.iter()) {
        let Some((k, v)) = entry.split_once('=') else {
            if !entry.is_empty() {
                passthrough.push(entry.clone());
            }
            continue;
        };
        let key = k.to_owned();
        if !values.contains_key(&key) {
            order.push(key.clone());
        }
        values.insert(key, v.to_owned());
    }

    let mut out = Vec::with_capacity(order.len() + passthrough.len());
    for key in order {
        if let Some(val) = values.remove(&key) {
            out.push(format!("{key}={val}"));
        }
    }
    out.extend(passthrough);
    out
}

/// Loads all `env_file` entries configured on `svc` (in declaration order) and merges them
/// beneath `svc.environment`.
pub fn resolve_service_env(svc: &ComposeService) -> Result<Vec<String>, String> {
    if svc.env_files.is_empty() {
        return Ok(svc.environment.clone());
    }
    let mut from_files = Vec::new();
    for path in &svc.env_files {
        from_files.extend(load_env_file(path)?);
    }
    Ok(merge_env_vars(&from_files, &svc.environment))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_env_file_comments_quotes_export_and_equals() {
        let raw = r#"
# Database config
PLAIN=hello
  SPACED = world
EMPTY=
export EXPORTED="line1\nline2"
SINGLE='literal $VAR'
CONN=postgres://u:p@db:5432/app?sslmode=disable
NO_EQUALS_SKIPPED
=empty_key_skipped
"#;
        let parsed = parse_env_file_content(raw);
        assert_eq!(
            parsed,
            vec![
                "PLAIN=hello",
                "SPACED=world",
                "EMPTY=",
                "EXPORTED=line1\nline2",
                "SINGLE=literal $VAR",
                "CONN=postgres://u:p@db:5432/app?sslmode=disable",
            ]
        );
    }

    #[test]
    fn merges_env_files_with_later_file_and_explicit_env_precedence() {
        let file_entries = vec![
            "A=from_base".to_owned(),
            "B=from_base".to_owned(),
            "B=from_local".to_owned(),
            "C=from_local".to_owned(),
        ];
        let explicit = vec!["C=explicit_wins".to_owned(), "D=explicit_only".to_owned()];
        let merged = merge_env_vars(&file_entries, &explicit);
        assert_eq!(
            merged,
            vec![
                "A=from_base",
                "B=from_local",
                "C=explicit_wins",
                "D=explicit_only",
            ]
        );
    }

    #[test]
    fn resolve_service_env_loads_files_and_errors_when_missing() {
        let dir = std::env::temp_dir().join(format!("tinbox_env_file_test_{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        let base_env = dir.join(".env");
        let local_env = dir.join(".env.local");
        fs::write(&base_env, "HOST=localhost\nPORT=8000\nMODE=dev\n").unwrap();
        fs::write(&local_env, "PORT=9000\nDEBUG=\"true\"\n").unwrap();

        let svc = ComposeService {
            name: "api".to_owned(),
            env_files: vec![base_env, local_env],
            environment: vec!["MODE=prod".to_owned(), "EXTRA=1".to_owned()],
            ..ComposeService::default()
        };
        let resolved = resolve_service_env(&svc).unwrap();
        assert_eq!(
            resolved,
            vec![
                "HOST=localhost",
                "PORT=9000",
                "MODE=prod",
                "DEBUG=true",
                "EXTRA=1",
            ]
        );

        let missing_svc = ComposeService {
            env_files: vec![PathBuf::from(&dir).join("missing.env")],
            ..ComposeService::default()
        };
        let err = resolve_service_env(&missing_svc).unwrap_err();
        assert!(err.contains("Failed reading env_file"));

        fs::remove_dir_all(&dir).unwrap();
    }
}
