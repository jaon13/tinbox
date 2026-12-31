//! CLI handlers for `tinbox proxy <status|routes|start|stop|init-ca|sync-hosts>`.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tinbox::container::is_pid_alive;
use tinbox::oci::store::ImageStore;
use tinbox::proxy::{
    ca_status, collect_route_table, default_windows_hosts_path, init_ca, load_proxy_state,
    proxy_stop_flag_path, remove_proxy_state, save_proxy_state, sync_hosts_file, ProxyRuntimeState,
    ProxyServer,
};
use tinbox::settings::load_settings;

use super::spec_parse::print_json;

static PROXY_CTRL_C: AtomicBool = AtomicBool::new(false);

type ConsoleCtrlHandlerFn = unsafe extern "system" fn(u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(handler: Option<ConsoleCtrlHandlerFn>, add: i32) -> i32;
}

/// Win32 console control callback invoked by the OS on Ctrl+C / break events.
///
/// # Safety
/// Must only be registered via `SetConsoleCtrlHandler`; performs a single lock-free atomic store.
unsafe extern "system" fn proxy_ctrl_handler(_ctrl_type: u32) -> i32 {
    PROXY_CTRL_C.store(true, Ordering::SeqCst);
    1
}

struct CtrlGuard(bool);

impl CtrlGuard {
    fn install() -> Self {
        PROXY_CTRL_C.store(false, Ordering::SeqCst);
        // SAFETY: `proxy_ctrl_handler` matches Win32 `PHANDLER_ROUTINE` and only writes an atomic.
        Self(unsafe { SetConsoleCtrlHandler(Some(proxy_ctrl_handler), 1) } != 0)
    }
}

impl Drop for CtrlGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Unregistering the exact handler installed in `install()`.
            let _ok = unsafe { SetConsoleCtrlHandler(Some(proxy_ctrl_handler), 0) };
        }
    }
}

struct StateFileGuard<'a>(&'a Path);

impl Drop for StateFileGuard<'_> {
    fn drop(&mut self) {
        remove_proxy_state(self.0);
        let flag = proxy_stop_flag_path(self.0);
        if flag.exists() {
            if let Err(err) = fs::remove_file(&flag) {
                eprintln!(
                    "Warning: failed removing proxy stop flag '{}': {err}",
                    flag.display()
                );
            }
        }
    }
}

fn print_proxy_usage() {
    println!("Usage:");
    println!("  tinbox proxy status [--json]");
    println!("  tinbox proxy routes [--json]");
    println!("  tinbox proxy start [--port <N>]");
    println!("  tinbox proxy stop");
    println!("  tinbox proxy init-ca [--trust] [--json]");
    println!("  tinbox proxy sync-hosts [--apply] [--json]");
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn cmd_proxy_status(engine_root: &Path, args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let cfg = load_settings(engine_root).proxy;
    let state = load_proxy_state(engine_root);
    let running = state.as_ref().is_some_and(|s| is_pid_alive(s.pid));
    let table = collect_route_table(engine_root, &cfg.domain_suffix);
    let ca = ca_status(engine_root);

    if json_mode {
        return print_json(&json!({
            "running": running,
            "pid": if running { state.as_ref().map(|s| s.pid) } else { None },
            "http_port": state.as_ref().filter(|_| running).map_or(cfg.http_port, |s| s.http_port),
            "https_port": cfg.https_port,
            "domain_suffix": cfg.domain_suffix,
            "enabled_in_settings": cfg.enabled,
            "auto_hosts": cfg.auto_hosts,
            "route_count": table.routes.len(),
            "ca": ca,
        }));
    }

    let port = state
        .as_ref()
        .filter(|_| running)
        .map_or(cfg.http_port, |s| s.http_port);
    println!(
        "Proxy: {} (suffix=*.{}, http_port={}, https_port={}, routes={})",
        if running { "running" } else { "stopped" },
        cfg.domain_suffix,
        port,
        cfg.https_port,
        table.routes.len()
    );
    if running {
        if let Some(st) = state {
            println!("  PID: {}", st.pid);
        }
    }
    println!(
        "  CA: {} (trusted={}, cert={})",
        if ca.cert_exists { "present" } else { "missing" },
        ca.trusted,
        ca.cert_path
    );
    ExitCode::SUCCESS
}

fn cmd_proxy_routes(engine_root: &Path, args: &[String]) -> ExitCode {
    let json_mode = args.iter().any(|a| a == "--json");
    let cfg = load_settings(engine_root).proxy;
    let table = collect_route_table(engine_root, &cfg.domain_suffix);
    if json_mode {
        return print_json(&table);
    }
    if table.routes.is_empty() {
        println!("No active *.{} routes.", table.suffix);
        return ExitCode::SUCCESS;
    }
    println!(
        "{:<36} {:<18} {:<10} CONTAINER",
        "HOST", "UPSTREAM", "SOURCE"
    );
    for r in &table.routes {
        println!(
            "{:<36} {:<18} {:<10} {}",
            r.host,
            format!("{}:{}", r.upstream_host, r.upstream_port),
            r.source,
            r.container_name
        );
    }
    ExitCode::SUCCESS
}

fn cmd_proxy_start(engine_root: &Path, args: &[String]) -> ExitCode {
    let cfg = load_settings(engine_root).proxy;
    let mut port = cfg.http_port;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                let Some(val) = args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) else {
                    eprintln!("Invalid or missing value for --port <N>");
                    return ExitCode::FAILURE;
                };
                port = val;
                i += 1;
            }
            "-h" | "--help" => {
                println!("Usage: tinbox proxy start [--port <N>]");
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("Unknown proxy start argument: {other}");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }

    let stop_flag = proxy_stop_flag_path(engine_root);
    if stop_flag.exists() {
        if let Err(err) = fs::remove_file(&stop_flag) {
            eprintln!(
                "Warning: failed clearing proxy stop flag '{}': {err}",
                stop_flag.display()
            );
        }
    }

    let mut server =
        match ProxyServer::start(engine_root.to_path_buf(), port, cfg.domain_suffix.clone()) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::FAILURE;
            }
        };
    let bound_port = server.local_addr().port();
    let state = ProxyRuntimeState {
        pid: std::process::id(),
        http_port: bound_port,
        https_port: cfg.https_port,
        domain_suffix: cfg.domain_suffix.clone(),
        started_at_unix_ms: now_unix_ms(),
    };
    if let Err(err) = save_proxy_state(engine_root, &state) {
        eprintln!("Warning: {err}");
    }

    let _ctrl = CtrlGuard::install();
    let _state_guard = StateFileGuard(engine_root);
    println!(
        "tinbox proxy listening on http://127.0.0.1:{bound_port} (suffix=*.{})",
        cfg.domain_suffix
    );
    println!("Press Ctrl+C or run `tinbox proxy stop` to exit.");

    while !PROXY_CTRL_C.load(Ordering::SeqCst) && !stop_flag.exists() {
        thread::sleep(Duration::from_millis(100));
    }
    server.stop();
    ExitCode::SUCCESS
}

