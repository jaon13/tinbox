//! Pure-Rust Windows `AF_UNIX` + `ttrpc` v1 RPC client for OpenVMM `v0.6.0` (`vmservice.VM`).
//!
//! Implements:
//! - Native WinSock2 `AF_UNIX` stream and listener wrappers with RAII cleanup.
//! - Minimal protobuf wire encoder/decoder (zero external gRPC/protobuf crates).
//! - OpenVMM `ttrpc` v1 framing (`[length: u32 BE][stream_id: u32 BE][msg_type: u8][flags: u8]`).
//! - Typed `vmservice.VM` RPC methods (`CreateVM`, `ResumeVM`, `PauseVM`, `SaveVM`,
//!   `RestoreVM`, `PropertiesVM`, `WaitVM`, `TeardownVM`, `Quit`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const AF_UNIX: i32 = 1;
const SOCK_STREAM: i32 = 1;
const INVALID_SOCKET: usize = usize::MAX;
const SOCKET_ERROR: i32 = -1;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_SNDBUF: i32 = 0x1001;
const SO_RCVBUF: i32 = 0x1002;
const SO_SNDTIMEO: i32 = 0x1005;
const SO_RCVTIMEO: i32 = 0x1006;
const SD_SEND: i32 = 1;
const SD_BOTH: i32 = 2;
const WSAETIMEDOUT: i32 = 10060;
const UNIX_PATH_MAX: usize = 108;

const MESSAGE_TYPE_REQUEST: u8 = 1;
const MESSAGE_TYPE_RESPONSE: u8 = 2;
const MAX_TTRPC_MESSAGE_SIZE: usize = 0x00FF_FFFF;
const VMSERVICE_NAME: &str = "vmservice.VM";

#[repr(C)]
struct WsaDataBuf {
    words: [u64; 64],
}

#[repr(C)]
struct SockAddrUn {
    sun_family: u16,
    sun_path: [u8; UNIX_PATH_MAX],
}

#[repr(C)]
struct FdSet {
    fd_count: u32,
    fd_array: [usize; 64],
}

#[repr(C)]
struct TimeVal {
    tv_sec: i32,
    tv_usec: i32,
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(w_version_requested: u16, lp_wsa_data: *mut WsaDataBuf) -> i32;
    fn WSAGetLastError() -> i32;
    fn socket(af: i32, sock_type: i32, protocol: i32) -> usize;
    fn connect(s: usize, name: *const SockAddrUn, namelen: i32) -> i32;
    fn bind(s: usize, name: *const SockAddrUn, namelen: i32) -> i32;
    fn listen(s: usize, backlog: i32) -> i32;
    fn accept(s: usize, addr: *mut u8, addrlen: *mut i32) -> usize;
    fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn select(
        nfds: i32,
        readfds: *mut FdSet,
        writefds: *mut FdSet,
        exceptfds: *mut FdSet,
        timeout: *const TimeVal,
    ) -> i32;
    fn shutdown(s: usize, how: i32) -> i32;
    fn closesocket(s: usize) -> i32;
}

static WINSOCK_INIT: OnceLock<Result<(), String>> = OnceLock::new();

