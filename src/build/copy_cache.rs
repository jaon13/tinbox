//! Host/stage `COPY` collection, tar packing, and content-addressed build cache helpers.

use std::fs;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::oci::erofs_writer::{ErofsBuilder, ExtractedEntryKind, ExtractedVfsEntry};
use crate::oci::store::LocalImageRecord;

use super::vars::resolve_posix_workdir;

#[path = "dockerignore.rs"]
mod dockerignore;

use dockerignore::DockerIgnore;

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

fn context_rel_posix(context_canon: &Path, path: &Path) -> String {
    let Ok(rel) = path.strip_prefix(context_canon) else {
        return String::new();
    };
    rel.to_string_lossy().replace('\\', "/")
}

fn collect_host_tree_entries(
    context_canon: &Path,
    ignore: &DockerIgnore,
    host_src: &Path,
    guest_dst: &str,
    out: &mut Vec<(String, ExtractedVfsEntry)>,
) -> Result<(), String> {
    let meta = fs::metadata(host_src)
        .map_err(|e| format!("Failed reading metadata for '{}': {e}", host_src.display()))?;
    let rel_ctx = context_rel_posix(context_canon, host_src);
    if meta.is_file() {
        if !rel_ctx.is_empty() && ignore.is_ignored(&rel_ctx, false) {
            return Ok(());
        }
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
        let dir_ignored = !rel_ctx.is_empty() && ignore.is_ignored(&rel_ctx, true);
        if dir_ignored && !ignore.has_negations() {
            return Ok(());
        }
        let start_len = out.len();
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
        let before_children = out.len();
        let entries = fs::read_dir(host_src)
            .map_err(|e| format!("Failed reading dir '{}': {e}", host_src.display()))?;
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let child_guest = join_guest_path(guest_dst, name);
            collect_host_tree_entries(context_canon, ignore, &child, &child_guest, out)?;
        }
        // Drop an ignored directory entry if no negation rule rescued any child inside it.
        if dir_ignored && out.len() == before_children {
            out.truncate(start_len);
        }
    }
    Ok(())
}

pub(super) fn collect_host_copy_entries(
    context_canon: &Path,
    srcs: &[String],
    dst: &str,
    workdir: &str,
    dst_builder: &ErofsBuilder,
) -> Result<Vec<(String, ExtractedVfsEntry)>, String> {
    let ignore = DockerIgnore::load_for_context(context_canon);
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
        collect_host_tree_entries(context_canon, &ignore, &host_src, &target_guest, &mut out)?;
    }
    Ok(out)
}

pub(super) fn collect_stage_copy_entries(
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

pub(super) fn hash_copy_entries(entries: &[(String, ExtractedVfsEntry)]) -> String {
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

pub(super) fn pack_copy_entries_to_tar(
    entries: &[(String, ExtractedVfsEntry)],
) -> Result<Vec<u8>, String> {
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

pub(super) fn pack_single_dir_tar(posix_dir: &str, mode: u32) -> Result<Vec<u8>, String> {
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

pub(super) fn compute_step_cache_key(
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

pub(super) fn compute_base_image_digest(rec: &LocalImageRecord) -> String {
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

pub(super) fn build_cache_dir(engine_root: &Path) -> PathBuf {
    engine_root.join(".cache").join("build-cache")
}

pub(super) fn read_cached_layer(cache_dir: &Path, key: &str) -> Result<Option<Vec<u8>>, String> {
    let path = cache_dir.join(format!("{key}.tar"));
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path)
        .map_err(|e| format!("Failed reading build cache '{}': {e}", path.display()))?;
    Ok(Some(bytes))
}

pub(super) fn write_cached_layer(
    cache_dir: &Path,
    key: &str,
    tar_bytes: &[u8],
) -> Result<(), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn host_copy_respects_dockerignore_and_negation() {
        let ctx = std::env::temp_dir().join(format!("tinbox_di_copy_test_{}", std::process::id()));
        if ctx.exists() {
            fs::remove_dir_all(&ctx).unwrap();
        }
        fs::create_dir_all(ctx.join("logs")).unwrap();
        fs::create_dir_all(ctx.join("src")).unwrap();
        fs::write(
            ctx.join(".dockerignore"),
            "*.log\nlogs/\n!logs/keep.txt\n.dockerignore\n",
        )
        .unwrap();
        fs::write(ctx.join("drop.log"), b"no").unwrap();
        fs::write(ctx.join("logs/drop.txt"), b"no").unwrap();
        fs::write(ctx.join("logs/keep.txt"), b"yes").unwrap();
        fs::write(ctx.join("src/main.rs"), b"fn main() {}").unwrap();

        let canon = fs::canonicalize(&ctx).unwrap();
        let builder = ErofsBuilder::new();
        let entries =
            collect_host_copy_entries(&canon, &[".".to_owned()], "/app", "/", &builder).unwrap();
        let paths: Vec<&str> = entries.iter().map(|(p, _)| p.as_str()).collect();
        assert!(paths.contains(&"app/src/main.rs"));
        assert!(paths.contains(&"app/logs/keep.txt"));
        assert!(!paths.contains(&"app/drop.log"));
        assert!(!paths.contains(&"app/logs/drop.txt"));
        assert!(!paths.contains(&"app/.dockerignore"));

        fs::remove_dir_all(&ctx).unwrap();
    }
}
