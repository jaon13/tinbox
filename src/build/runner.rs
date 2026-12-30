//! OCI config generation, MicroVM `RUN` step execution, and diff layer tar blob writer.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};

use crate::kernel::resolve_kernel_path;
use crate::oci::base64::encode_url_nopad;
use crate::oci::erofs_writer::ErofsBuilder;
use crate::oci::store::ImageStore;
use crate::vmm::openvmm_backend::{resolve_openvmm_bin, run_openvmm, OpenVmmConfig};
use crate::vmm::runner::{run_microvm, VmConfig};
use crate::vmm::VmmBackend;

use super::types::{BuildOptions, CommandSpec};

static BUILD_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn build_oci_config_json(
    entrypoint: &[String],
    cmd: &[String],
    env: &[String],
    workdir: &str,
    user: &str,
    exposed_ports: &[String],
) -> Result<Vec<u8>, String> {
    let mut exposed_map: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for p in exposed_ports {
        for tok in p.split_whitespace() {
            let key = if tok.contains('/') {
                tok.to_owned()
            } else {
                format!("{tok}/tcp")
            };
            exposed_map.insert(key, serde_json::json!({}));
        }
    }
    let doc = serde_json::json!({
        "architecture": crate::oci::pull::default_oci_arch(),
        "os": "linux",
        "config": {
            "User": user,
            "Entrypoint": if entrypoint.is_empty() { serde_json::Value::Null } else { serde_json::json!(entrypoint) },
            "Cmd": if cmd.is_empty() { serde_json::Value::Null } else { serde_json::json!(cmd) },
            "Env": env,
            "WorkingDir": workdir,
            "ExposedPorts": exposed_map,
        }
    });
    serde_json::to_vec_pretty(&doc).map_err(|e| format!("Failed serializing OCI config JSON: {e}"))
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(super) struct RunStepContext<'a> {
    pub(super) engine_root: &'a Path,
    pub(super) opts: &'a BuildOptions,
    pub(super) init_bytes: &'a [u8],
    pub(super) config_json: &'a [u8],
    pub(super) cmd_txt: &'a [u8],
    pub(super) env: &'a [String],
    pub(super) workdir: &'a str,
    pub(super) user: &'a str,
}

fn build_run_extra_tokens(
    env: &[String],
    workdir: &str,
    user: &str,
    run_cmd: &CommandSpec,
) -> Vec<String> {
    let mut extra_tokens = Vec::new();
    for kv in env {
        extra_tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if !workdir.is_empty() && workdir != "/" {
        extra_tokens.push(format!(
            "whpx.workdir={}",
            encode_url_nopad(workdir.as_bytes())
        ));
    }
    if !user.is_empty() {
        extra_tokens.push(format!("whpx.user={user}"));
    }
    match run_cmd {
        CommandSpec::Shell(sh) => {
            extra_tokens.push(format!("whpx.sh={}", encode_url_nopad(sh.as_bytes())));
        }
        CommandSpec::Exec(argv) => {
            for arg in argv {
                extra_tokens.push(format!("whpx.arg={}", encode_hex(arg.as_bytes())));
            }
        }
    }
    extra_tokens
}

pub(super) fn run_step_in_microvm(
    ctx: &RunStepContext<'_>,
    builder: &mut ErofsBuilder,
    run_cmd: &CommandSpec,
) -> Result<Vec<u8>, String> {
    builder.ensure_standard_dirs();
    builder.inject_file("/sbin/whpx-ctr-init", 0o755, ctx.init_bytes.to_vec())?;
    builder.inject_file("/etc/whpx-ctr/config.json", 0o644, ctx.config_json.to_vec())?;
    builder.inject_file("/etc/whpx-ctr/cmd.txt", 0o644, ctx.cmd_txt.to_vec())?;

    let seq = BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let temp_root = std::env::temp_dir().join(format!("tinbox_build_{pid}_{seq}"));
    let stage_dir = temp_root.join("stage");
    let erofs_tmp = temp_root.join("step.erofs");
    fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Failed creating build staging dir: {e}"))?;
    let _summary = builder.write_erofs_file(&erofs_tmp)?;

    let extra_tokens = build_run_extra_tokens(ctx.env, ctx.workdir, ctx.user, run_cmd);
    let kernel = resolve_kernel_path(
        ctx.engine_root,
        ctx.opts.backend,
        ctx.opts.kernel_override.as_deref(),
    )?;
    let (succeeded, exit_code, output, run_err) = match ctx.opts.backend {
        VmmBackend::Whpx => {
            let mut cfg = VmConfig::new(kernel.path, erofs_tmp.clone());
            cfg.timeout_ms = ctx.opts.timeout_ms;
            cfg.stream_console = !ctx.opts.quiet;
            cfg.enable_net = ctx.opts.enable_net;
            cfg.extra_cmdline_tokens = extra_tokens;
            cfg.export_tar_mount = Some((stage_dir.clone(), "buildout".to_owned()));
            let rep = run_microvm(&cfg, Vec::new())?;
            (
                rep.succeeded,
                rep.guest_exit_code,
                rep.console_output,
                rep.error,
            )
        }
        VmmBackend::OpenVmm => {
            let openvmm_bin =
                resolve_openvmm_bin(ctx.engine_root, ctx.opts.openvmm_bin.as_deref())?;
            let cfg = OpenVmmConfig {
                openvmm_bin,
                kernel_path: kernel.path,
                rootfs_erofs_path: erofs_tmp.clone(),
                cpus: ctx.opts.cpus,
                memory_mib: ctx.opts.memory_mib,
                init_path: "/sbin/whpx-ctr-init".to_owned(),
                extra_cmdline_tokens: extra_tokens,
                fs_mounts: Vec::new(),
                block_volumes: Vec::new(),
                export_tar_mount: Some((stage_dir.clone(), "buildout".to_owned())),
                port_forwards: Vec::new(),
                enable_net: ctx.opts.enable_net,
                net_mode: crate::settings::OpenVmmNetMode::Consomme,
                use_vsock_port_forwards: false,
                vsock_base_path: None,
                stream_console: !ctx.opts.quiet,
                interactive: false,
                tty: false,
                cols: 80,
                rows: 24,
                console_log_path: None,
                stop_flag: None,
                child_pid_slot: None,
                timeout_ms: ctx.opts.timeout_ms,
                restore_snapshot: None,
            };
            let rep = run_openvmm(&cfg)?;
            (
                rep.succeeded,
                rep.guest_exit_code,
                rep.console_output,
                rep.error,
            )
        }
    };

    let layer_tar_path = stage_dir.join("layer.tar");
    let tar_bytes = if layer_tar_path.is_file() {
        fs::read(&layer_tar_path)
            .map_err(|e| format!("Failed reading exported build layer tar: {e}"))?
    } else {
        Vec::new()
    };

    if let Err(err) = fs::remove_dir_all(&temp_root) {
        eprintln!(
            "Warning: failed removing build temp dir '{}': {err}",
            temp_root.display()
        );
    }

    if !succeeded || exit_code != Some(0) {
        return Err(format!(
            "Dockerfile RUN failed (exit_code={exit_code:?}, error={run_err:?}):\n{output}"
        ));
    }
    Ok(tar_bytes)
}

pub(super) fn write_combined_diff_blob(
    store: &ImageStore,
    diff_tars: &[Vec<u8>],
) -> Result<Option<String>, String> {
    let non_empty: Vec<&Vec<u8>> = diff_tars.iter().filter(|b| !b.is_empty()).collect();
    if non_empty.is_empty() {
        return Ok(None);
    }
    let mut tar_out = Vec::<u8>::new();
    {
        let mut tar_builder = tar::Builder::new(&mut tar_out);
        for raw_tar in non_empty {
            append_tar_blob(&mut tar_builder, raw_tar)?;
        }
        tar_builder
            .finish()
            .map_err(|e| format!("Failed finalizing diff tar: {e}"))?;
    }

    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar_out)
        .map_err(|e| format!("Failed gzipping diff layer: {e}"))?;
    let gz_bytes = gz
        .finish()
        .map_err(|e| format!("Failed finishing gzip diff layer: {e}"))?;

    let digest_hex = format!("{:x}", Sha256::digest(&gz_bytes));
    let digest = format!("sha256:{digest_hex}");
    store.ensure_dirs()?;
    let blob_path = store.blob_path(&digest)?;
    let mut f = File::create(&blob_path).map_err(|e| {
        format!(
            "Failed creating diff layer blob '{}': {e}",
            blob_path.display()
        )
    })?;
    f.write_all(&gz_bytes).map_err(|e| {
        format!(
            "Failed writing diff layer blob '{}': {e}",
            blob_path.display()
        )
    })?;
    Ok(Some(digest))
}