fn ensure_winsock() -> Result<(), String> {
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

fn wsa_last_error() -> i32 {
    // SAFETY: `WSAGetLastError` reads thread-local WinSock error state with no preconditions.
    unsafe { WSAGetLastError() }
}

fn build_sockaddr_un(path: &Path) -> Result<(SockAddrUn, i32), String> {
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

fn set_socket_timeout(sock: usize, optname: i32, timeout: Option<Duration>) -> Result<(), String> {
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

fn set_socket_buf_size(sock: usize, optname: i32, bytes: usize) {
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

/// RAII wrapper around a connected Windows `AF_UNIX` stream socket.
#[derive(Debug)]
pub struct UnixStream {
    sock: usize,
}

impl UnixStream {
    /// Connects to an existing Windows `AF_UNIX` listener socket at `path`.
    pub fn connect(path: &Path) -> Result<Self, String> {
        ensure_winsock()?;
        let (addr, addr_len) = build_sockaddr_un(path)?;
        // SAFETY: WinSock is initialized; `socket` creates a new AF_UNIX stream socket.
        let sock = unsafe { socket(AF_UNIX, SOCK_STREAM, 0) };
        if sock == INVALID_SOCKET {
            return Err(format!(
                "socket(AF_UNIX) failed (WSA error {})",
                wsa_last_error()
            ));
        }
        let stream = Self { sock };
        // SAFETY: `stream.sock` is a valid open socket and `addr` is a valid `SockAddrUn`.
        let rc = unsafe { connect(stream.sock, &addr, addr_len) };
        if rc == SOCKET_ERROR {
            return Err(format!(
                "connect(AF_UNIX '{}') failed (WSA error {})",
                path.display(),
                wsa_last_error()
            ));
        }
        Ok(stream)
    }

    /// Sets the socket receive timeout (`SO_RCVTIMEO`).
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), String> {
        set_socket_timeout(self.sock, SO_RCVTIMEO, timeout)
    }

    /// Sets the socket send timeout (`SO_SNDTIMEO`).
    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<(), String> {
        set_socket_timeout(self.sock, SO_SNDTIMEO, timeout)
    }

    /// Best-effort sets `SO_RCVBUF` and `SO_SNDBUF` on this `AF_UNIX` socket.
    pub fn set_buffer_sizes(&self, bytes: usize) {
        set_socket_buf_size(self.sock, SO_RCVBUF, bytes);
        set_socket_buf_size(self.sock, SO_SNDBUF, bytes);
    }

    /// Writes the entire slice to the socket.
    pub fn write_all(&self, mut buf: &[u8]) -> Result<(), String> {
        while !buf.is_empty() {
            let chunk_len = buf.len().min(i32::MAX as usize) as i32;
            // SAFETY: `self.sock` is live and `buf` has at least `chunk_len` readable bytes.
            let n = unsafe { send(self.sock, buf.as_ptr(), chunk_len, 0) };
            if n == SOCKET_ERROR {
                return Err(format!(
                    "AF_UNIX send failed (WSA error {})",
                    wsa_last_error()
                ));
            }
            if n == 0 {
                return Err("AF_UNIX send returned 0 bytes (peer closed)".to_owned());
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }

    /// Reads up to `buf.len()` bytes from the socket.
    /// Returns `Ok(0)` on peer EOF, or `Err(ReadError::TimedOut)` on `WSAETIMEDOUT`.
    pub fn recv_chunk(&self, buf: &mut [u8]) -> Result<usize, RecvError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk_len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: `self.sock` is live and `buf` has at least `chunk_len` writable bytes.
        let n = unsafe { recv(self.sock, buf.as_mut_ptr(), chunk_len, 0) };
        if n == SOCKET_ERROR {
            let code = wsa_last_error();
            if code == WSAETIMEDOUT {
                return Err(RecvError::TimedOut);
            }
            return Err(RecvError::Wsa(code));
        }
        Ok(n as usize)
    }

    /// Reads exactly `buf.len()` bytes from the socket.
    pub fn read_exact(&self, mut buf: &mut [u8]) -> Result<(), String> {
        while !buf.is_empty() {
            match self.recv_chunk(buf) {
                Ok(0) => return Err("AF_UNIX unexpected EOF while reading response".to_owned()),
                Ok(n) => buf = &mut buf[n..],
                Err(RecvError::TimedOut) => {
                    return Err("AF_UNIX read timed out waiting for response".to_owned());
                }
                Err(RecvError::Wsa(code)) => {
                    return Err(format!("AF_UNIX recv failed (WSA error {code})"));
                }
            }
        }
        Ok(())
    }

    /// Shuts down the write half (`SD_SEND`) to signal EOF to the peer while continuing reads.
    pub fn shutdown_write(&self) {
        // SAFETY: `self.sock` is owned by `self` and remains valid until `Drop`.
        let _rc = unsafe { shutdown(self.sock, SD_SEND) };
    }

    /// Shuts down both send and receive directions to unblock concurrent readers.
    pub fn shutdown(&self) {
        // SAFETY: `self.sock` is owned by `self` and remains valid until `Drop`.
        let _rc = unsafe { shutdown(self.sock, SD_BOTH) };
    }
}

impl Drop for UnixStream {
    fn drop(&mut self) {
        if self.sock != INVALID_SOCKET {
            // SAFETY: `self.sock` was created by WinSock `socket`/`accept` and is closed once.
            let _rc = unsafe { closesocket(self.sock) };
            self.sock = INVALID_SOCKET;
        }
    }
}

/// Error returned by [`UnixStream::recv_chunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvError {
    TimedOut,
    Wsa(i32),
}

/// RAII wrapper around a bound Windows `AF_UNIX` listening socket.
#[derive(Debug)]
pub struct UnixListener {
    sock: usize,
    path: PathBuf,
}

impl UnixListener {
    /// Binds and listens on a new Windows `AF_UNIX` socket at `path`.
    pub fn bind(path: &Path) -> Result<Self, String> {
        ensure_winsock()?;
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| {
                format!(
                    "Failed to remove stale AF_UNIX socket '{}': {e}",
                    path.display()
                )
            })?;
        }
        let (addr, addr_len) = build_sockaddr_un(path)?;
        // SAFETY: WinSock is initialized; `socket` allocates a new AF_UNIX stream socket.
        let sock = unsafe { socket(AF_UNIX, SOCK_STREAM, 0) };
        if sock == INVALID_SOCKET {
            return Err(format!(
                "socket(AF_UNIX) failed (WSA error {})",
                wsa_last_error()
            ));
        }
        let listener = Self {
            sock,
            path: path.to_path_buf(),
        };
        // SAFETY: `listener.sock` is valid and `addr` is a properly initialized `SockAddrUn`.
        let rc = unsafe { bind(listener.sock, &addr, addr_len) };
        if rc == SOCKET_ERROR {
            return Err(format!(
                "bind(AF_UNIX '{}') failed (WSA error {})",
                path.display(),
                wsa_last_error()
            ));
        }
        // SAFETY: `listener.sock` is bound and ready to listen.
        let lrc = unsafe { listen(listener.sock, 4) };
        if lrc == SOCKET_ERROR {
            return Err(format!(
                "listen(AF_UNIX '{}') failed (WSA error {})",
                path.display(),
                wsa_last_error()
            ));
        }
        Ok(listener)
    }

    /// Blocks until an incoming client connection arrives and accepts it.
    pub fn accept(&self) -> Result<UnixStream, String> {
        // SAFETY: `self.sock` is a valid bound and listening WinSock AF_UNIX handle.
        let client = unsafe { accept(self.sock, std::ptr::null_mut(), std::ptr::null_mut()) };
        if client == INVALID_SOCKET {
            return Err(format!(
                "accept(AF_UNIX '{}') failed (WSA error {})",
                self.path.display(),
                wsa_last_error()
            ));
        }
        Ok(UnixStream { sock: client })
    }

    /// Waits up to `timeout` for an incoming client connection and accepts it.
    pub fn accept_timeout(&self, timeout: Duration) -> Result<Option<UnixStream>, String> {
        let mut readfds = FdSet {
            fd_count: 1,
            fd_array: [0usize; 64],
        };
        readfds.fd_array[0] = self.sock;
        let tv = TimeVal {
            tv_sec: timeout.as_secs().min(i32::MAX as u64) as i32,
            tv_usec: timeout.subsec_micros() as i32,
        };
        // SAFETY: `readfds` contains one valid listening socket and `tv` is valid for `select`.
        let ready = unsafe {
            select(
                0,
                &mut readfds,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &tv,
            )
        };
        if ready == SOCKET_ERROR {
            return Err(format!(
                "select(AF_UNIX listener) failed (WSA error {})",
                wsa_last_error()
            ));
        }
        if ready == 0 {
            return Ok(None);
        }
        // SAFETY: `self.sock` is a listening socket reported readable by `select`.
        let client = unsafe { accept(self.sock, std::ptr::null_mut(), std::ptr::null_mut()) };
        if client == INVALID_SOCKET {
            return Err(format!(
                "accept(AF_UNIX '{}') failed (WSA error {})",
                self.path.display(),
                wsa_last_error()
            ));
        }
        Ok(Some(UnixStream { sock: client }))
    }

    /// Returns the socket path on disk.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UnixListener {
    fn drop(&mut self) {
        if self.sock != INVALID_SOCKET {
            // SAFETY: `self.sock` was created by `socket` and is closed once on drop.
            let _rc = unsafe { closesocket(self.sock) };
            self.sock = INVALID_SOCKET;
        }
        if self.path.exists() {
            if let Err(err) = std::fs::remove_file(&self.path) {
                eprintln!(
                    "Warning: failed to remove AF_UNIX socket '{}': {err}",
                    self.path.display()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal Protobuf Wire Encoder / Decoder
// ---------------------------------------------------------------------------

/// Minimal pure-Rust protobuf wire encoder.
#[derive(Debug, Default)]
pub struct PbEncoder {
    buf: Vec<u8>,
}

impl PbEncoder {
    /// Creates an empty protobuf encoder.
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Consumes the encoder and returns the encoded wire bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Appends a base-128 varint.
    pub fn write_varint(&mut self, mut val: u64) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            self.buf.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    fn write_tag(&mut self, field_num: u32, wire_type: u32) {
        self.write_varint(u64::from((field_num << 3) | (wire_type & 0x7)));
    }

    /// Encodes a proto3 `uint32` field (omitted if 0).
    pub fn write_uint32(&mut self, field_num: u32, val: u32) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(u64::from(val));
        }
    }

    /// Encodes a proto3 `optional uint32` field (always written when `Some`).
    pub fn write_optional_uint32(&mut self, field_num: u32, val: Option<u32>) {
        if let Some(v) = val {
            self.write_tag(field_num, 0);
            self.write_varint(u64::from(v));
        }
    }

    /// Encodes a proto3 `uint64` field (omitted if 0).
    pub fn write_uint64(&mut self, field_num: u32, val: u64) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(val);
        }
    }

    /// Encodes a proto3 `bool` field (omitted if false).
    pub fn write_bool(&mut self, field_num: u32, val: bool) {
        if val {
            self.write_tag(field_num, 0);
            self.write_varint(1);
        }
    }

    /// Encodes a proto3 enum field (omitted if 0).
    pub fn write_enum(&mut self, field_num: u32, val: i32) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(val as u64);
        }
    }

    /// Encodes a proto3 `string` field (omitted if empty).
    pub fn write_string(&mut self, field_num: u32, val: &str) {
        if !val.is_empty() {
            self.write_bytes_always(field_num, val.as_bytes());
        }
    }

    /// Encodes a proto3 `bytes` field (omitted if empty).
    pub fn write_bytes(&mut self, field_num: u32, val: &[u8]) {
        if !val.is_empty() {
            self.write_bytes_always(field_num, val);
        }
    }

    /// Encodes a length-delimited field unconditionally (used for sub-messages).
    pub fn write_bytes_always(&mut self, field_num: u32, val: &[u8]) {
        self.write_tag(field_num, 2);
        self.write_varint(val.len() as u64);
        self.buf.extend_from_slice(val);
    }
}

