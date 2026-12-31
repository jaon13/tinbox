use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use tinbox::compose::{
    compose_down, compose_logs, compose_ps, compose_up_with_options, resolve_compose_file,
    sanitize_project_name, ComposeUpOptions,
};
use tinbox::container::ContainerStore;
use tinbox::oci::store::ImageStore;
use tinbox::volume::{VolumeStore, DEFAULT_VOLUME_SIZE_MIB};

use super::spec_parse::print_json;

fn default_compose_project(compose_file: Option<&PathBuf>) -> String {
    if let Some(p) = compose_file {
        if let Ok(abs) = fs::canonicalize(p) {
            if let Some(name) = abs
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
            {
                return sanitize_project_name(name);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(name) = cwd.file_name().and_then(|n| n.to_str()) {
            return sanitize_project_name(name);
        }
    }
    "default".to_owned()
}

pub(crate) fn cmd_compose(args: &[String]) -> ExitCode {
    let mut compose_file: Option<PathBuf> = None;
    let mut project: Option<String> = None;
    let mut profiles: Vec<String> = Vec::new();
    let mut subcmd: Option<String> = None;
    let mut sub_args: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--file" if subcmd.is_none() => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -f <compose.yaml>");
                    return ExitCode::FAILURE;
                };
                compose_file = Some(PathBuf::from(v));
                i += 1;
            }
            "-p" | "--project-name" if subcmd.is_none() => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for -p <project>");
                    return ExitCode::FAILURE;
                };
                project = Some(sanitize_project_name(v));
                i += 1;
            }
            "--profile" if subcmd.is_none() => {
                let Some(v) = args.get(i + 1) else {
                    eprintln!("Missing value for --profile <name>");
                    return ExitCode::FAILURE;
                };
                profiles.push(v.clone());
                i += 1;
            }
            other if subcmd.is_none() && !other.starts_with('-') => {
                subcmd = Some(other.to_owned());
            }
            other => sub_args.push(other.to_owned()),
        }
        i += 1;
    }

    let Some(subcmd) = subcmd else {
        eprintln!(
            "Usage: tinbox compose [-f <file>] [-p <project>] [--profile <name>] <up [-d]|down|ps|logs>"
        );
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let proj = project.unwrap_or_else(|| default_compose_project(compose_file.as_ref()));

    match subcmd.as_str() {
        "up" => {
            let mut detach = false;
            let mut json_mode = false;
            let mut j = 0usize;
            while j < sub_args.len() {
                match sub_args[j].as_str() {
                    "-d" | "--detach" => detach = true,
                    "--json" => json_mode = true,
                    "--profile" => {
                        let Some(v) = sub_args.get(j + 1) else {
                            eprintln!("Missing value for --profile <name>");
                            return ExitCode::FAILURE;
                        };
                        profiles.push(v.clone());
                        j += 1;
                    }
                    other => {
                        eprintln!("Unknown compose up argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                j += 1;
            }
            let file = match resolve_compose_file(compose_file.as_deref()) {
                Ok(f) => f,
                Err(err) => {
                    eprintln!("{err}");
                    return ExitCode::FAILURE;
                }
            };
            let up_opts = ComposeUpOptions { profiles };
            let state = match compose_up_with_options(&engine_root, &file, &proj, &up_opts) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("compose up failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                if print_json(&state) == ExitCode::FAILURE {
                    return ExitCode::FAILURE;
                }
            } else {
                println!(
                    "Started compose project '{}' ({} service(s))",
                    state.project,
                    state.services.len()
                );
                for svc in &state.services {
                    println!(
                        "  + {} -> {} ({}, backend={})",
                        svc.service, svc.container_name, svc.container_id, svc.backend
                    );
                }
            }
            if !detach {
                let mut stdout = std::io::stdout().lock();
                if let Err(err) = compose_logs(&engine_root, &proj, None, None, false, &mut stdout)
                {
                    eprintln!("compose logs error: {err}");
                }
            }
            ExitCode::SUCCESS
        }
        "down" => {
            let json_mode = sub_args.iter().any(|a| a == "--json");
            let state = match compose_down(&engine_root, &proj) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("compose down failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                return print_json(&state);
            }
            println!(
                "Stopped & removed compose project '{}' ({} service(s))",
                state.project,
                state.services.len()
            );
            ExitCode::SUCCESS
        }
        "ps" => {
            let json_mode = sub_args.iter().any(|a| a == "--json");
            let entries = match compose_ps(&engine_root, &proj) {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("compose ps failed: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                return print_json(&entries);
            }
            println!(
                "{:<14} {:<16} {:<14} {:<9} {:<9} PORTS",
                "SERVICE", "NAME", "CONTAINER ID", "BACKEND", "STATUS"
            );
            for e in &entries {
                let ports = if e.ports.is_empty() {
                    "-".to_owned()
                } else {
                    e.ports
                        .iter()
                        .map(|p| format!("{}:{}", p.host_port, p.guest_port))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                println!(
                    "{:<14} {:<16} {:<14} {:<9} {:<9} {}",
                    e.service, e.container_name, e.container_id, e.backend, e.status, ports
                );
            }
            ExitCode::SUCCESS
        }
        "logs" => {
            let mut follow = false;
            let mut tail: Option<usize> = None;
            let mut service: Option<String> = None;
            let mut j = 0usize;
            while j < sub_args.len() {
                match sub_args[j].as_str() {
                    "-f" | "--follow" => follow = true,
                    "--tail" => {
                        let Some(v) = sub_args.get(j + 1).and_then(|s| s.parse::<usize>().ok())
                        else {
                            eprintln!("Invalid or missing value for --tail <N>");
                            return ExitCode::FAILURE;
                        };
                        tail = Some(v);
                        j += 1;
                    }
                    a if !a.starts_with('-') && service.is_none() => service = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown compose logs argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                j += 1;
            }
            let mut stdout = std::io::stdout().lock();
            if let Err(err) = compose_logs(
                &engine_root,
                &proj,
                service.as_deref(),
                tail,
                follow,
                &mut stdout,
            ) {
                eprintln!("compose logs failed: {err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown compose subcommand: {other}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn cmd_volume(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        eprintln!("Usage: tinbox volume <create|ls|rm> [options]");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let vstore = VolumeStore::from_engine_root(&engine_root);
    match sub.as_str() {
        "create" => {
            let mut name: Option<String> = None;
            let mut size_mib = DEFAULT_VOLUME_SIZE_MIB;
            let mut json_mode = false;
            let mut i = 0usize;
            let mut owner: Option<String> = None;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--json" => json_mode = true,
                    "--size" => {
                        let Some(v) = rest.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                            eprintln!("Invalid or missing value for --size <MiB>");
                            return ExitCode::FAILURE;
                        };
                        size_mib = v;
                        i += 1;
                    }
                    "--chown" => {
                        let Some(v) = rest.get(i + 1) else {
                            eprintln!("Missing value for --chown <uid[:gid]>");
                            return ExitCode::FAILURE;
                        };
                        owner = Some(v.clone());
                        i += 1;
                    }
                    a if !a.starts_with('-') && name.is_none() => name = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown volume create argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
                i += 1;
            }
            let Some(name) = name else {
                eprintln!(
                    "Usage: tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>] [--json]"
                );
                return ExitCode::FAILURE;
            };
            let rec = match vstore.create_with_owner(&name, size_mib, owner.as_deref()) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("Error creating volume '{name}': {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                return print_json(&rec);
            }
            println!(
                "Created ext2 volume '{}' ({} MiB) -> {}",
                rec.name, rec.size_mib, rec.path
            );
            ExitCode::SUCCESS
        }
        "ls" | "list" => {
            let json_mode = rest.iter().any(|a| a == "--json");
            let vols = match vstore.list() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("Error listing volumes: {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                return print_json(&vols);
            }
            if vols.is_empty() {
                println!("No named volumes. Run `tinbox volume create <name>` to create one.");
                return ExitCode::SUCCESS;
            }
            println!("{:<24} {:<8} {:>10}  PATH", "NAME", "FS", "SIZE(MiB)");
            for v in &vols {
                println!(
                    "{:<24} {:<8} {:>10}  {}",
                    v.name, v.fs_type, v.size_mib, v.path
                );
            }
            ExitCode::SUCCESS
        }
        "rm" | "remove" => {
            let mut force = false;
            let mut json_mode = false;
            let mut name: Option<String> = None;
            for arg in rest {
                match arg.as_str() {
                    "-f" | "--force" => force = true,
                    "--json" => json_mode = true,
                    a if !a.starts_with('-') && name.is_none() => name = Some(a.to_owned()),
                    other => {
                        eprintln!("Unknown volume rm argument: {other}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let Some(name) = name else {
                eprintln!("Usage: tinbox volume rm [-f] [--json] <name>");
                return ExitCode::FAILURE;
            };
            if !force {
                let cstore = ContainerStore::from_engine_root(&engine_root);
                if let Ok(containers) = cstore.list_reconciled() {
                    if let Some(in_use) = containers.iter().find(|c| {
                        c.status == "running"
                            && c.block_volumes.iter().any(|b| b.volume_name == name)
                    }) {
                        eprintln!(
                            "Error: volume '{name}' is mounted by running container '{}' ({}). Stop it first or pass `-f`.",
                            in_use.name, in_use.id
                        );
                        return ExitCode::FAILURE;
                    }
                }
            }
            let removed = match vstore.remove(&name) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("Error removing volume '{name}': {err}");
                    return ExitCode::FAILURE;
                }
            };
            if json_mode {
                return print_json(&removed);
            }
            println!("Removed volume '{}' ({})", removed.name, removed.path);
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown volume subcommand: {other}");
            eprintln!("Usage: tinbox volume <create|ls|rm> [options]");
            ExitCode::FAILURE
        }
    }
}
