//! Marker-delimited Windows `hosts` file sync (`# BEGIN tinbox.local` / `# END tinbox.local`),
//! preserving all unrelated lines verbatim with preview mode and atomic write helper.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::router::{normalize_host, normalize_suffix};

/// Default domain suffix used in hosts file marker lines.
pub const DEFAULT_HOSTS_SUFFIX: &str = "tinbox.local";

static HOSTS_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Result of previewing or applying a `hosts` file sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsSyncResult {
    pub path: String,
    pub suffix: String,
    pub applied: bool,
    pub changed: bool,
    pub hosts: Vec<String>,
    pub preview_block: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_hint: Option<String>,
}

/// Returns the default Windows hosts file path (`%SystemRoot%\System32\drivers\etc\hosts`).
#[must_use]
pub fn default_windows_hosts_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32")
        .join("drivers")
        .join("etc")
        .join("hosts")
}

fn begin_marker(suffix: &str) -> String {
    format!("# BEGIN {}", normalize_suffix(suffix))
}

fn end_marker(suffix: &str) -> String {
    format!("# END {}", normalize_suffix(suffix))
}

fn sanitized_sorted_hosts(hosts: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = hosts
        .iter()
        .map(|h| normalize_host(h))
        .filter(|h| !h.is_empty() && !h.chars().any(char::is_whitespace))
        .collect();
    set.into_iter().collect()
}

/// Renders the marker-delimited hosts block using `\n` line endings (empty if `hosts` is empty).
#[must_use]
pub fn render_hosts_block(hosts: &[String], suffix: &str) -> String {
    let clean = sanitized_sorted_hosts(hosts);
    if clean.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(clean.len() + 2);
    lines.push(begin_marker(suffix));
    for host in clean {
        lines.push(format!("127.0.0.1 {host}"));
    }
    lines.push(end_marker(suffix));
    lines.join("\n")
}

/// Replaces or appends the marker-delimited block while preserving all unrelated lines verbatim.
#[must_use]
pub fn merge_hosts_content(existing: &str, hosts: &[String], suffix: &str) -> String {
    let nl = if existing.contains("\r\n") {
        "\r\n"
    } else if existing.contains('\n') {
        "\n"
    } else if cfg!(windows) {
        "\r\n"
    } else {
        "\n"
    };
    let begin = begin_marker(suffix);
    let end = end_marker(suffix);
    let block = render_hosts_block(hosts, suffix).replace('\n', nl);

    let mut out_lines: Vec<String> = Vec::new();
    let mut in_block = false;
    let mut replaced = false;

    for raw_line in existing.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if !in_block && trimmed == begin {
            in_block = true;
            if !replaced && !block.is_empty() {
                for b in block.split(nl) {
                    out_lines.push(b.to_owned());
                }
                replaced = true;
            }
            continue;
        }
        if in_block {
            if trimmed == end {
                in_block = false;
            }
            continue;
        }
        out_lines.push(line.to_owned());
    }

    if !replaced && !block.is_empty() {
        while out_lines.last().is_some_and(|l| l.is_empty()) {
            out_lines.pop();
        }
        if !out_lines.is_empty() {
            out_lines.push(String::new());
        }
        for b in block.split(nl) {
            out_lines.push(b.to_owned());
        }
    }

    let needs_trailing_nl = (!existing.is_empty()
        && existing.ends_with('\n')
        && out_lines.last().is_some_and(|l| !l.is_empty()))
        || (existing.is_empty() && !out_lines.is_empty());
    if needs_trailing_nl {
        out_lines.push(String::new());
    }

    out_lines.join(nl)
}

