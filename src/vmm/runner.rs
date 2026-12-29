//! MicroVM orchestrator: loads ELF64 `vmlinux`, configures WHPX + MP-Table + pluggable MMIO bus,
//! runs the container rootfs (`EROFS`), and returns structured telemetry.

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::mem::size_of;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;

use crate::settings::NetTuningConfig;
use crate::tty::{
    format_resize_sequence, spawn_stdin_forwarder, CtrlCHandlerGuard, RawTerminalGuard,
    ResizePoller,
};
use crate::virtio::blk::VirtioBlk;
use crate::virtio::console::VirtioConsole;
use crate::virtio::fs::{FsCacheMode, FsStats, VirtioFs};
use crate::virtio::mmio_bus::{MmioBus, MmioDevice};
use crate::virtio::net::{NetStats, VirtioNet, VirtioNetTuning};
use crate::virtio::vsock::{PortForwardRule, VirtioVsock, VsockStats};
use crate::virtio::{
    VIRTIO_BLK_BASE, VIRTIO_BLK_IRQ, VIRTIO_BLK_VOL_BASE, VIRTIO_BLK_VOL_IRQ, VIRTIO_CONSOLE_BASE,
    VIRTIO_CONSOLE_IRQ, VIRTIO_FS_BASE, VIRTIO_FS_IRQ, VIRTIO_MMIO_SIZE, VIRTIO_NET_BASE,
    VIRTIO_NET_IRQ, VIRTIO_VSOCK_BASE, VIRTIO_VSOCK_IRQ,
};
use crate::vmm::device_bus::DeviceBus;
use crate::vmm::elf_kernel::{ElfKernel, ElfKernelInfo};
use crate::vmm::guest_setup::{
    write_boot_params_for_elf, write_gdt_and_page_tables, write_mp_table, BOOT_PARAMS_ADDR,
    BOOT_STACK_TOP, GDT_ADDR, GUEST_RAM_SIZE, PML4_ADDR, TSS_ADDR,
};
use crate::vmm::vcpu_loop::{run_vcpu_loop, AsyncPacer, CancelWatchdog, ExitStats, VcpuWaker};
use crate::volume::BlockVolumeMount;
use crate::whpx::abi::{
    FnSetVpRegs, GpaMapGuard, PartitionGuard, VpGuard, WhpxApi, WhvPartitionHandle,
    WhvRegisterValue, WhvX64CpuidResult, WhvX64SegmentRegister, WhvX64TableRegister,
    WHV_CAP_PROCESSOR_CLOCK_FREQ, WHV_LOCAL_APIC_EMULATION_MODE_XAPIC, WHV_MAP_GPA_RWX,
    WHV_MSR_ACTION_IGNORE_WRITE_READ_ZERO, WHV_PROP_CPUID_RESULT_LIST,
    WHV_PROP_LOCAL_APIC_EMULATION_MODE, WHV_PROP_PROCESSOR_COUNT,
    WHV_PROP_UNIMPLEMENTED_MSR_ACTION, WHV_REG_CR0, WHV_REG_CR3, WHV_REG_CR4, WHV_REG_CS,
    WHV_REG_DS, WHV_REG_EFER, WHV_REG_ES, WHV_REG_FS, WHV_REG_GDTR, WHV_REG_GS, WHV_REG_IDTR,
    WHV_REG_RAX, WHV_REG_RBP, WHV_REG_RBX, WHV_REG_RCX, WHV_REG_RDI, WHV_REG_RDX, WHV_REG_RFLAGS,
    WHV_REG_RIP, WHV_REG_RSI, WHV_REG_RSP, WHV_REG_SS, WHV_REG_TR,
};
use crate::whpx::emul::{EmulatorContext, EmulatorGuard, WhpxEmulApi};
use crate::whpx::win_ffi::{format_hresult, PageBuffer};

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_MAX_EXITS: u64 = 1_000_000;
const EXIT_MARKER_PREFIX: &str = "[WHPX-CTR-EXIT] code=";

