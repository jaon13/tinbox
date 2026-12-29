//! `tinbox` CLI: `pull`, `images`, `kernel`, and `run` commands for native Windows WHPX
//! and OpenVMM containers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use serde::Serialize;
use sha2::{Digest, Sha256};

use tinbox::build::{build_image, BuildOptions};
use tinbox::compose::{
    compose_down, compose_logs, compose_ps, compose_up, resolve_compose_file, sanitize_project_name,
};
use tinbox::container::{
    collect_container_stats, is_pid_alive, remove_container, run_supervisor,
    start_detached_container, stop_container, stream_container_logs, ContainerMeta, ContainerStore,
    DetachedLaunchSpec, StoredBlockVolumeMount, StoredPortForward, StoredVolumeMount,
};
use tinbox::daemon::{cmd_restart_container, cmd_start_container, run_daemon_cli};
use tinbox::exec::{exec_in_container, ExecOptions};
use tinbox::kernel::{
    kernel_fetch, kernel_set, kernel_status, resolve_kernel_path, KernelFetchOptions,
};
use tinbox::oci::base64::encode_url_nopad;
use tinbox::oci::erofs_writer::ErofsBuilder;
use tinbox::oci::pull::pull_oci_image;
use tinbox::oci::store::{normalize_image_query, ImageStore, LocalImageRecord};
use tinbox::restart::RestartPolicy;
use tinbox::tty::query_console_size;
use tinbox::tui::{dump_tui_frame, parse_frame_size, run_tui};
use tinbox::virtio::fs::FsCacheMode;
use tinbox::virtio::vsock::PortForwardRule;
use tinbox::vmm::openvmm_backend::{resolve_openvmm_bin, run_openvmm, OpenVmmConfig};
use tinbox::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotRestoreConfig, SnapshotSaveConfig,
    DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
};
use tinbox::vmm::runner::{run_microvm, FsMountConfig, VmConfig};
use tinbox::vmm::VmmBackend;
use tinbox::volume::{BlockVolumeMount, VolumeStore, DEFAULT_VOLUME_SIZE_MIB};

const DEFAULT_VIRTIOFS_TAG: &str = "hostshare";
const DEFAULT_MEMORY_MIB: u64 = 256;

#[derive(Debug, Serialize)]
struct PullJsonReport {
    succeeded: bool,
    reference: String,
    resolved_registry: String,
    resolved_repository: String,
    tag_or_digest: String,
    used_fallback: bool,
    manifest_digest: String,
    config_digest: String,
    layer_digests: Vec<String>,
    layer_count: usize,
    cache_hits: usize,
    bytes_downloaded: u64,
    erofs_path: String,
    erofs_size_bytes: u64,
    erofs_sha256: String,
    inode_count: u64,
    block_count: u32,
    meta_blocks: u32,
    data_blocks: u32,
    init_injected: bool,
    reused_cached_erofs: bool,
    pull_ms: f64,
    erofs_build_ms: f64,
    total_ms: f64,
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn build_cmd_override_tokens(cmd: &[String]) -> Vec<String> {
    if cmd.is_empty() {
        return Vec::new();
    }
    if cmd.len() == 3 && (cmd[0] == "/bin/sh" || cmd[0] == "sh") && cmd[1] == "-c" {
        return vec![format!("whpx.sh={}", encode_url_nopad(cmd[2].as_bytes()))];
    }
    cmd.iter()
        .map(|arg| format!("whpx.arg={}", encode_hex(arg.as_bytes())))
        .collect()
}

fn cmd_pull(args: &[String]) -> ExitCode {
    let mut image_ref: Option<String> = None;
    let mut json_mode = false;
    let mut rebuild = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_mode = true,
            "--rebuild" => rebuild = true,
            a if !a.starts_with("--") && image_ref.is_none() => image_ref = Some(a.to_owned()),
            other => {
                eprintln!("Unknown pull argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(image_ref) = image_ref else {
        eprintln!("Usage: tinbox pull <image> [--rebuild] [--json]");
        return ExitCode::FAILURE;
    };

    let engine_root = ImageStore::default_engine_root();
    let store = ImageStore::new(engine_root.join(".cache"));
    let init_path = engine_root.join("artifacts").join("whpx-ctr-init");

    let t_total = Instant::now();
    let t_pull = Instant::now();
    let pulled = match pull_oci_image(&image_ref, &store) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error pulling '{image_ref}': {err}");
            return ExitCode::FAILURE;
        }
    };
    let pull_ms = t_pull.elapsed().as_secs_f64() * 1000.0;

    let (init_bytes_opt, current_init_sha256) = if init_path.exists() {
        match fs::read(&init_path) {
            Ok(bytes) => {
                let hex = format!("{:x}", Sha256::digest(&bytes));
                (Some(bytes), Some(hex))
            }
            Err(err) => {
                eprintln!("Error reading '{}': {err}", init_path.display());
                return ExitCode::FAILURE;
            }
        }
    } else {
        (None, None)
    };
    let init_injected = init_bytes_opt.is_some();

    let erofs_path = store.erofs_path_for_ref(&pulled.image_ref.original);

    // Manifest-digest fast-path: reuse verified local EROFS immediately when unchanged.
    if !rebuild {
        if let Ok(Some(existing)) = store.find_image(&pulled.image_ref.original) {
            let existing_path = Path::new(&existing.erofs_path);
            let valid_size = existing_path
                .metadata()
                .map(|m| m.is_file() && m.len() == existing.erofs_size_bytes && m.len() > 0)
                .unwrap_or(false);
            if existing.manifest_digest == pulled.manifest_digest
                && existing.config_digest == pulled.config_digest
                && existing.init_injected == init_injected
                && existing.init_sha256 == current_init_sha256
                && valid_size
            {
                let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
                if json_mode {
                    let report = PullJsonReport {
                        succeeded: true,
                        reference: pulled.image_ref.original,
                        resolved_registry: pulled.image_ref.registry,
                        resolved_repository: pulled.image_ref.repository,
                        tag_or_digest: pulled.image_ref.reference,
                        used_fallback: pulled.used_fallback,
                        manifest_digest: pulled.manifest_digest,
                        config_digest: pulled.config_digest,
                        layer_count: pulled.layer_digests.len(),
                        layer_digests: pulled.layer_digests,
                        cache_hits: pulled.cache_hits,
                        bytes_downloaded: pulled.bytes_downloaded,
                        erofs_path: existing.erofs_path,
                        erofs_size_bytes: existing.erofs_size_bytes,
                        erofs_sha256: existing.erofs_sha256,
                        inode_count: existing.inode_count,
                        block_count: existing.block_count,
                        meta_blocks: 0,
                        data_blocks: 0,
                        init_injected: existing.init_injected,
                        reused_cached_erofs: true,
                        pull_ms,
                        erofs_build_ms: 0.0,
                        total_ms,
                    };
                    match serde_json::to_string_pretty(&report) {
                        Ok(s) => println!("{s}"),
                        Err(err) => {
                            eprintln!("JSON serialization error: {err}");
                            return ExitCode::FAILURE;
                        }
                    }
                } else {
                    println!(
                        "Image {} is up to date (reused cached EROFS: {} B, {} blocks, {} inodes)",
                        pulled.image_ref.original,
                        existing.erofs_size_bytes,
                        existing.block_count,
                        existing.inode_count
                    );
                    println!(
                        "Timings: pull={pull_ms:.2} ms, erofs_build=0.00 ms (cached), total={total_ms:.2} ms"
                    );
                }
                return ExitCode::SUCCESS;
            }
        }
    }

    let t_build = Instant::now();
    let mut builder = ErofsBuilder::new();
    if let Err(err) = builder.apply_tar_gz_files_parallel(&pulled.layer_paths) {
        eprintln!("Error applying OCI layers: {err}");
        return ExitCode::FAILURE;
    }
    builder.ensure_standard_dirs();

    if let Some(init_bytes) = init_bytes_opt {
        if let Err(err) = builder.inject_file("/sbin/whpx-ctr-init", 0o755, init_bytes) {
            eprintln!("Error injecting /sbin/whpx-ctr-init: {err}");
            return ExitCode::FAILURE;
        }
    } else {
        eprintln!(
            "Warning: '{}' not found; building EROFS without /sbin/whpx-ctr-init",
            init_path.display()
        );
    }

    let entrypoint = pulled.runtime_config.entrypoint.clone().unwrap_or_default();
    let default_cmd = pulled.runtime_config.cmd.clone().unwrap_or_default();
    let default_env = pulled.runtime_config.env.clone().unwrap_or_default();
    let working_dir = pulled
        .runtime_config
        .working_dir
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_owned());

    let cmd_txt = tinbox::oci::erofs_writer::encode_cmd_txt(&entrypoint, &default_cmd);
    if let Err(err) = builder
        .inject_file(
            "/etc/whpx-ctr/config.json",
            0o644,
            pulled.config_raw_json.clone(),
        )
        .and_then(|()| builder.inject_file("/etc/whpx-ctr/cmd.txt", 0o644, cmd_txt))
    {
        eprintln!("Error injecting /etc/whpx-ctr metadata: {err}");
        return ExitCode::FAILURE;
    }

    let (summary, erofs_sha256) = match builder.write_erofs_file_with_sha256(&erofs_path) {
        Ok(res) => res,
        Err(err) => {
            eprintln!("Error writing EROFS image: {err}");
            return ExitCode::FAILURE;
        }
    };
    let erofs_build_ms = t_build.elapsed().as_secs_f64() * 1000.0;

    let record = LocalImageRecord {
        reference: pulled.image_ref.original.clone(),
        resolved_registry: pulled.image_ref.registry.clone(),
        resolved_repository: pulled.image_ref.repository.clone(),
        tag_or_digest: pulled.image_ref.reference.clone(),
        manifest_digest: pulled.manifest_digest.clone(),
        config_digest: pulled.config_digest.clone(),
        layer_digests: pulled.layer_digests.clone(),
        erofs_path: erofs_path.to_string_lossy().into_owned(),
        erofs_size_bytes: summary.image_size_bytes,
        erofs_sha256: erofs_sha256.clone(),
        inode_count: summary.inode_count,
        block_count: summary.total_blocks,
        init_injected,
        init_sha256: current_init_sha256,
        default_entrypoint: entrypoint,
        default_cmd,
        default_env,
        working_dir,
    };

    if let Err(err) = store.save_image(record) {
        eprintln!("Error updating image store index: {err}");
        return ExitCode::FAILURE;
    }

    let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
    if json_mode {
        let report = PullJsonReport {
            succeeded: true,
            reference: pulled.image_ref.original,
            resolved_registry: pulled.image_ref.registry,
            resolved_repository: pulled.image_ref.repository,
            tag_or_digest: pulled.image_ref.reference,
            used_fallback: pulled.used_fallback,
            manifest_digest: pulled.manifest_digest,
            config_digest: pulled.config_digest,
            layer_count: pulled.layer_digests.len(),
            layer_digests: pulled.layer_digests,
            cache_hits: pulled.cache_hits,
            bytes_downloaded: pulled.bytes_downloaded,
            erofs_path: erofs_path.to_string_lossy().into_owned(),
            erofs_size_bytes: summary.image_size_bytes,
            erofs_sha256,
            inode_count: summary.inode_count,
            block_count: summary.total_blocks,
            meta_blocks: summary.meta_blocks,
            data_blocks: summary.data_blocks,
            init_injected,
            reused_cached_erofs: false,
            pull_ms,
            erofs_build_ms,
            total_ms,
        };
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "Pulled {} from {}/{} ({} layer(s), {} B downloaded, {} cache hit(s))",
            pulled.image_ref.original,
            pulled.image_ref.registry,
            pulled.image_ref.repository,
            pulled.layer_digests.len(),
            pulled.bytes_downloaded,
            pulled.cache_hits
        );
        println!(
            "Built pure-Rust EROFS: {} ({} B, {} blocks, {} inodes, init_injected={})",
            erofs_path.display(),
            summary.image_size_bytes,
            summary.total_blocks,
            summary.inode_count,
            init_injected
        );
        println!(
            "Timings: pull={pull_ms:.2} ms, erofs_build={erofs_build_ms:.2} ms, total={total_ms:.2} ms"
        );
    }
    ExitCode::SUCCESS
}

