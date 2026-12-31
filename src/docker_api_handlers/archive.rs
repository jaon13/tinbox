//! Docker Engine API v1.45 `/containers/{id}/archive` GET/PUT handlers.
//!
//! Uses pure-Rust `tar` archive creation/extraction for host bind-mounted paths
//! and falls back to base64-framed `tar` over exec for running containers.

use std::fs;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::json;
use tar::{Archive, Builder};

use crate::container::ContainerStore;
use crate::docker_api::{HttpRequest, HttpResponse as Resp};
use crate::gpu::cli_ops::{active_gpu_runtime_id, list_gpu_containers};
use crate::oci::base64::{decode_standard, encode_standard};
use crate::shared_vm::client::SharedVmClient;

use super::exec::{resolve_exec_target, run_exec_on_target};
use super::pending::find_pending;
use super::volumes::unix_ms_to_rfc3339;
use super::{e400, e404, e500, ApiRes};

const MAX_EXEC_PUT_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone)]
struct BindEntry {
    host_dir: PathBuf,
    guest_dir: String,
}

fn validate_container_path(raw: &str) -> Result<String, Resp> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(e400("Query parameter 'path' is required".into()));
    }
    if trimmed.contains('\0') {
        return Err(e400("Archive path contains NUL byte".into()));
    }
    if !trimmed.starts_with('/') {
        return Err(e400(format!(
            "Archive path must be absolute (got '{trimmed}')"
        )));
    }
    let normalized = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/').to_owned()
    } else {
        "/".to_owned()
    };
    if normalized.split('/').any(|seg| seg == "..") {
        return Err(e400(format!(
            "Archive path must not contain '..': '{trimmed}'"
        )));
    }
    Ok(normalized)
}

fn guest_bind_to_windows(guest_path: &str) -> Option<PathBuf> {
    let rest = guest_path.strip_prefix("/mnt/host/")?;
    let mut chars = rest.chars();
    let drive = chars.next()?.to_ascii_uppercase();
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    let after = chars.as_str();
    let tail = if after.is_empty() {
        ""
    } else {
        after.strip_prefix('/')?
    };
    let mut path = PathBuf::from(format!("{drive}:\\"));
    if !tail.is_empty() {
        path.push(tail.replace('/', "\\"));
    }
    Some(path)
}

fn collect_bind_mounts(root: &Path, id: &str) -> Result<(bool, Vec<BindEntry>), Resp> {
    let store = ContainerStore::from_engine_root(root);
    if let Ok(m) = store.resolve(id) {
        let mut out = Vec::new();
        if let Some(v) = &m.volume {
            out.push(BindEntry {
                host_dir: PathBuf::from(&v.host_dir),
                guest_dir: v.guest_dir.clone(),
            });
        }
        for v in &m.volumes {
            out.push(BindEntry {
                host_dir: PathBuf::from(&v.host_dir),
                guest_dir: v.guest_dir.clone(),
            });
        }
        return Ok((true, out));
    }
    if let Some(p) = find_pending(root, id) {
        let out = p
            .spec
            .bind_mounts
            .iter()
            .filter_map(|b| {
                guest_bind_to_windows(&b.host_guest_path).map(|host_dir| BindEntry {
                    host_dir,
                    guest_dir: b.container_path.clone(),
                })
            })
            .collect();
        return Ok((true, out));
    }
    if SharedVmClient::is_running() && SharedVmClient::inspect_container(id).is_ok() {
        return Ok((true, Vec::new()));
    }
    if active_gpu_runtime_id().is_some()
        && list_gpu_containers(true)
            .iter()
            .any(|c| c.id == id || c.name == id || c.id.starts_with(id))
    {
        return Ok((true, Vec::new()));
    }
    Err(e404(format!("No such container: {id}")))
}

