//! Tar packing, safe extraction, and guest shell script helpers for `tinbox cp`.

use std::fs::{self, File};
use std::io::Cursor;
use std::path::{Component, Path};

pub(super) fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(super) fn split_guest_parent_and_base(guest_path: &str) -> (&str, &str) {
    let trimmed = guest_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return ("/", ".");
    }
    match trimmed.rsplit_once('/') {
        Some(("", base)) => ("/", base),
        Some((parent, base)) => (parent, base),
        None => ("/", trimmed),
    }
}

pub(super) fn pack_host_to_tar(src: &Path) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut out);
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Invalid source filename '{}'", src.display()))?;
        if src.is_file() {
            let mut f =
                File::open(src).map_err(|e| format!("Failed opening '{}': {e}", src.display()))?;
            builder
                .append_file(name, &mut f)
                .map_err(|e| format!("Failed packing '{}': {e}", src.display()))?;
        } else if src.is_dir() {
            builder
                .append_dir_all(name, src)
                .map_err(|e| format!("Failed packing dir '{}': {e}", src.display()))?;
        } else {
            return Err(format!("Unsupported source path: '{}'", src.display()));
        }
        builder
            .finish()
            .map_err(|e| format!("Failed finalizing cp tar: {e}"))?;
    }
    Ok(out)
}

pub(super) fn build_extract_script(
    src_is_file: bool,
    src_name: &str,
    guest_dst: &str,
    tmp_tar: &str,
) -> String {
    let q_tmp = shell_single_quote(tmp_tar);
    let q_dst = shell_single_quote(guest_dst);
    if src_is_file && !guest_dst.ends_with('/') && guest_dst != "/" {
        let (parent, _) = split_guest_parent_and_base(guest_dst);
        let tmp_dir = format!("{tmp_tar}.d");
        let q_parent = shell_single_quote(parent);
        let q_dir = shell_single_quote(&tmp_dir);
        let q_name = shell_single_quote(src_name);
        return format!(
            "if [ -d {q_dst} ]; then tar -xf {q_tmp} -C {q_dst}; else mkdir -p {q_parent} {q_dir} && tar -xf {q_tmp} -C {q_dir} && mv -f {q_dir}/{q_name} {q_dst}; fi; rc=$?; rm -rf {q_dir} {q_tmp}; exit $rc"
        );
    }
    format!("mkdir -p {q_dst} && tar -xf {q_tmp} -C {q_dst}; rc=$?; rm -f {q_tmp}; exit $rc")
}

fn is_safe_tar_rel_path(rel: &Path) -> bool {
    !rel.is_absolute()
        && !rel
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
}

fn is_single_file_tar(tar_bytes: &[u8]) -> Result<bool, String> {
    let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
    let mut count = 0usize;
    let mut is_file = false;
    for entry in archive
        .entries()
        .map_err(|e| format!("Failed reading tar stream from container: {e}"))?
    {
        let entry = entry.map_err(|e| format!("Corrupt tar entry from container: {e}"))?;
        let rel = entry
            .path()
            .map_err(|e| format!("Invalid tar entry path: {e}"))?
            .into_owned();
        if !is_safe_tar_rel_path(&rel) {
            return Err(format!(
                "Refusing unsafe tar entry path from container: '{}'",
                rel.display()
            ));
        }
        count += 1;
        is_file = entry.header().entry_type().is_file();
    }
    Ok(count == 1 && is_file)
}

pub(super) fn extract_tar_safely(tar_bytes: &[u8], dst: &Path) -> Result<(), String> {
    let trailing_sep = dst.as_os_str().to_string_lossy().ends_with(['/', '\\']);
    let unpack_as_file = is_single_file_tar(tar_bytes)? && !dst.is_dir() && !trailing_sep;
    let mut archive = tar::Archive::new(Cursor::new(tar_bytes));
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed reading tar stream from container: {e}"))?;
    if unpack_as_file {
        if let Some(mut entry) = entries
            .into_iter()
            .next()
            .transpose()
            .map_err(|e| format!("Corrupt tar entry from container: {e}"))?
        {
            if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating '{}': {e}", parent.display()))?;
            }
            if dst.is_file() {
                fs::remove_file(dst)
                    .map_err(|e| format!("Failed replacing '{}': {e}", dst.display()))?;
            }
            entry
                .unpack(dst)
                .map_err(|e| format!("Failed unpacking '{}': {e}", dst.display()))?;
        }
        return Ok(());
    }
    fs::create_dir_all(dst)
        .map_err(|e| format!("Failed creating target dir '{}': {e}", dst.display()))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("Corrupt tar entry from container: {e}"))?;
        let rel = entry
            .path()
            .map_err(|e| format!("Invalid tar entry path: {e}"))?
            .into_owned();
        if !is_safe_tar_rel_path(&rel) {
            return Err(format!(
                "Refusing unsafe tar entry path from container: '{}'",
                rel.display()
            ));
        }
        let target = dst.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Failed creating '{}': {e}", target.display()))?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating '{}': {e}", parent.display()))?;
            }
            entry
                .unpack(&target)
                .map_err(|e| format!("Failed unpacking '{}': {e}", target.display()))?;
        }
    }
    Ok(())
}
