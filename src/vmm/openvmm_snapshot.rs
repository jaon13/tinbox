//! Non-interactive OpenVMM `v0.6.0` snapshot save & restore orchestration via `--rpc` (`ttrpc`).
//!
//! Uses only snapshot-capable OpenVMM devices (16550 COM1 serial over `AF_UNIX` +
//! VMBus `StorVsp` `SCSIDisk` for read-only EROFS rootfs). Keeps saved snapshot directories
//! immutable by cloning `manifest.bin`, `state.bin`, and `memory.bin` into a temporary
//! scratch directory before each restore (unless `--keep-inplace` is explicitly requested).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::oci::base64::encode_url_nopad;
use crate::oci::pull::sha256_hex_file;
use crate::vmm::openvmm_rpc::{
    DiskType, GuestPowerActionsConfig, OpenVmmRpcClient, RecvError, ScsiDiskConfig,
    SerialPortConfig, UnixListener, UnixStream, VmConfigProto,
};
use crate::vmm::runner::parse_guest_exit_code;

/// Default marker emitted by the guest shell when ready to be paused and snapshotted.
pub const DEFAULT_READY_MARKER: &str = "[WHPX-SNAP-READY]";
/// Default wake line sent over COM1 immediately after `RestoreVM`.
pub const DEFAULT_RESTORE_SEND_LINE: &str = "whpx-restore-ok";
/// Marker emitted by the guest shell after waking from `read LINE` post-restore.
pub const RESTORE_OK_MARKER: &str = "[WHPX-RESTORE-OK]";
/// Metadata file written inside every saved snapshot directory.
pub const SNAPSHOT_META_FILENAME: &str = "whpx_snapshot_meta.json";

static SNAP_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Configuration for [`save_openvmm_snapshot`].
#[derive(Debug, Clone)]
pub struct SnapshotSaveConfig {
    pub openvmm_bin: PathBuf,
    pub kernel_path: PathBuf,
    pub rootfs_erofs_path: PathBuf,
    pub image_ref: String,
    pub out_dir: PathBuf,
    pub cpus: u32,
    pub memory_mib: u64,
    pub ready_marker: String,
    pub timeout_ms: u64,
    pub stream_console: bool,
}

/// Configuration for [`restore_openvmm_snapshot`].
#[derive(Debug, Clone)]
pub struct SnapshotRestoreConfig {
    pub openvmm_bin: PathBuf,
    pub snapshot_dir: PathBuf,
    pub keep_inplace: bool,
    pub send_line: String,
    pub timeout_ms: u64,
    pub stream_console: bool,
}

/// Persistent metadata stored in `<snapshot_dir>/whpx_snapshot_meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMetadata {
    pub schema_version: u32,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub kernel_path: String,
    pub disk_path: String,
    pub disk_format: String,
    pub cmdline: String,
    pub ready_marker: String,
    pub created_at_utc: String,
    pub save_ms: f64,
    pub boot_to_ready_ms: f64,
    pub state_bytes: u64,
    pub manifest_bytes: u64,
    pub memory_bytes: u64,
    pub memory_sha256: String,
}

/// Structured result returned by [`save_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotSaveReport {
    pub succeeded: bool,
    pub snapshot_dir: String,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_format: String,
    pub disk_path: String,
    pub ready_marker: String,
    pub created_at_utc: String,
    pub rpc_connect_ms: f64,
    pub create_vm_ms: f64,
    pub boot_to_ready_ms: f64,
    pub pause_vm_ms: f64,
    pub save_ms: f64,
    pub teardown_ms: f64,
    pub total_wall_ms: f64,
    pub state_bytes: u64,
    pub manifest_bytes: u64,
    pub memory_bytes: u64,
    pub memory_sha256: String,
    pub console_output: String,
}

/// Structured timing breakdown for [`restore_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRestoreTimingsMs {
    pub clone_ms: f64,
    pub rpc_connect_ms: f64,
    pub restore_vm_ms: f64,
    pub first_post_restore_tx_ms: f64,
    pub total_wall_ms: f64,
}

/// Structured result returned by [`restore_openvmm_snapshot`].
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRestoreReport {
    pub succeeded: bool,
    pub snapshot_dir: String,
    pub snapshot_id: String,
    pub image_ref: String,
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_format: String,
    pub keep_inplace: bool,
    pub restore_ok_observed: bool,
    pub guest_exit_code: Option<i32>,
    pub openvmm_exit_code: Option<i32>,
    pub template_memory_sha256_before: String,
    pub template_memory_sha256_after: String,
    pub template_memory_sha256_unchanged: bool,
    pub clone_ms: f64,
    pub rpc_connect_ms: f64,
    pub restore_vm_ms: f64,
    pub first_post_restore_tx_ms: f64,
    pub total_wall_ms: f64,
    pub timings_ms: SnapshotRestoreTimingsMs,
    pub console_output: String,
    pub error: Option<String>,
}

