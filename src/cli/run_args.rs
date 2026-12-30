use std::path::PathBuf;

use tinbox::container::ContainerStore;
use tinbox::restart::RestartPolicy;
use tinbox::virtio::fs::FsCacheMode;
use tinbox::virtio::vsock::PortForwardRule;
use tinbox::vmm::VmmBackend;

use super::spec_parse::{
    parse_env_spec, parse_port_spec, parse_volume_spec, validate_user_spec, validate_workdir,
    PullPolicy, DEFAULT_MEMORY_MIB,
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParsedRunArgs {
    pub(super) image_ref: String,
    pub(super) pull_policy: PullPolicy,
    pub(super) backend: VmmBackend,
    pub(super) backend_override: Option<VmmBackend>,
    pub(super) isolate: bool,
    pub(super) gpu: bool,
    pub(super) cpus: u32,
    pub(super) cpus_explicit: bool,
    pub(super) memory_mib: u64,
    pub(super) memory_explicit: bool,
    pub(super) openvmm_bin: Option<PathBuf>,
    pub(super) restore_snapshot: Option<PathBuf>,
    pub(super) json_mode: bool,
    pub(super) timeout_ms: u64,
    pub(super) timeout_explicit: bool,
    pub(super) interactive: bool,
    pub(super) tty: bool,
    pub(super) cols: Option<u16>,
    pub(super) rows: Option<u16>,
    pub(super) detach: bool,
    pub(super) auto_remove: bool,
    pub(super) restart_policy: String,
    pub(super) name: Option<String>,
    pub(super) hostname: Option<String>,
    pub(super) entrypoint: Option<Vec<String>>,
    pub(super) cap_add: Vec<String>,
    pub(super) cap_drop: Vec<String>,
    pub(super) kernel_override: Option<PathBuf>,
    pub(super) volumes: Vec<(PathBuf, String)>,
    pub(super) fs_cache_mode: FsCacheMode,
    pub(super) env: Vec<String>,
    pub(super) workdir: Option<String>,
    pub(super) user: Option<String>,
    pub(super) port_forwards: Vec<PortForwardRule>,
    pub(super) enable_net: bool,
    pub(super) guest_cmd: Vec<String>,
}

fn parse_run_flag_with_value(
    flag: &str,
    val: Option<&String>,
    parsed: &mut ParsedRunArgs,
) -> Result<bool, String> {
    match flag {
        "--pull" => {
            let Some(v) = val else {
                return Err(
                    "Missing value for --pull (expected: missing | always | never)".to_owned(),
                );
            };
            parsed.pull_policy = PullPolicy::parse(v)?;
        }
        "--gpus" => {
            let Some(v) = val else {
                return Err("Missing value for --gpus (expected: all | none)".to_owned());
            };
            match v.as_str() {
                "all" => parsed.gpu = true,
                "none" => parsed.gpu = false,
                other => {
                    return Err(format!(
                        "Invalid value for --gpus: '{other}' (expected: all | none)"
                    ));
                }
            }
        }
        "--backend" => {
            let Some(v) = val.and_then(|s| VmmBackend::parse(s)) else {
                return Err(
                    "Invalid or missing value for --backend (expected: whpx | openvmm)".to_owned(),
                );
            };
            parsed.backend = v;
            parsed.backend_override = Some(v);
        }
        "--cpus" => {
            let Some(v) = val
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|&n| (1..=64).contains(&n))
            else {
                return Err("Invalid or missing value for --cpus (expected: 1..=64)".to_owned());
            };
            parsed.cpus = v;
            parsed.cpus_explicit = true;
        }
        "--memory" => {
            let Some(v) = val
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|&m| (64..=262_144).contains(&m))
            else {
                return Err(
                    "Invalid or missing value for --memory (expected MiB in 64..=262144)"
                        .to_owned(),
                );
            };
            parsed.memory_mib = v;
            parsed.memory_explicit = true;
        }
        "--hostname" => {
            let Some(v) = val else {
                return Err("Missing value for --hostname".to_owned());
            };
            parsed.hostname = Some(v.clone());
        }
        "--entrypoint" => {
            let Some(v) = val else {
                return Err("Missing value for --entrypoint".to_owned());
            };
            parsed.entrypoint = if v.is_empty() {
                Some(Vec::new())
            } else {
                Some(vec![v.clone()])
            };
        }
        "--cap-add" => {
            let Some(v) = val else {
                return Err("Missing value for --cap-add <CAP>".to_owned());
            };
            parsed.cap_add.push(v.clone());
        }
        "--cap-drop" => {
            let Some(v) = val else {
                return Err("Missing value for --cap-drop <CAP>".to_owned());
            };
            parsed.cap_drop.push(v.clone());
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

pub(super) fn parse_run_args(args: &[String]) -> Result<ParsedRunArgs, String> {
    let mut parsed = ParsedRunArgs {
        image_ref: String::new(),
        pull_policy: PullPolicy::Missing,
        backend: VmmBackend::Whpx,
        backend_override: None,
        isolate: false,
        gpu: false,
        cpus: 1,
        cpus_explicit: false,
        memory_mib: DEFAULT_MEMORY_MIB,
        memory_explicit: false,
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
        hostname: None,
        entrypoint: None,
        cap_add: Vec::new(),
        cap_drop: Vec::new(),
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
            "--isolate" => parsed.isolate = true,
            "--gpu" => parsed.gpu = true,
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
            "Usage: tinbox run <image> [--pull missing|always|never] [-i] [-t] [-it] [-d] [--rm] [--name <name>] [-e KEY=VAL] [-w <dir>] [--backend whpx|openvmm] [--cpus <N>] [--memory <MiB>] [-v <host_dir>:<guest_dir>] [-p <host_port>:<guest_port>] [--net] [--json] [--timeout-ms <ms>] [-- <cmd...>]"
                .to_owned(),
        );
    }

    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::super::container_ops::parse_exec_args;
    use super::super::spec_parse::{build_extra_cmdline_tokens, resolve_volume_mounts};
    use super::*;
    use tinbox::volume::VolumeStore;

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

    #[test]
    fn parses_pull_policy_run_flag() {
        let default_args: Vec<String> = vec!["alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            parse_run_args(&default_args).unwrap().pull_policy,
            PullPolicy::Missing
        );

        for (val, expected) in [
            ("missing", PullPolicy::Missing),
            ("always", PullPolicy::Always),
            ("never", PullPolicy::Never),
        ] {
            let args: Vec<String> = vec!["--pull", val, "alpine:latest"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            assert_eq!(parse_run_args(&args).unwrap().pull_policy, expected);
        }

        let invalid_args: Vec<String> = vec!["--pull", "sometimes", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let err = parse_run_args(&invalid_args).unwrap_err();
        assert!(err.contains("missing | always | never"));

        let missing_val: Vec<String> = vec!["alpine:latest", "--pull"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&missing_val).is_err());
    }

    #[test]
    fn parses_gpu_and_gpus_flags() {
        let base: Vec<String> = vec!["alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(!parse_run_args(&base).unwrap().gpu);

        let gpu_flag: Vec<String> = vec!["--gpu", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&gpu_flag).unwrap().gpu);

        let gpus_all: Vec<String> = vec!["--gpus", "all", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&gpus_all).unwrap().gpu);

        let gpus_none: Vec<String> = vec!["--gpu", "--gpus", "none", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(!parse_run_args(&gpus_none).unwrap().gpu);

        let gpus_bad: Vec<String> = vec!["--gpus", "device=0", "alpine:latest"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(parse_run_args(&gpus_bad).is_err());
    }
}