fn resolve_host_bind_path(binds: &[BindEntry], container_path: &str) -> Option<PathBuf> {
    let mut best: Option<(&BindEntry, &str)> = None;
    for bind in binds {
        let base = bind.guest_dir.trim_end_matches('/');
        let base_cmp = if base.is_empty() { "/" } else { base };
        let rel = if container_path == base_cmp {
            ""
        } else if base_cmp == "/" {
            container_path.strip_prefix('/').unwrap_or("")
        } else {
            let Some(rest) = container_path.strip_prefix(base_cmp) else {
                continue;
            };
            let Some(tail) = rest.strip_prefix('/') else {
                continue;
            };
            tail
        };
        if best.is_none_or(|(prev, _)| prev.guest_dir.len() < bind.guest_dir.len()) {
            best = Some((bind, rel));
        }
    }
    let (bind, rel) = best?;
    let mut target = bind.host_dir.clone();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        if seg == "." {
            continue;
        }
        if seg == ".." || seg.contains('\\') {
            return None;
        }
        target.push(seg);
    }
    Some(target)
}

fn build_tar_from_host(host_path: &Path) -> Result<(Vec<u8>, String), Resp> {
    let meta = fs::metadata(host_path)
        .map_err(|_| e404(format!("Could not find path '{}'", host_path.display())))?;
    let name = host_path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("archive");
    let mut buf = Vec::new();
    {
        let mut builder = Builder::new(&mut buf);
        if meta.is_dir() {
            builder
                .append_dir_all(name, host_path)
                .map_err(|e| e500(format!("Failed building tar archive: {e}")))?;
        } else {
            builder
                .append_path_with_name(host_path, name)
                .map_err(|e| e500(format!("Failed adding file to tar archive: {e}")))?;
        }
        builder
            .finish()
            .map_err(|e| e500(format!("Failed finalizing tar archive: {e}")))?;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64);
    let mode: u32 = if meta.is_dir() { 0o040755 } else { 0o100644 };
    let stat_json = json!({
        "name": name,
        "size": meta.len(),
        "mode": mode,
        "mtime": unix_ms_to_rfc3339(mtime_ms),
        "linkTarget": "",
    });
    let stat_b64 = encode_standard(stat_json.to_string().as_bytes());
    Ok((buf, stat_b64))
}

fn extract_tar_to_host(tar_bytes: &[u8], dest_dir: &Path) -> Result<(), Resp> {
    let meta = fs::metadata(dest_dir).map_err(|_| {
        e404(format!(
            "Destination path '{}' not found",
            dest_dir.display()
        ))
    })?;
    if !meta.is_dir() {
        return Err(e400("Destination path must be a directory".into()));
    }
    if tar_bytes.is_empty() {
        return Err(e400("Empty tar archive body".into()));
    }
    let mut validate = Archive::new(Cursor::new(tar_bytes));
    let entries = validate
        .entries()
        .map_err(|e| e400(format!("Invalid tar archive: {e}")))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| e400(format!("Corrupt tar entry: {e}")))?;
        let path = entry
            .path()
            .map_err(|e| e400(format!("Invalid tar entry path: {e}")))?;
        for comp in path.components() {
            if matches!(
                comp,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            ) {
                return Err(e400(format!(
                    "Unsafe path in tar archive: '{}'",
                    path.display()
                )));
            }
        }
    }
    let mut archive = Archive::new(Cursor::new(tar_bytes));
    archive
        .unpack(dest_dir)
        .map_err(|e| e500(format!("Failed extracting tar archive: {e}")))
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn split_parent_base(container_path: &str) -> (String, String) {
    if container_path == "/" {
        return ("/".to_owned(), ".".to_owned());
    }
    match container_path.rsplit_once('/') {
        Some(("", base)) => ("/".to_owned(), base.to_owned()),
        Some((parent, base)) => (parent.to_owned(), base.to_owned()),
        None => ("/".to_owned(), container_path.to_owned()),
    }
}