fn cmd_images(args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let engine_root = ImageStore::default_engine_root();
    let store = ImageStore::new(engine_root.join(".cache"));
    let images = match store.list_images() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Error listing local images: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&images) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }
    if images.is_empty() {
        println!("No local images cached. Run `tinbox pull alpine:latest` first.");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<24} {:<24} {:>10} {:>8} {:>6}  DIGEST",
        "IMAGE", "REGISTRY", "EROFS(KiB)", "INODES", "INIT"
    );
    for img in &images {
        let short_digest: String = img.manifest_digest.chars().take(19).collect();
        println!(
            "{:<24} {:<24} {:>10} {:>8} {:>6}  {}",
            img.reference,
            img.resolved_registry,
            img.erofs_size_bytes / 1024,
            img.inode_count,
            img.init_injected,
            short_digest
        );
    }
    ExitCode::SUCCESS
}

fn parse_volume_spec(spec: &str) -> Result<(PathBuf, String), String> {
    let (host, guest) = spec.rsplit_once(':').ok_or_else(|| {
        format!("Invalid -v volume spec '{spec}': expected <host_dir>:<guest_dir>")
    })?;
    if host.is_empty() {
        return Err(format!("Empty host directory in -v spec '{spec}'"));
    }
    if !guest.starts_with('/') || guest == "/" || guest.contains(char::is_whitespace) {
        return Err(format!(
            "Invalid guest mount path '{guest}' in -v spec '{spec}': must be an absolute non-root Linux path without spaces"
        ));
    }
    Ok((PathBuf::from(host), guest.to_owned()))
}

fn parse_port_spec(spec: &str) -> Result<PortForwardRule, String> {
    let (host_str, guest_str) = spec.split_once(':').ok_or_else(|| {
        format!("Invalid -p port spec '{spec}': expected <host_port>:<guest_port>")
    })?;
    let host_port = host_str.parse::<u16>().map_err(|_| {
        format!("Invalid host port '{host_str}' in -p spec '{spec}': expected 1..=65535")
    })?;
    let guest_port = guest_str.parse::<u16>().map_err(|_| {
        format!("Invalid guest port '{guest_str}' in -p spec '{spec}': expected 1..=65535")
    })?;
    if host_port == 0 || guest_port == 0 {
        return Err(format!(
            "Invalid -p port spec '{spec}': host and guest ports must be 1..=65535"
        ));
    }
    Ok(PortForwardRule {
        host_port,
        guest_port,
    })
}

fn parse_env_spec(spec: &str) -> Result<Option<String>, String> {
    if spec.is_empty() {
        return Err("Empty value for -e / --env".to_owned());
    }
    if let Some((key, _)) = spec.split_once('=') {
        if key.is_empty() {
            return Err(format!("Invalid -e env spec '{spec}': key cannot be empty"));
        }
        return Ok(Some(spec.to_owned()));
    }
    // Docker-compatible `-e KEY` inherits from host environment if set.
    Ok(std::env::var(spec).ok().map(|v| format!("{spec}={v}")))
}

fn validate_workdir(dir: &str) -> Result<String, String> {
    if !dir.starts_with('/') || dir.contains('\0') {
        return Err(format!(
            "Invalid -w / --workdir '{dir}': must be an absolute Linux path starting with '/'"
        ));
    }
    Ok(dir.to_owned())
}

fn validate_user_spec(spec: &str) -> Result<String, String> {
    if spec.is_empty()
        || spec.len() > 120
        || spec.contains('\0')
        || spec.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "Invalid -u / --user '{spec}': expected <user|uid>[:<group|gid>] without whitespace"
        ));
    }
    Ok(spec.to_owned())
}

fn build_extra_cmdline_tokens(
    env: &[String],
    workdir: Option<&str>,
    user: Option<&str>,
    guest_cmd: &[String],
) -> Vec<String> {
    let mut tokens = Vec::new();
    for kv in env {
        tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if let Some(wd) = workdir {
        tokens.push(format!("whpx.workdir={}", encode_url_nopad(wd.as_bytes())));
    }
    if let Some(u) = user {
        tokens.push(format!("whpx.user={u}"));
    }
    tokens.extend(build_cmd_override_tokens(guest_cmd));
    tokens
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRunArgs {
    image_ref: String,
    backend: VmmBackend,
    cpus: u32,
    memory_mib: u64,
    openvmm_bin: Option<PathBuf>,
    restore_snapshot: Option<PathBuf>,
    json_mode: bool,
    timeout_ms: u64,
    timeout_explicit: bool,
    interactive: bool,
    tty: bool,
    cols: Option<u16>,
    rows: Option<u16>,
    detach: bool,
    auto_remove: bool,
    restart_policy: String,
    name: Option<String>,
    kernel_override: Option<PathBuf>,
    volumes: Vec<(PathBuf, String)>,
    fs_cache_mode: FsCacheMode,
    env: Vec<String>,
    workdir: Option<String>,
    user: Option<String>,
    port_forwards: Vec<PortForwardRule>,
    enable_net: bool,
    guest_cmd: Vec<String>,
}

fn parse_run_flag_with_value(
    flag: &str,
    val: Option<&String>,
    parsed: &mut ParsedRunArgs,
) -> Result<bool, String> {
    match flag {
        "--backend" => {
            let Some(v) = val.and_then(|s| VmmBackend::parse(s)) else {
                return Err(
                    "Invalid or missing value for --backend (expected: whpx | openvmm)".to_owned(),
                );
            };
            parsed.backend = v;
        }
        "--cpus" => {
            let Some(v) = val
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|&n| (1..=64).contains(&n))
            else {
                return Err("Invalid or missing value for --cpus (expected: 1..=64)".to_owned());
            };
            parsed.cpus = v;
        }
        "--memory" => {
            let Some(v) = val
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&m| (64..=65_536).contains(&m))
            else {
                return Err(
                    "Invalid or missing value for --memory (expected MiB in 64..=65536)".to_owned(),
                );
            };
            parsed.memory_mib = v;
        }
        "--openvmm-bin" => {
            let Some(v) = val else {
                return Err("Missing value for --openvmm-bin".to_owned());
            };
            parsed.openvmm_bin = Some(PathBuf::from(v));
        }
        "--restore-snapshot" => {
            let Some(v) = val else {
                return Err("Missing value for --restore-snapshot".to_owned());
            };
            parsed.restore_snapshot = Some(PathBuf::from(v));
        }
        "--timeout-ms" => {
            let Some(v) = val.and_then(|s| s.parse::<u64>().ok()) else {
                return Err("Invalid or missing value for --timeout-ms".to_owned());
            };
            parsed.timeout_ms = v;
            parsed.timeout_explicit = true;
        }
        "--cols" => {
            let Some(v) = val.and_then(|s| s.parse::<u16>().ok()).filter(|&c| c >= 1) else {
                return Err("Invalid or missing value for --cols (expected: 1..=65535)".to_owned());
            };
            parsed.cols = Some(v);
        }
        "--rows" => {
            let Some(v) = val.and_then(|s| s.parse::<u16>().ok()).filter(|&r| r >= 1) else {
                return Err("Invalid or missing value for --rows (expected: 1..=65535)".to_owned());
            };
            parsed.rows = Some(v);
        }
        "--name" => {
            let Some(v) = val else {
                return Err("Missing value for --name".to_owned());
            };
            ContainerStore::validate_name(v)?;
            parsed.name = Some(v.clone());
        }
        "--restart" => {
            let Some(v) = val else {
                return Err("Missing value for --restart <policy>".to_owned());
            };
            let policy = RestartPolicy::parse(v)?;
            parsed.restart_policy = policy.as_str();
        }
        "--kernel" => {
            let Some(v) = val else {
                return Err("Missing value for --kernel".to_owned());
            };
            parsed.kernel_override = Some(PathBuf::from(v));
        }
        "-v" | "--volume" => {
            let Some(v) = val else {
                return Err("Missing value for -v <host_dir>:<guest_dir>".to_owned());
            };
            if parsed.volumes.len() >= 8 {
                return Err("At most 8 -v volume mounts are supported".to_owned());
            }
            let spec = parse_volume_spec(v)?;
            if parsed.volumes.iter().any(|(_, g)| g == &spec.1) {
                return Err(format!(
                    "Duplicate guest mount path '{}' in -v arguments",
                    spec.1
                ));
            }
            parsed.volumes.push(spec);
        }
        "-e" | "--env" => {
            let Some(v) = val else {
                return Err("Missing value for -e <KEY=VAL>".to_owned());
            };
            if parsed.env.len() >= 64 {
                return Err("At most 64 -e environment variables are supported".to_owned());
            }
            if let Some(kv) = parse_env_spec(v)? {
                parsed.env.push(kv);
            }
        }
        "-w" | "--workdir" => {
            let Some(v) = val else {
                return Err("Missing value for -w <dir>".to_owned());
            };
            parsed.workdir = Some(validate_workdir(v)?);
        }
        "-u" | "--user" => {
            let Some(v) = val else {
                return Err("Missing value for -u <user[:group]>".to_owned());
            };
            parsed.user = Some(validate_user_spec(v)?);
        }
        "--fs-cache" => {
            let Some(v) = val.and_then(|s| FsCacheMode::parse(s)) else {
                return Err(
                    "Invalid or missing value for --fs-cache (expected: none | auto | always)"
                        .to_owned(),
                );
            };
            parsed.fs_cache_mode = v;
        }
        "-p" | "--publish" => {
            let Some(v) = val else {
                return Err("Missing value for -p <host_port>:<guest_port>".to_owned());
            };
            let rule = parse_port_spec(v)?;
            if parsed.port_forwards.len() >= 16 {
                return Err("At most 16 -p port forwarding rules are supported".to_owned());
            }
            if parsed
                .port_forwards
                .iter()
                .any(|r| r.host_port == rule.host_port)
            {
                return Err(format!(
                    "Duplicate host port {} in -p arguments",
                    rule.host_port
                ));
            }
            parsed.port_forwards.push(rule);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn parse_run_args(args: &[String]) -> Result<ParsedRunArgs, String> {
    let mut parsed = ParsedRunArgs {
        image_ref: String::new(),
        backend: VmmBackend::Whpx,
        cpus: 1,
        memory_mib: DEFAULT_MEMORY_MIB,
        openvmm_bin: None,
        restore_snapshot: None,
        json_mode: false,
        timeout_ms: 15_000,
        timeout_explicit: false,
        interactive: false,
        tty: false,
        cols: None,
        rows: None,
        detach: false,
        auto_remove: false,
        restart_policy: "no".to_owned(),
        name: None,
        kernel_override: None,
        volumes: Vec::new(),
        fs_cache_mode: FsCacheMode::Auto,
        env: Vec::new(),
        workdir: None,
        user: None,
        port_forwards: Vec::new(),
        enable_net: false,
        guest_cmd: Vec::new(),
    };

    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "--" {
            parsed.guest_cmd.extend(args[i + 1..].iter().cloned());
            break;
        }
        match args[i].as_str() {
            "--json" => parsed.json_mode = true,
            "--net" => parsed.enable_net = true,
            "--rm" => parsed.auto_remove = true,
            "-i" | "--interactive" => parsed.interactive = true,
            "-t" | "--tty" => parsed.tty = true,
            "-it" | "-ti" => {
                parsed.interactive = true;
                parsed.tty = true;
            }
            "-d" | "--detach" => parsed.detach = true,
            flag if parse_run_flag_with_value(flag, args.get(i + 1), &mut parsed)? => {
                i += 1;
            }
            a if !a.starts_with('-') && parsed.image_ref.is_empty() => {
                parsed.image_ref = a.to_owned();
            }
            other => {
                return Err(format!("Unknown run argument: {other}"));
            }
        }
        i += 1;
    }

    if !parsed.timeout_explicit && (parsed.detach || parsed.interactive || parsed.tty) {
        parsed.timeout_ms = 0;
    }

    if parsed.image_ref.is_empty() {
        return Err(
            "Usage: tinbox run <image> [-i] [-t] [-it] [-d] [--rm] [--name <name>] [-e KEY=VAL] [-w <dir>] [--backend whpx|openvmm] [--cpus <N>] [--memory <MiB>] [-v <host_dir>:<guest_dir>] [-p <host_port>:<guest_port>] [--net] [--json] [--timeout-ms <ms>] [-- <cmd...>]"
                .to_owned(),
        );
    }

    Ok(parsed)
}

fn resolve_volume_mounts(
    volumes: &[(PathBuf, String)],
    cache_mode: FsCacheMode,
    vol_store: &VolumeStore,
) -> Result<(Vec<FsMountConfig>, Vec<BlockVolumeMount>), String> {
    let mut fs_mounts = Vec::new();
    let mut block_volumes = Vec::new();
    for (host_part, guest_dir) in volumes {
        let host_str = host_part.to_string_lossy();
        if VolumeStore::is_named_volume_token(&host_str) {
            if let Some(rec) = vol_store.find(&host_str)? {
                block_volumes.push(BlockVolumeMount {
                    volume_name: rec.name,
                    image_path: PathBuf::from(rec.path),
                    guest_dir: guest_dir.clone(),
                });
                continue;
            }
            if !host_part.is_dir() {
                return Err(format!(
                    "Volume or host directory '{}' not found. Create a persistent volume with `tinbox volume create {}` or pass an existing host directory path.",
                    host_str, host_str
                ));
            }
        }
        fs_mounts.push(FsMountConfig {
            host_dir: host_part.clone(),
            guest_dir: guest_dir.clone(),
            tag: DEFAULT_VIRTIOFS_TAG.to_owned(),
            cache_mode,
        });
    }
    Ok((fs_mounts, block_volumes))
}

fn run_with_whpx_backend(
    parsed: ParsedRunArgs,
    engine_root: &std::path::Path,
    kernel_path: PathBuf,
    erofs_path: PathBuf,
) -> ExitCode {
    if parsed.cpus != 1 {
        eprintln!(
            "Error: --backend whpx supports 1 vCPU only (got --cpus {}). Use --backend openvmm for SMP.",
            parsed.cpus
        );
        return ExitCode::FAILURE;
    }
    if parsed.memory_mib != DEFAULT_MEMORY_MIB {
        eprintln!(
            "Error: --backend whpx uses fixed {DEFAULT_MEMORY_MIB} MiB RAM (got --memory {}). Use --backend openvmm for custom memory.",
            parsed.memory_mib
        );
        return ExitCode::FAILURE;
    }
    if parsed.restore_snapshot.is_some() {
        eprintln!("Error: --restore-snapshot requires --backend openvmm.");
        return ExitCode::FAILURE;
    }

    let vol_store = VolumeStore::from_engine_root(engine_root);
    let (fs_mounts, block_volumes) =
        match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("tinbox run failed: {err}");
                return ExitCode::FAILURE;
            }
        };

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let mut cfg = VmConfig::new(kernel_path, erofs_path);
    cfg.net_tuning =
        tinbox::settings::load_settings(&tinbox::oci::store::ImageStore::default_engine_root())
            .net_tuning
            .with_env_overrides();
    cfg.timeout_ms = parsed.timeout_ms;
    cfg.stream_console = !parsed.json_mode;
    cfg.interactive = parsed.interactive;
    cfg.tty = parsed.tty;
    cfg.cols = parsed.cols.unwrap_or(auto_cols);
    cfg.rows = parsed.rows.unwrap_or(auto_rows);
    cfg.extra_cmdline_tokens = build_extra_cmdline_tokens(
        &parsed.env,
        parsed.workdir.as_deref(),
        parsed.user.as_deref(),
        &parsed.guest_cmd,
    );
    cfg.port_forwards = parsed.port_forwards;
    cfg.enable_net = parsed.enable_net;
    cfg.fs_mounts = fs_mounts;
    cfg.block_volumes = block_volumes;

    let report = match run_microvm(&cfg, Vec::new()) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox run failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if !report.succeeded {
        eprintln!(
            "Container exited abnormally (stop_reason={}, guest_exit_code={:?}, error={:?})",
            report.stop_reason, report.guest_exit_code, report.error
        );
    }

    match report.guest_exit_code {
        Some(0) if report.succeeded => ExitCode::SUCCESS,
        Some(code) => ExitCode::from((code.clamp(1, 255)) as u8),
        None => ExitCode::FAILURE,
    }
}

