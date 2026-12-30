//! Pure Win32 Named Pipe server/client and current-user SDDL ACL helper.
//!
//! Uses only `kernel32` and `advapi32` FFI; every pipe instance is secured with
//! `D:(A;;GA;;;<USER_SID>)` granting access exclusively to the current user.

use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::ptr;
use std::time::{Duration, Instant};

/// Default Tinbox Docker-compatible Engine API named pipe path.
pub const DEFAULT_TINBOX_PIPE: &str = r"\\.\pipe\tinbox_engine";
/// Optional Docker Desktop-compatible named pipe path (`--docker-compat`).
pub const DOCKER_COMPAT_PIPE: &str = r"\\.\pipe\docker_engine";

type Raw = *mut c_void;
const INVALID: Raw = -1isize as Raw;

#[repr(C)]
struct SecAttr {
    len: u32,
    sd: Raw,
    inherit: i32,
}

#[repr(C)]
struct TokenUser {
    sid: Raw,
    attrs: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentProcess() -> Raw;
    fn LocalFree(mem: Raw) -> Raw;
    fn CreateNamedPipeW(
        name: *const u16,
        open: u32,
        mode: u32,
        max: u32,
        out_b: u32,
        in_b: u32,
        t: u32,
        sa: *const SecAttr,
    ) -> Raw;
    fn ConnectNamedPipe(pipe: Raw, ov: Raw) -> i32;
    fn CreateFileW(
        name: *const u16,
        acc: u32,
        shr: u32,
        sa: *const c_void,
        disp: u32,
        flg: u32,
        t: Raw,
    ) -> Raw;
    fn ReadFile(h: Raw, buf: Raw, len: u32, read: *mut u32, ov: Raw) -> i32;
    fn WriteFile(h: Raw, buf: *const c_void, len: u32, written: *mut u32, ov: Raw) -> i32;
    fn FlushFileBuffers(h: Raw) -> i32;
    fn DisconnectNamedPipe(pipe: Raw) -> i32;
    fn CloseHandle(h: Raw) -> i32;
    fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
    fn CreateMutexW(attrs: *const c_void, initial_owner: i32, name: *const u16) -> Raw;
    fn GetLastError() -> u32;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(proc: Raw, access: u32, token: *mut Raw) -> i32;
    fn GetTokenInformation(tok: Raw, cls: u32, info: Raw, len: u32, ret: *mut u32) -> i32;
    fn ConvertSidToStringSidW(sid: Raw, out: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        rev: u32,
        sd: *mut Raw,
        sz: *mut u32,
    ) -> i32;
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_err() -> u32 {
    // SAFETY: `GetLastError` reads thread-local Win32 error state with no preconditions.
    unsafe { GetLastError() }
}

fn is_valid(h: Raw) -> bool {
    !h.is_null() && h != INVALID
}

struct WinAlloc(Raw, bool);
impl Drop for WinAlloc {
    fn drop(&mut self) {
        if self.1 {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by a Win32 API requiring `LocalFree`.
                let _rem = unsafe { LocalFree(self.0) };
            }
        } else if is_valid(self.0) {
            // SAFETY: `self.0` is an owned valid Win32 handle.
            let _ok = unsafe { CloseHandle(self.0) };
        }
        self.0 = ptr::null_mut();
    }
}