/// Formats the current system time as an ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_iso8601(secs)
}

fn format_unix_secs_iso8601(total_secs: u64) -> String {
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Computes Microsoft VHD1 CHS disk geometry for a given total 512-byte sector count.
fn vhd1_chs_geometry(total_sectors: u64) -> (u16, u8, u8) {
    let sectors = total_sectors.min(65_535 * 16 * 255);
    let (sectors_per_track, heads, cylinder_times_heads) = if sectors >= 65_535 * 16 * 63 {
        let spt = 255u64;
        let h = 16u64;
        (spt, h, sectors / spt)
    } else {
        let mut spt = 17u64;
        let mut cth = sectors / spt;
        let mut h = cth.div_ceil(1_024);
        if h < 4 {
            h = 4;
        }
        if cth >= (h * 1_024) || h > 16 {
            spt = 31;
            h = 16;
            cth = sectors / spt;
        }
        if cth >= (h * 1_024) {
            spt = 63;
            h = 16;
            cth = sectors / spt;
        }
        (spt, h, cth)
    };
    let cylinders = (cylinder_times_heads / heads).clamp(1, 65_535) as u16;
    (cylinders, heads as u8, sectors_per_track as u8)
}

/// Builds a 512-byte Microsoft Fixed VHD1 footer (`conectix`) for a raw disk of `raw_size` bytes.
#[must_use]
pub fn build_fixed_vhd1_footer(raw_size: u64) -> [u8; 512] {
    let padded_size = raw_size.div_ceil(512) * 512;
    let sectors = (padded_size / 512).max(1);
    let (cylinders, heads, spt) = vhd1_chs_geometry(sectors);

    let mut footer = [0u8; 512];
    footer[0..8].copy_from_slice(b"conectix");
    footer[8..12].copy_from_slice(&0x0000_0002u32.to_be_bytes());
    footer[12..16].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    footer[16..24].copy_from_slice(&u64::MAX.to_be_bytes());
    footer[28..32].copy_from_slice(b"whpx");
    footer[32..36].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    footer[36..40].copy_from_slice(b"Wi2k");
    footer[40..48].copy_from_slice(&padded_size.to_be_bytes());
    footer[48..56].copy_from_slice(&padded_size.to_be_bytes());
    footer[56..58].copy_from_slice(&cylinders.to_be_bytes());
    footer[58] = heads;
    footer[59] = spt;
    footer[60..64].copy_from_slice(&2u32.to_be_bytes()); // DiskType = Fixed (2)

    // Deterministic non-zero 16-byte Unique ID derived from disk size.
    footer[68..76].copy_from_slice(&padded_size.to_be_bytes());
    footer[76..84].copy_from_slice(b"WHPXERO1");

    let sum: u32 = footer.iter().map(|&b| u32::from(b)).sum();
    let checksum = !sum;
    footer[64..68].copy_from_slice(&checksum.to_be_bytes());
    footer
}

/// Wraps a raw `.erofs` image with a pure-Rust 512-byte Fixed VHD1 footer at `dst_vhd`.
pub fn write_fixed_vhd1_from_raw(src_raw: &Path, dst_vhd: &Path) -> Result<u64, String> {
    let mut src = File::open(src_raw)
        .map_err(|e| format!("Failed to open raw disk '{}': {e}", src_raw.display()))?;
    let mut dst = File::create(dst_vhd)
        .map_err(|e| format!("Failed to create VHD1 '{}': {e}", dst_vhd.display()))?;

    let mut total = 0u64;
    let mut buf = [0u8; 65_536];
    loop {
        let n = src
            .read(&mut buf)
            .map_err(|e| format!("Failed reading '{}': {e}", src_raw.display()))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .map_err(|e| format!("Failed writing '{}': {e}", dst_vhd.display()))?;
        total += n as u64;
    }

    let rem = (total % 512) as usize;
    if rem != 0 {
        let pad = [0u8; 512];
        dst.write_all(&pad[..512 - rem])
            .map_err(|e| format!("Failed padding '{}': {e}", dst_vhd.display()))?;
        total += (512 - rem) as u64;
    }

    let footer = build_fixed_vhd1_footer(total);
    dst.write_all(&footer)
        .map_err(|e| format!("Failed writing VHD1 footer to '{}': {e}", dst_vhd.display()))?;
    dst.flush()
        .map_err(|e| format!("Failed flushing '{}': {e}", dst_vhd.display()))?;
    Ok(total + 512)
}

/// Builds the snapshot-compatible kernel command line (`ttyS0` + VMBus SCSI `/dev/sda`).
#[must_use]
pub fn build_snapshot_cmdline(ready_marker: &str) -> String {
    let script = format!("echo '{ready_marker}'; read LINE; echo '{RESTORE_OK_MARKER}' \"$LINE\"");
    let encoded = encode_url_nopad(script.as_bytes());
    format!(
        "console=ttyS0 root=/dev/sda ro rootfstype=erofs init=/sbin/whpx-ctr-init quiet reboot=a panic=1 whpx.sh={encoded}"
    )
}

fn next_temp_id() -> (u32, u64) {
    (
        std::process::id(),
        SNAP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed),
    )
}