/// Decoded wire value from [`PbDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PbValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

/// Minimal pure-Rust protobuf wire decoder.
pub struct PbDecoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PbDecoder<'a> {
    /// Creates a decoder over a serialized protobuf byte slice.
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| "Truncated protobuf varint".to_owned())?;
            self.pos += 1;
            result |= u64::from(byte & 0x7F)
                .checked_shl(shift)
                .ok_or_else(|| "Protobuf varint overflow".to_owned())?;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err("Protobuf varint exceeded 10 bytes".to_owned())
    }

    /// Decodes the next `(field_number, value)` pair, or `None` at end of buffer.
    pub fn next_field(&mut self) -> Result<Option<(u32, PbValue<'a>)>, String> {
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        let tag = self.read_varint()?;
        let field_num = u32::try_from(tag >> 3)
            .map_err(|_| format!("Protobuf field number out of range: {tag}"))?;
        let wire_type = (tag & 0x7) as u32;
        match wire_type {
            0 => Ok(Some((field_num, PbValue::Varint(self.read_varint()?)))),
            1 => {
                let slice = self
                    .data
                    .get(self.pos..self.pos + 8)
                    .ok_or_else(|| "Truncated protobuf fixed64".to_owned())?;
                self.pos += 8;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(slice);
                Ok(Some((field_num, PbValue::Fixed64(u64::from_le_bytes(arr)))))
            }
            2 => {
                let len = usize::try_from(self.read_varint()?)
                    .map_err(|_| "Protobuf length-delimited size overflow".to_owned())?;
                let end = self
                    .pos
                    .checked_add(len)
                    .ok_or_else(|| "Protobuf length-delimited end overflow".to_owned())?;
                let slice = self
                    .data
                    .get(self.pos..end)
                    .ok_or_else(|| "Truncated protobuf length-delimited field".to_owned())?;
                self.pos = end;
                Ok(Some((field_num, PbValue::Bytes(slice))))
            }
            5 => {
                let slice = self
                    .data
                    .get(self.pos..self.pos + 4)
                    .ok_or_else(|| "Truncated protobuf fixed32".to_owned())?;
                self.pos += 4;
                let mut arr = [0u8; 4];
                arr.copy_from_slice(slice);
                Ok(Some((field_num, PbValue::Fixed32(u32::from_le_bytes(arr)))))
            }
            other => Err(format!("Unsupported protobuf wire type {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// OpenVMM vmservice.proto Data Structures & Encoders
// ---------------------------------------------------------------------------

/// `vmservice.DiskType` enum values verified from `openvmm-v0.6.0` `vmservice.proto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskType {
    Vhd1 = 0,
    Vhdx = 1,
    Physical = 2,
}

impl DiskType {
    /// Returns the canonical label used in metadata and benchmark outputs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vhd1 => "VHD1",
            Self::Vhdx => "VHDX",
            Self::Physical => "PHYSICAL",
        }
    }

    /// Parses a disk format string back into a [`DiskType`].
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_uppercase().as_str() {
            "VHD1" => Some(Self::Vhd1),
            "VHDX" => Some(Self::Vhdx),
            "PHYSICAL" => Some(Self::Physical),
            _ => None,
        }
    }
}