fn run_with_openvmm_backend(
    parsed: ParsedRunArgs,
    engine_root: &std::path::Path,
    kernel_path: PathBuf,
    erofs_path: PathBuf,
) -> ExitCode {
    let openvmm_bin = match resolve_openvmm_bin(engine_root, parsed.openvmm_bin.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("tinbox run (--backend openvmm) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    let vol_store = VolumeStore::from_engine_root(engine_root);
    let (fs_mounts, block_volumes) =
        match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("tinbox run (--backend openvmm) failed: {err}");
                return ExitCode::FAILURE;
            }
        };
    let extra_cmdline_tokens = build_extra_cmdline_tokens(
        &parsed.env,
        parsed.workdir.as_deref(),
        parsed.user.as_deref(),
        &parsed.guest_cmd,
    );

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let engine_root = tinbox::oci::store::ImageStore::default_engine_root();
    let net_tuning = tinbox::settings::load_settings(&engine_root)
        .net_tuning
        .with_env_overrides();
    let vsock_base_path = (net_tuning.openvmm_vsock_fwd && !parsed.port_forwards.is_empty())
        .then(|| std::env::temp_dir().join(format!("whpx_fg_{}", std::process::id())));
    let cfg = OpenVmmConfig {
        openvmm_bin,
        kernel_path,
        rootfs_erofs_path: erofs_path,
        cpus: parsed.cpus,
        memory_mib: parsed.memory_mib,
        init_path: "/sbin/whpx-ctr-init".to_owned(),
        extra_cmdline_tokens,
        fs_mounts,
        block_volumes,
        export_tar_mount: None,
        port_forwards: parsed.port_forwards,
        enable_net: parsed.enable_net,
        net_mode: net_tuning.openvmm_net_mode,
        use_vsock_port_forwards: net_tuning.openvmm_vsock_fwd,
        vsock_base_path,
        stream_console: !parsed.json_mode,
        interactive: parsed.interactive,
        tty: parsed.tty,
        cols: parsed.cols.unwrap_or(auto_cols),
        rows: parsed.rows.unwrap_or(auto_rows),
        console_log_path: None,
        stop_flag: None,
        child_pid_slot: None,
        timeout_ms: parsed.timeout_ms,
        restore_snapshot: parsed.restore_snapshot,
    };

    let report = match run_openvmm(&cfg) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox run (--backend openvmm) failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if !report.succeeded {
        eprintln!(
            "OpenVMM container exited abnormally (stop_reason={}, guest_exit_code={:?}, error={:?})",
            report.stop_reason, report.guest_exit_code, report.error
        );
    }

    match report.guest_exit_code {
        Some(0) if report.succeeded => ExitCode::SUCCESS,
        Some(code) => ExitCode::from((code.clamp(1, 255)) as u8),
        None => ExitCode::FAILURE,
    }
}

