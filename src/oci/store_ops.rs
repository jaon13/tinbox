//! Extended `ImageStore` operations (`tag`, `save`, `load`).

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::oci::pull::ImageRef;

use super::{ImageStore, LocalImageRecord};

const MAX_MANIFEST_JSON_BYTES: u64 = 4 * 1024 * 1024;

impl ImageStore {
    /// Duplicates an existing local image record under `dst_ref`, sharing the same `.erofs` file.
    pub fn tag_image(&self, src_ref: &str, dst_ref: &str) -> Result<LocalImageRecord, String> {
        let src = self
            .find_image(src_ref)?
            .ok_or_else(|| format!("No such local image: '{src_ref}'"))?;
        let parsed = ImageRef::parse(dst_ref)?;
        let mut tagged = src;
        tagged.reference = parsed.original;
        tagged.resolved_registry = parsed.registry;
        tagged.resolved_repository = parsed.repository;
        tagged.tag_or_digest = parsed.reference;
        self.save_image(tagged.clone())?;
        Ok(tagged)
    }

    /// Exports a local image as a tar archive containing `manifest.json` and its `.erofs` file.
    pub fn save_image_tar(
        &self,
        image_ref: &str,
        out_path: &Path,
    ) -> Result<LocalImageRecord, String> {
        let rec = self
            .find_image(image_ref)?
            .ok_or_else(|| format!("No such local image: '{image_ref}'"))?;
        let erofs_path = Path::new(&rec.erofs_path);
        if !erofs_path.is_file() {
            return Err(format!(
                "Image EROFS file '{}' does not exist",
                erofs_path.display()
            ));
        }
        let erofs_name = erofs_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| format!("Invalid EROFS filename '{}'", erofs_path.display()))?;
        validate_flat_tar_filename(erofs_name)?;

        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create output directory '{}': {e}",
                    parent.display()
                )
            })?;
        }
        let manifest_bytes = serde_json::to_vec_pretty(&rec)
            .map_err(|e| format!("Failed to serialize image manifest: {e}"))?;

        let tmp_path = out_path.with_file_name(format!(
            "{}.tmp.{}",
            out_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image.tar"),
            std::process::id()
        ));
        let write_res = write_image_tar(&tmp_path, &manifest_bytes, erofs_path, erofs_name);
        if let Err(err) = write_res {
            remove_file_if_exists(&tmp_path);
            return Err(err);
        }
        replace_file(&tmp_path, out_path)?;
        Ok(rec)
    }

    /// Imports an image tar archive previously written by [`Self::save_image_tar`].
    pub fn load_image_tar(&self, in_path: &Path) -> Result<LocalImageRecord, String> {
        self.ensure_dirs()?;
        let file = File::open(in_path)
            .map_err(|e| format!("Failed to open image archive '{}': {e}", in_path.display()))?;
        let mut archive = tar::Archive::new(file);
        let mut manifest_bytes: Option<Vec<u8>> = None;
        let mut staged_erofs: Option<PathBuf> = None;

        let entries = archive
            .entries()
            .map_err(|e| format!("Failed to read tar archive '{}': {e}", in_path.display()))?;
        for entry_res in entries {
            let mut entry = match entry_res {
                Ok(e) => e,
                Err(e) => {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err(format!("Corrupt tar entry in '{}': {e}", in_path.display()));
                }
            };
            let rel_path = match entry.path() {
                Ok(p) => p.into_owned(),
                Err(e) => {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err(format!("Invalid tar entry path: {e}"));
                }
            };
            let name = match validate_flat_tar_path(&rel_path) {
                Ok(n) => n,
                Err(e) => {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err(e);
                }
            };
            if name == "manifest.json" {
                let mut buf = Vec::new();
                if let Err(e) = (&mut entry)
                    .take(MAX_MANIFEST_JSON_BYTES.saturating_add(1))
                    .read_to_end(&mut buf)
                {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err(format!("Failed reading manifest.json from tar: {e}"));
                }
                if buf.len() as u64 > MAX_MANIFEST_JSON_BYTES {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err("manifest.json exceeds maximum allowed size (4 MiB)".to_owned());
                }
                manifest_bytes = Some(buf);
            } else if name.ends_with(".erofs") {
                if staged_erofs.is_some() {
                    cleanup_opt_file(staged_erofs.as_deref());
                    return Err("Image archive contains multiple .erofs files".to_owned());
                }
                let tmp = self
                    .images_dir()
                    .join(format!(".load_{}.erofs.tmp", std::process::id()));
                let mut out = match File::create(&tmp) {
                    Ok(f) => f,
                    Err(e) => {
                        return Err(format!(
                            "Failed creating staging file '{}': {e}",
                            tmp.display()
                        ));
                    }
                };
                if let Err(e) = io::copy(&mut entry, &mut out) {
                    drop(out);
                    remove_file_if_exists(&tmp);
                    return Err(format!("Failed extracting '{name}' from tar: {e}"));
                }
                staged_erofs = Some(tmp);
            }
        }

        let Some(manifest_bytes) = manifest_bytes else {
            cleanup_opt_file(staged_erofs.as_deref());
            return Err("Image archive is missing manifest.json".to_owned());
        };
        let Some(tmp_erofs) = staged_erofs else {
            return Err("Image archive is missing .erofs image payload".to_owned());
        };

        let mut record: LocalImageRecord = match serde_json::from_slice(&manifest_bytes) {
            Ok(r) => r,
            Err(e) => {
                remove_file_if_exists(&tmp_erofs);
                return Err(format!("Invalid manifest.json in archive: {e}"));
            }
        };
        let parsed_ref = match ImageRef::parse(&record.reference) {
            Ok(r) => r,
            Err(e) => {
                remove_file_if_exists(&tmp_erofs);
                return Err(format!("Invalid image reference in manifest.json: {e}"));
            }
        };
        let (size_bytes, sha256_hex) = match file_size_and_sha256(&tmp_erofs) {
            Ok(pair) => pair,
            Err(e) => {
                remove_file_if_exists(&tmp_erofs);
                return Err(e);
            }
        };

        let dst_erofs = self.erofs_path_for_ref(&parsed_ref.original);
        if let Err(e) = replace_file(&tmp_erofs, &dst_erofs) {
            remove_file_if_exists(&tmp_erofs);
            return Err(e);
        }
        record.reference = parsed_ref.original;
        record.erofs_path = dst_erofs.to_string_lossy().into_owned();
        record.erofs_size_bytes = size_bytes;
        record.erofs_sha256 = sha256_hex;
        self.save_image(record.clone())?;
        Ok(record)
    }
}