/// Extra VirtIO-MMIO device slot plugged into the microVM bus (Phase 2 `virtio-fs`, Phase 3 `vsock`/`net`).
pub struct ExtraMmioSlot {
    pub base: u64,
    pub size: u64,
    pub gsi: u32,
    pub device: Box<dyn MmioDevice>,
}

/// Host folder mount attached on `VR02` (`virtio-fs`, `0xD000_2000`, IRQ 7).
#[derive(Debug, Clone)]
pub struct FsMountConfig {
    pub host_dir: PathBuf,
    pub guest_dir: String,
    pub tag: String,
    pub cache_mode: FsCacheMode,
}

/// Runtime configuration for a `tinbox` microVM execution.
#[derive(Debug, Clone)]
pub struct VmConfig {
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub init_path: String,
    pub extra_cmdline_tokens: Vec<String>,
    pub fs_mounts: Vec<FsMountConfig>,
    pub block_volumes: Vec<BlockVolumeMount>,
    pub export_tar_mount: Option<(PathBuf, String)>,
    pub port_forwards: Vec<PortForwardRule>,
    pub enable_net: bool,
    pub mesh_dns: HashMap<String, Ipv4Addr>,
    pub mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    pub net_tuning: NetTuningConfig,
    pub stream_console: bool,
    pub interactive: bool,
    pub tty: bool,
    pub cols: u16,
    pub rows: u16,
    pub console_log_path: Option<PathBuf>,
    pub stop_flag: Option<Arc<AtomicBool>>,
    pub timeout_ms: u64,
    pub max_exits: u64,
}

impl VmConfig {
    /// Creates a standard EROFS container VM config with safe defaults.
    #[must_use]
    pub fn new(kernel_path: PathBuf, rootfs_erofs_path: PathBuf) -> Self {
        Self {
            kernel_path,
            rootfs_erofs_path,
            init_path: "/sbin/whpx-ctr-init".to_owned(),
            extra_cmdline_tokens: Vec::new(),
            fs_mounts: Vec::new(),
            block_volumes: Vec::new(),
            export_tar_mount: None,
            port_forwards: Vec::new(),
            enable_net: false,
            mesh_dns: HashMap::new(),
            mesh_tcp_routes: HashMap::new(),
            net_tuning: NetTuningConfig::default(),
            stream_console: true,
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            console_log_path: None,
            stop_flag: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_exits: DEFAULT_MAX_EXITS,
        }
    }
}

/// Phase-by-phase timing breakdown in milliseconds.
#[derive(Debug, Default, Clone, Serialize)]
pub struct VmTimingsMs {
    pub load_kernel: f64,
    pub partition_setup: f64,
    pub ram_setup: f64,
    pub first_console_tx: Option<f64>,
    pub total_run: f64,
    pub total_wall: f64,
}

/// VirtIO-console (`VR00`) summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ConsoleSummary {
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub tx_chunks: u64,
    pub emerg_writes: u64,
    pub queue_errors: u64,
    pub tx_bytes_len: usize,
    pub max_status_seen: u32,
}

/// VirtIO-blk (`VR01`) summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct BlkSummary {
    pub capacity_sectors: u64,
    pub read_only: bool,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub io_errors: u64,
    pub max_status_seen: u32,
}

/// IOAPIC summary metrics.
#[derive(Debug, Default, Clone, Serialize)]
pub struct IoApicSummary {
    pub mmio_reads: u64,
    pub mmio_writes: u64,
    pub irq_injected: u64,
    pub irq_masked: u64,
    pub irq_errors: u64,
    pub eoi_count: u64,
}

/// Complete structured report produced by [`run_microvm`].
#[derive(Debug, Clone, Serialize)]
pub struct VmRunReport {
    pub succeeded: bool,
    pub guest_exit_code: Option<i32>,
    pub stop_reason: String,
    pub error: Option<String>,
    pub kernel_path: String,
    pub rootfs_path: String,
    pub cmdline: String,
    pub elf_kernel: Option<ElfKernelInfo>,
    pub final_rip: Option<String>,
    pub timings_ms: VmTimingsMs,
    pub exit_stats: ExitStats,
    pub virtio_console: ConsoleSummary,
    pub virtio_blk: BlkSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_fs: Option<FsStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_vsock: Option<VsockStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtio_net: Option<NetStats>,
    pub ioapic: IoApicSummary,
    pub console_output: String,
}