fn cmd_proxy_stop(engine_root: &Path) -> ExitCode {
    let Some(state) = load_proxy_state(engine_root) else {
        println!("No running tinbox proxy state found.");
        return ExitCode::SUCCESS;
    };
    if !is_pid_alive(state.pid) {
        remove_proxy_state(engine_root);
        println!(
            "Proxy state was stale (PID {} not running); cleaned up.",
            state.pid
        );
        return ExitCode::SUCCESS;
    }
    let flag = proxy_stop_flag_path(engine_root);
    if let Some(parent) = flag.parent() {
        if let Err(err) = fs::create_dir_all(parent) {
            eprintln!("Failed creating cache dir: {err}");
            return ExitCode::FAILURE;
        }
    }
    if let Err(err) = fs::write(&flag, b"stop\n") {
        eprintln!(
            "Failed signaling proxy stop flag '{}': {err}",
            flag.display()
        );
        return ExitCode::FAILURE;
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !is_pid_alive(state.pid) {
            remove_proxy_state(engine_root);
            println!("Stopped tinbox proxy (PID {}).", state.pid);
            return ExitCode::SUCCESS;
        }
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!(
        "Signaled proxy PID {} to stop, but it is still running. Press Ctrl+C in its terminal if needed.",
        state.pid
    );
    ExitCode::FAILURE
}

fn cmd_proxy_init_ca(engine_root: &Path, args: &[String]) -> ExitCode {
    let trust = args.iter().any(|a| a == "--trust");
    let json_mode = args.iter().any(|a| a == "--json");
    let cfg = load_settings(engine_root).proxy;
    match init_ca(engine_root, &cfg.domain_suffix, trust) {
        Ok(status) => {
            if json_mode {
                return print_json(&status);
            }
            println!("CA dir: {}", status.ca_dir);
            println!(
                "Certificate: {} (exists={})",
                status.cert_path, status.cert_exists
            );
            println!("Trusted: {}", status.trusted);
            println!("Generator: {}", status.generator);
            println!("Trust command: {}", status.trust_command);
            for note in &status.notes {
                println!("Note: {note}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("CA init failed: {err}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_proxy_sync_hosts(engine_root: &Path, args: &[String]) -> ExitCode {
    let apply = args.iter().any(|a| a == "--apply");
    let json_mode = args.iter().any(|a| a == "--json");
    let cfg = load_settings(engine_root).proxy;
    let table = collect_route_table(engine_root, &cfg.domain_suffix);
    let hosts = table.unique_hosts();
    let hosts_path = default_windows_hosts_path();
    match sync_hosts_file(&hosts_path, &hosts, &cfg.domain_suffix, apply) {
        Ok(res) => {
            if json_mode {
                return print_json(&res);
            }
            println!("Hosts file: {}", res.path);
            println!(
                "Status: {} (changed={}, hosts={})",
                if res.applied { "applied" } else { "preview" },
                res.changed,
                res.hosts.len()
            );
            if !res.preview_block.is_empty() {
                println!("\n{}", res.preview_block);
            }
            if let Some(hint) = &res.error_hint {
                println!("\nHint: {hint}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("Hosts sync failed: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn cmd_proxy(args: &[String]) -> ExitCode {
    let Some((sub, rest)) = args.split_first() else {
        print_proxy_usage();
        return ExitCode::SUCCESS;
    };
    let engine_root = ImageStore::default_engine_root();
    match sub.as_str() {
        "status" => cmd_proxy_status(&engine_root, rest),
        "routes" => cmd_proxy_routes(&engine_root, rest),
        "start" => cmd_proxy_start(&engine_root, rest),
        "stop" => cmd_proxy_stop(&engine_root),
        "init-ca" => cmd_proxy_init_ca(&engine_root, rest),
        "sync-hosts" => cmd_proxy_sync_hosts(&engine_root, rest),
        "-h" | "--help" | "help" => {
            print_proxy_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown proxy subcommand: {other}");
            print_proxy_usage();
            ExitCode::FAILURE
        }
    }
}