fn remove_file_quiet(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_file(path) {
            eprintln!(
                "Warning: failed to remove temporary file '{}': {err}",
                path.display()
            );
        }
    }
}

fn remove_dir_quiet(path: &Path) {
    if path.exists() {
        if let Err(err) = fs::remove_dir_all(path) {
            eprintln!(
                "Warning: failed to remove temporary directory '{}': {err}",
                path.display()
            );
        }
    }
}

/// RAII cleanup guard for temporary files created during snapshot operations.
struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            remove_file_quiet(&self.path);
        }
    }
}

/// RAII cleanup guard for temporary directories created during snapshot restores.
struct TempDirGuard {
    path: PathBuf,
    active: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.active {
            remove_dir_quiet(&self.path);
        }
    }
}

// ---------------------------------------------------------------------------
// Bidirectional COM1 AF_UNIX Serial Relay
// ---------------------------------------------------------------------------

struct RelayState {
    buf: Vec<u8>,
    eof: bool,
    stream: Option<Arc<UnixStream>>,
    error: Option<String>,
}

struct Com1Relay {
    state: Arc<(Mutex<RelayState>, Condvar)>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    sock_path: PathBuf,
}

impl Com1Relay {
    fn start(
        sock_path: PathBuf,
        accept_timeout: Duration,
        stream_console: bool,
    ) -> Result<Self, String> {
        let listener = UnixListener::bind(&sock_path)?;
        let state = Arc::new((
            Mutex::new(RelayState {
                buf: Vec::with_capacity(4096),
                eof: false,
                stream: None,
                error: None,
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));

        let st_clone = Arc::clone(&state);
        let stop_clone = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            relay_worker(
                listener,
                st_clone,
                stop_clone,
                accept_timeout,
                stream_console,
            );
        });

        Ok(Self {
            state,
            stop,
            handle: Some(handle),
            sock_path,
        })
    }

    fn socket_path(&self) -> &Path {
        &self.sock_path
    }

    fn wait_for_substring(&self, needle: &str, timeout: Duration) -> Result<bool, String> {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.state;
        let mut guard = lock
            .lock()
            .map_err(|_| "COM1 relay state lock poisoned".to_owned())?;
        loop {
            let text = String::from_utf8_lossy(&guard.buf);
            if text.contains(needle) {
                return Ok(true);
            }
            if let Some(err) = &guard.error {
                return Err(err.clone());
            }
            if guard.eof {
                return Ok(false);
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(false);
            };
            let (new_guard, _) = cvar
                .wait_timeout(guard, rem.min(Duration::from_millis(50)))
                .map_err(|_| "COM1 relay wait lock poisoned".to_owned())?;
            guard = new_guard;
        }
    }

    fn send_line(&self, line: &str, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.state;
        let stream = {
            let mut guard = lock
                .lock()
                .map_err(|_| "COM1 relay lock poisoned".to_owned())?;
            loop {
                if let Some(s) = &guard.stream {
                    break Arc::clone(s);
                }
                if let Some(err) = &guard.error {
                    return Err(err.clone());
                }
                if guard.eof {
                    return Err("COM1 relay closed before OpenVMM connected".to_owned());
                }
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err("Timed out waiting for OpenVMM COM1 connection".to_owned());
                };
                let (new_guard, _) = cvar
                    .wait_timeout(guard, rem.min(Duration::from_millis(25)))
                    .map_err(|_| "COM1 relay wait lock poisoned".to_owned())?;
                guard = new_guard;
            }
        };
        let payload = format!("{line}\n");
        stream.write_all(payload.as_bytes())
    }

    fn finish(mut self) -> String {
        self.stop_inner();
        let (lock, _) = &*self.state;
        match lock.lock() {
            Ok(guard) => String::from_utf8_lossy(&guard.buf).into_owned(),
            Err(_) => String::new(),
        }
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let (lock, cvar) = &*self.state;
        if let Ok(guard) = lock.lock() {
            if let Some(s) = &guard.stream {
                s.shutdown();
            }
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("Warning: COM1 relay thread terminated abnormally");
            }
        }
        remove_file_quiet(&self.sock_path);
    }
}

