//! CLI handlers for `tinbox daemon`, `tinbox start`, and `tinbox restart`.

use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::container::{is_pid_alive, start_existing_container, stop_container, ContainerStore};
use crate::docker_api::DockerApiServer;
use crate::proxy::ProxyServer;
use crate::restart::RestartWatchdog;
use crate::settings::load_settings;
use crate::win_pipe::{DEFAULT_TINBOX_PIPE, DOCKER_COMPAT_PIPE};

static CTRL_C_REQUESTED: AtomicBool = AtomicBool::new(false);

type ConsoleCtrlHandlerFn = unsafe extern "system" fn(u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<ConsoleCtrlHandlerFn>, add: i32) -> i32;
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    CTRL_C_REQUESTED.store(true, Ordering::SeqCst);
    1
}

struct CtrlHandlerGuard(bool);

impl CtrlHandlerGuard {
    fn install() -> Self {
        CTRL_C_REQUESTED.store(false, Ordering::SeqCst);
        // SAFETY: `console_ctrl_handler` matches Win32 `PHANDLER_ROUTINE` and only writes an atomic.
        Self(unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 1) } != 0)
    }
}

impl Drop for CtrlHandlerGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Unregistering the exact handler installed in `install()`.
            let _ok = unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), 0) };
        }
    }
}

struct DaemonCliArgs {
    no_api: bool,
    no_restart: bool,
    docker_compat: bool,
    pipe_name: String,
    once_ms: Option<u64>,
    show_help: bool,
}

fn parse_daemon_args(args: &[String]) -> Result<DaemonCliArgs, String> {
    let mut parsed = DaemonCliArgs {
        no_api: false,
        no_restart: false,
        docker_compat: false,
        pipe_name: DEFAULT_TINBOX_PIPE.to_owned(),
        once_ms: None,
        show_help: false,
    };
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--no-api" => parsed.no_api = true,
            "--no-restart" => parsed.no_restart = true,
            "--docker-compat" => parsed.docker_compat = true,
            "-h" | "--help" => parsed.show_help = true,
            "--pipe" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("Missing value for --pipe <name>".to_owned());
                };
                parsed.pipe_name = val.clone();
                i += 1;
            }
            "--once-ms" => {
                let Some(val) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) else {
                    return Err("Invalid or missing value for --once-ms <ms>".to_owned());
                };
                parsed.once_ms = Some(val);
                i += 1;
            }
            other => return Err(format!("Unknown daemon argument: {other}")),
        }
        i += 1;
    }
    Ok(parsed)
}

fn print_daemon_usage() {
    println!("Usage: tinbox daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>] [--once-ms <ms>]");
}

