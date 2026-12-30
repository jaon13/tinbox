//! WinSock2 FFI bindings and socket helper functions for Windows `AF_UNIX` and TCP streams.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

pub(super) const AF_UNIX: i32 = 1;
pub(super) const SOCK_STREAM: i32 = 1;
pub(super) const INVALID_SOCKET: usize = usize::MAX;
pub(super) const SOCKET_ERROR: i32 = -1;
pub(super) const SOL_SOCKET: i32 = 0xFFFF;
pub(super) const SO_SNDBUF: i32 = 0x1001;
pub(super) const SO_RCVBUF: i32 = 0x1002;
pub(super) const SO_SNDTIMEO: i32 = 0x1005;
pub(super) const SO_RCVTIMEO: i32 = 0x1006;
pub(super) const SD_SEND: i32 = 1;
pub(super) const SD_BOTH: i32 = 2;
pub(super) const WSAETIMEDOUT: i32 = 10060;
const UNIX_PATH_MAX: usize = 108;

#[repr(C)]
struct WsaDataBuf {
    words: [u64; 64],
}

#[repr(C)]
pub(super) struct SockAddrUn {
    sun_family: u16,
    sun_path: [u8; UNIX_PATH_MAX],
}

#[repr(C)]
pub(super) struct FdSet {
    pub(super) fd_count: u32,
    pub(super) fd_array: [usize; 64],
}

#[repr(C)]
pub(super) struct TimeVal {
    pub(super) tv_sec: i32,
    pub(super) tv_usec: i32,
}

#[link(name = "ws2_32")]
extern "system" {
    #[allow(clashing_extern_declarations)]
    fn WSAStartup(w_version_requested: u16, lp_wsa_data: *mut WsaDataBuf) -> i32;
    fn WSAGetLastError() -> i32;
    pub(super) fn socket(af: i32, sock_type: i32, protocol: i32) -> usize;
    #[allow(clashing_extern_declarations)]
    pub(super) fn connect(s: usize, name: *const SockAddrUn, namelen: i32) -> i32;
    pub(super) fn bind(s: usize, name: *const SockAddrUn, namelen: i32) -> i32;
    pub(super) fn listen(s: usize, backlog: i32) -> i32;
    pub(super) fn accept(s: usize, addr: *mut u8, addrlen: *mut i32) -> usize;
    pub(super) fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    pub(super) fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    pub(super) fn select(
        nfds: i32,
        readfds: *mut FdSet,
        writefds: *mut FdSet,
        exceptfds: *mut FdSet,
        timeout: *const TimeVal,
    ) -> i32;
    pub(super) fn shutdown(s: usize, how: i32) -> i32;
    pub(super) fn closesocket(s: usize) -> i32;
}

static WINSOCK_INIT: OnceLock<Result<(), String>> = OnceLock::new();

pub(super) fn ensure_winsock() -> Result<(), String> {
    WINSOCK_INIT
        .get_or_init(|| {
            let mut data = WsaDataBuf { words: [0u64; 64] };
            // SAFETY: `data` is a properly aligned 512-byte buffer (>= sizeof(WSADATA) = 408 B)
            // valid for writes during `WSAStartup`.
            let rc = unsafe { WSAStartup(0x0202, &mut data) };
            if rc != 0 {
                return Err(format!("WSAStartup(2.2) failed with error {rc}"));
            }
            Ok(())
        })
        .clone()
}

pub(super) fn wsa_last_error() -> i32 {
    // SAFETY: `WSAGetLastError` reads thread-local WinSock error state with no preconditions.
    unsafe { WSAGetLastError() }
}

pub(super) fn build_sockaddr_un(path: &Path) -> Result<(SockAddrUn, i32), String> {
    let path_str = path
        .to_str()
        .ok_or_else(|| format!("AF_UNIX path '{}' is not valid UTF-8", path.display()))?;
    let bytes = path_str.as_bytes();
    if bytes.is_empty() {
        return Err("AF_UNIX socket path must not be empty".to_owned());
    }
    if bytes.contains(&0) {
        return Err(format!(
            "AF_UNIX socket path '{}' contains interior NUL byte",
            path.display()
        ));
    }
    if bytes.len() >= UNIX_PATH_MAX {
        return Err(format!(
            "AF_UNIX socket path '{}' length {} exceeds Windows UNIX_PATH_MAX-1 ({})",
            path.display(),
            bytes.len(),
            UNIX_PATH_MAX - 1
        ));
    }
    let mut addr = SockAddrUn {
        sun_family: AF_UNIX as u16,
        sun_path: [0u8; UNIX_PATH_MAX],
    };
    addr.sun_path[..bytes.len()].copy_from_slice(bytes);
    let len = std::mem::size_of::<SockAddrUn>() as i32;
    Ok((addr, len))
}

pub(super) fn set_socket_timeout(
    sock: usize,
    optname: i32,
    timeout: Option<Duration>,
) -> Result<(), String> {
    let millis: u32 = match timeout {
        Some(d) => d.as_millis().clamp(1, u32::MAX as u128) as u32,
        None => 0,
    };
    let raw = millis.to_ne_bytes();
    // SAFETY: `sock` is a valid WinSock handle and `raw` points to a valid 4-byte DWORD value.
    let rc = unsafe { setsockopt(sock, SOL_SOCKET, optname, raw.as_ptr(), raw.len() as i32) };
    if rc == SOCKET_ERROR {
        return Err(format!(
            "setsockopt({optname:#x}, {millis}ms) failed (WSA error {})",
            wsa_last_error()
        ));
    }
    Ok(())
}

pub(super) fn set_socket_buf_size(sock: usize, optname: i32, bytes: usize) {
    let val = bytes.clamp(4_096, i32::MAX as usize) as i32;
    let raw = val.to_ne_bytes();
    // SAFETY: `sock` is a valid WinSock handle and `raw` points to a valid 4-byte int buffer.
    let _rc = unsafe { setsockopt(sock, SOL_SOCKET, optname, raw.as_ptr(), raw.len() as i32) };
}

/// Best-effort sets `SO_RCVBUF` and `SO_SNDBUF` on a Windows `TcpStream`.
pub fn set_tcp_buffer_sizes(stream: &std::net::TcpStream, bytes: usize) {
    use std::os::windows::io::AsRawSocket;
    let sock = stream.as_raw_socket() as usize;
    set_socket_buf_size(sock, SO_RCVBUF, bytes);
    set_socket_buf_size(sock, SO_SNDBUF, bytes);
}

/// Waits up to `timeout` using WinSock `select()` until `stream` is readable (data, EOF, or error).
///
/// Returns `Ok(true)` if readable, `Ok(false)` on timeout, or `Err(wsa_error)` on socket error.
pub fn wait_tcp_readable(stream: &std::net::TcpStream, timeout: Duration) -> Result<bool, i32> {
    use std::os::windows::io::AsRawSocket;
    let sock = stream.as_raw_socket() as usize;
    let mut readfds = FdSet {
        fd_count: 1,
        fd_array: [0usize; 64],
    };
    readfds.fd_array[0] = sock;
    let tv = TimeVal {
        tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
        tv_usec: timeout.subsec_micros() as i32,
    };
    // SAFETY: `readfds` holds one valid borrowed socket handle and `tv` is a valid `TimeVal`.
    let rc = unsafe {
        select(
            0,
            &mut readfds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &tv,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(wsa_last_error());
    }
    Ok(rc > 0)
}