impl Drop for Com1Relay {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

fn relay_worker(
    listener: UnixListener,
    state: Arc<(Mutex<RelayState>, Condvar)>,
    stop: Arc<AtomicBool>,
    accept_timeout: Duration,
    stream_console: bool,
) {
    let deadline = Instant::now() + accept_timeout;
    let stream = loop {
        if stop.load(Ordering::SeqCst) {
            mark_relay_eof(&state, None);
            return;
        }
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            mark_relay_eof(
                &state,
                Some("Timed out waiting for OpenVMM to connect to COM1 socket".to_owned()),
            );
            return;
        };
        match listener.accept_timeout(rem.min(Duration::from_millis(50))) {
            Ok(Some(s)) => break Arc::new(s),
            Ok(None) => continue,
            Err(err) => {
                mark_relay_eof(&state, Some(err));
                return;
            }
        }
    };

    if let Err(err) = stream.set_read_timeout(Some(Duration::from_millis(50))) {
        mark_relay_eof(&state, Some(err));
        return;
    }

    let (lock, cvar) = &*state;
    if let Ok(mut guard) = lock.lock() {
        guard.stream = Some(Arc::clone(&stream));
        cvar.notify_all();
    }

    let mut chunk = [0u8; 4096];
    while !stop.load(Ordering::SeqCst) {
        match stream.recv_chunk(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if stream_console {
                    let text = String::from_utf8_lossy(&chunk[..n]);
                    print!("{text}");
                    if let Err(err) = std::io::stdout().flush() {
                        eprintln!("Warning: stdout flush failed: {err}");
                    }
                }
                if let Ok(mut guard) = lock.lock() {
                    guard.buf.extend_from_slice(&chunk[..n]);
                    cvar.notify_all();
                }
            }
            Err(RecvError::TimedOut) => continue,
            Err(RecvError::Wsa(_)) => break,
        }
    }
    mark_relay_eof(&state, None);
}

fn mark_relay_eof(state: &Arc<(Mutex<RelayState>, Condvar)>, error: Option<String>) {
    let (lock, cvar) = &**state;
    if let Ok(mut guard) = lock.lock() {
        guard.eof = true;
        if guard.error.is_none() {
            guard.error = error;
        }
        cvar.notify_all();
    }
}

// ---------------------------------------------------------------------------
// OpenVMM RPC Server Child Process Guard
// ---------------------------------------------------------------------------

struct OpenVmmRpcProcess {
    child: Child,
    log_path: PathBuf,
    exited_code: Option<i32>,
}