/// `vmservice.SCSIDisk` message configuration.
#[derive(Debug, Clone)]
pub struct ScsiDiskConfig {
    pub controller: u32,
    pub lun: u32,
    pub host_path: String,
    pub disk_type: DiskType,
    pub read_only: bool,
}

impl ScsiDiskConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.controller);
        enc.write_uint32(2, self.lun);
        enc.write_string(3, &self.host_path);
        enc.write_enum(4, self.disk_type as i32);
        enc.write_bool(5, self.read_only);
        enc.into_bytes()
    }
}

/// `vmservice.PortConfig` message for `ConsommeBackend`.
#[derive(Debug, Clone)]
pub struct ConsommePortConfig {
    pub host_port: u32,
    pub guest_port: u32,
    pub udp: bool,
    pub host_address: String,
}

impl ConsommePortConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.host_port);
        enc.write_uint32(2, self.guest_port);
        enc.write_enum(3, i32::from(self.udp));
        enc.write_string(4, &self.host_address);
        enc.into_bytes()
    }
}

/// VMBus NetVsp `vmservice.NICConfig` backed by `ConsommeBackend`.
#[derive(Debug, Clone)]
pub struct ConsommeNicConfig {
    pub nic_id: String,
    pub mac_address: String,
    pub nic_name: String,
    pub cidr: String,
    pub ports: Vec<ConsommePortConfig>,
}

