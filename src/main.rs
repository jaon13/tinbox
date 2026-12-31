//! `tinbox` CLI: `pull`, `images`, `kernel`, and `run` commands for native Windows WHPX
//! and OpenVMM containers.

mod cli;

use std::process::ExitCode;

use tinbox::daemon::{cmd_restart_container, cmd_start_container, run_daemon_cli};
use tinbox::oci::store::ImageStore;

fn print_usage() {
    println!("tinbox - Native Windows WHPX & OpenVMM Container Engine");
    println!();
    println!("Usage:");
    println!("  tinbox pull <image> [--rebuild] [--json]");
    println!("  tinbox search [--registry docker.io|quay.io] [--limit N] [--json] <query>");
    println!("  tinbox login [registry] [-u <user>] [--password-stdin]");
    println!("  tinbox logout [registry]");
    println!("  tinbox mcp [--engine-root <dir>] [--print-config]");
    println!("  tinbox images [--json]");
    println!("  tinbox rmi [-f] [--json] <image>");
    println!("  tinbox build -t <tag> [-f <Dockerfile>] [--build-arg <KEY=VAL>] [--no-cache] [--backend whpx|openvmm] [--net] [--json] <context_dir>");
    println!("  tinbox kernel status [--json]");
    println!("  tinbox kernel set <path> [--backend whpx|openvmm] [--sha256 <hex>] [--json]");
    println!(
        "  tinbox kernel fetch [--manifest <url>] [--profile whpx|openvmm] [--pubkey <hex|path>] [--base-url <url>] [--url <url>] [--sha256 <hex>] [--out <path>] [--allow-unsigned] [--json]"
    );
    println!(
        "  tinbox run <image> [--pull missing|always|never] [--gpu | --gpus all|none] [-i] [-t] [-it] [-d] [--rm] [--restart <policy>] [--name <name>] [-e KEY=VAL] [-w <dir>] [-u <user[:group]>] [--backend whpx|openvmm] [--cpus <N>] [--memory <MiB>] [-v <vol|host_dir>:<guest_dir>] [-p <host_port>:<guest_port>] [--net] [--json] [--timeout-ms <ms>] [-- <cmd...>]"
    );
    println!("  tinbox gpu <status|probe|stop-vm|fetch-kernel|install-service|uninstall-service> [--json]");
    println!("  tinbox volume create <name> [--size <MiB>] [--chown <uid[:gid]>] [--json]");
    println!("  tinbox volume ls [--json]");
    println!("  tinbox volume rm [-f] [--json] <name>");
    println!(
        "  tinbox exec [-i] [-t] [-it] [-e KEY=VAL] [-w <dir>] [--json] <id|name> -- <cmd...>"
    );
    println!("  tinbox ps [-a|--all] [--json]");
    println!("  tinbox inspect <id|name|image>");
    println!("  tinbox stats [--no-stream] [--json] [id|name]");
    println!("  tinbox logs [-f|--follow] [--tail <N>] <id|name>");
    println!("  tinbox start [--json] <id|name>");
    println!("  tinbox stop [-t <sec>] [--json] <id|name>");
    println!("  tinbox restart [-t <sec>] [--json] <id|name>");
    println!("  tinbox rm [-f] [--json] <id|name>");
    println!("  tinbox daemon [--no-api] [--no-restart] [--docker-compat] [--pipe <name>] [--once-ms <ms>]");
    println!("  tinbox compose [-f <file>] [-p <project>] <up [-d]|down|ps|logs>");
    println!(
        "  tinbox snapshot save <image> --out <dir> [--cpus <N>] [--memory <MiB>] [--ready-marker <str>] [--kernel <path>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
    );
    println!(
        "  tinbox snapshot restore <dir> [--keep-inplace] [--send-line <str>] [--openvmm-bin <path>] [--timeout-ms <ms>] [--json]"
    );
    println!("  tinbox vm <status|start|stop|restart> [--json]");
    println!("  tinbox proxy <status|routes|start|stop|init-ca|sync-hosts> [options]");
    println!("  tinbox sandbox <warm|run|ls|rm> [options]");
    println!("  tinbox system <df|prune> [options]");
    println!("  tinbox cp <ctr>:<path> <host_path> | <host_path> <ctr>:<path>");
    println!("  tinbox tag <src> <dst> [--json]");
    println!("  tinbox save -o <file.tar> <image> [--json]");
    println!("  tinbox load -i <file.tar> [--json]");
    println!("  tinbox tui [--dump-frame <cols>x<rows>]");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = args.split_first() else {
        print_usage();
        return ExitCode::SUCCESS;
    };
    match cmd.as_str() {
        "pull" => cli::cmd_pull(rest),
        "search" => tinbox::oci::cli::cmd_search(rest),
        "login" => tinbox::oci::cli::cmd_login(rest),
        "logout" => tinbox::oci::cli::cmd_logout(rest),
        "mcp" => tinbox::mcp::cmd_mcp(rest),
        "images" => cli::cmd_images(rest),
        "rmi" => cli::cmd_rmi(rest),
        "build" => cli::cmd_build(rest),
        "kernel" => cli::cmd_kernel(rest),
        "gpu" => cli::cmd_gpu(rest),
        "run" => cli::cmd_run(rest),
        "exec" => cli::cmd_exec(rest),
        "ps" => cli::cmd_ps(rest),
        "inspect" => cli::cmd_inspect(rest),
        "stats" => cli::cmd_stats(rest),
        "logs" => cli::cmd_logs(rest),
        "start" => cmd_start_container(&ImageStore::default_engine_root(), rest),
        "stop" => cli::cmd_stop(rest),
        "restart" => cmd_restart_container(&ImageStore::default_engine_root(), rest),
        "rm" => cli::cmd_rm(rest),
        "daemon" => run_daemon_cli(&ImageStore::default_engine_root(), rest),
        "compose" => cli::cmd_compose(rest),
        "volume" => cli::cmd_volume(rest),
        "__supervise" => cli::cmd_supervise(rest),
        "__vm-daemon" => tinbox::shared_vm::cli::cmd_vm_daemon(&ImageStore::default_engine_root()),
        "__gpu-service" => cli::cmd_gpu_service(rest),
        "__gpu-service-install" => cli::cmd_gpu_service_install(rest),
        "__gpu-service-uninstall" => cli::cmd_gpu_service_uninstall(),
        "vm" => tinbox::shared_vm::cli::cmd_vm(&ImageStore::default_engine_root(), rest),
        "proxy" => cli::cmd_proxy(rest),
        "sandbox" => cli::cmd_sandbox(rest),
        "system" => cli::cmd_system(rest),
        "cp" => cli::cmd_cp(rest),
        "tag" => cli::cmd_tag(rest),
        "save" => cli::cmd_save(rest),
        "load" => cli::cmd_load(rest),
        "snapshot" => cli::cmd_snapshot(rest),
        "tui" => cli::cmd_tui(rest),
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("Unknown subcommand: {other}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}