impl OpenVmmRpcProcess {
    fn spawn_and_connect(
        openvmm_bin: &Path,
        rpc_sock: &Path,
        log_path: PathBuf,
        timeout: Duration,
    ) -> Result<(Self, OpenVmmRpcClient), String> {
        remove_file_quiet(rpc_sock);
        let rpc_arg = format!("path={},transport=ttrpc", rpc_sock.to_string_lossy());
        let mut cmd = Command::new(openvmm_bin);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .args([
                "--hypervisor",
                "whp",
                "--hv",
                "--single-process",
                "--rpc",
                &rpc_arg,
                "--log-file",
                &log_path.to_string_lossy(),
            ])
            .env("OPENVMM_LOG", "error")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                format!(
                    "Failed to spawn OpenVMM RPC server '{}': {e}",
                    openvmm_bin.display()
                )
            })?;

        // OpenVMM closes stdout (`pal::close_stdout`) as soon as the RPC listener is ready.
        let stdout_closed = Arc::new(AtomicBool::new(false));
        let stdout_thread = child.stdout.take().map(|mut out| {
            let flag = Arc::clone(&stdout_closed);
            thread::spawn(move || {
                let mut sink = [0u8; 256];
                while matches!(out.read(&mut sink), Ok(n) if n > 0) {}
                flag.store(true, Ordering::SeqCst);
            })
        });

        let mut proc = Self {
            child,
            log_path,
            exited_code: None,
        };

        let deadline = Instant::now() + timeout;
        while !stdout_closed.load(Ordering::SeqCst) {
            if let Some(status) = proc
                .child
                .try_wait()
                .map_err(|e| format!("Failed polling openvmm.exe startup: {e}"))?
            {
                proc.exited_code = status.code();
                let tail = proc.read_log_tail();
                return Err(format!(
                    "openvmm.exe exited prematurely during RPC startup ({:?}): {tail}",
                    status.code()
                ));
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for openvmm.exe RPC readiness ({}ms)",
                    timeout.as_millis()
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }

        if let Some(h) = stdout_thread {
            if h.join().is_err() {
                eprintln!("Warning: openvmm stdout watcher thread failed");
            }
        }

        let rem = deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::from_millis(500));
        let client = OpenVmmRpcClient::connect(rpc_sock, rem).map_err(|e| {
            let tail = proc.read_log_tail();
            if tail.is_empty() {
                e
            } else {
                format!("{e} (openvmm log: {tail})")
            }
        })?;
        Ok((proc, client))
    }

    fn wait_exit_bounded(&mut self, timeout: Duration) -> Option<i32> {
        if self.exited_code.is_some() {
            return self.exited_code;
        }
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.exited_code = status.code();
                    return self.exited_code;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
    }

    fn terminate_and_wait(&mut self) -> Option<i32> {
        if let Some(code) = self.wait_exit_bounded(Duration::from_millis(300)) {
            return Some(code);
        }
        if let Err(err) = self.child.kill() {
            if self.child.try_wait().ok().flatten().is_none() {
                eprintln!("Warning: failed to kill openvmm.exe: {err}");
            }
        }
        self.exited_code = self.child.wait().ok().and_then(|s| s.code());
        self.exited_code
    }

    fn read_log_tail(&self) -> String {
        fs::read_to_string(&self.log_path)
            .map(|content| {
                content
                    .lines()
                    .rev()
                    .take(5)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default()
    }
}

impl Drop for OpenVmmRpcProcess {
    fn drop(&mut self) {
        if self.exited_code.is_none() {
            let _code = self.terminate_and_wait();
        }
        remove_file_quiet(&self.log_path);
    }
}

fn build_vm_config(
    memory_mib: u64,
    backing_file: Option<&Path>,
    cpus: u32,
    disk_path: &Path,
    disk_type: DiskType,
    com1_sock: &Path,
    kernel_path: &Path,
    cmdline: &str,
) -> VmConfigProto {
    VmConfigProto {
        memory_mb: memory_mib,
        backing_file_path: backing_file.map(|p| p.to_string_lossy().into_owned()),
        processor_count: cpus,
        scsi_disks: vec![ScsiDiskConfig {
            controller: 0,
            lun: 0,
            host_path: disk_path.to_string_lossy().into_owned(),
            disk_type,
            read_only: true,
        }],
        consomme_nics: Vec::new(),
        serial_ports: vec![SerialPortConfig {
            port: 0,
            socket_path: com1_sock.to_string_lossy().into_owned(),
            connect: true,
        }],
        kernel_path: kernel_path.to_string_lossy().into_owned(),
        initrd_path: String::new(),
        kernel_cmdline: cmdline.to_owned(),
        guest_power_actions: Some(GuestPowerActionsConfig::default()),
    }
}

fn validate_save_config(cfg: &SnapshotSaveConfig) -> Result<PathBuf, String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    if !cfg.kernel_path.is_file() {
        return Err(format!(
            "OpenVMM kernel '{}' not found",
            cfg.kernel_path.display()
        ));
    }
    if !cfg.rootfs_erofs_path.is_file() {
        return Err(format!(
            "EROFS rootfs '{}' not found",
            cfg.rootfs_erofs_path.display()
        ));
    }
    if cfg.cpus == 0 || cfg.cpus > 64 {
        return Err(format!("Invalid --cpus {}: expected 1..=64", cfg.cpus));
    }
    if cfg.memory_mib < 64 || cfg.memory_mib > 65_536 {
        return Err(format!(
            "Invalid --memory {} MiB: expected 64..=65536",
            cfg.memory_mib
        ));
    }
    if cfg.ready_marker.is_empty() || cfg.ready_marker.contains('\'') {
        return Err("Invalid --ready-marker: must be non-empty without single quotes".to_owned());
    }
    if cfg.out_dir.exists() {
        return Err(format!(
            "Snapshot output directory '{}' already exists (OpenVMM SaveVM requires a fresh path)",
            cfg.out_dir.display()
        ));
    }
    let abs_out = if cfg.out_dir.is_absolute() {
        cfg.out_dir.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed resolving current directory: {e}"))?
            .join(&cfg.out_dir)
    };
    let parent = abs_out.parent().ok_or_else(|| {
        format!(
            "Snapshot output directory '{}' has no parent directory",
            abs_out.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "Failed creating parent directory '{}': {e}",
            parent.display()
        )
    })?;
    Ok(abs_out)
}

fn teardown_rpc_cleanly(
    mut client: OpenVmmRpcClient,
    proc: &mut OpenVmmRpcProcess,
    timeout_ms: u64,
) {
    let rpc_to = timeout_ms.min(5_000);
    if let Err(err) = client.teardown_vm(rpc_to) {
        if proc.wait_exit_bounded(Duration::from_millis(50)).is_none() {
            eprintln!("Warning: OpenVMM TeardownVM failed: {err}");
        }
    }
    if let Err(err) = client.quit(rpc_to) {
        if proc.wait_exit_bounded(Duration::from_millis(50)).is_none() {
            eprintln!("Warning: OpenVMM Quit failed: {err}");
        }
    }
    drop(client);
    let _code = proc.terminate_and_wait();
}

