//! OpenVMM binary resolution, CLI argument construction, and config validation.

use std::path::{Path, PathBuf};

use super::OpenVmmConfig;
use crate::settings::OpenVmmNetMode;
use crate::virtio::vsock::PortForwardRule;

/// Resolves `openvmm.exe` from an explicit CLI override, local `bin/openvmm.exe`, or `PATH`.
pub fn resolve_openvmm_bin(
    engine_root: &Path,
    cli_override: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(p) = cli_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "Specified --openvmm-bin '{}' does not exist",
            p.display()
        ));
    }

    let local = engine_root.join("bin").join("openvmm.exe");
    if local.is_file() {
        return Ok(local);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let exe = dir.join("openvmm.exe");
            if exe.is_file() {
                return Ok(exe);
            }
        }
    }

    Err(format!(
        "Could not locate openvmm.exe (checked '{}' and PATH). Pass --openvmm-bin <path>.",
        local.display()
    ))
}

/// Builds the Linux kernel command line for OpenVMM direct boot.
#[must_use]
pub fn build_openvmm_cmdline(cfg: &OpenVmmConfig) -> String {
    let mut parts = vec![
        "console=hvc0".to_owned(),
        "root=/dev/vda".to_owned(),
        "ro".to_owned(),
        "rootfstype=erofs".to_owned(),
        format!("init={}", cfg.init_path),
        "quiet".to_owned(),
        "reboot=a".to_owned(),
        "panic=1".to_owned(),
    ];

    if let Some((_, tag)) = &cfg.export_tar_mount {
        parts.push(format!("whpx.export_tar={tag}"));
    }
    for (idx, mount) in cfg.fs_mounts.iter().enumerate() {
        let tag = openvmm_mount_tag(cfg.fs_mounts.len(), idx, &mount.tag);
        parts.push(format!("whpx.mount={tag}:{}", mount.guest_dir));
    }
    for (idx, vol) in cfg.block_volumes.iter().enumerate() {
        let dev_letter = (b'a' + idx as u8) as char;
        parts.push(format!("whpx.blkvol=/dev/sd{dev_letter}:{}", vol.guest_dir));
    }
    if cfg.enable_net || !cfg.port_forwards.is_empty() {
        parts.push("whpx.net=consomme".to_owned());
    }
    if cfg.use_vsock_port_forwards {
        let mut seen_ports: Vec<u16> = Vec::new();
        for rule in &cfg.port_forwards {
            if !seen_ports.contains(&rule.guest_port) {
                seen_ports.push(rule.guest_port);
                parts.push(format!("whpx.fwd={}", rule.guest_port));
            }
        }
    }
    if cfg.tty {
        parts.push("whpx.tty=1".to_owned());
        parts.push(format!("whpx.size={}x{}", cfg.cols.max(1), cfg.rows.max(1)));
    }
    parts.extend(cfg.extra_cmdline_tokens.iter().cloned());
    parts.join(" ")
}

/// Builds the `--net consomme[...]` argument value when networking or `-p` is enabled.
#[must_use]
pub fn build_consomme_net_spec(
    enable_net: bool,
    port_forwards: &[PortForwardRule],
) -> Option<String> {
    if !enable_net && port_forwards.is_empty() {
        return None;
    }
    if port_forwards.is_empty() {
        return Some("consomme".to_owned());
    }
    let fwds: Vec<String> = port_forwards
        .iter()
        .map(|r| format!("hostfwd=tcp:127.0.0.1:{}-:{}", r.host_port, r.guest_port))
        .collect();
    Some(format!("consomme:{}", fwds.join(",")))
}

fn openvmm_mount_tag(total: usize, idx: usize, configured_tag: &str) -> String {
    if total <= 1 {
        configured_tag.to_owned()
    } else {
        format!("hostshare{idx}")
    }
}