impl ConsommeNicConfig {
    fn encode(&self) -> Vec<u8> {
        let mut consomme = PbEncoder::new();
        consomme.write_string(1, &self.cidr);
        for p in &self.ports {
            consomme.write_bytes_always(2, &p.encode());
        }

        let mut enc = PbEncoder::new();
        enc.write_string(1, &self.nic_id);
        enc.write_string(3, &self.mac_address);
        enc.write_string(5, &self.nic_name);
        enc.write_bytes_always(8, &consomme.into_bytes());
        // field 9: NicFrontend = 0 (NIC_FRONTEND_VMBUS) is proto3 default.
        enc.into_bytes()
    }
}

/// `vmservice.SerialConfig.Config` entry (port 0 = COM1).
#[derive(Debug, Clone)]
pub struct SerialPortConfig {
    pub port: u32,
    pub socket_path: String,
    pub connect: bool,
}

impl SerialPortConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_uint32(1, self.port);
        enc.write_string(2, &self.socket_path);
        enc.write_bool(3, self.connect);
        enc.into_bytes()
    }
}

/// `vmservice.VMConfig.GuestPowerAction` enum values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestPowerAction {
    Unspecified = 0,
    Restart = 1,
    Halt = 2,
    Exit = 3,
}

/// `vmservice.VMConfig.GuestPowerActions` message.
#[derive(Debug, Clone, Copy)]
pub struct GuestPowerActionsConfig {
    pub shutdown: GuestPowerAction,
    pub reset: GuestPowerAction,
    pub crash: GuestPowerAction,
    pub shutdown_exit_code: Option<u32>,
    pub reset_exit_code: Option<u32>,
    pub crash_exit_code: Option<u32>,
}

impl Default for GuestPowerActionsConfig {
    fn default() -> Self {
        Self {
            shutdown: GuestPowerAction::Exit,
            reset: GuestPowerAction::Exit,
            crash: GuestPowerAction::Exit,
            shutdown_exit_code: Some(0),
            reset_exit_code: Some(0),
            crash_exit_code: Some(1),
        }
    }
}

impl GuestPowerActionsConfig {
    fn encode(&self) -> Vec<u8> {
        let mut enc = PbEncoder::new();
        enc.write_enum(1, self.shutdown as i32);
        enc.write_enum(2, self.reset as i32);
        enc.write_enum(3, self.crash as i32);
        enc.write_optional_uint32(5, self.shutdown_exit_code);
        enc.write_optional_uint32(6, self.reset_exit_code);
        enc.write_optional_uint32(7, self.crash_exit_code);
        enc.into_bytes()
    }
}

/// `vmservice.VMConfig` message for `CreateVM` and `RestoreVM`.
#[derive(Debug, Clone)]
pub struct VmConfigProto {
    pub memory_mb: u64,
    pub backing_file_path: Option<String>,
    pub processor_count: u32,
    pub scsi_disks: Vec<ScsiDiskConfig>,
    pub consomme_nics: Vec<ConsommeNicConfig>,
    pub serial_ports: Vec<SerialPortConfig>,
    pub kernel_path: String,
    pub initrd_path: String,
    pub kernel_cmdline: String,
    pub guest_power_actions: Option<GuestPowerActionsConfig>,
}

impl VmConfigProto {
    /// Encodes this configuration into a serialized `vmservice.VMConfig` protobuf message.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut mem = PbEncoder::new();
        mem.write_uint64(1, self.memory_mb);
        if let Some(path) = &self.backing_file_path {
            if !path.is_empty() {
                mem.write_string(10, path);
            }
        }