/// Returns the current process user's string SID (e.g., `S-1-5-21-...`).
pub fn current_user_sid() -> Result<String, String> {
    let mut tok_raw: Raw = ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `tok_raw` is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), 0x0008, &mut tok_raw) } == 0
        || tok_raw.is_null()
    {
        return Err(format!("OpenProcessToken failed ({})", last_err()));
    }
    let tok = WinAlloc(tok_raw, false);

    let mut needed: u32 = 0;
    // SAFETY: Null buffer + 0 length probes required `TokenUser` size.
    let _p = unsafe { GetTokenInformation(tok.0, 1, ptr::null_mut(), 0, &mut needed) };
    let pe = last_err();
    if needed == 0 || (pe != 122 && pe != 0) {
        return Err(format!("GetTokenInformation probe failed ({pe})"));
    }

    let words = (needed as usize).div_ceil(size_of::<usize>()).max(1);
    let mut buf = vec![0usize; words];
    let bytes = (words * size_of::<usize>()) as u32;
    // SAFETY: `buf` is `usize`-aligned and sized >= `needed` for `TokenUser`.
    if unsafe { GetTokenInformation(tok.0, 1, buf.as_mut_ptr().cast(), bytes, &mut needed) } == 0 {
        return Err(format!("GetTokenInformation failed ({})", last_err()));
    }

    // SAFETY: `buf` holds a Win32-populated `TokenUser` struct.
    let sid_ptr = unsafe { (*buf.as_ptr().cast::<TokenUser>()).sid };
    if sid_ptr.is_null() {
        return Err("TokenUser returned null SID".to_owned());
    }
    let mut wide_sid: *mut u16 = ptr::null_mut();
    // SAFETY: `sid_ptr` points into live `buf`; `wide_sid` receives a LocalAlloc UTF-16 string.
    let sid_ok = unsafe { ConvertSidToStringSidW(sid_ptr, &mut wide_sid) };
    if sid_ok == 0 || wide_sid.is_null() {
        return Err(format!("ConvertSidToStringSidW failed ({})", last_err()));
    }
    let _guard = WinAlloc(wide_sid.cast(), true);

    let mut len = 0usize;
    // SAFETY: `wide_sid` is a valid null-terminated UTF-16 string from `ConvertSidToStringSidW`.
    unsafe {
        while *wide_sid.add(len) != 0 && len <= 256 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(wide_sid, len))
            .map_err(|e| format!("Invalid UTF-16 SID: {e}"))
    }
}

/// Validates a Windows string SID (`S-1-...`) against SDDL injection characters.
pub fn validate_windows_sid(user_sid: &str) -> Result<&str, String> {
    let trimmed = user_sid.trim();
    if !trimmed.starts_with("S-1-")
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| matches!(b, b'S' | b'-' | b'0'..=b'9'))
        || trimmed.ends_with('-')
    {
        return Err(format!("Invalid Windows SID syntax: '{user_sid}'"));
    }
    let rest = &trimmed[4..];
    if rest.is_empty()
        || rest
            .split('-')
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(format!("Invalid Windows SID syntax: '{user_sid}'"));
    }
    Ok(trimmed)
}

/// Returns an SDDL DACL granting `GENERIC_ALL` exclusively to the current user SID.
pub fn current_user_sddl() -> Result<String, String> {
    Ok(format!("D:(A;;GA;;;{})", current_user_sid()?))
}

/// Returns an SDDL DACL granting `GENERIC_ALL` to `SYSTEM`, `Administrators`, and `user_sid`.
pub fn broker_sddl_for_user(user_sid: &str) -> Result<String, String> {
    let sid = validate_windows_sid(user_sid)?;
    Ok(format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{sid})"))
}

/// Non-blocking probe checking whether a Windows Named Pipe currently exists.
#[must_use]
pub fn pipe_exists(pipe_path: &str) -> bool {
    let w = wide_null(pipe_path);
    // SAFETY: `w` is null-terminated UTF-16; timeout 0 is non-blocking.
    if unsafe { WaitNamedPipeW(w.as_ptr(), 0) } != 0 {
        return true;
    }
    matches!(last_err(), 5 | 121 | 231)
}

/// RAII stream over a connected Windows Named Pipe handle (server or client side).
pub struct PipeStream {
    handle: Raw,
    is_server: bool,
}

// SAFETY: `PipeStream` exclusively owns its Win32 pipe handle across threads.
unsafe impl Send for PipeStream {}