/// Boots an OpenVMM container via `--rpc`, pauses on `ready_marker`, saves a snapshot,
/// writes `whpx_snapshot_meta.json`, and cleans up all temporary files and processes.
pub fn save_openvmm_snapshot(cfg: &SnapshotSaveConfig) -> Result<SnapshotSaveReport, String> {
    let t_wall = Instant::now();
    let abs_out = validate_save_config(cfg)?;
    let out_parent = abs_out
        .parent()
        .ok_or_else(|| "Snapshot output directory has no parent".to_owned())?;

    let (pid, seq) = next_temp_id();
    let temp_dir = std::env::temp_dir();
    // Place RAM backing file on the SAME filesystem as `--out`, outside `--out`,
    // because OpenVMM hard-links it into `<out>/memory.bin`.
    let ram_guard = TempFileGuard::new(out_parent.join(format!(".whpx_ram_{pid}_{seq}.bin")));
    let rpc_sock_guard = TempFileGuard::new(temp_dir.join(format!("whpx_rpc_{pid}_{seq}.sock")));
    let com1_sock_path = temp_dir.join(format!("whpx_com1_{pid}_{seq}.sock"));
    let log_path = temp_dir.join(format!("whpx_snap_{pid}_{seq}.log"));

    let disk_type = DiskType::Physical;
    let disk_path = cfg.rootfs_erofs_path.clone();
    let cmdline = build_snapshot_cmdline(&cfg.ready_marker);
    let timeout = Duration::from_millis(cfg.timeout_ms);

    let relay = Com1Relay::start(com1_sock_path, timeout, cfg.stream_console)?;

    let t_rpc = Instant::now();
    let (mut proc, mut client) = OpenVmmRpcProcess::spawn_and_connect(
        &cfg.openvmm_bin,
        rpc_sock_guard.path(),
        log_path,
        timeout,
    )?;
    let rpc_connect_ms = t_rpc.elapsed().as_secs_f64() * 1000.0;

    let vm_cfg = build_vm_config(
        cfg.memory_mib,
        Some(ram_guard.path()),
        cfg.cpus,
        &disk_path,
        disk_type,
        relay.socket_path(),
        &cfg.kernel_path,
        &cmdline,
    );

    let t_create = Instant::now();
    client.create_vm(&vm_cfg, "tinbox-snapshot-save", cfg.timeout_ms)?;
    let create_vm_ms = t_create.elapsed().as_secs_f64() * 1000.0;

    let t_boot = Instant::now();
    client.resume_vm(cfg.timeout_ms)?;
    let saw_marker = relay.wait_for_substring(&cfg.ready_marker, timeout)?;
    let boot_to_ready_ms = t_boot.elapsed().as_secs_f64() * 1000.0;
    if !saw_marker {
        let log_tail = proc.read_log_tail();
        teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
        let console_out = relay.finish();
        return Err(format!(
            "Timed out waiting for ready marker '{}' on COM1 (console='{}', log='{}')",
            cfg.ready_marker,
            console_out.trim(),
            log_tail
        ));
    }

    let t_pause = Instant::now();
    client.pause_vm(cfg.timeout_ms)?;
    let pause_vm_ms = t_pause.elapsed().as_secs_f64() * 1000.0;

    let t_save = Instant::now();
    let save_res = client.save_vm(&abs_out, cfg.timeout_ms);
    let save_ms = t_save.elapsed().as_secs_f64() * 1000.0;

    let t_teardown = Instant::now();
    teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
    let teardown_ms = t_teardown.elapsed().as_secs_f64() * 1000.0;
    let console_output = relay.finish();
    drop(proc);

    let snapshot_id = save_res?;
    // Remove temporary RAM backing file and RPC socket now that OpenVMM exited.
    drop(ram_guard);
    drop(rpc_sock_guard);

    let state_bytes = fs::metadata(abs_out.join("state.bin"))
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing state.bin: {e}"))?;
    let manifest_bytes = fs::metadata(abs_out.join("manifest.bin"))
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing manifest.bin: {e}"))?;
    let memory_path = abs_out.join("memory.bin");
    let memory_bytes = fs::metadata(&memory_path)
        .map(|m| m.len())
        .map_err(|e| format!("Snapshot missing memory.bin: {e}"))?;
    let memory_sha256 = sha256_hex_file(&memory_path)?;
    let created_at_utc = utc_now_iso8601();

    let meta = SnapshotMetadata {
        schema_version: 1,
        snapshot_id: snapshot_id.clone(),
        image_ref: cfg.image_ref.clone(),
        cpus: cfg.cpus,
        memory_mib: cfg.memory_mib,
        kernel_path: cfg.kernel_path.to_string_lossy().into_owned(),
        disk_path: disk_path.to_string_lossy().into_owned(),
        disk_format: disk_type.as_str().to_owned(),
        cmdline,
        ready_marker: cfg.ready_marker.clone(),
        created_at_utc: created_at_utc.clone(),
        save_ms,
        boot_to_ready_ms,
        state_bytes,
        manifest_bytes,
        memory_bytes,
        memory_sha256: memory_sha256.clone(),
    };
    let meta_json = serde_json::to_string_pretty(&meta)
        .map_err(|e| format!("Failed serializing snapshot metadata: {e}"))?;
    fs::write(abs_out.join(SNAPSHOT_META_FILENAME), meta_json)
        .map_err(|e| format!("Failed writing {SNAPSHOT_META_FILENAME}: {e}"))?;

    Ok(SnapshotSaveReport {
        succeeded: true,
        snapshot_dir: abs_out.to_string_lossy().into_owned(),
        snapshot_id,
        image_ref: cfg.image_ref.clone(),
        cpus: cfg.cpus,
        memory_mib: cfg.memory_mib,
        disk_format: disk_type.as_str().to_owned(),
        disk_path: disk_path.to_string_lossy().into_owned(),
        ready_marker: cfg.ready_marker.clone(),
        created_at_utc,
        rpc_connect_ms,
        create_vm_ms,
        boot_to_ready_ms,
        pause_vm_ms,
        save_ms,
        teardown_ms,
        total_wall_ms: t_wall.elapsed().as_secs_f64() * 1000.0,
        state_bytes,
        manifest_bytes,
        memory_bytes,
        memory_sha256,
        console_output,
    })
}

