//! CLI entrypoint for `tinbox sandbox <warm|run|ls|rm>`.

use std::path::Path;
use std::process::ExitCode;

use serde_json::json;

use tinbox::oci::store::ImageStore;
use tinbox::sandbox::{
    clamp_timeout_ms, list_templates, remove_template, run_sandbox, validate_ro_mount,
    validate_template_name, warm_sandbox, SandboxNetwork, SandboxRunOptions, DEFAULT_TIMEOUT_MS,
};

use super::spec_parse::{print_json, DEFAULT_MEMORY_MIB};

#[derive(Debug, PartialEq, Eq)]
struct ParsedWarmArgs {
    image: String,
    name: String,
    cpus: u32,
    memory_mib: u64,
    timeout_ms: u64,
    json_mode: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedSandboxRunArgs {
    opts: SandboxRunOptions,
    json_mode: bool,
}

fn parse_warm_args(args: &[String]) -> Result<ParsedWarmArgs, String> {
    let mut image = String::new();
    let mut name: Option<String> = None;
    let mut cpus = 1u32;
    let mut memory_mib = DEFAULT_MEMORY_MIB;
    let mut timeout_ms = DEFAULT_TIMEOUT_MS;
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--name" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --name <tpl>".to_owned());
                };
                name = Some(validate_template_name(v)?);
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
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                timeout_ms = clamp_timeout_ms(v);
                i += 1;
            }
            a if !a.starts_with('-') && image.is_empty() => image = a.to_owned(),
            other => return Err(format!("Unknown sandbox warm argument: {other}")),
        }
        i += 1;
    }

    let Some(name) = name else {
        return Err(
            "Usage: tinbox sandbox warm <image> --name <tpl> [--cpus <N>] [--memory <MiB>] [--timeout-ms <ms>] [--json]"
                .to_owned(),
        );
    };
    if image.is_empty() {
        return Err(
            "Usage: tinbox sandbox warm <image> --name <tpl> [--cpus <N>] [--memory <MiB>] [--timeout-ms <ms>] [--json]"
                .to_owned(),
        );
    }

    Ok(ParsedWarmArgs {
        image,
        name,
        cpus,
        memory_mib,
        timeout_ms,
        json_mode,
    })
}

fn parse_sandbox_run_args(args: &[String]) -> Result<ParsedSandboxRunArgs, String> {
    let mut opts = SandboxRunOptions::default();
    let mut json_mode = false;

    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "--" {
            opts.cmd.extend(args[i + 1..].iter().cloned());
            break;
        }
        match args[i].as_str() {
            "--json" => json_mode = true,
            "--isolate" => opts.isolate = true,
            "--network" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --network (expected: none | nat)".to_owned());
                };
                opts.network = SandboxNetwork::parse(v)?;
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                opts.timeout_ms = clamp_timeout_ms(v);
                i += 1;
            }
            "--ro-mount" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for --ro-mount <host:guest>".to_owned());
                };
                let _validated = validate_ro_mount(v)?;
                opts.ro_mounts.push(v.clone());
                i += 1;
            }
            a if !a.starts_with('-') && opts.target.is_empty() => opts.target = a.to_owned(),
            other => return Err(format!("Unknown sandbox run argument: {other}")),
        }
        i += 1;
    }

    if opts.target.is_empty() {
        return Err(
            "Usage: tinbox sandbox run <tpl-or-image> [--network none|nat] [--timeout-ms <ms>] [--ro-mount <host:guest>] [--isolate] [--json] -- <cmd...>"
                .to_owned(),
        );
    }

    Ok(ParsedSandboxRunArgs { opts, json_mode })
}

fn parse_json_flag_and_optional_name(
    args: &[String],
    usage: &str,
) -> Result<(bool, Option<String>), String> {
    let mut json_mode = false;
    let mut name: Option<String> = None;
    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if !arg.starts_with('-') && name.is_none() {
            name = Some(arg.clone());
        } else {
            return Err(format!("Unknown argument '{arg}'. {usage}"));
        }
    }
    Ok((json_mode, name))
}

fn print_sandbox_help() {
    println!("tinbox sandbox — Fast isolated AI code-execution sandboxes");
    println!();
    println!("USAGE:");
    println!("  tinbox sandbox warm <image> --name <tpl> [--cpus N] [--memory MiB] [--timeout-ms N] [--json]");
    println!("  tinbox sandbox run <tpl-or-image> [--network none|nat] [--timeout-ms N] [--ro-mount host:guest] [--isolate] [--json] -- <cmd...>");
    println!("  tinbox sandbox ls [--json]");
    println!("  tinbox sandbox rm <tpl> [--json]");
}

pub(crate) fn cmd_sandbox(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        print_sandbox_help();
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    match sub.as_str() {
        "-h" | "--help" => {
            print_sandbox_help();
            ExitCode::SUCCESS
        }
        "warm" => cmd_sandbox_warm(&engine_root, rest),
        "run" => cmd_sandbox_run(&engine_root, rest),
        "ls" | "list" => cmd_sandbox_ls(&engine_root, rest),
        "rm" | "remove" => cmd_sandbox_rm(&engine_root, rest),
        other => {
            eprintln!("Unknown sandbox subcommand: {other}");
            print_sandbox_help();
            ExitCode::FAILURE
        }
    }
}

