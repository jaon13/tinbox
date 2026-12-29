//! Top-level WHPX microVM execution flow and telemetry report assembly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::devices::{attach_virtio_devices, build_cmdline, parse_guest_exit_code};
use super::whpx_setup::{configure_vp_64bit_linux_regs, setup_partition};
use super::{
    BlkSummary, ConsoleSummary, ExtraMmioSlot, IoApicSummary, VmConfig, VmRunReport, VmTimingsMs,
};
use crate::tty::{
    format_resize_sequence, spawn_stdin_forwarder, CtrlCHandlerGuard, RawTerminalGuard,
    ResizePoller,
};
use crate::vmm::device_bus::DeviceBus;
use crate::vmm::elf_kernel::ElfKernel;
use crate::vmm::guest_setup::{
    write_boot_params_for_elf, write_gdt_and_page_tables, write_mp_table, GUEST_RAM_SIZE,
};
use crate::vmm::vcpu_loop::{run_vcpu_loop, AsyncPacer, CancelWatchdog, VcpuWaker};
use crate::whpx::abi::{GpaMapGuard, VpGuard, WhpxApi, WHV_MAP_GPA_RWX};
use crate::whpx::emul::{EmulatorContext, EmulatorGuard, WhpxEmulApi};
use crate::whpx::win_ffi::{format_hresult, PageBuffer};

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
    let wired = attach_virtio_devices(cfg, &waker, extra_slots)?;
    let interactive_enabled = cfg.interactive || cfg.tty;
    let async_devices_enabled =
        !cfg.port_forwards.is_empty() || cfg.enable_net || interactive_enabled;
    let cmdline = build_cmdline(cfg, &wired.mmio_bus);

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

    let bus = DeviceBus::new(wired.mmio_bus);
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
            let input_c = wired.console_input.clone();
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
            let input_r = wired.console_input.clone();
            Some(ResizePoller::start(cfg.cols, cfg.rows, move |c, r| {
                input_r.set_size(c, r);
                input_r.push_rx_bytes(&format_resize_sequence(c, r));
            }))
        } else {
            None
        };
        if interactive_enabled {
            let input_s = wired.console_input.clone();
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

    let (console_summary, console_output, first_console_tx) = match wired.console_state.lock() {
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

    let blk_summary = match wired.blk_stats.lock() {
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

    let virtio_fs = wired
        .fs_stats
        .and_then(|arc| arc.lock().ok().map(|st| st.clone()));
    let virtio_vsock = wired
        .vsock_stats
        .and_then(|arc| arc.lock().ok().map(|st| st.clone()));
    let virtio_net = wired
        .net_stats
        .and_then(|arc| arc.lock().ok().map(|st| st.clone()));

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
