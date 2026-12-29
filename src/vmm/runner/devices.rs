//! VirtIO-MMIO device registration, kernel command-line assembly, and exit-code parsing.

use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::{ExtraMmioSlot, VmConfig};
use crate::virtio::blk::{BlkStats, VirtioBlk};
use crate::virtio::console::{ConsoleInputHandle, ConsoleState, VirtioConsole};
use crate::virtio::fs::{FsCacheMode, FsStats, VirtioFs};
use crate::virtio::mmio_bus::MmioBus;
use crate::virtio::net::{NetStats, VirtioNet, VirtioNetTuning};
use crate::virtio::vsock::{VirtioVsock, VsockStats};
use crate::virtio::{
    VIRTIO_BLK_BASE, VIRTIO_BLK_IRQ, VIRTIO_BLK_VOL_BASE, VIRTIO_BLK_VOL_IRQ, VIRTIO_CONSOLE_BASE,
    VIRTIO_CONSOLE_IRQ, VIRTIO_FS_BASE, VIRTIO_FS_IRQ, VIRTIO_MMIO_SIZE, VIRTIO_NET_BASE,
    VIRTIO_NET_IRQ, VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_IRQ,
};
use crate::vmm::vcpu_loop::VcpuWaker;

const EXIT_MARKER_PREFIX: &str = "[WHPX-CTR-EXIT] code=";

pub(super) struct WiredDevices {
    pub(super) mmio_bus: MmioBus,
    pub(super) console_state: Arc<Mutex<ConsoleState>>,
    pub(super) console_input: ConsoleInputHandle,
    pub(super) blk_stats: Arc<Mutex<BlkStats>>,
    pub(super) fs_stats: Option<Arc<Mutex<FsStats>>>,
    pub(super) vsock_stats: Option<Arc<Mutex<VsockStats>>>,
    pub(super) net_stats: Option<Arc<Mutex<NetStats>>>,
}

/// Parses `[WHPX-CTR-EXIT] code=<rc>` from captured guest console output.
#[must_use]
pub fn parse_guest_exit_code(console_output: &str) -> Option<i32> {
    for line in console_output.lines().rev() {
        if let Some(rest) = line.split(EXIT_MARKER_PREFIX).nth(1) {
            let token = rest.split_whitespace().next()?;
            if let Ok(code) = token.parse::<i32>() {
                return Some(code);
            }
        }
    }
    None
}

pub(super) fn build_cmdline(cfg: &VmConfig, mmio_bus: &MmioBus) -> String {
    let mut parts = vec![
        "console=hvc0".to_owned(),
        "root=/dev/vda".to_owned(),
        "ro".to_owned(),
        "rootfstype=erofs".to_owned(),
        format!("init={}", cfg.init_path),
        "quiet".to_owned(),
        "reboot=k".to_owned(),
        "panic=1".to_owned(),
        "acpi=off".to_owned(),
        "pci=off".to_owned(),
    ];
    parts.extend(mmio_bus.cmdline_devices());
    if let Some((_, tag)) = &cfg.export_tar_mount {
        parts.push(format!("whpx.export_tar={tag}"));
    } else if cfg.fs_mounts.len() == 1 {
        let mount = &cfg.fs_mounts[0];
        parts.push(format!("whpx.mount={}:{}", mount.tag, mount.guest_dir));
    } else if cfg.fs_mounts.len() >= 2 {
        let tag = cfg
            .fs_mounts
            .first()
            .map_or("hostshare", |m| m.tag.as_str());
        parts.push(format!("whpx.vroot={tag}"));
        for (idx, mount) in cfg.fs_mounts.iter().enumerate() {
            parts.push(format!("whpx.bind=m{idx}:{}", mount.guest_dir));
        }
    }
    for (idx, vol) in cfg.block_volumes.iter().enumerate() {
        let dev_letter = (b'b' + idx as u8) as char;
        parts.push(format!("whpx.blkvol=/dev/vd{dev_letter}:{}", vol.guest_dir));
    }
    let mut seen_fwd_ports: Vec<u16> = Vec::new();
    for rule in &cfg.port_forwards {
        if !seen_fwd_ports.contains(&rule.guest_port) {
            seen_fwd_ports.push(rule.guest_port);
            parts.push(format!("whpx.fwd={}", rule.guest_port));
        }
    }
    if cfg.enable_net {
        parts.push("whpx.net=1".to_owned());
    }
    if cfg.tty {
        parts.push("whpx.tty=1".to_owned());
        parts.push(format!("whpx.size={}x{}", cfg.cols.max(1), cfg.rows.max(1)));
    }
    parts.extend(cfg.extra_cmdline_tokens.iter().cloned());
    parts.join(" ")
}