fn cmd_run(args: &[String]) -> ExitCode {
    let parsed = match parse_run_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let engine_root = ImageStore::default_engine_root();
    let store = ImageStore::new(engine_root.join(".cache"));
    let rec = match store.find_image(&parsed.image_ref) {
        Ok(Some(r)) => r,
        Ok(None) => {
            eprintln!(
                "Image '{}' not found locally. Run `tinbox pull {}` first.",
                parsed.image_ref, parsed.image_ref
            );
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("Error querying image store: {err}");
            return ExitCode::FAILURE;
        }
    };

    let resolved_kernel = match resolve_kernel_path(
        &engine_root,
        parsed.backend,
        parsed.kernel_override.as_deref(),
    ) {
        Ok(k) => k,
        Err(err) => {
            eprintln!("Error resolving external kernel: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.detach {
        if parsed.backend == VmmBackend::Whpx && parsed.cpus != 1 {
            eprintln!(
                "Error: --backend whpx supports 1 vCPU only (got --cpus {}). Use --backend openvmm for SMP.",
                parsed.cpus
            );
            return ExitCode::FAILURE;
        }
        if parsed.backend == VmmBackend::Whpx && parsed.memory_mib != DEFAULT_MEMORY_MIB {
            eprintln!(
                "Error: --backend whpx uses fixed {DEFAULT_MEMORY_MIB} MiB RAM (got --memory {}). Use --backend openvmm for custom memory.",
                parsed.memory_mib
            );
            return ExitCode::FAILURE;
        }
        let openvmm_bin = if parsed.backend == VmmBackend::OpenVmm {
            match resolve_openvmm_bin(&engine_root, parsed.openvmm_bin.as_deref()) {
                Ok(p) => Some(p),
                Err(err) => {
                    eprintln!("tinbox run -d (--backend openvmm) failed: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            None
        };
        let vol_store = VolumeStore::from_engine_root(&engine_root);
        let (fs_mounts, block_volumes) =
            match resolve_volume_mounts(&parsed.volumes, parsed.fs_cache_mode, &vol_store) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("tinbox run -d failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
        let cstore = ContainerStore::from_engine_root(&engine_root);
        let spec = DetachedLaunchSpec {
            name: parsed.name,
            image: parsed.image_ref,
            backend: parsed.backend,
            cpus: parsed.cpus,
            memory_mib: parsed.memory_mib,
            port_forwards: parsed.port_forwards,
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            fs_mounts,
            block_volumes,
            env: parsed.env,
            workdir: parsed.workdir,
            user: parsed.user,
            auto_remove: parsed.auto_remove,
            restart_policy: parsed.restart_policy,
            enable_net: parsed.enable_net,
            cmd: parsed.guest_cmd,
            kernel_path: resolved_kernel.path,
            erofs_path: PathBuf::from(&rec.erofs_path),
            openvmm_bin,
            timeout_ms: parsed.timeout_ms,
        };
        let meta = match start_detached_container(&cstore, spec) {
            Ok(m) => m,
            Err(err) => {
                eprintln!("tinbox run -d failed: {err}");
                return ExitCode::FAILURE;
            }
        };
        if parsed.json_mode {
            match serde_json::to_string_pretty(&meta) {
                Ok(s) => println!("{s}"),
                Err(err) => {
                    eprintln!("JSON serialization error: {err}");
                    return ExitCode::FAILURE;
                }
            }
        } else {
            println!("{}", meta.id);
        }
        return ExitCode::SUCCESS;
    }

    match parsed.backend {
        VmmBackend::Whpx => run_with_whpx_backend(
            parsed,
            &engine_root,
            resolved_kernel.path,
            PathBuf::from(&rec.erofs_path),
        ),
        VmmBackend::OpenVmm => run_with_openvmm_backend(
            parsed,
            &engine_root,
            resolved_kernel.path,
            PathBuf::from(&rec.erofs_path),
        ),
    }
}

fn cmd_kernel(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("Usage: tinbox kernel <status|set|fetch> [options]");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    match sub.as_str() {
        "status" => cmd_kernel_status(&engine_root, rest),
        "set" => cmd_kernel_set(&engine_root, rest),
        "fetch" => cmd_kernel_fetch(&engine_root, rest),
        other => {
            eprintln!("Unknown kernel subcommand: {other}");
            eprintln!("Usage: tinbox kernel <status|set|fetch> [options]");
            ExitCode::FAILURE
        }
    }
}

fn cmd_kernel_status(engine_root: &std::path::Path, args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let report = match kernel_status(engine_root) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error inspecting kernel status: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    println!("External Kernel Status");
    println!("License: {}", report.license_notice);
    println!("Config:  {}", report.config_path);
    for b in &report.backends {
        println!();
        println!(
            "  [{}] source={} exists={}",
            b.backend.as_str(),
            b.source,
            b.exists
        );
        println!("    path: {}", b.configured_path);
        if let Some(info) = &b.inspection {
            println!(
                "    size: {} B  elf64_x86_64={}",
                info.size_bytes, info.elf64_x86_64
            );
            println!(
                "    sha256: {} (verified={}, profile={})",
                info.sha256, info.sha256_verified, info.known_profile
            );
        } else if let Some(err) = &b.error {
            println!("    status: {err}");
        }
    }
    ExitCode::SUCCESS
}

fn cmd_kernel_set(engine_root: &std::path::Path, args: &[String]) -> ExitCode {
    let mut path_arg: Option<PathBuf> = None;
    let mut backend: Option<VmmBackend> = None;
    let mut sha256: Option<String> = None;
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--backend" => {
                let Some(v) = args.get(i + 1).and_then(|s| VmmBackend::parse(s)) else {
                    eprintln!("Invalid or missing value for --backend (expected: whpx | openvmm)");
                    return ExitCode::FAILURE;
                };
                backend = Some(v);
                i += 1;
            }
            "--sha256" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --sha256");
                    return ExitCode::FAILURE;
                };
                sha256 = Some(v.clone());
                i += 1;
            }
            a if !a.starts_with('-') && path_arg.is_none() => {
                path_arg = Some(PathBuf::from(a));
            }
            other => {
                eprintln!("Unknown kernel set argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let Some(path) = path_arg else {
        eprintln!(
            "Usage: tinbox kernel set <path> [--backend whpx|openvmm] [--sha256 <hex>] [--json]"
        );
        return ExitCode::FAILURE;
    };

    let info = match kernel_set(engine_root, &path, backend, sha256.as_deref()) {
        Ok(i) => i,
        Err(err) => {
            eprintln!("Error setting kernel: {err}");
            return ExitCode::FAILURE;
        }
    };

    if json_mode {
        match serde_json::to_string_pretty(&info) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("Configured external kernel: {}", info.path);
        println!(
            "  size={} B, sha256={}, verified={}, profile={}",
            info.size_bytes, info.sha256, info.sha256_verified, info.known_profile
        );
        println!("  {}", info.license_notice);
    }
    ExitCode::SUCCESS
}

fn cmd_kernel_fetch(engine_root: &std::path::Path, args: &[String]) -> ExitCode {
    let mut opts = KernelFetchOptions::default();
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--allow-unsigned" => opts.allow_unsigned = true,
            "--manifest" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --manifest");
                    return ExitCode::FAILURE;
                };
                opts.manifest_url = Some(v.clone());
                i += 1;
            }
            "--profile" | "--backend" => {
                let Some(v) = args.get(i + 1).and_then(|s| VmmBackend::parse(s)) else {
                    eprintln!("Invalid or missing value for --profile (expected: whpx | openvmm)");
                    return ExitCode::FAILURE;
                };
                opts.profile = Some(v);
                i += 1;
            }
            "--pubkey" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --pubkey <hex|path>");
                    return ExitCode::FAILURE;
                };
                opts.pubkey = Some(v.clone());
                i += 1;
            }
            "--base-url" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --base-url <url>");
                    return ExitCode::FAILURE;
                };
                opts.base_url = Some(v.clone());
                i += 1;
            }
            "--url" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --url");
                    return ExitCode::FAILURE;
                };
                opts.direct_url = Some(v.clone());
                i += 1;
            }
            "--sha256" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --sha256");
                    return ExitCode::FAILURE;
                };
                opts.expected_sha256 = Some(v.clone());
                i += 1;
            }
            "--out" => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --out");
                    return ExitCode::FAILURE;
                };
                opts.out_path = Some(PathBuf::from(v));
                i += 1;
            }
            other => {
                eprintln!("Unknown kernel fetch argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let report = match kernel_fetch(engine_root, &opts) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error fetching kernel: {err}");
            return ExitCode::FAILURE;
        }
    };

    if json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", report.license_notice);
        if let Some(info) = &report.inspection {
            println!("Fetched and configured external kernel: {}", info.path);
            println!(
                "  size={} B, sha256={}, ed25519_verified={}, sha256_verified={}, elf64_x86_64={}",
                info.size_bytes,
                info.sha256,
                report.ed25519_verified,
                report.sha256_verified,
                report.elf64_x86_64
            );
        }
        for line in &report.guidance {
            println!("  - {line}");
        }
    }
    ExitCode::SUCCESS
}

fn cmd_ps(args: &[String]) -> ExitCode {
    let mut show_all = false;
    let mut json_mode = false;
    for arg in args {
        match arg.as_str() {
            "-a" | "--all" => show_all = true,
            "--json" => json_mode = true,
            other => {
                eprintln!("Unknown ps argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let mut items = match store.list_reconciled() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Error listing containers: {err}");
            return ExitCode::FAILURE;
        }
    };
    if !show_all {
        items.retain(|m| m.status == "running");
    }
    if json_mode {
        match serde_json::to_string_pretty(&items) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<14} {:<16} {:<16} {:<9} {:<9} {:<8} PORTS",
        "CONTAINER ID", "NAME", "IMAGE", "BACKEND", "STATUS", "PID"
    );
    for m in &items {
        let pid_str = m.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let ports = if m.port_forwards.is_empty() {
            "-".to_owned()
        } else {
            m.port_forwards
                .iter()
                .map(|p| format!("{}:{}", p.host_port, p.guest_port))
                .collect::<Vec<_>>()
                .join(",")
        };
        println!(
            "{:<14} {:<16} {:<16} {:<9} {:<9} {:<8} {}",
            m.id, m.name, m.image, m.backend, m.status, pid_str, ports
        );
    }
    ExitCode::SUCCESS
}

fn cmd_logs(args: &[String]) -> ExitCode {
    let mut follow = false;
    let mut tail: Option<usize> = None;
    let mut query: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--follow" => follow = true,
            "--tail" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("Invalid or missing value for --tail <N>");
                    return ExitCode::FAILURE;
                };
                tail = Some(v);
                i += 1;
            }
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown logs argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox logs [-f|--follow] [--tail <N>] <id|name>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let mut stdout = std::io::stdout().lock();
    if let Err(err) = stream_container_logs(&store, &query, tail, follow, &mut stdout) {
        eprintln!("Error reading container logs: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn cmd_stop(args: &[String]) -> ExitCode {
    let mut timeout_secs = 5u64;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "-t" | "--time" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    eprintln!("Invalid or missing value for -t <sec>");
                    return ExitCode::FAILURE;
                };
                timeout_secs = v;
                i += 1;
            }
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown stop argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox stop [-t <sec>] [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match stop_container(&store, &query, timeout_secs) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error stopping container '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&meta) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", meta.id);
    }
    ExitCode::SUCCESS
}

fn cmd_rm(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-f" | "--force" => force = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown rm argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox rm [-f] [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match remove_container(&store, &query, force) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error removing container '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&meta) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", meta.id);
    }
    ExitCode::SUCCESS
}

#[derive(Debug, Serialize)]
struct ContainerInspectReport {
    kind: &'static str,
    id: String,
    name: String,
    image: String,
    backend: String,
    status: String,
    running: bool,
    pid: Option<u32>,
    child_pid: Option<u32>,
    cpus: u32,
    memory_mib: u64,
    created_at_unix_ms: u64,
    started_at_unix_ms: Option<u64>,
    finished_at_unix_ms: Option<u64>,
    exit_code: Option<i32>,
    port_forwards: Vec<StoredPortForward>,
    volumes: Vec<StoredVolumeMount>,
    block_volumes: Vec<StoredBlockVolumeMount>,
    env: Vec<String>,
    workdir: Option<String>,
    user: Option<String>,
    auto_remove: bool,
    exec_enabled: bool,
    exec_host_port: Option<u16>,
    enable_net: bool,
    cmd: Vec<String>,
    kernel_path: String,
    erofs_path: String,
    log_path: String,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ImageInspectReport {
    kind: &'static str,
    #[serde(flatten)]
    image: LocalImageRecord,
}

fn cmd_rmi(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-f" | "--force" => force = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown rmi argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox rmi [-f] [--json] <image>");
        return ExitCode::FAILURE;
    };

    let engine_root = ImageStore::default_engine_root();
    let img_store = ImageStore::new(engine_root.join(".cache"));
    let ctr_store = ContainerStore::from_engine_root(&engine_root);

    let target_norm = normalize_image_query(&query);
    if !force {
        if let Ok(containers) = ctr_store.list_reconciled() {
            if let Some(in_use) = containers.iter().find(|c| {
                c.status == "running"
                    && (c.image == query || normalize_image_query(&c.image) == target_norm)
            }) {
                eprintln!(
                    "Error: image '{query}' is in use by running container '{}' ({}). Stop it first or pass `-f`.",
                    in_use.name, in_use.id
                );
                return ExitCode::FAILURE;
            }
        }
    }

    let removed = match img_store.remove_image(&query) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error removing image '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&removed) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "Untagged & deleted: {} ({})",
            removed.reference, removed.erofs_path
        );
    }
    ExitCode::SUCCESS
}

