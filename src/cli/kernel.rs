use std::path::{Path, PathBuf};
use std::process::ExitCode;

use tinbox::kernel::{
    fetch_gpu_kernel, kernel_fetch, kernel_set, kernel_status, KernelFetchOptions,
};
use tinbox::oci::store::ImageStore;
use tinbox::vmm::VmmBackend;

use super::spec_parse::print_json;

pub(crate) fn cmd_kernel(args: &[String]) -> ExitCode {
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

fn cmd_kernel_status(engine_root: &Path, args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let report = match kernel_status(engine_root) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("Error inspecting kernel status: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&report);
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

fn cmd_kernel_set(engine_root: &Path, args: &[String]) -> ExitCode {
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
        return print_json(&info);
    }
    println!("Configured external kernel: {}", info.path);
    println!(
        "  size={} B, sha256={}, verified={}, profile={}",
        info.size_bytes, info.sha256, info.sha256_verified, info.known_profile
    );
    println!("  {}", info.license_notice);
    ExitCode::SUCCESS
}

fn cmd_kernel_fetch(engine_root: &Path, args: &[String]) -> ExitCode {
    let mut opts = KernelFetchOptions::default();
    let mut gpu_profile: Option<String> = None;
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
                let Some(raw) = args.get(i + 1) else {
                    eprintln!(
                        "Invalid or missing value for --profile (expected: whpx | openvmm | gpu | gpu-x64 | gpu-arm64)"
                    );
                    return ExitCode::FAILURE;
                };
                let lowered = raw.trim().to_ascii_lowercase();
                if matches!(lowered.as_str(), "gpu" | "gpu-x64" | "gpu-arm64") {
                    gpu_profile = Some(lowered);
                    opts.profile = None;
                } else if let Some(v) = VmmBackend::parse(raw) {
                    opts.profile = Some(v);
                    gpu_profile = None;
                } else {
                    eprintln!(
                        "Invalid or missing value for --profile (expected: whpx | openvmm | gpu | gpu-x64 | gpu-arm64)"
                    );
                    return ExitCode::FAILURE;
                }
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

    let report = if let Some(profile) = gpu_profile.as_deref() {
        if opts.direct_url.is_some()
            || opts.base_url.is_some()
            || opts.expected_sha256.is_some()
            || opts.out_path.is_some()
        {
            eprintln!(
                "GPU kernel profile '{profile}' does not support --url, --base-url, --sha256, or --out"
            );
            return ExitCode::FAILURE;
        }
        match fetch_gpu_kernel(
            engine_root,
            opts.manifest_url.as_deref(),
            Some(profile),
            opts.pubkey.as_deref(),
            opts.allow_unsigned,
        ) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("Error fetching GPU kernel: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match kernel_fetch(engine_root, &opts) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("Error fetching kernel: {err}");
                return ExitCode::FAILURE;
            }
        }
    };

    if json_mode {
        return print_json(&report);
    }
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
    ExitCode::SUCCESS
}
