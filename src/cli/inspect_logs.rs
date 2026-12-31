use std::process::ExitCode;

use serde::Serialize;

use tinbox::container::{
    collect_container_stats, is_pid_alive, stream_container_logs, ContainerMeta, ContainerStore,
    StoredBlockVolumeMount, StoredPortForward, StoredVolumeMount,
};
use tinbox::oci::store::{ImageStore, LocalImageRecord};

use super::spec_parse::print_json;

#[derive(Debug, Serialize)]
struct ContainerInspectReport {
    kind: &'static str,
    id: String,
    name: String,
    image: String,
    backend: String,
    status: String,
    running: bool,
    pid: Option<u32>,
    child_pid: Option<u32>,
    cpus: u32,
    memory_mib: u64,
    created_at_unix_ms: u64,
    started_at_unix_ms: Option<u64>,
    finished_at_unix_ms: Option<u64>,
    exit_code: Option<i32>,
    port_forwards: Vec<StoredPortForward>,
    volumes: Vec<StoredVolumeMount>,
    block_volumes: Vec<StoredBlockVolumeMount>,
    env: Vec<String>,
    workdir: Option<String>,
    user: Option<String>,
    auto_remove: bool,
    exec_enabled: bool,
    exec_host_port: Option<u16>,
    enable_net: bool,
    cmd: Vec<String>,
    kernel_path: String,
    erofs_path: String,
    log_path: String,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct ImageInspectReport {
    kind: &'static str,
    #[serde(flatten)]
    image: LocalImageRecord,
}

pub(crate) fn cmd_logs(args: &[String]) -> ExitCode {
    let mut follow = false;
    let mut tail: Option<usize> = None;
    let mut query: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--follow" => follow = true,
            "--tail" => {
                let Some(v) = args.get(i + 1).and_then(|s| s.parse::<usize>().ok()) else {
                    eprintln!("Invalid or missing value for --tail <N>");
                    return ExitCode::FAILURE;
                };
                tail = Some(v);
                i += 1;
            }
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown logs argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox logs [-f|--follow] [--tail <N>] <id|name>");
        return ExitCode::FAILURE;
    };
    if let Some(code) = tinbox::shared_vm::cli::try_shared_vm_logs(&query, tail, follow) {
        return code;
    }
    if let Some(code) = tinbox::gpu::cli_ops::try_gpu_vm_logs(&query, tail, follow) {
        return code;
    }
    let engine_root = ImageStore::default_engine_root();
    let store = ContainerStore::from_engine_root(&engine_root);
    let mut stdout = std::io::stdout().lock();
    if let Err(err) = stream_container_logs(&store, &query, tail, follow, &mut stdout) {
        eprintln!("Error reading container logs: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn build_container_inspect(store: &ContainerStore, m: ContainerMeta) -> ContainerInspectReport {
    let running = m.status == "running" && m.pid.is_some_and(is_pid_alive);
    let volumes = if !m.volumes.is_empty() {
        m.volumes
    } else {
        m.volume.into_iter().collect()
    };
    let log_path = store.log_path(&m.id).to_string_lossy().into_owned();
    ContainerInspectReport {
        kind: "container",
        id: m.id,
        name: m.name,
        image: m.image,
        backend: m.backend,
        status: m.status,
        running,
        pid: m.pid,
        child_pid: m.child_pid,
        cpus: m.cpus,
        memory_mib: m.memory_mib,
        created_at_unix_ms: m.created_at_unix_ms,
        started_at_unix_ms: m.started_at_unix_ms,
        finished_at_unix_ms: m.finished_at_unix_ms,
        exit_code: m.exit_code,
        port_forwards: m.port_forwards,
        volumes,
        block_volumes: m.block_volumes,
        env: m.env,
        workdir: m.workdir,
        user: m.user,
        auto_remove: m.auto_remove,
        exec_enabled: m.exec_host_port.is_some() && m.exec_token.is_some(),
        exec_host_port: m.exec_host_port,
        enable_net: m.enable_net,
        cmd: m.cmd,
        kernel_path: m.kernel_path,
        erofs_path: m.erofs_path,
        log_path,
        error: m.error,
    }
}

pub(crate) fn cmd_inspect(args: &[String]) -> ExitCode {
    let Some(query) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("Usage: tinbox inspect <id|name|image>");
        return ExitCode::FAILURE;
    };
    let engine_root = ImageStore::default_engine_root();
    let ctr_store = ContainerStore::from_engine_root(&engine_root);
    if let Ok(meta) = ctr_store.resolve(query) {
        let rep = build_container_inspect(&ctr_store, meta);
        return print_json(&rep);
    }
    if let Some(code) = tinbox::gpu::cli_ops::try_gpu_vm_inspect(query) {
        return code;
    }

    let img_store = ImageStore::new(engine_root.join(".cache"));
    match img_store.find_image(query) {
        Ok(Some(rec)) => {
            let rep = ImageInspectReport {
                kind: "image",
                image: rec,
            };
            print_json(&rep)
        }
        Ok(None) => {
            eprintln!("No such container or image: '{query}'");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("Error inspecting '{query}': {err}");
            ExitCode::FAILURE
        }
    }
}

fn print_stats_table(snaps: &[tinbox::container::ContainerStatsSnapshot]) {
    println!(
        "{:<14} {:<16} {:<9} {:>10} {:>9} {:>10}  PIDS",
        "CONTAINER ID", "NAME", "BACKEND", "MEM(MiB)", "MEM%", "CPU(ms)"
    );
    for s in snaps {
        let mem_mib = (s.working_set_bytes as f64) / (1024.0 * 1024.0);
        let pids = match (s.pid, s.child_pid) {
            (Some(p), Some(c)) if c != p => format!("{p}/{c}"),
            (Some(p), _) => p.to_string(),
            _ => "-".to_owned(),
        };
        println!(
            "{:<14} {:<16} {:<9} {:>10.2} {:>8.1}% {:>10.1}  {}",
            s.id, s.name, s.backend, mem_mib, s.memory_percent, s.cpu_ms, pids
        );
    }
}

pub(crate) fn cmd_stats(args: &[String]) -> ExitCode {
    let mut no_stream = false;
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--no-stream" => no_stream = true,
            "--json" => json_mode = true,
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown stats argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let engine_root = ImageStore::default_engine_root();
    let ctr_store = ContainerStore::from_engine_root(&engine_root);

    loop {
        let targets = match &query {
            Some(q) => match ctr_store.resolve(q) {
                Ok(m) => vec![m],
                Err(err) => {
                    eprintln!("Error resolving container '{q}': {err}");
                    return ExitCode::FAILURE;
                }
            },
            None => match ctr_store.list_reconciled() {
                Ok(list) => list.into_iter().filter(|m| m.status == "running").collect(),
                Err(err) => {
                    eprintln!("Error listing containers: {err}");
                    return ExitCode::FAILURE;
                }
            },
        };
        let snaps: Vec<_> = targets.iter().map(collect_container_stats).collect();
        if json_mode {
            return print_json(&snaps);
        }
        print_stats_table(&snaps);
        if no_stream {
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