fn print_container_result(meta: &crate::container::ContainerMeta, json_mode: bool) -> ExitCode {
    if json_mode {
        match serde_json::to_string_pretty(meta) {
            Ok(s) => println!("{s}"),
            Err(err) => {
                eprintln!("JSON serialization error: {err}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!("{}", meta.id);
    }
    ExitCode::SUCCESS
}

/// Runs the foreground Tinbox engine daemon (Docker Engine API Named Pipe + restart watchdog).
pub fn run_daemon_cli(engine_root: &Path, args: &[String]) -> ExitCode {
    let parsed = match parse_daemon_args(args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("{err}");
            print_daemon_usage();
            return ExitCode::FAILURE;
        }
    };
    if parsed.show_help {
        print_daemon_usage();
        return ExitCode::SUCCESS;
    }

    let _ctrl_guard = CtrlHandlerGuard::install();
    let mut watchdog = (!parsed.no_restart)
        .then(|| RestartWatchdog::start(engine_root.to_path_buf(), Duration::from_secs(2)));

    let mut primary_api = if !parsed.no_api {
        match DockerApiServer::start(engine_root.to_path_buf(), parsed.pipe_name.clone()) {
            Ok(srv) => Some(srv),
            Err(err) => {
                eprintln!("Failed to start Docker API server: {err}");
                if let Some(mut wd) = watchdog.take() {
                    wd.stop();
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let mut compat_api = if parsed.docker_compat && parsed.pipe_name != DOCKER_COMPAT_PIPE {
        match DockerApiServer::start(engine_root.to_path_buf(), DOCKER_COMPAT_PIPE.to_owned()) {
            Ok(srv) => Some(srv),
            Err(err) => {
                eprintln!("Failed to start Docker-compatible pipe ({DOCKER_COMPAT_PIPE}): {err}");
                if let Some(mut api) = primary_api.take() {
                    api.stop();
                }
                if let Some(mut wd) = watchdog.take() {
                    wd.stop();
                }
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };

    let settings = load_settings(engine_root);
    let mut proxy_srv = if settings.proxy.enabled {
        match ProxyServer::start(
            engine_root.to_path_buf(),
            settings.proxy.http_port,
            settings.proxy.domain_suffix.clone(),
        ) {
            Ok(srv) => Some(srv),
            Err(err) => {
                eprintln!("Warning: failed to start local reverse proxy: {err}");
                None
            }
        }
    } else {
        None
    };

    println!(
        "tinbox daemon running (api={}, docker_compat={}, watchdog={}, proxy={})",
        primary_api
            .as_ref()
            .map_or("disabled", DockerApiServer::pipe_path),
        compat_api
            .as_ref()
            .map_or("disabled", DockerApiServer::pipe_path),
        if watchdog.is_some() {
            "active"
        } else {
            "disabled"
        },
        proxy_srv
            .as_ref()
            .map_or_else(|| "disabled".to_owned(), |s| s.local_addr().to_string())
    );

    let deadline = parsed
        .once_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    while !CTRL_C_REQUESTED.load(Ordering::SeqCst) {
        if deadline.is_some_and(|end| Instant::now() >= end) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    if let Some(mut px) = proxy_srv.take() {
        px.stop();
    }

    if let Some(mut c) = compat_api.take() {
        c.stop();
    }
    if let Some(mut p) = primary_api.take() {
        p.stop();
    }
    if let Some(mut w) = watchdog.take() {
        w.stop();
    }
    ExitCode::SUCCESS
}

/// CLI handler for `tinbox start [--json] <id|name>`.
pub fn cmd_start_container(engine_root: &Path, args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut query: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox start [--json] <id|name>");
                return ExitCode::SUCCESS;
            }
            a if !a.starts_with('-') && query.is_none() => query = Some(a.to_owned()),
            other => {
                eprintln!("Unknown start argument: {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox start [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    let store = ContainerStore::from_engine_root(engine_root);
    match start_existing_container(&store, &query, false) {
        Ok(meta) => print_container_result(&meta, json_mode),
        Err(err) => {
            eprintln!("Error starting container '{query}': {err}");
            ExitCode::FAILURE
        }
    }
}

/// CLI handler for `tinbox restart [-t <sec>] [--json] <id|name>`.
pub fn cmd_restart_container(engine_root: &Path, args: &[String]) -> ExitCode {
    let mut json_mode = false;
    let mut timeout_secs: u64 = 5;
    let mut query: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_mode = true,
            "-h" | "--help" => {
                println!("Usage: tinbox restart [-t <sec>] [--json] <id|name>");
                return ExitCode::SUCCESS;
            }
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
                eprintln!("Unknown restart argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    let Some(query) = query else {
        eprintln!("Usage: tinbox restart [-t <sec>] [--json] <id|name>");
        return ExitCode::FAILURE;
    };
    let store = ContainerStore::from_engine_root(engine_root);
    let existing = match store.resolve(&query) {
        Ok(m) => m,
        Err(err) => {
            eprintln!("Error resolving container '{query}': {err}");
            return ExitCode::FAILURE;
        }
    };
    if existing.status == "running" && existing.pid.is_some_and(is_pid_alive) {
        if let Err(err) = stop_container(&store, &existing.id, timeout_secs) {
            eprintln!("Error stopping container '{query}' during restart: {err}");
            return ExitCode::FAILURE;
        }
    }
    match start_existing_container(&store, &existing.id, false) {
        Ok(meta) => print_container_result(&meta, json_mode),
        Err(err) => {
            eprintln!("Error starting container '{query}' during restart: {err}");
            ExitCode::FAILURE
        }
    }
}
