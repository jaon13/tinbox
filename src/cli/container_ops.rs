use std::process::ExitCode;

use tinbox::container::{
    is_pid_alive, remove_container, run_supervisor, stop_container, ContainerStore,
};
use tinbox::exec::{exec_in_container, ExecOptions};
use tinbox::oci::store::ImageStore;
use tinbox::tty::query_console_size;

use super::spec_parse::{parse_env_spec, print_json, validate_workdir};

pub(crate) fn cmd_ps(args: &[String]) -> ExitCode {
    let mut show_all = false;
    let mut json_mode = false;
    for arg in args {
        match arg.as_str() {
            "-a" | "--all" => show_all = true,
            "--json" => json_mode = true,
            other => {
                eprintln!("Unknown ps argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let mut items = match store.list_reconciled() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Error listing containers: {err}");
            return ExitCode::FAILURE;
        }
    };
    if !show_all {
        items.retain(|m| m.status == "running");
    }
    let gpu = tinbox::gpu::cli_ops::list_gpu_containers(show_all);
    tinbox::shared_vm::cli::print_merged_ps(&items, &gpu, show_all, json_mode)
}

pub(crate) fn cmd_stop(args: &[String]) -> ExitCode {
    let mut timeout_secs = 5u64;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "-t" | "--time" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    eprintln!("Invalid or missing value for -t <sec>");
                    return ExitCode::FAILURE;
                };
                timeout_secs = v;
                i += 1;
            }
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown stop argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox stop [-t <sec>] [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    if let Some(code) = tinbox::shared_vm::cli::try_shared_vm_stop(&query, timeout_secs, json_mode)
    {
        return code;
    }
    if let Some(code) = tinbox::gpu::cli_ops::try_gpu_vm_stop(&query, timeout_secs, json_mode) {
        return code;
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match stop_container(&store, &query, timeout_secs) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error stopping container '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&meta);
    }
    println!("{}", meta.id);
    ExitCode::SUCCESS
}

pub(crate) fn cmd_rm(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-f" | "--force" => force = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown rm argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox rm [-f] [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    if let Some(code) = tinbox::shared_vm::cli::try_shared_vm_rm(&query, force, json_mode) {
        return code;
    }
    if let Some(code) = tinbox::gpu::cli_ops::try_gpu_vm_rm(&query, force, json_mode) {
        return code;
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match remove_container(&store, &query, force) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error removing container '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if json_mode {
        return print_json(&meta);
    }
    println!("{}", meta.id);
    ExitCode::SUCCESS
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ParsedExecArgs {
    pub(super) query: String,
    pub(super) interactive: bool,
    pub(super) tty: bool,
    pub(super) cols: Option<u16>,
    pub(super) rows: Option<u16>,
    pub(super) env: Vec<String>,
    pub(super) workdir: Option<String>,
    pub(super) timeout_ms: u64,
    pub(super) json_mode: bool,
    pub(super) cmd: Vec<String>,
}

