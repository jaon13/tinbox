//! OpenVMM production backend (`--backend openvmm`) running on Windows WHP (`--hypervisor whp`).
//!
//! Launches `openvmm.exe` using verified flags from `openvmm.exe --help` (`v0.6.0`),
//! reusing the same pure-Rust `EROFS` rootfs images and `/sbin/whpx-ctr-init` guest init
//! while unlocking multi-vCPU SMP (`-p <N>`), configurable memory (`-m <MiB>M`),
//! `virtio-fs` (`--virtio-fs`), `consomme` userspace networking + `hostfwd=` (`--net`),
//! and bidirectional TCP console bridging (`--virtio-console listen=tcp:127.0.0.1:<port>`)
//! for interactive `-it` TTY/Signals and detached live log streaming.

mod command;
mod console_bridge;
mod run;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::Arc;

use serde::Serialize;

use crate::settings::OpenVmmNetMode;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::runner::FsMountConfig;
use crate::volume::BlockVolumeMount;

pub use command::{
    build_consomme_net_spec, build_openvmm_args, build_openvmm_cmdline, resolve_openvmm_bin,
};
pub use run::run_openvmm;

/// Runtime configuration for launching a container under `openvmm.exe`.
#[derive(Debug, Clone)]
pub struct OpenVmmConfig {
    pub openvmm_bin: PathBuf,
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub cpus: u32,
    pub memory_mib: u64,
    pub init_path: String,
    pub extra_cmdline_tokens: Vec<String>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub export_tar_mount: Option<(PathBuf, String)>,
    pub port_forwards: Vec<PortForwardRule>,
    pub enable_net: bool,
    pub net_mode: OpenVmmNetMode,
    pub use_vsock_port_forwards: bool,
    pub vsock_base_path: Option<PathBuf>,
    pub stream_console: bool,
    pub interactive: bool,
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    pub console_log_path: Option<PathBuf>,
    pub stop_flag: Option<Arc<AtomicBool>>,
    pub child_pid_slot: Option<Arc<AtomicU32>>,
    pub timeout_ms: u64,
    pub restore_snapshot: Option<PathBuf>,
}

/// Timing breakdown for an OpenVMM container run.
#[derive(Debug, Default, Clone, Serialize)]
pub struct OpenVmmTimingsMs {
    pub spawn_ms: f64,
    pub total_run_ms: f64,
    pub total_wall_ms: f64,
}

/// Structured execution report produced by [`run_openvmm`].
#[derive(Debug, Clone, Serialize)]
pub struct OpenVmmRunReport {
    pub backend: String,
    pub succeeded: bool,
    pub guest_exit_code: Option<i32>,
    pub openvmm_exit_code: Option<i32>,
    pub used_force_kill: bool,
    pub stop_reason: String,
    pub error: Option<String>,
    pub openvmm_bin: String,
    pub kernel_path: String,
    pub rootfs_path: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub cmdline: String,
    pub openvmm_args: Vec<String>,
    pub timings_ms: OpenVmmTimingsMs,
    pub console_output: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::fs::FsCacheMode;
    use std::path::Path;

    #[test]
    fn builds_exact_openvmm_cli_args_with_fs_and_consomme_hostfwd() {
        let cfg = OpenVmmConfig {
            openvmm_bin: PathBuf::from(r"D:\bin\openvmm.exe"),
            kernel_path: PathBuf::from(r"D:\artifacts\vmlinux-openvmm.elf"),
            rootfs_erofs_path: PathBuf::from(r"D:\cache\alpine_latest.erofs"),
            cpus: 4,
            memory_mib: 512,
            init_path: "/sbin/whpx-ctr-init".to_owned(),
            extra_cmdline_tokens: vec!["whpx.sh=ZWNobyBvaw".to_owned()],
            fs_mounts: vec![FsMountConfig {
                host_dir: PathBuf::from(r"C:\Temp\work"),
                guest_dir: "/work".to_owned(),
                tag: "hostshare".to_owned(),
                cache_mode: FsCacheMode::Auto,
            }],
            block_volumes: vec![BlockVolumeMount {
                volume_name: "pgdata".to_owned(),
                image_path: PathBuf::from(r"D:\cache\volumes\pgdata.img"),
                guest_dir: "/var/lib/postgresql/data".to_owned(),
            }],
            export_tar_mount: None,
            port_forwards: vec![PortForwardRule {
                host_port: 18080,
                guest_port: 8080,
            }],
            enable_net: true,
            net_mode: OpenVmmNetMode::Consomme,
            use_vsock_port_forwards: false,
            vsock_base_path: None,
            stream_console: false,
            interactive: false,
            tty: true,
            cols: 120,
            rows: 40,
            console_log_path: None,
            stop_flag: None,
            child_pid_slot: None,
            timeout_ms: 15_000,
            restore_snapshot: None,
        };

        let cmdline = build_openvmm_cmdline(&cfg);
        assert!(cmdline.contains("console=hvc0"));
        assert!(cmdline.contains("reboot=a"));
        assert!(cmdline.contains("whpx.mount=hostshare:/work"));
        assert!(cmdline.contains("whpx.blkvol=/dev/sda:/var/lib/postgresql/data"));
        assert!(cmdline.contains("whpx.net=consomme"));
        assert!(cmdline.contains("whpx.tty=1"));
        assert!(cmdline.contains("whpx.size=120x40"));
        assert!(cmdline.contains("whpx.sh=ZWNobyBvaw"));

        let args = build_openvmm_args(
            &cfg,
            &cmdline,
            "listen=tcp:127.0.0.1:45123",
            Path::new(r"C:\Temp\l.tmp"),
        );
        assert!(args.windows(2).any(|w| w == ["--hypervisor", "whp"]));
        assert!(args.contains(&"--hv".to_owned()));
        assert!(args.contains(&"--single-process".to_owned()));
        assert!(args.windows(2).any(|w| w == ["-p", "4"]));
        assert!(args.windows(2).any(|w| w == ["-m", "512M"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-blk", r"file:D:\cache\alpine_latest.erofs,ro"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--disk", r"file:D:\cache\volumes\pgdata.img"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-fs", r"hostshare,C:\Temp\work"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--net", "consomme:hostfwd=tcp:127.0.0.1:18080-:8080"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--virtio-console", "listen=tcp:127.0.0.1:45123"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--guest-reset-action", "exit:0"]));
    }

    #[test]
    fn builds_consomme_net_spec_variants() {
        assert_eq!(build_consomme_net_spec(false, &[]), None);
        assert_eq!(
            build_consomme_net_spec(true, &[]),
            Some("consomme".to_owned())
        );
        assert_eq!(
            build_consomme_net_spec(
                false,
                &[
                    PortForwardRule {
                        host_port: 18080,
                        guest_port: 8080
                    },
                    PortForwardRule {
                        host_port: 18443,
                        guest_port: 8443
                    }
                ]
            ),
            Some(
                "consomme:hostfwd=tcp:127.0.0.1:18080-:8080,hostfwd=tcp:127.0.0.1:18443-:8443"
                    .to_owned()
            )
        );
    }
}