fn setup_partition(api: &WhpxApi) -> Result<PartitionGuard<'_>, String> {
    let mut handle: WhvPartitionHandle = ptr::null_mut();
    // SAFETY: `handle` receives the newly allocated WHPX partition handle.
    let hr = unsafe { (api.create_partition)(ptr::addr_of_mut!(handle)) };
    if hr < 0 {
        return Err(format!("WHvCreatePartition: {}", format_hresult(hr)));
    }
    let part = PartitionGuard { api, handle };

    let proc_count: u32 = 1;
    // SAFETY: `proc_count` is a 4-byte `WHvPartitionPropertyCodeProcessorCount` buffer.
    let hr = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_PROCESSOR_COUNT,
            ptr::addr_of!(proc_count).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr < 0 {
        return Err(format!(
            "WHvSetPartitionProperty(ProcessorCount=1): {}",
            format_hresult(hr)
        ));
    }

    let msr_action: u32 = WHV_MSR_ACTION_IGNORE_WRITE_READ_ZERO;
    // SAFETY: `msr_action` is a 4-byte `WHV_MSR_ACTION` enum value.
    let hr_msr = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_UNIMPLEMENTED_MSR_ACTION,
            ptr::addr_of!(msr_action).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr_msr < 0 {
        eprintln!(
            "Warning: WHvSetPartitionProperty(UnimplementedMsrAction): {}",
            format_hresult(hr_msr)
        );
    }

    let apic_mode: u32 = WHV_LOCAL_APIC_EMULATION_MODE_XAPIC;
    // SAFETY: `apic_mode` is a 4-byte `WHV_X64_LOCAL_APIC_EMULATION_MODE` enum value.
    let hr_apic = unsafe {
        (api.set_partition_property)(
            part.handle,
            WHV_PROP_LOCAL_APIC_EMULATION_MODE,
            ptr::addr_of!(apic_mode).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if hr_apic < 0 {
        return Err(format!(
            "WHvSetPartitionProperty(LocalApicEmulationMode=XApic): {}",
            format_hresult(hr_apic)
        ));
    }

    if let Ok(hz) = api.query_u64(WHV_CAP_PROCESSOR_CLOCK_FREQ) {
        let tsc_mhz = (hz / 1_000_000).clamp(100, 4_200) as u32;
        let leaf15 = WhvX64CpuidResult {
            function: 0x15,
            reserved: [0; 3],
            eax: 1,
            ebx: tsc_mhz,
            ecx: 1_000_000,
            edx: 0,
        };
        // SAFETY: `leaf15` is a 32-byte `WHV_X64_CPUID_RESULT` list with 1 element.
        let hr_cpuid = unsafe {
            (api.set_partition_property)(
                part.handle,
                WHV_PROP_CPUID_RESULT_LIST,
                ptr::addr_of!(leaf15).cast::<c_void>(),
                size_of::<WhvX64CpuidResult>() as u32,
            )
        };
        if hr_cpuid < 0 {
            eprintln!(
                "Warning: WHvSetPartitionProperty(CpuidResultList 0x15): {}",
                format_hresult(hr_cpuid)
            );
        }
    }

    // SAFETY: `part.handle` is configured and ready for `WHvSetupPartition`.
    let hr = unsafe { (api.setup_partition)(part.handle) };
    if hr < 0 {
        return Err(format!("WHvSetupPartition: {}", format_hresult(hr)));
    }
    Ok(part)
}

fn configure_vp_64bit_linux_regs(
    set_vp_regs: FnSetVpRegs,
    partition: WhvPartitionHandle,
    entry_rip: u64,
) -> Result<(), String> {
    let cs = WhvX64SegmentRegister {
        base: 0,
        limit: 0xFFFF_FFFF,
        selector: 0x0010,
        attributes: 0xA09B,
    };
    let data = WhvX64SegmentRegister {
        base: 0,
        limit: 0xFFFF_FFFF,
        selector: 0x0018,
        attributes: 0xC093,
    };
    let tr = WhvX64SegmentRegister {
        base: TSS_ADDR,
        limit: 0x0067,
        selector: 0x0020,
        attributes: 0x008B,
    };
    let gdtr = WhvX64TableRegister {
        pad: [0; 3],
        limit: 0x002F,
        base: GDT_ADDR,
    };
    let idtr = WhvX64TableRegister {
        pad: [0; 3],
        limit: 0,
        base: 0,
    };

    let names = [
        WHV_REG_CR0,
        WHV_REG_CR3,
        WHV_REG_CR4,
        WHV_REG_EFER,
        WHV_REG_CS,
        WHV_REG_DS,
        WHV_REG_ES,
        WHV_REG_FS,
        WHV_REG_GS,
        WHV_REG_SS,
        WHV_REG_TR,
        WHV_REG_GDTR,
        WHV_REG_IDTR,
        WHV_REG_RIP,
        WHV_REG_RSI,
        WHV_REG_RSP,
        WHV_REG_RFLAGS,
        WHV_REG_RAX,
        WHV_REG_RBX,
        WHV_REG_RCX,
        WHV_REG_RDX,
        WHV_REG_RBP,
        WHV_REG_RDI,
    ];
    let vals = [
        WhvRegisterValue::from_u64(0x8005_0033),
        WhvRegisterValue::from_u64(PML4_ADDR),
        WhvRegisterValue::from_u64(0x0000_0020),
        WhvRegisterValue::from_u64(0x0000_0500),
        WhvRegisterValue::from_segment(cs),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(data),
        WhvRegisterValue::from_segment(tr),
        WhvRegisterValue::from_table(gdtr),
        WhvRegisterValue::from_table(idtr),
        WhvRegisterValue::from_u64(entry_rip),
        WhvRegisterValue::from_u64(BOOT_PARAMS_ADDR),
        WhvRegisterValue::from_u64(BOOT_STACK_TOP),
        WhvRegisterValue::from_u64(0x0000_0002),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
        WhvRegisterValue::from_u64(0),
    ];

    // SAFETY: `names` and `vals` have identical length and valid 16-byte-aligned WHPX values.
    let hr = unsafe {
        (set_vp_regs)(
            partition,
            0,
            names.as_ptr(),
            names.len() as u32,
            vals.as_ptr(),
        )
    };
    if hr < 0 {
        return Err(format!(
            "WHvSetVirtualProcessorRegisters(64-bit Linux state): {}",
            format_hresult(hr)
        ));
    }
    Ok(())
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

fn build_cmdline(cfg: &VmConfig, mmio_bus: &MmioBus) -> String {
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

/// Boots a `tinbox` microVM using the configured ELF64 kernel, immutable EROFS rootfs,
/// and optional extra VirtIO-MMIO devices (`virtio-fs`, `virtio-vsock`, `virtio-net`).
pub fn run_microvm(cfg: &VmConfig, extra_slots: Vec<ExtraMmioSlot>) -> Result<VmRunReport, String> {
    let t_wall = Instant::now();

    let t_kernel = Instant::now();
    let kernel = ElfKernel::from_file(&cfg.kernel_path)?;
    let load_kernel_ms = t_kernel.elapsed().as_secs_f64() * 1000.0;

    let api = WhpxApi::load()?;
    let emul_api = WhpxEmulApi::load()?;

    let waker = VcpuWaker::new();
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
    let interactive_enabled = cfg.interactive || cfg.tty;
    let async_devices_enabled =
        !cfg.port_forwards.is_empty() || cfg.enable_net || interactive_enabled;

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

    let cmdline = build_cmdline(cfg, &mmio_bus);

    let t_part = Instant::now();
    let part = setup_partition(&api)?;
    let partition_setup_ms = t_part.elapsed().as_secs_f64() * 1000.0;

    let t_ram = Instant::now();
    let mut ram = PageBuffer::allocate(GUEST_RAM_SIZE)?;
    write_gdt_and_page_tables(&mut ram)?;
    write_mp_table(&mut ram)?;
    write_boot_params_for_elf(&mut ram, &kernel, &cmdline)?;

    // SAFETY: `ram` is 256 MiB page-aligned RW memory kept alive past `_map_guard` drop.
    let hr = unsafe {
        (api.map_gpa_range)(
            part.handle,
            ram.as_mut_c_void(),
            0,
            ram.len() as u64,
            WHV_MAP_GPA_RWX,
        )
    };
    if hr < 0 {
        return Err(format!("WHvMapGpaRange(256MiB): {}", format_hresult(hr)));
    }
    let _map_guard = GpaMapGuard {
        unmap_fn: api.unmap_gpa_range,
        partition: part.handle,
        guest_addr: 0,
        size: ram.len() as u64,
    };

    // SAFETY: Creating VP 0 on live setup partition.
    let hr = unsafe { (api.create_vp)(part.handle, 0, 0) };
    if hr < 0 {
        return Err(format!("WHvCreateVirtualProcessor: {}", format_hresult(hr)));
    }
    let _vp_guard = VpGuard {
        delete_fn: api.delete_vp,
        partition: part.handle,
        vp_index: 0,
    };

    configure_vp_64bit_linux_regs(api.set_vp_regs, part.handle, kernel.info.entry_paddr)?;
    let emul = EmulatorGuard::create(&emul_api)?;
    let ram_setup_ms = t_ram.elapsed().as_secs_f64() * 1000.0;

    let bus = DeviceBus::new(mmio_bus);
    let t_run = Instant::now();
    let (outcome, ioapic_summary) = {
        let mut emul_ctx = EmulatorContext {
            partition: part.handle,
            vp_index: 0,
            get_vp_regs: api.get_vp_regs,
            set_vp_regs: api.set_vp_regs,
            translate_gva: api.translate_gva,
            request_interrupt: api.request_interrupt,
            ram: &mut ram,
            bus,
        };
        let _waker_guard = waker.attach(api.cancel_run_vp, part.handle);
        let pacer_interval_us =
            if cfg.net_tuning.virtio_vsock_fast_path || cfg.net_tuning.virtio_net_fast_path {
                1_000
            } else {
                500
            };
        let _pacer =
            async_devices_enabled.then(|| AsyncPacer::start(waker.clone(), pacer_interval_us));
        let watchdog = CancelWatchdog::start(
            api.cancel_run_vp,
            part.handle,
            cfg.timeout_ms,
            cfg.stop_flag.clone(),
        );

        let _raw_guard = interactive_enabled.then(|| RawTerminalGuard::enter(cfg.tty));
        let stdin_stop = Arc::new(AtomicBool::new(false));
        let _ctrl_c_guard = if cfg.tty {
            let input_c = console_input.clone();
            Some(CtrlCHandlerGuard::install(move || {
                input_c.push_rx_bytes(&[0x03]);
            }))
        } else {
            None
        };
        let _resize_poller = if cfg.tty
            && _raw_guard
                .as_ref()
                .is_some_and(RawTerminalGuard::stdout_is_console)
        {
            let input_r = console_input.clone();
            Some(ResizePoller::start(cfg.cols, cfg.rows, move |c, r| {
                input_r.set_size(c, r);
                input_r.push_rx_bytes(&format_resize_sequence(c, r));
            }))
        } else {
            None
        };
        if interactive_enabled {
            let input_s = console_input.clone();
            spawn_stdin_forwarder(Arc::clone(&stdin_stop), move |bytes| {
                input_s.push_rx_bytes(bytes);
            });
        }

        let out = run_vcpu_loop(
            api.run_vp,
            api.set_vp_regs,
            &emul_api,
            &emul,
            &mut emul_ctx,
            &waker,
            &watchdog,
            async_devices_enabled,
            cfg.timeout_ms,
            cfg.max_exits,
        );
        stdin_stop.store(true, Ordering::SeqCst);
        let ioapic = IoApicSummary {
            mmio_reads: emul_ctx.bus.ioapic.mmio_reads,
            mmio_writes: emul_ctx.bus.ioapic.mmio_writes,
            irq_injected: emul_ctx.bus.ioapic.irq_injected_count,
            irq_masked: emul_ctx.bus.ioapic.irq_masked_count,
            irq_errors: emul_ctx.bus.ioapic.irq_error_count,
            eoi_count: emul_ctx.bus.ioapic.eoi_count,
        };
        (out, ioapic)
    };
    let total_run_ms = t_run.elapsed().as_secs_f64() * 1000.0;

    let (console_summary, console_output, first_console_tx) = match console_state.lock() {
        Ok(st) => {
            let first = st
                .first_tx_at
                .map(|ts| ts.saturating_duration_since(t_run).as_secs_f64() * 1000.0);
            let text = String::from_utf8_lossy(&st.tx_bytes).into_owned();
            let summary = ConsoleSummary {
                total_reads: st.total_reads,
                total_writes: st.total_writes,
                queue_notifies: st.queue_notifies,
                tx_chunks: st.tx_chunks,
                emerg_writes: st.emerg_writes,
                queue_errors: st.queue_errors,
                tx_bytes_len: st.tx_bytes.len(),
                max_status_seen: st.max_status_seen,
            };
            (summary, text, first)
        }
        Err(_) => (ConsoleSummary::default(), String::new(), None),
    };

    let blk_summary = match blk_stats.lock() {
        Ok(st) => BlkSummary {
            capacity_sectors: st.capacity_sectors,
            read_only: st.read_only,
            total_reads: st.total_reads,
            total_writes: st.total_writes,
            queue_notifies: st.queue_notifies,
            read_ops: st.read_ops,
            write_ops: st.write_ops,
            bytes_read: st.bytes_read,
            bytes_written: st.bytes_written,
            io_errors: st.io_errors,
            max_status_seen: st.max_status_seen,
        },
        Err(_) => BlkSummary::default(),
    };

    let virtio_fs = fs_stats.and_then(|arc| arc.lock().ok().map(|st| st.clone()));
    let virtio_vsock = vsock_stats.and_then(|arc| arc.lock().ok().map(|st| st.clone()));
    let virtio_net = net_stats.and_then(|arc| arc.lock().ok().map(|st| st.clone()));

    let guest_exit_code = parse_guest_exit_code(&console_output);
    let succeeded = outcome.error.is_none()
        && outcome.stop_reason.starts_with("GuestReset(")
        && guest_exit_code == Some(0);

    Ok(VmRunReport {
        succeeded,
        guest_exit_code,
        stop_reason: outcome.stop_reason,
        error: outcome.error,
        kernel_path: cfg.kernel_path.to_string_lossy().into_owned(),
        rootfs_path: cfg.rootfs_erofs_path.to_string_lossy().into_owned(),
        cmdline,
        elf_kernel: Some(kernel.info),
        final_rip: outcome.final_rip.map(|ip| format!("0x{ip:016X}")),
        timings_ms: VmTimingsMs {
            load_kernel: load_kernel_ms,
            partition_setup: partition_setup_ms,
            ram_setup: ram_setup_ms,
            first_console_tx,
            total_run: total_run_ms,
            total_wall: t_wall.elapsed().as_secs_f64() * 1000.0,
        },
        exit_stats: outcome.exit_stats,
        virtio_console: console_summary,
        virtio_blk: blk_summary,
        virtio_fs,
        virtio_vsock,
        virtio_net,
        ioapic: ioapic_summary,
        console_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guest_exit_code_marker() {
        let out = "3.21.3\nHELLO_FROM_WHPX_CTR\n[WHPX-CTR-EXIT] code=0\n";
        assert_eq!(parse_guest_exit_code(out), Some(0));
        let fail = "oops\n[WHPX-CTR-EXIT] code=42\n";
        assert_eq!(parse_guest_exit_code(fail), Some(42));
        assert_eq!(parse_guest_exit_code("no marker here"), None);
    }
}