/// Handles `GET /containers/{id}/archive?path=...`.
pub(super) fn handle_archive_get(root: &Path, id: &str, req: &HttpRequest) -> ApiRes {
    let raw_path = req.query.get("path").map_or("", String::as_str);
    let container_path = validate_container_path(raw_path)?;
    let (_, binds) = collect_bind_mounts(root, id)?;
    if let Some(host_path) = resolve_host_bind_path(&binds, &container_path) {
        let (tar_bytes, stat_b64) = build_tar_from_host(&host_path)?;
        return Ok(Resp {
            status: 200,
            reason: "OK",
            headers: vec![
                ("Content-Type".to_owned(), "application/x-tar".to_owned()),
                ("X-Docker-Container-Path-Stat".to_owned(), stat_b64),
            ],
            body: tar_bytes,
        });
    }

    let target = resolve_exec_target(root, id)?;
    let (parent, base) = split_parent_base(&container_path);
    let script = format!(
        "tar -cf - -C {} {} | base64",
        sh_quote(&parent),
        sh_quote(&base)
    );
    let (out, code) = run_exec_on_target(
        &target,
        vec!["sh".to_owned(), "-c".to_owned(), script],
        Vec::new(),
        None,
        None,
        false,
    )
    .map_err(e500)?;
    if code != 0 {
        let msg = String::from_utf8_lossy(&out).trim().to_owned();
        return Err(e404(if msg.is_empty() {
            format!("Could not archive path '{container_path}' (exit {code})")
        } else {
            msg
        }));
    }
    let text = String::from_utf8_lossy(&out);
    let tar_bytes = decode_standard(&text)
        .map_err(|e| e500(format!("Failed decoding base64 tar from guest: {e}")))?;
    let stat_b64 = encode_standard(
        json!({
            "name": base,
            "size": tar_bytes.len(),
            "mode": 0o100644,
            "mtime": unix_ms_to_rfc3339(0),
            "linkTarget": "",
        })
        .to_string()
        .as_bytes(),
    );
    Ok(Resp {
        status: 200,
        reason: "OK",
        headers: vec![
            ("Content-Type".to_owned(), "application/x-tar".to_owned()),
            ("X-Docker-Container-Path-Stat".to_owned(), stat_b64),
        ],
        body: tar_bytes,
    })
}

/// Handles `PUT /containers/{id}/archive?path=...`.
pub(super) fn handle_archive_put(root: &Path, id: &str, req: &HttpRequest) -> ApiRes {
    let raw_path = req.query.get("path").map_or("", String::as_str);
    let container_path = validate_container_path(raw_path)?;
    let (_, binds) = collect_bind_mounts(root, id)?;
    if let Some(host_path) = resolve_host_bind_path(&binds, &container_path) {
        extract_tar_to_host(&req.body, &host_path)?;
        return Ok(Resp::text(200, "OK", "application/json", ""));
    }

    if req.body.is_empty() {
        return Err(e400("Empty tar archive body".into()));
    }
    if req.body.len() > MAX_EXEC_PUT_BYTES {
        return Err(e400(format!(
            "Archive payload exceeds {} bytes for non-bind-mounted exec upload",
            MAX_EXEC_PUT_BYTES
        )));
    }
    let target = resolve_exec_target(root, id)?;
    let encoded = encode_standard(&req.body);
    let script = format!(
        "printf '%s' {} | base64 -d | tar -xf - -C {}",
        sh_quote(&encoded),
        sh_quote(&container_path)
    );
    let (out, code) = run_exec_on_target(
        &target,
        vec!["sh".to_owned(), "-c".to_owned(), script],
        Vec::new(),
        None,
        None,
        false,
    )
    .map_err(e500)?;
    if code != 0 {
        let msg = String::from_utf8_lossy(&out).trim().to_owned();
        return Err(e500(if msg.is_empty() {
            format!("Guest tar extract failed (exit {code})")
        } else {
            msg
        }));
    }
    Ok(Resp::text(200, "OK", "application/json", ""))
}