pub(super) fn attach_virtio_devices(
    cfg: &VmConfig,
    waker: &VcpuWaker,
    extra_slots: Vec<ExtraMmioSlot>,
) -> Result<WiredDevices, String> {
    let log_sink = match &cfg.console_log_path {
        Some(path) => {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| format!("Failed to open console log '{}': {e}", path.display()))?;
            Some(Arc::new(Mutex::new(file)))
        }
        None => None,
    };

    let mut mmio_bus = MmioBus::new();
    let (vcon, console_state, console_input) = VirtioConsole::with_options(
        cfg.stream_console,
        cfg.cols,
        cfg.rows,
        waker.clone(),
        log_sink,
    );
    mmio_bus.register(
        VIRTIO_CONSOLE_BASE,
        VIRTIO_MMIO_SIZE,
        VIRTIO_CONSOLE_IRQ,
        Box::new(vcon),
    )?;
    let (vblk, blk_stats) = VirtioBlk::open_readonly(&cfg.rootfs_erofs_path)?;
    mmio_bus.register(
        VIRTIO_BLK_BASE,
        VIRTIO_MMIO_SIZE,
        VIRTIO_BLK_IRQ,
        Box::new(vblk),
    )?;
    let fs_stats = if let Some((export_dir, tag)) = &cfg.export_tar_mount {
        let (vfs, stats) = VirtioFs::new(export_dir, tag, FsCacheMode::Auto)?;
        mmio_bus.register(
            VIRTIO_FS_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_FS_IRQ,
            Box::new(vfs),
        )?;
        Some(stats)
    } else if cfg.fs_mounts.len() == 1 {
        let mount = &cfg.fs_mounts[0];
        let (vfs, stats) = VirtioFs::new(&mount.host_dir, &mount.tag, mount.cache_mode)?;
        mmio_bus.register(
            VIRTIO_FS_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_FS_IRQ,
            Box::new(vfs),
        )?;
        Some(stats)
    } else if cfg.fs_mounts.len() >= 2 {
        let cache_mode = cfg.fs_mounts[0].cache_mode;
        let tag = cfg.fs_mounts[0].tag.as_str();
        let roots: Vec<(String, PathBuf)> = cfg
            .fs_mounts
            .iter()
            .enumerate()
            .map(|(idx, m)| (format!("m{idx}"), m.host_dir.clone()))
            .collect();
        let (vfs, stats) = VirtioFs::new_multi(roots, tag, cache_mode)?;
        mmio_bus.register(
            VIRTIO_FS_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_FS_IRQ,
            Box::new(vfs),
        )?;
        Some(stats)
    } else {
        None
    };

    let vsock_stats = if !cfg.port_forwards.is_empty() {
        let (vvsock, stats) = VirtioVsock::new_with_tuning(
            &cfg.port_forwards,
            waker.clone(),
            cfg.net_tuning.virtio_vsock_fast_path,
        )?;
        mmio_bus.register(
            VIRTIO_VSOCK_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_VSOCK_IRQ,
            Box::new(vvsock),
        )?;
        Some(stats)
    } else {
        None
    };

    let net_stats = if cfg.enable_net {
        let (vnet, stats) = VirtioNet::with_mesh_and_tuning(
            waker.clone(),
            cfg.mesh_dns.clone(),
            cfg.mesh_tcp_routes.clone(),
            VirtioNetTuning {
                fast_path: cfg.net_tuning.virtio_net_fast_path,
                jumbo_mtu: cfg.net_tuning.virtio_net_jumbo_mtu,
            },
        );
        mmio_bus.register(
            VIRTIO_NET_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_NET_IRQ,
            Box::new(vnet),
        )?;
        Some(stats)
    } else {
        None
    };

    if cfg.block_volumes.len() > 1 {
        return Err(format!(
            "--backend whpx supports at most 1 persistent block volume (got {}). Use --backend openvmm for multiple block volumes.",
            cfg.block_volumes.len()
        ));
    }
    if let Some(vol) = cfg.block_volumes.first() {
        let (vblk_vol, _vol_stats) = VirtioBlk::open_readwrite(&vol.image_path)?;
        mmio_bus.register(
            VIRTIO_BLK_VOL_BASE,
            VIRTIO_MMIO_SIZE,
            VIRTIO_BLK_VOL_IRQ,
            Box::new(vblk_vol),
        )?;
    }

    for slot in extra_slots {
        mmio_bus.register(slot.base, slot.size, slot.gsi, slot.device)?;
    }

    Ok(WiredDevices {
        mmio_bus,
        console_state,
        console_input,
        blk_stats,
        fs_stats,
        vsock_stats,
        net_stats,
    })
}