fn cmd_sandbox_warm(engine_root: &Path, args: &[String]) -> ExitCode {
    let parsed = match parse_warm_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let tpl = match warm_sandbox(
        engine_root,
        &parsed.image,
        &parsed.name,
        parsed.cpus,
        parsed.memory_mib,
        parsed.timeout_ms,
    ) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("tinbox sandbox warm failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if parsed.json_mode {
        return print_json(&tpl);
    }
    println!(
        "Warmed sandbox template '{}' from {} (cpus={}, memory={} MiB, snapshot={})",
        tpl.name, tpl.image, tpl.cpus, tpl.memory_mib, tpl.snapshot_dir
    );
    ExitCode::SUCCESS
}

fn cmd_sandbox_run(engine_root: &Path, args: &[String]) -> ExitCode {
    let parsed = match parse_sandbox_run_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let result = match run_sandbox(engine_root, &parsed.opts) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox sandbox run failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if parsed.json_mode {
        if print_json(&result) == ExitCode::FAILURE {
            return ExitCode::FAILURE;
        }
    } else {
        if !result.stdout.is_empty() {
            print!("{}", result.stdout);
        }
        if !result.stderr.is_empty() {
            eprint!("{}", result.stderr);
        }
        if result.timed_out {
            eprintln!(
                "Sandbox execution timed out after {} ms",
                result.duration_ms
            );
        }
    }
    if result.timed_out {
        return ExitCode::from(124);
    }
    match result.exit_code {
        Some(0) => ExitCode::SUCCESS,
        Some(code) => ExitCode::from(code.clamp(1, 255) as u8),
        None => ExitCode::FAILURE,
    }
}

fn cmd_sandbox_ls(engine_root: &Path, args: &[String]) -> ExitCode {
    let (json_mode, extra) =
        match parse_json_flag_and_optional_name(args, "Usage: tinbox sandbox ls [--json]") {
            Ok(v) => v,
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::FAILURE;
            }
        };
    if let Some(unexpected) = extra {
        eprintln!("Unexpected argument '{unexpected}'. Usage: tinbox sandbox ls [--json]");
        return ExitCode::FAILURE;
    }
    let templates = match list_templates(engine_root) {
        Ok(t) => t,
        Err(err) => {
            eprintln!("tinbox sandbox ls failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&json!({ "templates": templates }));
    }
    if templates.is_empty() {
        println!("No warmed sandbox templates.");
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<20} {:<28} {:<5} {:<8}",
        "NAME", "IMAGE", "CPUS", "MEM(MiB)"
    );
    for tpl in templates {
        println!(
            "{:<20} {:<28} {:<5} {:<8}",
            tpl.name, tpl.image, tpl.cpus, tpl.memory_mib
        );
    }
    ExitCode::SUCCESS
}

fn cmd_sandbox_rm(engine_root: &Path, args: &[String]) -> ExitCode {
    let (json_mode, maybe_name) =
        match parse_json_flag_and_optional_name(args, "Usage: tinbox sandbox rm <tpl> [--json]") {
            Ok(v) => v,
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::FAILURE;
            }
        };
    let Some(name) = maybe_name else {
        eprintln!("Usage: tinbox sandbox rm <tpl> [--json]");
        return ExitCode::FAILURE;
    };
    let removed = match remove_template(engine_root, &name) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("tinbox sandbox rm failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&json!({ "name": name, "removed": removed }));
    }
    if removed {
        println!("Removed sandbox template '{name}'.");
        ExitCode::SUCCESS
    } else {
        eprintln!("Sandbox template '{name}' not found.");
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_warm_args_and_validates() {
        let parsed = parse_warm_args(&vec_s(&[
            "python:3.12-alpine",
            "--name",
            "py312",
            "--cpus",
            "2",
            "--memory",
            "512",
            "--timeout-ms",
            "15000",
            "--json",
        ]))
        .unwrap();
        assert_eq!(parsed.image, "python:3.12-alpine");
        assert_eq!(parsed.name, "py312");
        assert_eq!(parsed.cpus, 2);
        assert_eq!(parsed.memory_mib, 512);
        assert_eq!(parsed.timeout_ms, 15_000);
        assert!(parsed.json_mode);

        assert!(parse_warm_args(&vec_s(&["alpine:latest"])).is_err());
        assert!(parse_warm_args(&vec_s(&["--name", "../bad", "alpine:latest"])).is_err());
        assert!(
            parse_warm_args(&vec_s(&["--name", "ok", "--cpus", "0", "alpine:latest"])).is_err()
        );
    }

    #[test]
    fn parses_sandbox_run_args_and_validates() {
        let parsed = parse_sandbox_run_args(&vec_s(&[
            "py312",
            "--network",
            "nat",
            "--timeout-ms",
            "4000",
            "--ro-mount",
            r"D:\src:/work",
            "--isolate",
            "--json",
            "--",
            "python3",
            "-c",
            "print(1)",
        ]))
        .unwrap();
        assert_eq!(parsed.opts.target, "py312");
        assert_eq!(parsed.opts.network, SandboxNetwork::Nat);
        assert_eq!(parsed.opts.timeout_ms, 4_000);
        assert_eq!(parsed.opts.ro_mounts, vec![r"D:\src:/work"]);
        assert!(parsed.opts.isolate);
        assert!(parsed.json_mode);
        assert_eq!(parsed.opts.cmd, vec!["python3", "-c", "print(1)"]);

        assert!(parse_sandbox_run_args(&vec_s(&[])).is_err());
        assert!(parse_sandbox_run_args(&vec_s(&["alpine", "--network", "host"])).is_err());
        assert!(parse_sandbox_run_args(&vec_s(&["alpine", "--ro-mount", "bad"])).is_err());
    }
}
