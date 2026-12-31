//! Shared VM container inspection/lifecycle CLI adapters (`ps`, `logs`, `exec`, `stop`, `rm`).

use std::io::Write;
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use tinbox_proto::{ExecSpec, GuestContainerInfo};

use crate::container::ContainerMeta;
use crate::shared_vm::client::SharedVmClient;
use crate::tty::query_console_size;

/// Input options for executing a command in a running shared VM container.
#[derive(Debug, Clone)]
pub struct SharedExecArgs {
    pub query: String,
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub workdir: Option<String>,
    pub interactive: bool,
    pub tty: bool,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub json_mode: bool,
}

fn guest_row_json(c: &GuestContainerInfo, backend: &str) -> serde_json::Value {
    let ports: Vec<serde_json::Value> = c
        .ports
        .iter()
        .map(|p| {
            serde_json::json!({
                "host_port": p.host_port,
                "guest_port": p.container_port,
            })
        })
        .collect();
    let image = if c.image.is_empty() {
        "-"
    } else {
        c.image.as_str()
    };
    serde_json::json!({
        "id": c.id,
        "name": c.name,
        "image": image,
        "backend": backend,
        "status": c.status,
        "pid": c.pid,
        "ip": c.ip,
        "exit_code": c.exit_code,
        "port_forwards": ports,
    })
}

fn print_guest_row(c: &GuestContainerInfo, backend: &str) {
    let pid_str = c.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
    let ports = if c.ports.is_empty() {
        "-".to_owned()
    } else {
        c.ports
            .iter()
            .map(|p| format!("{}:{}", p.host_port, p.container_port))
            .collect::<Vec<_>>()
            .join(",")
    };
    let image = if c.image.is_empty() {
        "-"
    } else {
        c.image.as_str()
    };
    println!(
        "{:<14} {:<16} {:<16} {:<9} {:<9} {:<8} {}",
        c.id, c.name, image, backend, c.status, pid_str, ports
    );
}

/// Prints combined `ps` rows from standalone, Shared VM (only if running), and GPU VM containers.
pub fn print_merged_ps(
    standalone: &[ContainerMeta],
    gpu: &[GuestContainerInfo],
    show_all: bool,
    json_mode: bool,
) -> ExitCode {
    let shared: Vec<GuestContainerInfo> = if SharedVmClient::is_running() {
        SharedVmClient::list_containers()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| show_all || c.status == "running")
            .collect()
    } else {
        Vec::new()
    };

    if json_mode {
        let mut rows: Vec<serde_json::Value> = standalone
            .iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .collect();
        for c in &shared {
            rows.push(guest_row_json(c, "shared"));
        }
        for c in gpu {
            rows.push(guest_row_json(c, "gpu"));
        }
        match serde_json::to_string_pretty(&rows) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("JSON error: {e}");
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }

    println!(
        "{:<14} {:<16} {:<16} {:<9} {:<9} {:<8} PORTS",
        "CONTAINER ID", "NAME", "IMAGE", "BACKEND", "STATUS", "PID"
    );
    for m in standalone {
        let pid_str = m.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let ports = if m.port_forwards.is_empty() {
            "-".to_owned()
        } else {
            m.port_forwards
                .iter()
                .map(|p| format!("{}:{}", p.host_port, p.guest_port))
                .collect::<Vec<_>>()
                .join(",")
        };
        println!(
            "{:<14} {:<16} {:<16} {:<9} {:<9} {:<8} {}",
            m.id, m.name, m.image, m.backend, m.status, pid_str, ports
        );
    }
    for c in &shared {
        print_guest_row(c, "shared");
    }
    for c in gpu {
        print_guest_row(c, "gpu");
    }
    ExitCode::SUCCESS
}

/// Attempts `logs` against the shared VM if running and container exists there.
pub fn try_shared_vm_logs(query: &str, tail: Option<usize>, follow: bool) -> Option<ExitCode> {
    if !SharedVmClient::is_running() {
        return None;
    }
    SharedVmClient::inspect_container(query).ok()?;
    let mut printed_len = 0usize;
    loop {
        match SharedVmClient::get_logs(query, if follow { 0 } else { tail.unwrap_or(0) }) {
            Ok((_, data)) => {
                if !follow {
                    print!("{data}");
                    return Some(ExitCode::SUCCESS);
                }
                if data.len() > printed_len {
                    print!("{}", &data[printed_len..]);
                    if let Err(err) = std::io::stdout().flush() {
                        eprintln!("stdout flush error: {err}");
                    }
                    printed_len = data.len();
                }
            }
            Err(err) => {
                eprintln!("shared VM logs failed: {err}");
                return Some(ExitCode::FAILURE);
            }
        }
        match SharedVmClient::inspect_container(query) {
            Ok(info) if info.status != "running" => return Some(ExitCode::SUCCESS),
            Ok(_) => thread::sleep(Duration::from_millis(120)),
            Err(_) => return Some(ExitCode::SUCCESS),
        }
    }
}

/// Attempts `exec` against the shared VM if running and container exists there.
pub fn try_shared_vm_exec(args: SharedExecArgs) -> Option<ExitCode> {
    if !SharedVmClient::is_running() {
        return None;
    }
    let info = SharedVmClient::inspect_container(&args.query).ok()?;
    let (auto_cols, auto_rows) = query_console_size().unwrap_or((80, 24));
    let spec = ExecSpec {
        container_id: info.id,
        cmd: args.cmd,
        env: args.env,
        workdir: args.workdir,
        user: None,
        tty: args.tty,
        interactive: args.interactive,
        cols: args.cols.unwrap_or(auto_cols),
        rows: args.rows.unwrap_or(auto_rows),
    };
    let outcome = match SharedVmClient::exec_container(&spec, args.interactive, !args.json_mode) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("shared VM exec failed: {err}");
            return Some(ExitCode::FAILURE);
        }
    };
    if args.json_mode {
        println!(
            "{}",
            serde_json::json!({"stdout": outcome.stdout, "exit_code": outcome.exit_code})
        );
    }
    Some(if outcome.exit_code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(outcome.exit_code.clamp(1, 255) as u8)
    })
}

/// Attempts `stop` against the shared VM if running and container exists there.
pub fn try_shared_vm_stop(query: &str, timeout_secs: u64, json_mode: bool) -> Option<ExitCode> {
    if !SharedVmClient::is_running() {
        return None;
    }
    SharedVmClient::inspect_container(query).ok()?;
    match SharedVmClient::stop_container(query, timeout_secs.min(u32::MAX as u64) as u32) {
        Ok(info) => {
            if json_mode {
                if let Ok(s) = serde_json::to_string_pretty(&info) {
                    println!("{s}");
                }
            } else {
                println!("{}", info.id);
            }
            Some(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("shared VM stop failed: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}

/// Attempts `rm` against the shared VM if running and container exists there.
pub fn try_shared_vm_rm(query: &str, force: bool, json_mode: bool) -> Option<ExitCode> {
    if !SharedVmClient::is_running() {
        return None;
    }
    let info = SharedVmClient::inspect_container(query).ok()?;
    match SharedVmClient::remove_container(&info.id, force) {
        Ok(()) => {
            if json_mode {
                println!("{}", serde_json::json!({"id": info.id, "removed": true}));
            } else {
                println!("{}", info.id);
            }
            Some(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("shared VM rm failed: {err}");
            Some(ExitCode::FAILURE)
        }
    }
}