pub(super) fn parse_exec_args(args: &[String]) -> Result<ParsedExecArgs, String> {
    let mut parsed = ParsedExecArgs {
        query: String::new(),
        interactive: false,
        tty: false,
        cols: None,
        rows: None,
        env: Vec::new(),
        workdir: None,
        timeout_ms: 8_000,
        json_mode: false,
        cmd: Vec::new(),
    };
    let mut i = 0usize;
    while i < args.len() {
        if !parsed.query.is_empty() {
            if args[i] == "--" {
                parsed.cmd.extend(args[i + 1..].iter().cloned());
            } else {
                parsed.cmd.extend(args[i..].iter().cloned());
            }
            break;
        }
        match args[i].as_str() {
            "-i" | "--interactive" => parsed.interactive = true,
            "-t" | "--tty" => parsed.tty = true,
            "-it" | "-ti" => {
                parsed.interactive = true;
                parsed.tty = true;
            }
            "--json" => parsed.json_mode = true,
            "-e" | "--env" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -e <KEY=VAL>".to_owned());
                };
                if let Some(kv) = parse_env_spec(v)? {
                    parsed.env.push(kv);
                }
                i += 1;
            }
            "-w" | "--workdir" => {
                let Some(v) = args.get(i + 1) else {
                    return Err("Missing value for -w <dir>".to_owned());
                };
                parsed.workdir = Some(validate_workdir(v)?);
                i += 1;
            }
            "--cols" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&c| c >= 1)
                else {
                    return Err("Invalid or missing value for --cols".to_owned());
                };
                parsed.cols = Some(v);
                i += 1;
            }
            "--rows" => {
                let Some(v) = args
                    .get(i + 1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&r| r >= 1)
                else {
                    return Err("Invalid or missing value for --rows".to_owned());
                };
                parsed.rows = Some(v);
                i += 1;
            }
            "--timeout-ms" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --timeout-ms".to_owned());
                };
                parsed.timeout_ms = v;
                i += 1;
            }
            a if !a.starts_with('-') => parsed.query = a.to_owned(),
            other => return Err(format!("Unknown exec argument: {other}")),
        }
        i += 1;
    }

    if parsed.query.is_empty() || parsed.cmd.is_empty() {
        return Err(
            "Usage: tinbox exec [-i] [-t] [-it] [-e KEY=VAL] [-w <dir>] [--json] <id|name> -- <cmd...>"
                .to_owned(),
        );
    }
    Ok(parsed)
}

pub(crate) fn cmd_exec(args: &[String]) -> ExitCode {
    let parsed = match parse_exec_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let exec_args = tinbox::shared_vm::cli::SharedExecArgs {
        query: parsed.query.clone(),
        cmd: parsed.cmd.clone(),
        env: parsed.env.clone(),
        workdir: parsed.workdir.clone(),
        interactive: parsed.interactive,
        tty: parsed.tty,
        cols: parsed.cols,
        rows: parsed.rows,
        json_mode: parsed.json_mode,
    };
    if let Some(code) = tinbox::shared_vm::cli::try_shared_vm_exec(exec_args.clone()) {
        return code;
    }
    if let Some(code) = tinbox::gpu::cli_ops::try_gpu_vm_exec(exec_args) {
        return code;
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let meta = match store.resolve(&parsed.query) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error resolving container '{}': {err}", parsed.query);
            return ExitCode::FAILURE;
        }
    };
    if meta.status != "running" || !meta.pid.is_some_and(is_pid_alive) {
        eprintln!(
            "Error: container '{}' ({}) is not running (status={})",
            meta.name, meta.id, meta.status
        );
        return ExitCode::FAILURE;
    }
    let (Some(host_port), Some(token)) = (meta.exec_host_port, meta.exec_token) else {
        eprintln!(
            "Error: container '{}' ({}) was started without exec agent metadata",
            meta.name, meta.id
        );
        return ExitCode::FAILURE;
    };

    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let opts = ExecOptions {
        host_port,
        token,
        cmd: parsed.cmd,
        env: parsed.env,
        workdir: parsed.workdir,
        interactive: parsed.interactive,
        tty: parsed.tty,
        cols: parsed.cols.unwrap_or(auto_cols),
        rows: parsed.rows.unwrap_or(auto_rows),
        connect_timeout_ms: parsed.timeout_ms,
        stream_stdout: !parsed.json_mode,
    };

    let outcome = match exec_in_container(&opts) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("tinbox exec failed: {err}");
            return ExitCode::FAILURE;
        }
    };
    if parsed.json_mode && print_json(&outcome) == ExitCode::FAILURE {
        return ExitCode::FAILURE;
    }
    if outcome.exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from((outcome.exit_code.clamp(1, 255)) as u8)
    }
}

pub(crate) fn cmd_supervise(args: &[String]) -> ExitCode {
    let Some(id) = args.first() else {
        eprintln!("Usage: tinbox __supervise <id>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    if let Err(err) = run_supervisor(&store, id) {
        eprintln!("Supervisor error for '{id}': {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