fn build_container_inspect(store: &ContainerStore, m: ContainerMeta) -> ContainerInspectReport {
    let running = m.status == "running" && m.pid.is_some_and(is_pid_alive);
    let volumes = if !m.volumes.is_empty() {
        m.volumes
    } else {
        m.volume.into_iter().collect()
    };
    let log_path = store.log_path(&m.id).to_string_lossy().into_owned();
    ContainerInspectReport {
        kind: "container",
        id: m.id,
        name: m.name,
        image: m.image,
        backend: m.backend,
        status: m.status,
        running,
        pid: m.pid,
        child_pid: m.child_pid,
        cpus: m.cpus,
        memory_mib: m.memory_mib,
        created_at_unix_ms: m.created_at_unix_ms,
        started_at_unix_ms: m.started_at_unix_ms,
        finished_at_unix_ms: m.finished_at_unix_ms,
        exit_code: m.exit_code,
        port_forwards: m.port_forwards,
        volumes,
        block_volumes: m.block_volumes,
        env: m.env,
        workdir: m.workdir,
        user: m.user,
        auto_remove: m.auto_remove,
        exec_enabled: m.exec_host_port.is_some() && m.exec_token.is_some(),
        exec_host_port: m.exec_host_port,
        enable_net: m.enable_net,
        cmd: m.cmd,
        kernel_path: m.kernel_path,
        erofs_path: m.erofs_path,
        log_path,
        error: m.error,
    }
}

fn cmd_inspect(args: &[String]) -> ExitCode {
    let Some(query) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("Usage: tinbox inspect <id|name|image>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let ctr_store = ContainerStore::from_engine_root(&engine_root);
    if let Ok(meta) = ctr_store.resolve(query) {
        let rep = build_container_inspect(&ctr_store, meta);
        match serde_json::to_string_pretty(&rep) {
            Ok(s) => {
                println!("{s}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    let img_store = ImageStore::new(engine_root.join(".cache"));
    match img_store.find_image(query) {
        Ok(Some(rec)) => {
            let rep = ImageInspectReport {
                kind: "image",
                image: rec,
            };
            match serde_json::to_string_pretty(&rep) {
                Ok(s) => {
                    println!("{s}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("JSON serialization error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(None) => {
            eprintln!("No such container or image: '{query}'");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("Error inspecting '{query}': {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_stats_table(snaps: &[tinbox::container::ContainerStatsSnapshot]) {
    println!(
        "{:<14} {:<16} {:<9} {:>10} {:>9} {:>10}  PIDS",
        "CONTAINER ID", "NAME", "BACKEND", "MEM(MiB)", "MEM%", "CPU(ms)"
    );
    for s in snaps {
        let mem_mib = (s.working_set_bytes as f64) / (1024.0 * 1024.0);
        let pids = match (s.pid, s.child_pid) {
            (Some(p), Some(c)) if c != p => format!("{p}/{c}"),
            (Some(p), _) => p.to_string(),
            _ => "-".to_owned(),
        };
        println!(
            "{:<14} {:<16} {:<9} {:>10.2} {:>8.1}% {:>10.1}  {}",
            s.id, s.name, s.backend, mem_mib, s.memory_percent, s.cpu_ms, pids
        );
    }
}

fn cmd_stats(args: &[String]) -> ExitCode {
    let mut no_stream = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--no-stream" => no_stream = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown stats argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let engine_root = ImageStore::default_engine_root();
    let ctr_store = ContainerStore::from_engine_root(&engine_root);

    loop {
        let targets = match &query {
            Some(q) => match ctr_store.resolve(q) {
                Ok(m) => vec![m],
                Err(err) => {
                    eprintln!("Error resolving container '{q}': {err}");
                    return ExitCode::FAILURE;
                }
            },
            None => match ctr_store.list_reconciled() {
                Ok(list) => list.into_iter().filter(|m| m.status == "running").collect(),
                Err(err) => {
                    eprintln!("Error listing containers: {err}");
                    return ExitCode::FAILURE;
                }
            },
        };
        let snaps: Vec<_> = targets.iter().map(collect_container_stats).collect();
        if json_mode {
            match serde_json::to_string_pretty(&snaps) {
                Ok(s) => println!("{s}"),
                Err(err) => {
                    eprintln!("JSON serialization error: {err}");
                    return ExitCode::FAILURE;
                }
            }
            return ExitCode::SUCCESS;
        }
        print_stats_table(&snaps);
        if no_stream {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedExecArgs {
    query: String,
    interactive: bool,
    tty: bool,
    cols: Option<u16>,
    rows: Option<u16>,
    env: Vec<String>,
    workdir: Option<String>,
    timeout_ms: u64,
    json_mode: bool,
    cmd: Vec<String>,
}

fn parse_exec_args(args: &[String]) -> Result<ParsedExecArgs, String> {
    let mut parsed = ParsedExecArgs {
        query: String::new(),
        interactive: false,
        tty: false,
        cols: None,
        rows: None,
        env: Vec::new(),
        workdir: None,
        timeout_ms: 8_000,
        json_mode: false,
        cmd: Vec::new(),
    };
    let mut i = 0usize;
    while i < args.len() {
        if !parsed.query.is_empty() {
            if args[i] == "--" {
                parsed.cmd.extend(args[i + 1..].iter().cloned());
            } else {
                parsed.cmd.extend(args[i..].iter().cloned());
            }
            break;
        }
        match args[i].as_str() {
            "-i" | "--interactive" => parsed.interactive = true,
            "-t" | "--tty" => parsed.tty = true,
            "-it" | "-ti" => {
                parsed.interactive = true;
                parsed.tty = true;
            }
            "--json" => parsed.json_mode = true,
            "-e" | "--env" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -e <KEY=VAL>".to_owned());
                };
                if let Some(kv) = parse_env_spec(v)? {
                    parsed.env.push(kv);
                }
                i += 1;
            }
            "-w" | "--workdir" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -w <dir>".to_owned());
                };
                parsed.workdir = Some(validate_workdir(v)?);
                i += 1;
            }
            "--cols" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&c| c >= 1)
                else {
                    return Err("Invalid or missing value for --cols".to_owned());
                };
                parsed.cols = Some(v);
                i += 1;
            }
            "--rows" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&r| r >= 1)
                else {
                    return Err("Invalid or missing value for --rows".to_owned());
                };
                parsed.rows = Some(v);
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                parsed.timeout_ms = v;
                i += 1;
            }
            a if !a.starts_with('-') => parsed.query = a.to_owned(),
            other => return Err(format!("Unknown exec argument: {other}")),
        }
        i += 1;
    }

    if parsed.query.is_empty() || parsed.cmd.is_empty() {
        return Err(
            "Usage: tinbox exec [-i] [-t] [-it] [-e KEY=VAL] [-w <dir>] [--json] <id|name> -- <cmd...>"
                .to_owned(),
        );
    }
    Ok(parsed)
}

fn cmd_exec(args: &[String]) -> ExitCode {
    let parsed = match parse_exec_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match store.resolve(&parsed.query) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error resolving container '{}': {err}", parsed.query);
            return ExitCode::FAILURE;
        }
    };
    if meta.status != "running" || !meta.pid.is_some_and(is_pid_alive) {
        eprintln!(
            "Error: container '{}' ({}) is not running (status={})",
            meta.name, meta.id, meta.status
        );
        return ExitCode::FAILURE;
    }
    let (Some(host_port), Some(token)) = (meta.exec_host_port, meta.exec_token) else {
        eprintln!(
            "Error: container '{}' ({}) was started without exec agent metadata",
            meta.name, meta.id
        );
        return ExitCode::FAILURE;
    };

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let opts = ExecOptions {
        host_port,
        token,
        cmd: parsed.cmd,
        env: parsed.env,
        workdir: parsed.workdir,
        interactive: parsed.interactive,
        tty: parsed.tty,
        cols: parsed.cols.unwrap_or(auto_cols),
        rows: parsed.rows.unwrap_or(auto_rows),
        connect_timeout_ms: parsed.timeout_ms,
        stream_stdout: !parsed.json_mode,
    };

    let outcome = match exec_in_container(&opts) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("tinbox exec failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if parsed.json_mode {
        match serde_json::to_string_pretty(&outcome) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    }
    if outcome.exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from((outcome.exit_code.clamp(1, 255)) as u8)
    }
}

fn default_compose_project(compose_file: Option<&PathBuf>) -> String {
    if let Some(p) = compose_file {
        if let Ok(abs) = fs::canonicalize(p) {
            if let Some(name) = abs
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
            {
                return sanitize_project_name(name);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(name) = cwd.file_name().and_then(|n| n.to_str()) {
            return sanitize_project_name(name);
        }
    }
    "default".to_owned()
}

fn cmd_compose(args: &[String]) -> ExitCode {
    let mut compose_file: Option<PathBuf> = None;
    let mut project: Option<String> = None;
    let mut subcmd: Option<String> = None;
    let mut sub_args: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--file" if subcmd.is_none() => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -f <compose.yaml>");
                    return ExitCode::FAILURE;
                };
                compose_file = Some(PathBuf::from(v));
                i += 1;
            }
            "-p" | "--project-name" if subcmd.is_none() => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -p <project>");
                    return ExitCode::FAILURE;
                };
                project = Some(sanitize_project_name(v));
                i += 1;
            }
            other if subcmd.is_none() && !other.starts_with('-') => {
                subcmd = Some(other.to_owned());
            }
            other => sub_args.push(other.to_owned()),
        }
        i += 1;
    }

    let Some(subcmd) = subcmd else {
        eprintln!("Usage: tinbox compose [-f <file>] [-p <project>] <up [-d]|down|ps|logs>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let proj = project.unwrap_or_else(|| default_compose_project(compose_file.as_ref()));

    match subcmd.as_str() {
        "up" => {
            let detach = sub_args.iter().any(|a| a == "-d" || a == "--detach");
            let json_mode = sub_args.iter().any(|a| a == "--json");
            let file = match resolve_compose_file(compose_file.as_deref()) {
                Ok(f) => f,
                Err(err) => {
                    eprintln!("{err}");
                    return ExitCode::FAILURE;
                }
            };
            let state = match compose_up(&engine_root, &file, &proj) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("compose up failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&state) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "Started compose project '{}' ({} service(s))",
                    state.project,
                    state.services.len()
                );
                for svc in &state.services {
                    println!(
                        "  + {} -> {} ({}, backend={})",
                        svc.service, svc.container_name, svc.container_id, svc.backend
                    );
                }
            }
            if !detach {
                let mut stdout = std::io::stdout().lock();
                if let Err(err) = compose_logs(&engine_root, &proj, None, None, false, &mut stdout)
                {
                    eprintln!("compose logs error: {err}");
                }
            }
            ExitCode::SUCCESS
        }
        "down" => {
            let json_mode = sub_args.iter().any(|a| a == "--json");
            let state = match compose_down(&engine_root, &proj) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("compose down failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&state) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "Stopped & removed compose project '{}' ({} service(s))",
                    state.project,
                    state.services.len()
                );
            }
            ExitCode::SUCCESS
        }
        "ps" => {
            let json_mode = sub_args.iter().any(|a| a == "--json");
            let entries = match compose_ps(&engine_root, &proj) {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("compose ps failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&entries) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                return ExitCode::SUCCESS;
            }
            println!(
                "{:<14} {:<16} {:<14} {:<9} {:<9} PORTS",
                "SERVICE", "NAME", "CONTAINER ID", "BACKEND", "STATUS"
            );
            for e in &entries {
                let ports = if e.ports.is_empty() {
                    "-".to_owned()
                } else {
                    e.ports
                        .iter()
                        .map(|p| format!("{}:{}", p.host_port, p.guest_port))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                println!(
                    "{:<14} {:<16} {:<14} {:<9} {:<9} {}",
                    e.service, e.container_name, e.container_id, e.backend, e.status, ports
                );
            }
            ExitCode::SUCCESS
        }
        "logs" => {
            let mut follow = false;
            let mut tail: Option<usize> = None;
            let mut service: Option<String> = None;
            let mut j = 0usize;
            while j < sub_args.len() {
                match sub_args[j].as_str() {
                    "-f" | "--follow" => follow = true,
                    "--tail" => {
                        let Some(v) = sub_args.get(j + 1).and_then(|s| s.parse::<usize>().ok())
                        else {
                            eprintln!("Invalid or missing value for --tail <N>");
                            return ExitCode::FAILURE;
                        };
                        tail = Some(v);
                        j += 1;
                    }
                    a if !a.starts_with('-') && service.is_none() => service = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown compose logs argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                j += 1;
            }
            let mut stdout = std::io::stdout().lock();
            if let Err(err) = compose_logs(
                &engine_root,
                &proj,
                service.as_deref(),
                tail,
                follow,
                &mut stdout,
            ) {
                eprintln!("compose logs failed: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown compose subcommand: {other}");
            ExitCode::FAILURE
        }
    }
}

fn parse_build_args(args: &[String]) -> Result<(BuildOptions, bool), String> {
    let mut tag = String::new();
    let mut dockerfile: Option<PathBuf> = None;
    let mut context_dir: Option<PathBuf> = None;
    let mut backend = VmmBackend::Whpx;
    let mut cpus = 1u32;
    let mut memory_mib = DEFAULT_MEMORY_MIB;
    let mut kernel_override: Option<PathBuf> = None;
    let mut openvmm_bin: Option<PathBuf> = None;
    let mut timeout_ms = 60_000u64;
    let mut enable_net = false;
    let mut no_cache = false;
    let mut build_args: Vec<(String, String)> = Vec::new();
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-t" | "--tag" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -t <tag>".to_owned());
                };
                tag = v.clone();
                i += 1;
            }
            "-f" | "--file" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -f <Dockerfile>".to_owned());
                };
                dockerfile = Some(PathBuf::from(v));
                i += 1;
            }
            "--build-arg" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --build-arg <KEY=VAL>".to_owned());
                };
                if let Some((k, val)) = v.split_once('=') {
                    if k.is_empty() {
                        return Err(format!("Invalid --build-arg '{v}': key cannot be empty"));
                    }
                    build_args.push((k.to_owned(), val.to_owned()));
                } else if !v.is_empty() {
                    if let Ok(host_val) = std::env::var(v) {
                        build_args.push((v.clone(), host_val));
                    }
                } else {
                    return Err("Invalid empty --build-arg".to_owned());
                }
                i += 1;
            }
            "--no-cache" => no_cache = true,
            "--backend" => {
                let Some(v) = args.get(i + 1).and_then(|s| VmmBackend::parse(s)) else {
                    return Err("Invalid or missing value for --backend".to_owned());
                };
                backend = v;
                i += 1;
            }
            "--cpus" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&n| (1..=64).contains(&n))
                else {
                    return Err("Invalid or missing value for --cpus".to_owned());
                };
                cpus = v;
                i += 1;
            }
            "--memory" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&m| (64..=65_536).contains(&m))
                else {
                    return Err("Invalid or missing value for --memory".to_owned());
                };
                memory_mib = v;
                i += 1;
            }
            "--kernel" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --kernel".to_owned());
                };
                kernel_override = Some(PathBuf::from(v));
                i += 1;
            }
            "--openvmm-bin" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --openvmm-bin".to_owned());
                };
                openvmm_bin = Some(PathBuf::from(v));
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                timeout_ms = v;
                i += 1;
            }
            "--net" => enable_net = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && context_dir.is_none() => {
                context_dir = Some(PathBuf::from(a));
            }
            other => return Err(format!("Unknown build argument: {other}")),
        }
        i += 1;
    }

    let Some(context_dir) = context_dir else {
        return Err(
            "Usage: tinbox build -t <tag> [-f <Dockerfile>] [--build-arg <KEY=VAL>] [--no-cache] [--backend whpx|openvmm] [--net] [--json] <context_dir>"
                .to_owned(),
        );
    };
    if tag.is_empty() {
        return Err(
            "Missing required `-t <tag>`. Usage: tinbox build -t <tag> [-f <Dockerfile>] [--build-arg <KEY=VAL>] [--no-cache] [--backend whpx|openvmm] <context_dir>"
                .to_owned(),
        );
    }

    Ok((
        BuildOptions {
            tag,
            dockerfile,
            context_dir,
            backend,
            cpus,
            memory_mib,
            kernel_override,
            openvmm_bin,
            timeout_ms,
            enable_net,
            quiet: json_mode,
            build_args,
            no_cache,
        },
        json_mode,
    ))
}