        let mut proc_cfg = PbEncoder::new();
        proc_cfg.write_uint32(1, self.processor_count);

        let mut devices = PbEncoder::new();
        for disk in &self.scsi_disks {
            devices.write_bytes_always(1, &disk.encode());
        }
        for nic in &self.consomme_nics {
            devices.write_bytes_always(3, &nic.encode());
        }

        let mut serial = PbEncoder::new();
        for port in &self.serial_ports {
            serial.write_bytes_always(3, &port.encode());
        }

        let mut direct_boot = PbEncoder::new();
        direct_boot.write_string(1, &self.kernel_path);
        direct_boot.write_string(2, &self.initrd_path);
        direct_boot.write_string(3, &self.kernel_cmdline);

        let mut enc = PbEncoder::new();
        enc.write_bytes_always(1, &mem.into_bytes());
        enc.write_bytes_always(2, &proc_cfg.into_bytes());
        if !self.scsi_disks.is_empty() || !self.consomme_nics.is_empty() {
            enc.write_bytes_always(3, &devices.into_bytes());
        }
        if !self.serial_ports.is_empty() {
            enc.write_bytes_always(4, &serial.into_bytes());
        }
        enc.write_bytes_always(5, &direct_boot.into_bytes());
        if let Some(actions) = &self.guest_power_actions {
            enc.write_bytes_always(12, &actions.encode());
        }
        enc.into_bytes()
    }
}

/// `vmservice.VmState` returned by `PropertiesVM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmState {
    Uninitialized,
    Paused,
    Running,
    Halted,
    Unknown(u64),
}

/// Decoded `vmservice.PropertiesVMResponse`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmProperties {
    pub state: VmState,
    pub halt_reason: Option<String>,
}

fn encode_ttrpc_request(method: &str, payload: &[u8], timeout_ms: u64) -> Vec<u8> {
    let mut enc = PbEncoder::new();
    enc.write_string(1, VMSERVICE_NAME);
    enc.write_string(2, method);
    enc.write_bytes(3, payload);
    enc.write_uint64(4, timeout_ms.saturating_mul(1_000_000));
    enc.into_bytes()
}

fn decode_rpc_status(bytes: &[u8]) -> Result<(i32, String), String> {
    let mut dec = PbDecoder::new(bytes);
    let mut code = 0i32;
    let mut message = String::new();
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (1, PbValue::Varint(v)) => code = v as i32,
            (2, PbValue::Bytes(b)) => message = String::from_utf8_lossy(b).into_owned(),
            _ => {}
        }
    }
    Ok((code, message))
}

fn decode_ttrpc_response(bytes: &[u8]) -> Result<Result<Vec<u8>, (i32, String)>, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut status: Option<(i32, String)> = None;
    let mut payload = Vec::new();
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (1, PbValue::Bytes(b)) => status = Some(decode_rpc_status(b)?),
            (2, PbValue::Bytes(b)) => payload = b.to_vec(),
            _ => {}
        }
    }
    if let Some((code, msg)) = status {
        if code != 0 || !msg.is_empty() {
            return Ok(Err((code, msg)));
        }
    }
    Ok(Ok(payload))
}

fn decode_snapshot_id_response(bytes: &[u8]) -> Result<String, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut snapshot_id = String::new();
    while let Some((field, val)) = dec.next_field()? {
        if field == 1 {
            if let PbValue::Bytes(b) = val {
                snapshot_id = String::from_utf8_lossy(b).into_owned();
            }
        }
    }
    if snapshot_id.is_empty() {
        return Err("OpenVMM snapshot response did not contain a snapshot_id".to_owned());
    }
    Ok(snapshot_id)
}

fn decode_properties_response(bytes: &[u8]) -> Result<VmProperties, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut state = VmState::Uninitialized;
    let mut halt_reason = None;
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (3, PbValue::Varint(v)) => {
                state = match v {
                    0 => VmState::Uninitialized,
                    1 => VmState::Paused,
                    2 => VmState::Running,
                    3 => VmState::Halted,
                    other => VmState::Unknown(other),
                };
            }
            (4, PbValue::Bytes(b)) => {
                halt_reason = Some(String::from_utf8_lossy(b).into_owned());
            }
            _ => {}
        }
    }
    Ok(VmProperties { state, halt_reason })
}

/// Client for OpenVMM's `vmservice.VM` RPC interface over Windows `AF_UNIX` `ttrpc` v1.
pub struct OpenVmmRpcClient {
    stream: UnixStream,
    next_stream_id: u32,
}