fn append_tar_blob<W: Write>(
    tar_builder: &mut tar::Builder<W>,
    raw_tar: &[u8],
) -> Result<(), String> {
    let mut archive = tar::Archive::new(Cursor::new(raw_tar));
    let entries = archive
        .entries()
        .map_err(|e| format!("Failed iterating diff layer tar: {e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("Failed reading diff layer entry: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("Invalid path in diff layer tar: {e}"))?
            .into_owned();
        let etype = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0o644);
        let uid = entry.header().uid().unwrap_or(0);
        let gid = entry.header().gid().unwrap_or(0);
        let mtime = entry.header().mtime().unwrap_or(0);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(etype);
        hdr.set_mode(mode);
        hdr.set_uid(uid);
        hdr.set_gid(gid);
        hdr.set_mtime(mtime);
        if etype == tar::EntryType::Symlink {
            let target = entry
                .link_name()
                .map_err(|e| format!("Invalid symlink in diff layer: {e}"))?
                .ok_or_else(|| "Missing symlink target in diff layer".to_owned())?
                .into_owned();
            hdr.set_size(0);
            tar_builder
                .append_link(&mut hdr, &path, &target)
                .map_err(|e| format!("Failed appending symlink to diff tar: {e}"))?;
        } else if etype == tar::EntryType::Directory {
            hdr.set_size(0);
            hdr.set_cksum();
            tar_builder
                .append_data(&mut hdr, &path, std::io::empty())
                .map_err(|e| format!("Failed appending dir to diff tar: {e}"))?;
        } else {
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("Failed reading diff entry data: {e}"))?;
            hdr.set_size(buf.len() as u64);
            hdr.set_cksum();
            tar_builder
                .append_data(&mut hdr, &path, Cursor::new(buf))
                .map_err(|e| format!("Failed appending file to diff tar: {e}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_user_in_oci_config_and_run_cmdline() {
        let cfg = build_oci_config_json(
            &[],
            &["/bin/sh".to_owned()],
            &["PATH=/bin".to_owned()],
            "/app",
            "nobody:nogroup",
            &["8080".to_owned()],
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&cfg).unwrap();
        assert_eq!(parsed["config"]["User"], "nobody:nogroup");
        assert_eq!(parsed["config"]["WorkingDir"], "/app");

        let tokens = build_run_extra_tokens(
            &["A=1".to_owned()],
            "/app",
            "nobody",
            &CommandSpec::Shell("id -u".to_owned()),
        );
        assert!(tokens.contains(&"whpx.user=nobody".to_owned()));
        assert!(tokens.iter().any(|t| t.starts_with("whpx.workdir=")));
        assert!(tokens.iter().any(|t| t.starts_with("whpx.sh=")));
    }
}
