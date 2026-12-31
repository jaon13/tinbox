//! Fast isolated code-execution sandbox runner (`warm_sandbox`, `run_sandbox`).
//!
//! Uses immutable OpenVMM CoW snapshot templates when warmed; otherwise runs an
//! ephemeral `tinbox run --rm` subprocess with strict wall-clock timeout enforcement.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::templates::{
    load_template, now_unix_ms, save_template_meta, template_dir, template_snapshot_dir,
    validate_template_name, SandboxTemplate,
};
use crate::kernel::resolve_kernel_path;
use crate::oci::store::ImageStore;
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotRestoreConfig, SnapshotSaveConfig,
    DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
};
use crate::vmm::VmmBackend;

/// Default execution wall-clock timeout (30 s).
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Minimum permitted wall-clock timeout (500 ms).
pub const MIN_TIMEOUT_MS: u64 = 500;
/// Maximum permitted wall-clock timeout (5 min).
pub const MAX_TIMEOUT_MS: u64 = 300_000;

const MAX_OUTPUT_BYTES: usize = 128 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Network policy for sandbox executions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxNetwork {
    #[default]
    None,
    Nat,
}

impl SandboxNetwork {
    /// Parses `"none"` or `"nat"` (case-insensitive).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "nat" => Ok(Self::Nat),
            other => Err(format!(
                "Invalid sandbox network mode '{other}' (expected: none | nat)"
            )),
        }
    }

    /// Returns canonical lowercase string representation.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Nat => "nat",
        }
    }
}

/// Options for [`run_sandbox`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxRunOptions {
    pub target: String,
    pub network: SandboxNetwork,
    pub timeout_ms: u64,
    pub ro_mounts: Vec<String>,
    pub isolate: bool,
    pub cmd: Vec<String>,
}

impl Default for SandboxRunOptions {
    fn default() -> Self {
        Self {
            target: String::new(),
            network: SandboxNetwork::None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            ro_mounts: Vec::new(),
            isolate: false,
            cmd: Vec::new(),
        }
    }
}

/// Structured result returned by [`run_sandbox`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRunResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub mode: String,
    pub timed_out: bool,
}

/// Clamps a requested timeout to [`MIN_TIMEOUT_MS`]..=[`MAX_TIMEOUT_MS`].
#[must_use]
pub fn clamp_timeout_ms(timeout_ms: u64) -> u64 {
    timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
}

/// Validates a `host:guest` (or `host:guest:ro`) mount spec and returns `(host_path, guest_path)`.
pub fn validate_ro_mount(spec: &str) -> Result<(PathBuf, String), String> {
    let trimmed = spec.trim();
    let without_mode = trimmed.strip_suffix(":ro").unwrap_or(trimmed);
    let (host, guest) = without_mode.rsplit_once(':').ok_or_else(|| {
        format!("Invalid --ro-mount spec '{spec}': expected <host_dir>:<guest_dir>")
    })?;
    if host.is_empty() {
        return Err(format!("Empty host directory in --ro-mount spec '{spec}'"));
    }
    if !guest.starts_with('/')
        || guest == "/"
        || guest.contains('\0')
        || guest.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "Invalid guest mount path '{guest}' in --ro-mount spec '{spec}': must be an absolute non-root Linux path without spaces"
        ));
    }
    Ok((PathBuf::from(host), guest.to_owned()))
}

/// Builds the `tinbox run` argv used for ephemeral sandbox executions.
pub fn build_ephemeral_argv(opts: &SandboxRunOptions) -> Result<Vec<String>, String> {
    let target = opts.target.trim();
    if target.is_empty() {
        return Err("Sandbox target template or image must not be empty".to_owned());
    }
    let timeout_ms = clamp_timeout_ms(opts.timeout_ms);
    let mut argv = vec!["run".to_owned(), "--rm".to_owned()];
    if opts.isolate || opts.network == SandboxNetwork::None {
        argv.push("--isolate".to_owned());
    }
    if opts.network == SandboxNetwork::Nat {
        argv.push("--net".to_owned());
    }
    argv.push("--timeout-ms".to_owned());
    argv.push(timeout_ms.to_string());
    for mount in &opts.ro_mounts {
        let (host, guest) = validate_ro_mount(mount)?;
        argv.push("-v".to_owned());
        argv.push(format!("{}:{guest}", host.display()));
    }
    argv.push(target.to_owned());
    if !opts.cmd.is_empty() {
        argv.push("--".to_owned());
        argv.extend(opts.cmd.iter().cloned());
    }
    Ok(argv)
}

fn truncate_output(bytes: &[u8]) -> String {
    if bytes.len() <= MAX_OUTPUT_BYTES {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let prefix = String::from_utf8_lossy(&bytes[..MAX_OUTPUT_BYTES]);
    format!(
        "{prefix}\n... (truncated {} bytes)",
        bytes.len() - MAX_OUTPUT_BYTES
    )
}

fn spawn_pipe_reader<R: Read + Send + 'static>(mut reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() <= MAX_OUTPUT_BYTES {
                        let remain = (MAX_OUTPUT_BYTES + 1).saturating_sub(buf.len());
                        buf.extend_from_slice(&chunk[..n.min(remain)]);
                    }
                }
            }
        }
        buf
    })
}