impl Drop for PipeStream {
    fn drop(&mut self) {
        if is_valid(self.handle) {
            if self.is_server {
                // SAFETY: `self.handle` is a connected server-side pipe handle.
                let _f = unsafe { FlushFileBuffers(self.handle) };
                // SAFETY: Disconnect cleanly before closing so peers observe EOF.
                let _d = unsafe { DisconnectNamedPipe(self.handle) };
            }
            // SAFETY: `self.handle` is an owned Win32 handle closed once on drop.
            let _c = unsafe { CloseHandle(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

impl Read for PipeStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize) as u32;
        if len == 0 {
            return Ok(0);
        }
        let mut n = 0u32;
        // SAFETY: `self.handle` is valid and `buf` is writable for `len` bytes.
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr().cast(),
                len,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok != 0 {
            return Ok(n as usize);
        }
        let err = last_err();
        if matches!(err, 109 | 233) {
            Ok(0)
        } else {
            Err(io::Error::from_raw_os_error(err as i32))
        }
    }
}

impl Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(u32::MAX as usize) as u32;
        if len == 0 {
            return Ok(0);
        }
        let mut n = 0u32;
        // SAFETY: `self.handle` is valid and `buf` is readable for `len` bytes.
        let ok = unsafe {
            WriteFile(
                self.handle,
                buf.as_ptr().cast(),
                len,
                &mut n,
                ptr::null_mut(),
            )
        };
        if ok != 0 {
            Ok(n as usize)
        } else {
            Err(io::Error::from_raw_os_error(last_err() as i32))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // SAFETY: `self.handle` is a valid pipe handle.
        if unsafe { FlushFileBuffers(self.handle) } != 0 || matches!(last_err(), 109 | 233) {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(last_err() as i32))
        }
    }
}

/// Listening Windows Named Pipe instance secured by an SDDL DACL.
pub struct NamedPipeServer {
    handle: Raw,
}

// SAFETY: `NamedPipeServer` exclusively owns its Win32 pipe handle.
unsafe impl Send for NamedPipeServer {}

impl NamedPipeServer {
    /// Creates a listening named pipe instance secured by `sddl`.
    pub fn create_instance(pipe_path: &str, sddl: &str) -> Result<Self, String> {
        let (sddl_w, mut sd) = (wide_null(sddl), ptr::null_mut());
        // SAFETY: `sddl_w` is null-terminated UTF-16; `sd` receives a LocalAlloc SD.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(format!("SDDL conversion failed ({})", last_err()));
        }
        let _sd_guard = WinAlloc(sd, true);
        let sa = SecAttr {
            len: size_of::<SecAttr>() as u32,
            sd,
            inherit: 0,
        };
        let path_w = wide_null(pipe_path);
        // SAFETY: `path_w` is null-terminated UTF-16; `sd` stays alive via `_sd_guard`.
        let h = unsafe { CreateNamedPipeW(path_w.as_ptr(), 0x3, 0x0, 255, 65_536, 65_536, 0, &sa) };
        if is_valid(h) {
            Ok(Self { handle: h })
        } else {
            Err(format!(
                "CreateNamedPipeW('{pipe_path}') failed ({})",
                last_err()
            ))
        }
    }

    /// Blocks until a client connects and returns a connected [`PipeStream`].
    pub fn accept_one(&mut self) -> Result<PipeStream, String> {
        if !is_valid(self.handle) {
            return Err("NamedPipeServer handle already consumed".to_owned());
        }
        // SAFETY: `self.handle` is a valid listening named pipe handle.
        if unsafe { ConnectNamedPipe(self.handle, ptr::null_mut()) } != 0 || last_err() == 535 {
            let h = self.handle;
            self.handle = ptr::null_mut();
            return Ok(PipeStream {
                handle: h,
                is_server: true,
            });
        }
        Err(format!("ConnectNamedPipe failed ({})", last_err()))
    }
}