fn clone_snapshot_dir(src_dir: &Path, dst_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_dir).map_err(|e| {
        format!(
            "Failed creating restore scratch directory '{}': {e}",
            dst_dir.display()
        )
    })?;
    for name in ["manifest.bin", "state.bin", "memory.bin"] {
        let src = src_dir.join(name);
        let dst = dst_dir.join(name);
        fs::copy(&src, &dst).map_err(|e| {
            format!(
                "Failed cloning snapshot file '{}' -> '{}': {e}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(())
}

fn load_snapshot_metadata(snapshot_dir: &Path) -> Result<SnapshotMetadata, String> {
    let meta_path = snapshot_dir.join(SNAPSHOT_META_FILENAME);
    let raw = fs::read_to_string(&meta_path)
        .map_err(|e| format!("Failed reading '{}': {e}", meta_path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("Failed parsing '{}': {e}", meta_path.display()))
}

/// Restores a saved OpenVMM snapshot via `--rpc` `RestoreVM`, wakes the guest over COM1,
/// verifies `[WHPX-RESTORE-OK]` + guest exit code, and leaves the template directory immutable
/// unless `keep_inplace` is true.
pub fn restore_openvmm_snapshot(
    cfg: &SnapshotRestoreConfig,
) -> Result<SnapshotRestoreReport, String> {
    if !cfg.openvmm_bin.is_file() {
        return Err(format!(
            "OpenVMM binary '{}' not found",
            cfg.openvmm_bin.display()
        ));
    }
    let meta = load_snapshot_metadata(&cfg.snapshot_dir)?;
    let disk_type = DiskType::parse(&meta.disk_format).unwrap_or(DiskType::Physical);
    let template_mem_path = cfg.snapshot_dir.join("memory.bin");
    let template_sha_before = sha256_hex_file(&template_mem_path)?;

    let t_wall = Instant::now();

    let (pid, seq) = next_temp_id();
    let temp_dir = std::env::temp_dir();

    let (restore_src_dir, scratch_guard, clone_ms) = if cfg.keep_inplace {
        (cfg.snapshot_dir.clone(), None, 0.0)
    } else {
        let t_clone = Instant::now();
        let scratch = temp_dir.join(format!("whpx_snap_rst_{pid}_{seq}"));
        let guard = TempDirGuard::new(scratch.clone());
        clone_snapshot_dir(&cfg.snapshot_dir, &scratch)?;
        (
            scratch,
            Some(guard),
            t_clone.elapsed().as_secs_f64() * 1000.0,
        )
    };

    let rpc_sock_guard = TempFileGuard::new(temp_dir.join(format!("whpx_rrpc_{pid}_{seq}.sock")));
    let com1_sock_path = temp_dir.join(format!("whpx_rcom1_{pid}_{seq}.sock"));
    let log_path = temp_dir.join(format!("whpx_rsnap_{pid}_{seq}.log"));
    let timeout = Duration::from_millis(cfg.timeout_ms);

    let relay = Com1Relay::start(com1_sock_path, timeout, cfg.stream_console)?;

    let t_rpc = Instant::now();
    let (mut proc, mut client) = OpenVmmRpcProcess::spawn_and_connect(
        &cfg.openvmm_bin,
        rpc_sock_guard.path(),
        log_path,
        timeout,
    )?;
    let rpc_connect_ms = t_rpc.elapsed().as_secs_f64() * 1000.0;

    let vm_cfg = build_vm_config(
        meta.memory_mib,
        None,
        meta.cpus,
        Path::new(&meta.disk_path),
        disk_type,
        relay.socket_path(),
        Path::new(&meta.kernel_path),
        &meta.cmdline,
    );

    let t_restore = Instant::now();
    let restored_id = client.restore_vm(
        &restore_src_dir,
        &vm_cfg,
        Some(&meta.snapshot_id),
        true,
        cfg.timeout_ms,
    )?;
    let restore_vm_ms = t_restore.elapsed().as_secs_f64() * 1000.0;

    let t_tx = Instant::now();
    relay.send_line(&cfg.send_line, timeout)?;
    let restore_ok_observed = relay.wait_for_substring(RESTORE_OK_MARKER, timeout)?;
    let first_post_restore_tx_ms = t_tx.elapsed().as_secs_f64() * 1000.0;

    let rem_exit = timeout
        .checked_sub(t_tx.elapsed())
        .unwrap_or(Duration::from_millis(500));
    let _saw_exit = relay.wait_for_substring("[WHPX-CTR-EXIT]", rem_exit)?;

    // Guest reboots after printing [WHPX-CTR-EXIT]; with GuestPowerAction::Exit(0),
    // openvmm.exe exits cleanly on its own. Fall back to explicit TeardownVM + Quit.
    let openvmm_exit_code = if let Some(code) = proc.wait_exit_bounded(Duration::from_millis(1_500))
    {
        drop(client);
        Some(code)
    } else {
        teardown_rpc_cleanly(client, &mut proc, cfg.timeout_ms);
        proc.exited_code
    };

    let console_output = relay.finish();
    drop(proc);
    drop(rpc_sock_guard);
    drop(scratch_guard);

    let total_wall_ms = t_wall.elapsed().as_secs_f64() * 1000.0;
    let template_sha_after = sha256_hex_file(&template_mem_path)?;
    let template_unchanged = template_sha_before == template_sha_after;
    let guest_exit_code = parse_guest_exit_code(&console_output);

    let error = if restored_id != meta.snapshot_id {
        Some(format!(
            "Restored snapshot_id '{}' != expected '{}'",
            restored_id, meta.snapshot_id
        ))
    } else if !restore_ok_observed {
        Some(format!(
            "Did not observe '{RESTORE_OK_MARKER}' on COM1 after restore"
        ))
    } else if guest_exit_code != Some(0) {
        Some(format!(
            "Unexpected guest exit code after restore: {guest_exit_code:?}"
        ))
    } else {
        None
    };

    let succeeded = error.is_none();
    Ok(SnapshotRestoreReport {
        succeeded,
        snapshot_dir: cfg.snapshot_dir.to_string_lossy().into_owned(),
        snapshot_id: restored_id,
        image_ref: meta.image_ref,
        cpus: meta.cpus,
        memory_mib: meta.memory_mib,
        disk_format: meta.disk_format,
        keep_inplace: cfg.keep_inplace,
        restore_ok_observed,
        guest_exit_code,
        openvmm_exit_code,
        template_memory_sha256_before: template_sha_before,
        template_memory_sha256_after: template_sha_after,
        template_memory_sha256_unchanged: template_unchanged,
        clone_ms,
        rpc_connect_ms,
        restore_vm_ms,
        first_post_restore_tx_ms,
        total_wall_ms,
        timings_ms: SnapshotRestoreTimingsMs {
            clone_ms,
            rpc_connect_ms,
            restore_vm_ms,
            first_post_restore_tx_ms,
            total_wall_ms,
        },
        console_output,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_fixed_vhd1_footer_and_checksum() {
        let raw_size = 10 * 1024 * 1024 + 100; // non-512-aligned
        let footer = build_fixed_vhd1_footer(raw_size);
        assert_eq!(&footer[0..8], b"conectix");
        assert_eq!(
            u32::from_be_bytes([footer[8], footer[9], footer[10], footer[11]]),
            2
        );
        assert_eq!(
            u32::from_be_bytes([footer[12], footer[13], footer[14], footer[15]]),
            0x0001_0000
        );
        assert_eq!(
            u64::from_be_bytes([
                footer[16], footer[17], footer[18], footer[19], footer[20], footer[21], footer[22],
                footer[23]
            ]),
            u64::MAX
        );
        assert_eq!(
            u32::from_be_bytes([footer[60], footer[61], footer[62], footer[63]]),
            2
        );

        // Verify one's-complement checksum matches spec.
        let stored = u32::from_be_bytes([footer[64], footer[65], footer[66], footer[67]]);
        let mut copy = footer;
        copy[64..68].fill(0);
        let sum: u32 = copy.iter().map(|&b| u32::from(b)).sum();
        assert_eq!(stored, !sum);
    }

    #[test]
    fn formats_utc_iso8601_epoch_and_known_date() {
        assert_eq!(format_unix_secs_iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_iso8601(1_735_689_600),
            "2025-01-01T00:00:00Z"
        );
    }

    #[test]
    fn builds_snapshot_cmdline_with_tty_s0_and_sda() {
        let cmd = build_snapshot_cmdline("[WHPX-SNAP-READY]");
        assert!(cmd.contains("console=ttyS0"));
        assert!(cmd.contains("root=/dev/sda"));
        assert!(cmd.contains("rootfstype=erofs"));
        assert!(cmd.contains("whpx.sh="));
    }
}
