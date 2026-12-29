use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tinbox::kernel::resolve_kernel_path;
use tinbox::oci::store::ImageStore;
use tinbox::tui::{dump_tui_frame, parse_frame_size, run_tui};
use tinbox::vmm::openvmm_backend::resolve_openvmm_bin;
use tinbox::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotRestoreConfig, SnapshotSaveConfig,
    DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
};
use tinbox::vmm::VmmBackend;

use super::spec_parse::{print_json, DEFAULT_MEMORY_MIB};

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

pub(crate) fn cmd_snapshot(args: &[String]) -> ExitCode {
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

fn cmd_snapshot_save(engine_root: &Path, args: &[String]) -> ExitCode {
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
        return print_json(&report);
    }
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
    ExitCode::SUCCESS
}

fn cmd_snapshot_restore(engine_root: &Path, args: &[String]) -> ExitCode {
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
        if print_json(&report) == ExitCode::FAILURE {
            return ExitCode::FAILURE;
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

pub(crate) fn cmd_tui(args: &[String]) -> ExitCode {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