/// Builds exact CLI arguments for `openvmm.exe` strictly matching `openvmm.exe --help` (`v0.6.0`).
#[must_use]
pub fn build_openvmm_args(
    cfg: &OpenVmmConfig,
    cmdline: &str,
    console_spec: &str,
    log_file: &Path,
) -> Vec<String> {
    let mut args = vec![
        "--hypervisor".to_owned(),
        "whp".to_owned(),
        "--hv".to_owned(),
        "--single-process".to_owned(),
        "-p".to_owned(),
        cfg.cpus.to_string(),
        "-m".to_owned(),
        format!("{}M", cfg.memory_mib),
        "-k".to_owned(),
        cfg.kernel_path.to_string_lossy().into_owned(),
        "-c".to_owned(),
        cmdline.to_owned(),
        "--virtio-blk".to_owned(),
        format!("file:{},ro", cfg.rootfs_erofs_path.to_string_lossy()),
    ];

    for vol in &cfg.block_volumes {
        args.push("--disk".to_owned());
        args.push(format!("file:{}", vol.image_path.to_string_lossy()));
    }

    if let Some((export_dir, tag)) = &cfg.export_tar_mount {
        args.push("--virtio-fs".to_owned());
        args.push(format!("{tag},{}", export_dir.to_string_lossy()));
    }
    for (idx, mount) in cfg.fs_mounts.iter().enumerate() {
        let tag = openvmm_mount_tag(cfg.fs_mounts.len(), idx, &mount.tag);
        args.push("--virtio-fs".to_owned());
        args.push(format!("{tag},{}", mount.host_dir.to_string_lossy()));
    }

    match cfg.net_mode {
        OpenVmmNetMode::Consomme => {
            let fwd_rules: &[PortForwardRule] = if cfg.use_vsock_port_forwards {
                &[]
            } else {
                &cfg.port_forwards
            };
            let need_consomme = cfg.enable_net || !fwd_rules.is_empty();
            if let Some(net_spec) = build_consomme_net_spec(need_consomme, fwd_rules) {
                args.push("--net".to_owned());
                args.push(net_spec);
            }
        }
        OpenVmmNetMode::KernelVmnic => {
            args.push("--kernel-vmnic".to_owned());
            args.push("default".to_owned());
        }
        OpenVmmNetMode::Dio => {
            args.push("--net".to_owned());
            args.push("dio".to_owned());
        }
    }

    if let Some(vsock_path) = &cfg.vsock_base_path {
        args.push("--virtio-vsock-path".to_owned());
        args.push(vsock_path.to_string_lossy().into_owned());
    }

    if let Some(snap_dir) = &cfg.restore_snapshot {
        args.push("--restore-snapshot".to_owned());
        args.push(snap_dir.to_string_lossy().into_owned());
    }

    args.push("--virtio-console".to_owned());
    args.push(console_spec.to_owned());
    args.push("--log-file".to_owned());
    args.push(log_file.to_string_lossy().into_owned());
    args.push("--guest-reset-action".to_owned());
    args.push("exit:0".to_owned());
    args.push("--guest-shutdown-action".to_owned());
    args.push("exit:0".to_owned());
    args.push("--guest-crash-action".to_owned());
    args.push("exit:1".to_owned());

    args
}

pub(super) fn validate_config(cfg: &OpenVmmConfig) -> Result<(), String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    if !cfg.kernel_path.is_file() {
        return Err(format!(
            "Kernel image '{}' not found. Run `tinbox kernel status` or pass `--kernel <path>`.",
            cfg.kernel_path.display()
        ));
    }
    if !cfg.rootfs_erofs_path.is_file() {
        return Err(format!(
            "EROFS rootfs '{}' not found",
            cfg.rootfs_erofs_path.display()
        ));
    }
    if cfg.cpus == 0 || cfg.cpus > 64 {
        return Err(format!("Invalid --cpus {}: expected 1..=64", cfg.cpus));
    }
    if cfg.memory_mib < 64 || cfg.memory_mib > 65_536 {
        return Err(format!(
            "Invalid --memory {} MiB: expected 64..=65536",
            cfg.memory_mib
        ));
    }
    for mount in &cfg.fs_mounts {
        if !mount.host_dir.is_dir() {
            return Err(format!(
                "Host virtio-fs directory '{}' does not exist",
                mount.host_dir.display()
            ));
        }
    }
    for vol in &cfg.block_volumes {
        if !vol.image_path.is_file() {
            return Err(format!(
                "Block volume image '{}' (volume '{}') does not exist",
                vol.image_path.display(),
                vol.volume_name
            ));
        }
    }
    if let Some((export_dir, _)) = &cfg.export_tar_mount {
        if !export_dir.is_dir() {
            return Err(format!(
                "Export staging directory '{}' does not exist",
                export_dir.display()
            ));
        }
    }
    Ok(())
}