fn write_image_tar(
    out_path: &Path,
    manifest_bytes: &[u8],
    erofs_path: &Path,
    erofs_name: &str,
) -> Result<(), String> {
    let out_file = File::create(out_path)
        .map_err(|e| format!("Failed to create archive '{}': {e}", out_path.display()))?;
    let mut builder = tar::Builder::new(out_file);

    let mut manifest_hdr = tar::Header::new_gnu();
    manifest_hdr.set_entry_type(tar::EntryType::Regular);
    manifest_hdr.set_mode(0o644);
    manifest_hdr.set_size(manifest_bytes.len() as u64);
    manifest_hdr.set_cksum();
    builder
        .append_data(&mut manifest_hdr, "manifest.json", manifest_bytes)
        .map_err(|e| format!("Failed writing manifest.json to tar: {e}"))?;

    let mut erofs_file = File::open(erofs_path)
        .map_err(|e| format!("Failed opening EROFS '{}': {e}", erofs_path.display()))?;
    let erofs_len = erofs_file
        .metadata()
        .map_err(|e| format!("Failed stating EROFS '{}': {e}", erofs_path.display()))?
        .len();
    let mut erofs_hdr = tar::Header::new_gnu();
    erofs_hdr.set_entry_type(tar::EntryType::Regular);
    erofs_hdr.set_mode(0o644);
    erofs_hdr.set_size(erofs_len);
    erofs_hdr.set_cksum();
    builder
        .append_data(&mut erofs_hdr, erofs_name, &mut erofs_file)
        .map_err(|e| format!("Failed writing '{erofs_name}' to tar: {e}"))?;

    builder
        .finish()
        .map_err(|e| format!("Failed finalizing image tar: {e}"))?;
    Ok(())
}

fn validate_flat_tar_filename(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("Unsafe tar entry filename: '{name}'"));
    }
    Ok(())
}

fn validate_flat_tar_path(path: &Path) -> Result<String, String> {
    let mut comps = path.components();
    let Some(first) = comps.next() else {
        return Err("Empty tar entry path".to_owned());
    };
    if comps.next().is_some() {
        return Err(format!(
            "Unsafe nested tar entry path: '{}'",
            path.display()
        ));
    }
    let Component::Normal(os_name) = first else {
        return Err(format!("Unsafe tar entry path: '{}'", path.display()));
    };
    let name = os_name
        .to_str()
        .ok_or_else(|| format!("Non-UTF-8 tar entry path: '{}'", path.display()))?;
    validate_flat_tar_filename(name)?;
    Ok(name.to_owned())
}

fn file_size_and_sha256(path: &Path) -> Result<(u64, String), String> {
    let mut file = File::open(path)
        .map_err(|e| format!("Failed opening '{}' for hashing: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed reading '{}' for hashing: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, format!("{:x}", hasher.finalize())))
}

fn remove_file_if_exists(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_file(path) {
            eprintln!("Warning: failed removing '{}': {err}", path.display());
        }
    }
}

fn cleanup_opt_file(path: Option<&Path>) {
    if let Some(p) = path {
        remove_file_if_exists(p);
    }
}

fn replace_file(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    remove_file_if_exists(dst);
    fs::rename(src, dst).map_err(|e| {
        format!(
            "Failed moving '{}' to '{}': {e}",
            src.display(),
            dst.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_tar_path_traversal_and_nested_entries() {
        assert_eq!(
            validate_flat_tar_path(Path::new("manifest.json")).unwrap(),
            "manifest.json"
        );
        assert!(validate_flat_tar_path(Path::new("../escape.erofs")).is_err());
        assert!(validate_flat_tar_path(Path::new("sub/dir.erofs")).is_err());
        assert!(validate_flat_tar_path(Path::new("/abs.erofs")).is_err());
        assert!(validate_flat_tar_filename(r"a\b.erofs").is_err());
    }
}
