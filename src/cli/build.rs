use std::path::PathBuf;
use std::process::ExitCode;

use tinbox::build::{build_image, BuildOptions};
use tinbox::oci::store::ImageStore;
use tinbox::vmm::VmmBackend;

use super::spec_parse::{print_json, DEFAULT_MEMORY_MIB};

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

pub(crate) fn cmd_build(args: &[String]) -> ExitCode {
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
        return print_json(&report);
    }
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
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