impl OpenVmmRpcClient {
    /// Connects to an OpenVMM `--rpc path=<sock>,transport=ttrpc` listener, retrying until `timeout`.
    pub fn connect(socket_path: &Path, timeout: Duration) -> Result<Self, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match UnixStream::connect(socket_path) {
                Ok(stream) => {
                    return Ok(Self {
                        stream,
                        next_stream_id: 1,
                    });
                }
                Err(err) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out connecting to OpenVMM RPC socket '{}': {err}",
                            socket_path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Sends a single `ttrpc` v1 request and decodes the matching response.
    pub fn call(
        &mut self,
        method: &str,
        payload: &[u8],
        timeout_ms: u64,
    ) -> Result<Vec<u8>, String> {
        let stream_id = self.next_stream_id;
        // OpenVMM mesh_rpc requires odd client stream IDs (1, 3, 5, ...).
        self.next_stream_id = self.next_stream_id.wrapping_add(2) | 1;

        let sock_timeout = Duration::from_millis(timeout_ms.max(1_000));
        self.stream.set_write_timeout(Some(sock_timeout))?;
        self.stream.set_read_timeout(Some(sock_timeout))?;

        let req_bytes = encode_ttrpc_request(method, payload, timeout_ms);
        if req_bytes.len() > MAX_TTRPC_MESSAGE_SIZE {
            return Err(format!(
                "ttrpc request '{method}' length {} exceeds max {MAX_TTRPC_MESSAGE_SIZE}",
                req_bytes.len()
            ));
        }

        let mut frame = Vec::with_capacity(10 + req_bytes.len());
        frame.extend_from_slice(&(req_bytes.len() as u32).to_be_bytes());
        frame.extend_from_slice(&stream_id.to_be_bytes());
        frame.push(MESSAGE_TYPE_REQUEST);
        frame.push(0);
        frame.extend_from_slice(&req_bytes);
        self.stream.write_all(&frame)?;

        let mut hdr = [0u8; 10];
        self.stream.read_exact(&mut hdr)?;
        let resp_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let resp_stream = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let resp_type = hdr[8];

        if resp_type != MESSAGE_TYPE_RESPONSE {
            return Err(format!(
                "ttrpc '{method}': unexpected message type {resp_type} (expected {MESSAGE_TYPE_RESPONSE})"
            ));
        }
        if resp_stream != stream_id {
            return Err(format!(
                "ttrpc '{method}': mismatched stream_id {resp_stream} (expected {stream_id})"
            ));
        }
        if resp_len > MAX_TTRPC_MESSAGE_SIZE {
            return Err(format!(
                "ttrpc '{method}': response length {resp_len} exceeds max {MAX_TTRPC_MESSAGE_SIZE}"
            ));
        }

        let mut resp_buf = vec![0u8; resp_len];
        self.stream.read_exact(&mut resp_buf)?;

        match decode_ttrpc_response(&resp_buf)? {
            Ok(data) => Ok(data),
            Err((code, msg)) => Err(format!("OpenVMM RPC {method} error (code={code}): {msg}")),
        }
    }

    /// Calls `vmservice.VM/CreateVM`.
    pub fn create_vm(
        &mut self,
        config: &VmConfigProto,
        log_id: &str,
        timeout_ms: u64,
    ) -> Result<(), String> {
        let mut req = PbEncoder::new();
        req.write_bytes_always(1, &config.encode());
        req.write_string(2, log_id);
        let _resp = self.call("CreateVM", &req.into_bytes(), timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/ResumeVM`.
    pub fn resume_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("ResumeVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/PauseVM`.
    pub fn pause_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("PauseVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/SaveVM` and returns the OpenVMM-generated `snapshot_id`.
    pub fn save_vm(&mut self, destination_dir: &Path, timeout_ms: u64) -> Result<String, String> {
        let mut req = PbEncoder::new();
        req.write_string(1, &destination_dir.to_string_lossy());
        let resp = self.call("SaveVM", &req.into_bytes(), timeout_ms)?;
        decode_snapshot_id_response(&resp)
    }

    /// Calls `vmservice.VM/RestoreVM` and returns the manifest `snapshot_id`.
    pub fn restore_vm(
        &mut self,
        source_dir: &Path,
        config: &VmConfigProto,
        expected_snapshot_id: Option<&str>,
        resume: bool,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let mut req = PbEncoder::new();
        req.write_string(1, &source_dir.to_string_lossy());
        req.write_bytes_always(2, &config.encode());
        if let Some(id) = expected_snapshot_id {
            if !id.is_empty() {
                req.write_string(3, id);
            }
        }
        req.write_bool(4, resume);
        let resp = self.call("RestoreVM", &req.into_bytes(), timeout_ms)?;
        decode_snapshot_id_response(&resp)
    }

    /// Calls `vmservice.VM/PropertiesVM`.
    pub fn properties_vm(&mut self, timeout_ms: u64) -> Result<VmProperties, String> {
        let resp = self.call("PropertiesVM", &[], timeout_ms)?;
        decode_properties_response(&resp)
    }

    /// Calls `vmservice.VM/WaitVM`.
    pub fn wait_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("WaitVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/TeardownVM`.
    pub fn teardown_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("TeardownVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/Quit`.
    pub fn quit(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("Quit", &[], timeout_ms)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SOCK_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn encodes_and_decodes_ttrpc_request_and_response() {
        let req = encode_ttrpc_request("SaveVM", b"\x0a\x03abc", 5_000);
        let mut dec = PbDecoder::new(&req);
        let mut fields = Vec::new();
        while let Some((f, v)) = dec.next_field().unwrap() {
            fields.push((f, v));
        }
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], (1, PbValue::Bytes(b"vmservice.VM")));
        assert_eq!(fields[1], (2, PbValue::Bytes(b"SaveVM")));
        assert_eq!(fields[2], (3, PbValue::Bytes(b"\x0a\x03abc")));
        assert_eq!(fields[3], (4, PbValue::Varint(5_000_000_000)));

        // Success response with SaveVMResponse payload
        let mut inner = PbEncoder::new();
        inner.write_string(1, "11111111-2222-3333-4444-555555555555");
        let mut resp = PbEncoder::new();
        resp.write_bytes_always(2, &inner.into_bytes());
        let ok_payload = decode_ttrpc_response(&resp.into_bytes()).unwrap().unwrap();
        assert_eq!(
            decode_snapshot_id_response(&ok_payload).unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );

        // Error response with google.rpc.Status
        let mut st = PbEncoder::new();
        st.write_enum(1, 9);
        st.write_string(2, "SaveVM requires MemoryConfig.backing_file_path");
        let mut err_resp = PbEncoder::new();
        err_resp.write_bytes_always(1, &st.into_bytes());
        let err = decode_ttrpc_response(&err_resp.into_bytes())
            .unwrap()
            .unwrap_err();
        assert_eq!(err.0, 9);
        assert!(err.1.contains("backing_file_path"));
    }

    #[test]
    fn encodes_vm_config_proto_with_exact_field_numbers() {
        let cfg = VmConfigProto {
            memory_mb: 256,
            backing_file_path: Some(r"D:\tmp\ram.bin".to_owned()),
            processor_count: 4,
            scsi_disks: vec![ScsiDiskConfig {
                controller: 0,
                lun: 0,
                host_path: r"D:\img\alpine.erofs".to_owned(),
                disk_type: DiskType::Physical,
                read_only: true,
            }],
            consomme_nics: vec![],
            serial_ports: vec![SerialPortConfig {
                port: 0,
                socket_path: r"C:\Temp\com1.sock".to_owned(),
                connect: true,
            }],
            kernel_path: r"D:\k\vmlinux-openvmm.elf".to_owned(),
            initrd_path: String::new(),
            kernel_cmdline: "console=ttyS0 root=/dev/sda ro rootfstype=erofs".to_owned(),
            guest_power_actions: Some(GuestPowerActionsConfig::default()),
        };

        let wire = cfg.encode();
        let mut dec = PbDecoder::new(&wire);
        let mut seen = Vec::new();
        while let Some((field, _)) = dec.next_field().unwrap() {
            seen.push(field);
        }
        assert_eq!(seen, vec![1, 2, 3, 4, 5, 12]);
    }

    #[test]
    fn decodes_properties_response() {
        let mut enc = PbEncoder::new();
        enc.write_enum(3, 3);
        enc.write_string(4, "PowerOff");
        let props = decode_properties_response(&enc.into_bytes()).unwrap();
        assert_eq!(props.state, VmState::Halted);
        assert_eq!(props.halt_reason.as_deref(), Some("PowerOff"));
    }

    #[test]
    fn windows_af_unix_loopback_roundtrip() {
        let seq = TEST_SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        let sock_path =
            std::env::temp_dir().join(format!("whpx_afunix_ut_{}_{seq}.sock", std::process::id()));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let path_clone = sock_path.clone();

        let client_handle = std::thread::spawn(move || {
            let cli = UnixStream::connect(&path_clone).unwrap();
            cli.write_all(b"ping").unwrap();
            let mut resp = [0u8; 4];
            cli.read_exact(&mut resp).unwrap();
            assert_eq!(&resp, b"pong");
        });

        let srv = listener
            .accept_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let mut req = [0u8; 4];
        srv.read_exact(&mut req).unwrap();
        assert_eq!(&req, b"ping");
        srv.write_all(b"pong").unwrap();

        client_handle.join().unwrap();
        drop(srv);
        drop(listener);
        assert!(!sock_path.exists());
    }
}