fn cmd_build(args: &[String]) -> ExitCode {
    let (opts, json_mode) = match parse_build_args(args) {
        Ok(v) => v,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let engine_root = ImageStore::default_engine_root();
    let report = match build_image(&engine_root, &opts) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox build failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "Successfully built {} from {} ({} stage(s), {} step(s), cache {}/{} hit/miss, {} B EROFS, {} inodes, {:.2} ms)",
            report.tag,
            report.base_image,
            report.stages_built,
            report.steps_executed,
            report.cache_hits,
            report.cache_misses,
            report.erofs_size_bytes,
            report.inode_count,
            report.total_ms
        );
    }
    ExitCode::SUCCESS
}

fn cmd_supervise(args: &[String]) -> ExitCode {
    let Some(id) = args.first() else {
        eprintln!("Usage: tinbox __supervise <id>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    if let Err(err) = run_supervisor(&store, id) {
        eprintln!("Supervisor error for '{id}': {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedSnapshotSaveArgs {
    image_ref: String,
    out_dir: PathBuf,
    cpus: u32,
    memory_mib: u64,
    ready_marker: String,
    kernel_override: Option<PathBuf>,
    openvmm_bin: Option<PathBuf>,
    timeout_ms: u64,
    json_mode: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedSnapshotRestoreArgs {
    snapshot_dir: PathBuf,
    keep_inplace: bool,
    send_line: String,
    openvmm_bin: Option<PathBuf>,
    timeout_ms: u64,
    json_mode: bool,
}

fn parse_snapshot_save_args(args: &[String]) -> Result<ParsedSnapshotSaveArgs, String> {
    let mut image_ref = String::new();
    let mut out_dir: Option<PathBuf> = None;
    let mut cpus = 1u32;
    let mut memory_mib = DEFAULT_MEMORY_MIB;
    let mut ready_marker = DEFAULT_READY_MARKER.to_owned();
    let mut kernel_override: Option<PathBuf> = None;
    let mut openvmm_bin: Option<PathBuf> = None;
    let mut timeout_ms = 20_000u64;
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--out" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --out <dir>".to_owned());
                };
                out_dir = Some(PathBuf::from(v));
                i += 1;
            }
            "--cpus" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&n| (1..=64).contains(&n))
                else {
                    return Err("Invalid or missing value for --cpus (expected: 1..=64)".to_owned());
                };
                cpus = v;
                i += 1;
            }
            "--memory" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&m| (64..=65_536).contains(&m))
                else {
                    return Err(
                        "Invalid or missing value for --memory (expected MiB in 64..=65536)"
                            .to_owned(),
                    );
                };
                memory_mib = v;
                i += 1;
            }
            "--ready-marker" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --ready-marker <str>".to_owned());
                };
                ready_marker = v.clone();
                i += 1;
            }
            "--kernel" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --kernel <path>".to_owned());
                };
                kernel_override = Some(PathBuf::from(v));
                i += 1;
            }
            "--openvmm-bin" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --openvmm-bin <path>".to_owned());
                };
                openvmm_bin = Some(PathBuf::from(v));
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                timeout_ms = v;
                i += 1;
            }
            a if !a.starts_with('-') && image_ref.is_empty() => image_ref = a.to_owned(),
            other => return Err(format!("Unknown snapshot save argument: {other}")),
        }
        i += 1;
    }

    let Some(out_dir) = out_dir else {
        return Err(
            "Usage: tinbox snapshot save <image> --out <dir> [--cpus <N>] [--memory <MiB>] [--ready-marker <str>] [--kernel <path>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
                .to_owned(),
        );
    };
    if image_ref.is_empty() {
        return Err(
            "Usage: tinbox snapshot save <image> --out <dir> [--cpus <N>] [--memory <MiB>] [--ready-marker <str>] [--kernel <path>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
                .to_owned(),
        );
    }

    Ok(ParsedSnapshotSaveArgs {
        image_ref,
        out_dir,
        cpus,
        memory_mib,
        ready_marker,
        kernel_override,
        openvmm_bin,
        timeout_ms,
        json_mode,
    })
}

fn parse_snapshot_restore_args(args: &[String]) -> Result<ParsedSnapshotRestoreArgs, String> {
    let mut snapshot_dir: Option<PathBuf> = None;
    let mut keep_inplace = false;
    let mut send_line = DEFAULT_RESTORE_SEND_LINE.to_owned();
    let mut openvmm_bin: Option<PathBuf> = None;
    let mut timeout_ms = 20_000u64;
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--keep-inplace" => keep_inplace = true,
            "--send-line" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --send-line <str>".to_owned());
                };
                send_line = v.clone();
                i += 1;
            }
            "--openvmm-bin" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --openvmm-bin <path>".to_owned());
                };
                openvmm_bin = Some(PathBuf::from(v));
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                timeout_ms = v;
                i += 1;
            }
            a if !a.starts_with('-') && snapshot_dir.is_none() => {
                snapshot_dir = Some(PathBuf::from(a));
            }
            other => return Err(format!("Unknown snapshot restore argument: {other}")),
        }
        i += 1;
    }

    let Some(snapshot_dir) = snapshot_dir else {
        return Err(
            "Usage: tinbox snapshot restore <dir> [--keep-inplace] [--send-line <str>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
                .to_owned(),
        );
    };

    Ok(ParsedSnapshotRestoreArgs {
        snapshot_dir,
        keep_inplace,
        send_line,
        openvmm_bin,
        timeout_ms,
        json_mode,
    })
}

fn cmd_snapshot(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("Usage: tinbox snapshot <save|restore> [options]");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    match sub.as_str() {
        "save" => cmd_snapshot_save(&engine_root, rest),
        "restore" => cmd_snapshot_restore(&engine_root, rest),
        other => {
            eprintln!("Unknown snapshot subcommand: {other}");
            eprintln!("Usage: tinbox snapshot <save|restore> [options]");
            ExitCode::FAILURE
        }
    }
}