pub(crate) fn run_command_with_timeout(
    cmd: &mut Command,
    timeout_ms: u64,
    mode: &str,
) -> Result<SandboxRunResult, String> {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(clamp_timeout_ms(timeout_ms));

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning sandbox subprocess: {e}"))?;

    let stdout_handle = child.stdout.take().map(spawn_pipe_reader);
    let stderr_handle = child.stderr.take().map(spawn_pipe_reader);

    let mut timed_out = false;
    let mut exit_status = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                return Err(format!("Failed polling sandbox subprocess: {err}"));
            }
        }
    }

    if timed_out {
        if let Err(err) = child.kill() {
            eprintln!("Warning: failed to kill timed-out sandbox subprocess: {err}");
        }
        if let Err(err) = child.wait() {
            eprintln!("Warning: failed to wait on killed sandbox subprocess: {err}");
        }
    }

    let stdout_bytes = stdout_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr_bytes = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    Ok(SandboxRunResult {
        exit_code: exit_status.and_then(|s| s.code()),
        stdout: truncate_output(&stdout_bytes),
        stderr: truncate_output(&stderr_bytes),
        duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        mode: mode.to_owned(),
        timed_out,
    })
}

/// Saves a reusable OpenVMM CoW snapshot template under `<engine_root>/.cache/sandboxes/<name>/`.
pub fn warm_sandbox(
    engine_root: &Path,
    image: &str,
    name: &str,
    cpus: u32,
    memory_mib: u64,
    timeout_ms: u64,
) -> Result<SandboxTemplate, String> {
    let valid_name = validate_template_name(name)?;
    if !(1..=64).contains(&cpus) {
        return Err(format!("Invalid --cpus {cpus}: expected 1..=64"));
    }
    if !(64..=65_536).contains(&memory_mib) {
        return Err(format!(
            "Invalid --memory {memory_mib} MiB: expected 64..=65536"
        ));
    }

    let tpl_dir = template_dir(engine_root, &valid_name)?;
    if tpl_dir.exists() {
        return Err(format!(
            "Sandbox template '{valid_name}' already exists. Run `tinbox sandbox rm {valid_name}` first."
        ));
    }
    let snap_dir = template_snapshot_dir(engine_root, &valid_name)?;

    let store = ImageStore::new(engine_root.join(".cache"));
    let rec = store.find_image(image)?.ok_or_else(|| {
        format!("Image '{image}' not found locally. Run `tinbox pull {image}` first.")
    })?;
    let kernel = resolve_kernel_path(engine_root, VmmBackend::OpenVmm, None)?;
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;

    fs::create_dir_all(&tpl_dir).map_err(|e| {
        format!(
            "Failed creating template directory '{}': {e}",
            tpl_dir.display()
        )
    })?;

    let cfg = SnapshotSaveConfig {
        openvmm_bin,
        kernel_path: kernel.path,
        rootfs_erofs_path: PathBuf::from(&rec.erofs_path),
        image_ref: image.to_owned(),
        out_dir: snap_dir.clone(),
        cpus,
        memory_mib,
        ready_marker: DEFAULT_READY_MARKER.to_owned(),
        timeout_ms: clamp_timeout_ms(timeout_ms),
        stream_console: false,
    };

    if let Err(err) = save_openvmm_snapshot(&cfg) {
        if let Err(rm_err) = fs::remove_dir_all(&tpl_dir) {
            eprintln!(
                "Warning: failed removing partial sandbox template '{}': {rm_err}",
                tpl_dir.display()
            );
        }
        return Err(format!(
            "Failed warming sandbox template '{valid_name}': {err}"
        ));
    }

    let tpl = SandboxTemplate {
        name: valid_name,
        image: image.to_owned(),
        cpus,
        memory_mib,
        created_at_ms: now_unix_ms(),
        snapshot_dir: snap_dir.to_string_lossy().into_owned(),
    };
    save_template_meta(engine_root, &tpl)?;
    Ok(tpl)
}

fn run_from_snapshot_template(
    engine_root: &Path,
    tpl: &SandboxTemplate,
    opts: &SandboxRunOptions,
    timeout_ms: u64,
) -> Result<SandboxRunResult, String> {
    let start = Instant::now();
    let openvmm_bin = resolve_openvmm_bin(engine_root, None)?;
    let send_line = if opts.cmd.is_empty() {
        DEFAULT_RESTORE_SEND_LINE.to_owned()
    } else {
        opts.cmd.join(" ")
    };

    let cfg = SnapshotRestoreConfig {
        openvmm_bin,
        snapshot_dir: PathBuf::from(&tpl.snapshot_dir),
        keep_inplace: false,
        send_line,
        timeout_ms,
        stream_console: false,
    };
    let report = restore_openvmm_snapshot(&cfg)?;
    let timed_out = report
        .error
        .as_deref()
        .is_some_and(|e| e.to_ascii_lowercase().contains("timed out"));
    let stderr = report.error.unwrap_or_default();
    Ok(SandboxRunResult {
        exit_code: report.guest_exit_code,
        stdout: truncate_output(report.console_output.as_bytes()),
        stderr: truncate_output(stderr.as_bytes()),
        duration_ms: start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        mode: "snapshot".to_owned(),
        timed_out,
    })
}