impl Drop for NamedPipeServer {
    fn drop(&mut self) {
        if is_valid(self.handle) {
            // SAFETY: `self.handle` is an owned unconnected pipe handle.
            let _c = unsafe { CloseHandle(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

/// Connects a client [`PipeStream`] to an existing Windows Named Pipe within `timeout_ms`.
pub fn connect_client(pipe_path: &str, timeout_ms: u32) -> Result<PipeStream, String> {
    let path_w = wide_null(pipe_path);
    let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
    loop {
        // SAFETY: `path_w` is a valid null-terminated UTF-16 pipe path.
        let h = unsafe {
            CreateFileW(
                path_w.as_ptr(),
                0xC000_0000,
                0,
                ptr::null(),
                3,
                0,
                ptr::null_mut(),
            )
        };
        if is_valid(h) {
            return Ok(PipeStream {
                handle: h,
                is_server: false,
            });
        }
        let err = last_err();
        if err == 231 {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!("Timed out connecting to '{pipe_path}'"));
            }
            // SAFETY: `path_w` is a valid null-terminated UTF-16 pipe path.
            let _w = unsafe {
                WaitNamedPipeW(path_w.as_ptr(), (rem.as_millis().min(250) as u32).max(1))
            };
            continue;
        }
        return Err(format!("CreateFileW('{pipe_path}') failed ({err})"));
    }
}

/// Process-lifetime named Win32 mutex preventing duplicate daemon or GUI instances.
pub struct SingleInstanceGuard {
    handle: Raw,
}

impl SingleInstanceGuard {
    /// Attempts to claim the named mutex; returns `None` if another instance already owns it.
    #[must_use]
    pub fn try_acquire(name: &str) -> Option<Self> {
        const ERROR_ALREADY_EXISTS: u32 = 183;
        let name_w = wide_null(name);
        // SAFETY: `name_w` is NUL-terminated UTF-16; null security attrs use default ACL.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, name_w.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        if last_err() == ERROR_ALREADY_EXISTS {
            // SAFETY: Releases the duplicate mutex handle opened by `CreateMutexW`.
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self { handle })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Releases the mutex handle acquired in `try_acquire`.
            let _ = unsafe { CloseHandle(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_pipe(tag: &str) -> String {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!(r"\\.\pipe\tinbox_{tag}_{}_{ts}", std::process::id())
    }

    #[test]
    fn current_user_sddl_matches_user_sid_prefix() {
        let sddl = current_user_sddl().unwrap();
        assert!(sddl.starts_with("D:(A;;GA;;;S-1-") && sddl.ends_with(')'));
    }

    #[test]
    fn broker_sddl_validates_sid_and_rejects_injection() {
        let ok = broker_sddl_for_user("S-1-5-21-100-200-300-1001").unwrap();
        assert_eq!(
            ok,
            "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;S-1-5-21-100-200-300-1001)"
        );
        for bad in [
            "",
            "S-1-",
            "S-2-5-1",
            "S-1-5-21-(A;;GA;;;WD)",
            "S-1-5-21-",
            "S-1-5-21--1",
            "S-1-5-21-100;WD",
            "S-1-S-5-1",
        ] {
            assert!(
                broker_sddl_for_user(bad).is_err(),
                "expected error for '{bad}'"
            );
        }
    }

    #[test]
    fn pipe_exists_false_for_random_pipe() {
        assert!(!pipe_exists(&unique_pipe("missing")));
    }

    #[test]
    fn named_pipe_round_trip_echo() {
        let pipe = unique_pipe("test");
        let mut srv_p =
            NamedPipeServer::create_instance(&pipe, &current_user_sddl().unwrap()).unwrap();
        assert!(pipe_exists(&pipe));
        let srv = std::thread::spawn(move || {
            let mut s = srv_p.accept_one().unwrap();
            let mut b = [0u8; 64];
            let n = s.read(&mut b).unwrap();
            s.write_all(&b[..n]).unwrap();
        });
        let (mut c, mut reply) = (connect_client(&pipe, 2_000).unwrap(), Vec::new());
        c.write_all(b"tinbox-pipe-ping").unwrap();
        c.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"tinbox-pipe-ping");
        srv.join().unwrap();
    }

    #[test]
    fn single_instance_guard_blocks_duplicate_acquire_until_dropped() {
        let name = format!("Local\\TinboxWinPipeGuardTest_{}", std::process::id());
        let first = SingleInstanceGuard::try_acquire(&name);
        assert!(first.is_some());
        let second = SingleInstanceGuard::try_acquire(&name);
        assert!(second.is_none());
        drop(first);
        let third = SingleInstanceGuard::try_acquire(&name);
        assert!(third.is_some());
    }
}