fn cmd_snapshot_save(engine_root: &std::path::Path, args: &[String]) -> ExitCode {
    let parsed = match parse_snapshot_save_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let store = ImageStore::new(engine_root.join(".cache"));
    let rec = match store.find_image(&parsed.image_ref) {
        Ok(Some(r)) => r,
        Ok(None) => {
            eprintln!(
                "Image '{}' not found locally. Run `tinbox pull {}` first.",
                parsed.image_ref, parsed.image_ref
            );
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("Error querying image store: {err}");
            return ExitCode::FAILURE;
        }
    };

    let kernel = match resolve_kernel_path(
        engine_root,
        VmmBackend::OpenVmm,
        parsed.kernel_override.as_deref(),
    ) {
        Ok(k) => k,
        Err(err) => {
            eprintln!("Error resolving OpenVMM kernel: {err}");
            return ExitCode::FAILURE;
        }
    };

    let openvmm_bin = match resolve_openvmm_bin(engine_root, parsed.openvmm_bin.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error resolving openvmm.exe: {err}");
            return ExitCode::FAILURE;
        }
    };

    let cfg = SnapshotSaveConfig {
        openvmm_bin,
        kernel_path: kernel.path,
        rootfs_erofs_path: PathBuf::from(&rec.erofs_path),
        image_ref: parsed.image_ref,
        out_dir: parsed.out_dir,
        cpus: parsed.cpus,
        memory_mib: parsed.memory_mib,
        ready_marker: parsed.ready_marker,
        timeout_ms: parsed.timeout_ms,
        stream_console: !parsed.json_mode,
    };

    let report = match save_openvmm_snapshot(&cfg) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox snapshot save failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "Saved OpenVMM snapshot {} -> {} (cpus={}, mem={} MiB, disk={}, save={:.2} ms, boot_to_ready={:.2} ms)",
            report.snapshot_id,
            report.snapshot_dir,
            report.cpus,
            report.memory_mib,
            report.disk_format,
            report.save_ms,
            report.boot_to_ready_ms
        );
    }
    ExitCode::SUCCESS
}

