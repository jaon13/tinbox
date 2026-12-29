//! Bidirectional COM1 `AF_UNIX` serial relay and temporary file/directory RAII guards.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::vmm::openvmm_rpc::{RecvError, UnixListener, UnixStream};

static SNAP_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn next_temp_id() -> (u32, u64) {
    (
        std::process::id(),
        SNAP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed),
    )
}

pub(super) fn remove_file_quiet(path: &Path) {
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
pub(super) struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    pub(super) fn path(&self) -> &Path {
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
pub(super) struct TempDirGuard {
    path: PathBuf,
    active: bool,
}

impl TempDirGuard {
    pub(super) fn new(path: PathBuf) -> Self {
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

struct RelayState {
    buf: Vec<u8>,
    eof: bool,
    stream: Option<Arc<UnixStream>>,
    error: Option<String>,
}

pub(super) struct Com1Relay {
    state: Arc<(Mutex<RelayState>, Condvar)>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    sock_path: PathBuf,
}

impl Com1Relay {
    pub(super) fn start(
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

    pub(super) fn socket_path(&self) -> &Path {
        &self.sock_path
    }

    pub(super) fn wait_for_substring(
        &self,
        needle: &str,
        timeout: Duration,
    ) -> Result<bool, String> {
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

    pub(super) fn send_line(&self, line: &str, timeout: Duration) -> Result<(), String> {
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

    pub(super) fn finish(mut self) -> String {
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