fn atomic_write_hosts(path: &Path, content: &str) -> Result<(), String> {
    let Some(dir) = path.parent() else {
        return Err(format!(
            "Hosts path '{}' has no parent directory",
            path.display()
        ));
    };
    let tmp = dir.join(format!(
        "hosts.tinbox.{}.{}.tmp",
        std::process::id(),
        HOSTS_TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(err) = fs::write(&tmp, content) {
        if err.kind() == ErrorKind::PermissionDenied {
            return Err(format!(
                "Permission denied writing '{}'. Re-run in an elevated Administrator terminal.",
                path.display()
            ));
        }
        return Err(format!(
            "Failed writing temp hosts file '{}': {err}",
            tmp.display()
        ));
    }
    if let Err(rename_err) = fs::rename(&tmp, path) {
        // Windows rename cannot overwrite an existing file; remove temp and try direct write.
        if let Err(rm_err) = fs::remove_file(&tmp) {
            eprintln!(
                "Warning: failed removing temp hosts '{}': {rm_err}",
                tmp.display()
            );
        }
        if let Err(write_err) = fs::write(path, content) {
            if write_err.kind() == ErrorKind::PermissionDenied {
                return Err(format!(
                    "Permission denied updating '{}'. Re-run in an elevated Administrator terminal.",
                    path.display()
                ));
            }
            return Err(format!(
                "Failed updating hosts '{}' (rename: {rename_err}; direct write: {write_err})",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Previews or atomically applies the marker-delimited `hosts` block sync.
pub fn sync_hosts_file(
    path: &Path,
    hosts: &[String],
    suffix: &str,
    apply: bool,
) -> Result<HostsSyncResult, String> {
    let norm_suffix = normalize_suffix(suffix);
    let clean_hosts = sanitized_sorted_hosts(hosts);
    let existing = fs::read_to_string(path).map_err(|e| {
        if e.kind() == ErrorKind::PermissionDenied {
            format!(
                "Permission denied reading '{}'. Check file permissions or run as Administrator.",
                path.display()
            )
        } else {
            format!("Failed reading hosts file '{}': {e}", path.display())
        }
    })?;
    let updated = merge_hosts_content(&existing, &clean_hosts, &norm_suffix);
    let changed = updated != existing;
    let preview_block = render_hosts_block(&clean_hosts, &norm_suffix);

    if apply && changed {
        atomic_write_hosts(path, &updated)?;
    }

    let error_hint = if !apply && changed {
        Some(
            "Preview only; re-run with --apply (Administrator may be required for system hosts)."
                .to_owned(),
        )
    } else {
        None
    };

    Ok(HostsSyncResult {
        path: path.display().to_string(),
        suffix: norm_suffix,
        applied: apply && changed,
        changed,
        hosts: clean_hosts,
        preview_block,
        error_hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_hosts_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("tinbox_hosts_{tag}_{}_{nanos}", std::process::id()))
    }

    #[test]
    fn appends_replaces_and_preserves_unrelated_lines_verbatim() {
        let initial =
            "# Header comment\r\n127.0.0.1 localhost\r\n10.0.0.5 custom.internal # keep\r\n";
        let hosts = vec![
            "web.tinbox.local".to_owned(),
            "api.demo.tinbox.local".to_owned(),
        ];
        let added = merge_hosts_content(initial, &hosts, "tinbox.local");
        assert!(added.contains(
            "# Header comment\r\n127.0.0.1 localhost\r\n10.0.0.5 custom.internal # keep\r\n"
        ));
        assert!(added.contains("# BEGIN tinbox.local\r\n127.0.0.1 api.demo.tinbox.local\r\n127.0.0.1 web.tinbox.local\r\n# END tinbox.local\r\n"));

        // Replace existing block while preserving trailing unrelated entries too.
        let with_trailer = format!("{added}192.168.1.9 nas.local\r\n");
        let replaced = merge_hosts_content(
            &with_trailer,
            &["vllm.tinbox.local".to_owned()],
            "tinbox.local",
        );
        assert!(replaced.contains("10.0.0.5 custom.internal # keep\r\n"));
        assert!(replaced.contains("192.168.1.9 nas.local\r\n"));
        assert!(replaced.contains("127.0.0.1 vllm.tinbox.local\r\n"));
        assert!(!replaced.contains("web.tinbox.local"));

        // Empty hosts removes the block cleanly.
        let removed = merge_hosts_content(&replaced, &[], "tinbox.local");
        assert!(!removed.contains("# BEGIN tinbox.local"));
        assert!(!removed.contains("# END tinbox.local"));
        assert!(removed.contains("10.0.0.5 custom.internal # keep\r\n"));
        assert!(removed.contains("192.168.1.9 nas.local\r\n"));
    }

    #[test]
    fn preview_does_not_modify_file_and_apply_writes_atomically() {
        let path = temp_hosts_path("sync");
        let orig = "127.0.0.1 localhost\n# custom note\n";
        fs::write(&path, orig).unwrap();

        let hosts = vec!["Web.Tinbox.Local:8080".to_owned()];
        let preview = sync_hosts_file(&path, &hosts, "tinbox.local", false).unwrap();
        assert!(!preview.applied);
        assert!(preview.changed);
        assert_eq!(preview.hosts, vec!["web.tinbox.local".to_owned()]);
        assert_eq!(fs::read_to_string(&path).unwrap(), orig);

        let applied = sync_hosts_file(&path, &hosts, "tinbox.local", true).unwrap();
        assert!(applied.applied);
        assert!(applied.changed);
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("127.0.0.1 localhost\n# custom note\n"));
        assert!(after
            .contains("# BEGIN tinbox.local\n127.0.0.1 web.tinbox.local\n# END tinbox.local\n"));

        // Second apply is a no-op.
        let second = sync_hosts_file(&path, &hosts, "tinbox.local", true).unwrap();
        assert!(!second.applied);
        assert!(!second.changed);

        fs::remove_file(&path).unwrap();
    }
}