fn cmd_snapshot_restore(engine_root: &std::path::Path, args: &[String]) -> ExitCode {
    let parsed = match parse_snapshot_restore_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };

    let openvmm_bin = match resolve_openvmm_bin(engine_root, parsed.openvmm_bin.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error resolving openvmm.exe: {err}");
            return ExitCode::FAILURE;
        }
    };

    let cfg = SnapshotRestoreConfig {
        openvmm_bin,
        snapshot_dir: parsed.snapshot_dir,
        keep_inplace: parsed.keep_inplace,
        send_line: parsed.send_line,
        timeout_ms: parsed.timeout_ms,
        stream_console: !parsed.json_mode,
    };

    let report = match restore_openvmm_snapshot(&cfg) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox snapshot restore failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    if parsed.json_mode {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else if !report.succeeded {
        eprintln!(
            "Snapshot restore failed (guest_exit_code={:?}, error={:?})",
            report.guest_exit_code, report.error
        );
    } else {
        println!(
            "Restored snapshot {} (restore_vm={:.2} ms, first_tx={:.2} ms, clone={:.2} ms, wall={:.2} ms, template_unchanged={})",
            report.snapshot_id,
            report.restore_vm_ms,
            report.first_post_restore_tx_ms,
            report.clone_ms,
            report.total_wall_ms,
            report.template_memory_sha256_unchanged
        );
    }

    if report.succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn cmd_volume(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("Usage: tinbox volume <create|ls|rm> [options]");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let vstore = VolumeStore::from_engine_root(&engine_root);
    match sub.as_str() {
        "create" => {
            let mut name: Option<String> = None;
            let mut size_mib = DEFAULT_VOLUME_SIZE_MIB;
            let mut json_mode = false;
            let mut i = 0usize;
            let mut owner: Option<String> = None;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => json_mode = true,
                    "--size" => {
                        let Some(v) = rest.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                            eprintln!("Invalid or missing value for --size <MiB>");
                            return ExitCode::FAILURE;
                        };
                        size_mib = v;
                        i += 1;
                    }
                    "--chown" => {
                        let Some(v) = rest.get(i + 1) else {
                            eprintln!("Missing value for --chown <uid[:gid]>");
                            return ExitCode::FAILURE;
                        };
                        owner = Some(v.clone());
                        i += 1;
                    }
                    a if !a.starts_with('-') && name.is_none() => name = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown volume create argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            let Some(name) = name else {
                eprintln!("Usage: tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>] [--json]");
                return ExitCode::FAILURE;
            };
            let rec = match vstore.create_with_owner(&name, size_mib, owner.as_deref()) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("Error creating volume '{name}': {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&rec) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!(
                    "Created ext2 volume '{}' ({} MiB) -> {}",
                    rec.name, rec.size_mib, rec.path
                );
            }
            ExitCode::SUCCESS
        }
        "ls" | "list" => {
            let json_mode = rest.iter().any(|a| a == "--json");
            let vols = match vstore.list() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("Error listing volumes: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&vols) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
                return ExitCode::SUCCESS;
            }
            if vols.is_empty() {
                println!("No named volumes. Run `tinbox volume create <name>` to create one.");
                return ExitCode::SUCCESS;
            }
            println!("{:<24} {:<8} {:>10}  PATH", "NAME", "FS", "SIZE(MiB)");
            for v in &vols {
                println!(
                    "{:<24} {:<8} {:>10}  {}",
                    v.name, v.fs_type, v.size_mib, v.path
                );
            }
            ExitCode::SUCCESS
        }
        "rm" | "remove" => {
            let mut force = false;
            let mut json_mode = false;
            let mut name: Option<String> = None;
            for arg in rest {
                match arg.as_str() {
                    "-f" | "--force" => force = true,
                    "--json" => json_mode = true,
                    a if !a.starts_with('-') && name.is_none() => name = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown volume rm argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let Some(name) = name else {
                eprintln!("Usage: tinbox volume rm [-f] [--json] <name>");
                return ExitCode::FAILURE;
            };
            if !force {
                let cstore = ContainerStore::from_engine_root(&engine_root);
                if let Ok(containers) = cstore.list_reconciled() {
                    if let Some(in_use) = containers.iter().find(|c| {
                        c.status == "running"
                            && c.block_volumes.iter().any(|b| b.volume_name == name)
                    }) {
                        eprintln!(
                            "Error: volume '{name}' is mounted by running container '{}' ({}). Stop it first or pass `-f`.",
                            in_use.name, in_use.id
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            let removed = match vstore.remove(&name) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("Error removing volume '{name}': {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                match serde_json::to_string_pretty(&removed) {
                    Ok(s) => println!("{s}"),
                    Err(err) => {
                        eprintln!("JSON serialization error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                println!("Removed volume '{}' ({})", removed.name, removed.path);
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown volume subcommand: {other}");
            eprintln!("Usage: tinbox volume <create|ls|rm> [options]");
            ExitCode::FAILURE
        }
    }
}

fn print_usage() {
    println!("tinbox - Native Windows WHPX & OpenVMM Container Engine");
    println!();
    println!("Usage:");
    println!("  tinbox pull <image> [--rebuild] [--json]");
    println!("  tinbox images [--json]");
    println!("  tinbox rmi [-f] [--json] <image>");
    println!("  tinbox build -t <tag> [-f <Dockerfile>] [--build-arg <KEY=VAL>] [--no-cache] [--backend whpx|openvmm] [--net] [--json] <context_dir>");
    println!("  tinbox kernel status [--json]");
    println!("  tinbox kernel set <path> [--backend whpx|openvmm] [--sha256 <hex>] [--json]");
    println!(
        "  tinbox kernel fetch [--manifest <url>] [--profile whpx|openvmm] [--pubkey <hex|path>] [--base-url <url>] [--url <url>] [--sha256 <hex>] [--out <path>] [--allow-unsigned] [--json]"
    );
    println!(
        "  tinbox run <image> [-i] [-t] [-it] [-d] [--rm] [--restart <policy>] [--name <name>] [-e KEY=VAL] [-w <dir>] [-u <user[:group]>] [--backend whpx|openvmm] [--cpus <N>] [--memory <MiB>] [-v <vol|host_dir>:<guest_dir>] [-p <host_port>:<guest_port>] [--net] [--json] [--timeout-ms <ms>] [-- <cmd...>]"
    );
    println!("  tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>] [--json]");
    println!("  tinbox volume ls [--json]");
    println!("  tinbox volume rm [-f] [--json] <name>");
    println!(
        "  tinbox exec [-i] [-t] [-it] [-e KEY=VAL] [-w <dir>] [--json] <id|name> -- <cmd...>"
    );
    println!("  tinbox ps [-a|--all] [--json]");
    println!("  tinbox inspect <id|name|image>");
    println!("  tinbox stats [--no-stream] [--json] [id|name]");
    println!("  tinbox logs [-f|--follow] [--tail <N>] <id|name>");
    println!("  tinbox start [--json] <id|name>");
    println!("  tinbox stop [-t <sec>] [--json] <id|name>");
    println!("  tinbox restart [-t <sec>] [--json] <id|name>");
    println!("  tinbox rm [-f] [--json] <id|name>");
    println!("  tinbox daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>] [--once-ms <ms>]");
    println!("  tinbox compose [-f <file>] [-p <project>] <up [-d]|down|ps|logs>");
    println!(
        "  tinbox snapshot save <image> --out <dir> [--cpus <N>] [--memory <MiB>] [--ready-marker <str>] [--kernel <path>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
    );
    println!(
        "  tinbox snapshot restore <dir> [--keep-inplace] [--send-line <str>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
    );
    println!("  tinbox tui [--dump-frame <cols>x<rows>]");
}

fn cmd_tui(args: &[String]) -> ExitCode {
    let mut dump_frame: Option<(u16, u16)> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--dump-frame" => {
                let Some(spec) = args.get(i + 1) else {
                    eprintln!("Usage: tinbox tui [--dump-frame <cols>x<rows>]");
                    return ExitCode::FAILURE;
                };
                match parse_frame_size(spec) {
                    Ok(sz) => dump_frame = Some(sz),
                    Err(err) => {
                        eprintln!("{err}");
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            "-h" | "--help" => {
                println!("Usage: tinbox tui [--dump-frame <cols>x<rows>]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("Unknown tui argument: {other}");
                eprintln!("Usage: tinbox tui [--dump-frame <cols>x<rows>]");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let engine_root = ImageStore::default_engine_root();
    if let Some((cols, rows)) = dump_frame {
        match dump_tui_frame(&engine_root, cols, rows) {
            Ok(frame) => {
                println!("{frame}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("tinbox tui --dump-frame failed: {err}");
                ExitCode::FAILURE
            }
        }
    } else {
        match run_tui(&engine_root) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("tinbox tui failed: {err}");
                ExitCode::FAILURE
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        print_usage();
        return ExitCode::SUCCESS;
    };
    match cmd.as_str() {
        "pull" => cmd_pull(rest),
        "images" => cmd_images(rest),
        "rmi" => cmd_rmi(rest),
        "build" => cmd_build(rest),
        "kernel" => cmd_kernel(rest),
        "run" => cmd_run(rest),
        "exec" => cmd_exec(rest),
        "ps" => cmd_ps(rest),
        "inspect" => cmd_inspect(rest),
        "stats" => cmd_stats(rest),
        "logs" => cmd_logs(rest),
        "start" => cmd_start_container(&ImageStore::default_engine_root(), rest),
        "stop" => cmd_stop(rest),
        "restart" => cmd_restart_container(&ImageStore::default_engine_root(), rest),
        "rm" => cmd_rm(rest),
        "daemon" => run_daemon_cli(&ImageStore::default_engine_root(), rest),
        "compose" => cmd_compose(rest),
        "volume" => cmd_volume(rest),
        "__supervise" => cmd_supervise(rest),
        "snapshot" => cmd_snapshot(rest),
        "tui" => cmd_tui(rest),
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown subcommand: {other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_sh_and_arbitrary_argv_overrides() {
        let sh_cmd = vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()];
        assert_eq!(
            build_cmd_override_tokens(&sh_cmd),
            vec!["whpx.sh=ZWNobyBoaQ".to_owned()]
        );

        let raw_cmd = vec!["/bin/uname".to_owned(), "-a".to_owned()];
        assert_eq!(
            build_cmd_override_tokens(&raw_cmd),
            vec![
                "whpx.arg=2f62696e2f756e616d65".to_owned(),
                "whpx.arg=2d61".to_owned(),
            ]
        );
    }

    #[test]
    fn parses_windows_drive_volume_specs() {
        let (host, guest) = parse_volume_spec(r"C:\Temp\share:/work").unwrap();
        assert_eq!(host, PathBuf::from(r"C:\Temp\share"));
        assert_eq!(guest, "/work");

        let (host2, guest2) = parse_volume_spec("D:/a/b:/mnt/data").unwrap();
        assert_eq!(host2, PathBuf::from("D:/a/b"));
        assert_eq!(guest2, "/mnt/data");

        assert!(parse_volume_spec(r"C:\Temp\share:/").is_err());
        assert!(parse_volume_spec(r"C:\Temp\share:work").is_err());
        assert!(parse_volume_spec("no_colon").is_err());
    }

    #[test]
    fn parses_port_forward_and_net_cli_flags() {
        let rule = parse_port_spec("18080:8080").unwrap();
        assert_eq!(
            rule,
            PortForwardRule {
                host_port: 18080,
                guest_port: 8080
            }
        );
        assert!(parse_port_spec("0:8080").is_err());
        assert!(parse_port_spec("18080:0").is_err());
        assert!(parse_port_spec("abc:80").is_err());
        assert!(parse_port_spec("8080").is_err());

        let args: Vec<String> = vec![
            "-v",
            r"C:\Temp\work:/work",
            "--fs-cache",
            "always",
            "-p",
            "18080:8080",
            "--publish",
            "18443:8443",
            "--net",
            "--timeout-ms",
            "30000",
            "alpine:latest",
            "--",
            "/bin/sh",
            "-c",
            "echo ok",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.image_ref, "alpine:latest");
        assert!(parsed.enable_net);
        assert_eq!(parsed.timeout_ms, 30_000);
        assert_eq!(parsed.fs_cache_mode, FsCacheMode::Always);
        assert_eq!(
            parsed.port_forwards,
            vec![
                PortForwardRule {
                    host_port: 18080,
                    guest_port: 8080
                },
                PortForwardRule {
                    host_port: 18443,
                    guest_port: 8443
                }
            ]
        );
        assert_eq!(parsed.guest_cmd, vec!["/bin/sh", "-c", "echo ok"]);

        // Duplicate host port rejected
        let dup_args: Vec<String> = vec!["-p", "18080:8080", "-p", "18080:8081", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&dup_args).is_err());
    }

    #[test]
    fn parses_openvmm_backend_cpus_memory_and_bin_flags() {
        let args: Vec<String> = vec![
            "--backend",
            "openvmm",
            "--cpus",
            "4",
            "--memory",
            "512",
            "--openvmm-bin",
            r"D:\bin\openvmm.exe",
            "--kernel",
            r"D:\artifacts\vmlinux-openvmm.elf",
            "alpine:latest",
            "--",
            "/bin/sh",
            "-c",
            "nproc",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.backend, VmmBackend::OpenVmm);
        assert_eq!(parsed.cpus, 4);
        assert_eq!(parsed.memory_mib, 512);
        assert_eq!(
            parsed.openvmm_bin,
            Some(PathBuf::from(r"D:\bin\openvmm.exe"))
        );
        assert_eq!(
            parsed.kernel_override,
            Some(PathBuf::from(r"D:\artifacts\vmlinux-openvmm.elf"))
        );

        let bad_backend: Vec<String> = vec!["--backend", "qemu", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&bad_backend).is_err());

        let bad_cpus: Vec<String> = vec!["--cpus", "0", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&bad_cpus).is_err());
    }

    #[test]
    fn parses_snapshot_save_and_restore_cli_flags() {
        let save_args: Vec<String> = vec![
            "alpine:latest",
            "--out",
            r"D:\tmp\snap1",
            "--cpus",
            "4",
            "--memory",
            "256",
            "--ready-marker",
            "[CUSTOM-READY]",
            "--timeout-ms",
            "15000",
            "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed_save = parse_snapshot_save_args(&save_args).unwrap();
        assert_eq!(parsed_save.image_ref, "alpine:latest");
        assert_eq!(parsed_save.out_dir, PathBuf::from(r"D:\tmp\snap1"));
        assert_eq!(parsed_save.cpus, 4);
        assert_eq!(parsed_save.memory_mib, 256);
        assert_eq!(parsed_save.ready_marker, "[CUSTOM-READY]");
        assert_eq!(parsed_save.timeout_ms, 15_000);
        assert!(parsed_save.json_mode);

        let restore_args: Vec<String> = vec![
            r"D:\tmp\snap1",
            "--keep-inplace",
            "--send-line",
            "hello",
            "--timeout-ms",
            "12000",
            "--json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed_restore = parse_snapshot_restore_args(&restore_args).unwrap();
        assert_eq!(parsed_restore.snapshot_dir, PathBuf::from(r"D:\tmp\snap1"));
        assert!(parsed_restore.keep_inplace);
        assert_eq!(parsed_restore.send_line, "hello");
        assert_eq!(parsed_restore.timeout_ms, 12_000);
        assert!(parsed_restore.json_mode);
    }

    #[test]
    fn parses_tty_and_detached_run_flags() {
        let tty_args: Vec<String> = vec![
            "-it",
            "--cols",
            "120",
            "--rows",
            "40",
            "--backend",
            "openvmm",
            "alpine:latest",
            "--",
            "/bin/sh",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed = parse_run_args(&tty_args).unwrap();
        assert!(parsed.interactive);
        assert!(parsed.tty);
        assert_eq!(parsed.cols, Some(120));
        assert_eq!(parsed.rows, Some(40));
        assert_eq!(parsed.timeout_ms, 0);

        let det_args: Vec<String> = vec![
            "-d",
            "--name",
            "web-demo",
            "--backend",
            "openvmm",
            "-p",
            "18082:8080",
            "alpine:latest",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed_det = parse_run_args(&det_args).unwrap();
        assert!(parsed_det.detach);
        assert_eq!(parsed_det.name.as_deref(), Some("web-demo"));
        assert_eq!(parsed_det.timeout_ms, 0);
    }

    #[test]
    fn parses_env_workdir_rm_multi_volume_and_exec_flags() {
        let args: Vec<String> = vec![
            "--rm",
            "-e",
            "FOO=bar",
            "--env",
            "HELLO=world 123",
            "-w",
            "/app/sub",
            "-v",
            r"C:\Temp\d1:/mnt/d1",
            "-v",
            r"C:\Temp\d2:/mnt/d2",
            "alpine:latest",
            "--",
            "/bin/sh",
            "-c",
            "pwd",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed = parse_run_args(&args).unwrap();
        assert!(parsed.auto_remove);
        assert_eq!(parsed.env, vec!["FOO=bar", "HELLO=world 123"]);
        assert_eq!(parsed.workdir.as_deref(), Some("/app/sub"));
        assert_eq!(parsed.volumes.len(), 2);
        assert_eq!(parsed.volumes[0].1, "/mnt/d1");
        assert_eq!(parsed.volumes[1].1, "/mnt/d2");

        let exec_args: Vec<String> = vec![
            "-it", "-e", "K=V", "-w", "/tmp", "web-demo", "--", "/bin/sh", "-c", "echo ok",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let pe = parse_exec_args(&exec_args).unwrap();
        assert!(pe.interactive && pe.tty);
        assert_eq!(pe.query, "web-demo");
        assert_eq!(pe.env, vec!["K=V"]);
        assert_eq!(pe.workdir.as_deref(), Some("/tmp"));
        assert_eq!(pe.cmd, vec!["/bin/sh", "-c", "echo ok"]);
    }

    #[test]
    fn parses_user_flag_and_resolves_named_volumes() {
        let args: Vec<String> = vec![
            "-u",
            "nobody:nogroup",
            "-v",
            "pgvol:/var/lib/postgresql/data",
            "alpine:latest",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.user.as_deref(), Some("nobody:nogroup"));
        let tokens = build_extra_cmdline_tokens(&[], None, parsed.user.as_deref(), &[]);
        assert_eq!(tokens, vec!["whpx.user=nobody:nogroup"]);

        let tmp = std::env::temp_dir().join(format!("tinbox_main_vol_{}", std::process::id()));
        let vstore = VolumeStore::new(tmp.clone());
        let rec = vstore.create("pgvol", 4).unwrap();
        let (fs_mounts, blk_vols) =
            resolve_volume_mounts(&parsed.volumes, FsCacheMode::Auto, &vstore).unwrap();
        assert!(fs_mounts.is_empty());
        assert_eq!(blk_vols.len(), 1);
        assert_eq!(blk_vols[0].volume_name, "pgvol");
        assert_eq!(blk_vols[0].image_path, PathBuf::from(&rec.path));
        assert_eq!(blk_vols[0].guest_dir, "/var/lib/postgresql/data");

        vstore.remove("pgvol").unwrap();
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn parses_build_arg_and_no_cache_flags() {
        let args: Vec<String> = vec![
            "-t",
            "demo:v2",
            "--build-arg",
            "APP_VER=2.0.0",
            "--build-arg",
            "FLAVOR=prod",
            "--no-cache",
            "--json",
            ".",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let (opts, json_mode) = parse_build_args(&args).unwrap();
        assert_eq!(opts.tag, "demo:v2");
        assert!(opts.no_cache);
        assert!(json_mode);
        assert_eq!(
            opts.build_args,
            vec![
                ("APP_VER".to_owned(), "2.0.0".to_owned()),
                ("FLAVOR".to_owned(), "prod".to_owned()),
            ]
        );
    }

    #[test]
    fn parses_restart_policy_run_flag() {
        let ok_args: Vec<String> = vec!["--restart", "unless-stopped", "-d", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parsed = parse_run_args(&ok_args).unwrap();
        assert_eq!(parsed.restart_policy, "unless-stopped");

        let on_fail_args: Vec<String> = vec!["--restart", "on-failure:5", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let parsed_of = parse_run_args(&on_fail_args).unwrap();
        assert_eq!(parsed_of.restart_policy, "on-failure:5");

        let bad_args: Vec<String> = vec!["--restart", "bogus", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&bad_args).is_err());
    }
}