/// Runs an isolated ephemeral sandbox command.
///
/// If `opts.target` matches a warmed template under `.cache/sandboxes/<name>/`,
/// restores from its immutable CoW snapshot (`mode = "snapshot"`). Otherwise runs
/// `tinbox run --rm` (`mode = "ephemeral"`) with hard wall-clock timeout enforcement.
pub fn run_sandbox(
    engine_root: &Path,
    opts: &SandboxRunOptions,
) -> Result<SandboxRunResult, String> {
    let target = opts.target.trim();
    if target.is_empty() {
        return Err("Sandbox target template or image must not be empty".to_owned());
    }
    let timeout_ms = clamp_timeout_ms(opts.timeout_ms);

    if validate_template_name(target).is_ok() {
        if let Some(tpl) = load_template(engine_root, target)? {
            return run_from_snapshot_template(engine_root, &tpl, opts, timeout_ms);
        }
    }

    let argv = build_ephemeral_argv(opts)?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed resolving current executable path: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(engine_root).args(&argv);
    run_command_with_timeout(&mut cmd, timeout_ms, "ephemeral")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_timeout_and_parses_network_modes() {
        assert_eq!(clamp_timeout_ms(0), MIN_TIMEOUT_MS);
        assert_eq!(clamp_timeout_ms(100), MIN_TIMEOUT_MS);
        assert_eq!(clamp_timeout_ms(30_000), 30_000);
        assert_eq!(clamp_timeout_ms(999_999), MAX_TIMEOUT_MS);

        assert_eq!(SandboxNetwork::parse("none").unwrap(), SandboxNetwork::None);
        assert_eq!(SandboxNetwork::parse("NAT").unwrap(), SandboxNetwork::Nat);
        assert!(SandboxNetwork::parse("bridge").is_err());
    }

    #[test]
    fn validates_ro_mounts_and_builds_ephemeral_argv() {
        let (h, g) = validate_ro_mount(r"D:\src:/work:ro").unwrap();
        assert_eq!(h, PathBuf::from(r"D:\src"));
        assert_eq!(g, "/work");
        assert!(validate_ro_mount(r"D:\src:/").is_err());
        assert!(validate_ro_mount("badspec").is_err());

        let opts = SandboxRunOptions {
            target: "alpine:latest".to_owned(),
            network: SandboxNetwork::None,
            timeout_ms: 5_000,
            ro_mounts: vec![r"D:\src:/work:ro".to_owned()],
            isolate: false,
            cmd: vec!["sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()],
        };
        let argv = build_ephemeral_argv(&opts).unwrap();
        assert_eq!(
            argv,
            vec![
                "run",
                "--rm",
                "--isolate",
                "--timeout-ms",
                "5000",
                "-v",
                r"D:\src:/work",
                "alpine:latest",
                "--",
                "sh",
                "-c",
                "echo hi",
            ]
        );

        let nat_opts = SandboxRunOptions {
            target: "alpine:latest".to_owned(),
            network: SandboxNetwork::Nat,
            timeout_ms: 100,
            ro_mounts: Vec::new(),
            isolate: false,
            cmd: Vec::new(),
        };
        let nat_argv = build_ephemeral_argv(&nat_opts).unwrap();
        assert!(!nat_argv.iter().any(|a| a == "--isolate"));
        assert!(nat_argv.iter().any(|a| a == "--net"));
        assert!(nat_argv.iter().any(|a| a == "500"));
    }

    #[test]
    fn serializes_sandbox_run_result_json() {
        let res = SandboxRunResult {
            exit_code: Some(0),
            stdout: "hello\n".to_owned(),
            stderr: String::new(),
            duration_ms: 42,
            mode: "ephemeral".to_owned(),
            timed_out: false,
        };
        let v = serde_json::to_value(&res).unwrap();
        assert_eq!(v["exit_code"], 0);
        assert_eq!(v["stdout"], "hello\n");
        assert_eq!(v["duration_ms"], 42);
        assert_eq!(v["mode"], "ephemeral");
        assert_eq!(v["timed_out"], false);
    }

    #[cfg(windows)]
    #[test]
    fn enforces_timeout_and_captures_output() {
        let mut ok_cmd = Command::new("cmd.exe");
        ok_cmd.args(["/C", "echo sandbox-ok"]);
        let ok = run_command_with_timeout(&mut ok_cmd, 5_000, "ephemeral").unwrap();
        assert!(!ok.timed_out);
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.stdout.contains("sandbox-ok"));
        assert_eq!(ok.mode, "ephemeral");

        let mut slow_cmd = Command::new("cmd.exe");
        slow_cmd.args(["/C", "ping -n 10 127.0.0.1 >nul"]);
        let timed = run_command_with_timeout(&mut slow_cmd, MIN_TIMEOUT_MS, "ephemeral").unwrap();
        assert!(timed.timed_out);
        assert_eq!(timed.exit_code, None);
    }
}
