//! Pure Win32 `AF_HYPERV` (HvSocket) stream client connecting to HCS UtilityVMs.

use std::io::{self, Read, Write};
use std::mem::size_of;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::{
    read_frame, write_frame, ExecSpec, GuestRequest, GuestResponse, EXEC_FRAME_DATA,
    EXEC_FRAME_EXIT, GUEST_EXEC_VSOCK_PORT, GUEST_RPC_VSOCK_PORT, MAX_FRAME_LEN,
};

use crate::tty::RawTerminalGuard;

const AF_HYPERV: i32 = 34;
const SOCK_STREAM: i32 = 1;
const HV_PROTOCOL_RAW: i32 = 1;
const HVSOCKET_CONNECT_TIMEOUT: i32 = 1;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_RCVTIMEO: i32 = 0x1006;
const SO_SNDTIMEO: i32 = 0x1005;
const INVALID_SOCKET: usize = usize::MAX;
const SOCKET_ERROR: i32 = -1;

/// Win32 GUID layout matching `SOCKADDR_HV`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
struct SockAddrHv {
    family: u16,
    reserved: u16,
    vm_id: Guid,
    service_id: Guid,
}

#[repr(C)]
struct WsaData {
    w_version: u16,
    w_high_version: u16,
    i_max_sockets: u16,
    i_max_udp_dg: u16,
    lp_vendor_info: *mut u8,
    sz_description: [u8; 257],
    sz_system_status: [u8; 129],
}

#[link(name = "ws2_32")]
extern "system" {
    #[allow(clashing_extern_declarations)]
    fn WSAStartup(version_requested: u16, data: *mut WsaData) -> i32;
    fn WSAGetLastError() -> i32;
    fn socket(af: i32, sock_type: i32, protocol: i32) -> usize;
    #[allow(clashing_extern_declarations)]
    fn connect(s: usize, name: *const SockAddrHv, namelen: i32) -> i32;
    fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn shutdown(s: usize, how: i32) -> i32;
    fn closesocket(s: usize) -> i32;
}

fn ensure_wsa() -> Result<(), String> {
    static WSA_INIT: OnceLock<Result<(), String>> = OnceLock::new();
    WSA_INIT
        .get_or_init(|| {
            let mut data = WsaData {
                w_version: 0,
                w_high_version: 0,
                i_max_sockets: 0,
                i_max_udp_dg: 0,
                lp_vendor_info: std::ptr::null_mut(),
                sz_description: [0; 257],
                sz_system_status: [0; 129],
            };
            // SAFETY: Request Winsock 2.2 with writable `WsaData` struct.
            let rc = unsafe { WSAStartup(0x0202, &mut data) };
            if rc != 0 {
                Err(format!("WSAStartup failed ({rc})"))
            } else {
                Ok(())
            }
        })
        .clone()
}

/// Parses a standard `8-4-4-4-12` GUID string (with or without outer braces).
pub fn parse_guid(text: &str) -> Result<Guid, String> {
    let trimmed = text.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return Err(format!("Invalid GUID format: '{text}'"));
    }
    let data1 = u32::from_str_radix(parts[0], 16)
        .map_err(|e| format!("Invalid GUID data1 '{text}': {e}"))?;
    let data2 = u16::from_str_radix(parts[1], 16)
        .map_err(|e| format!("Invalid GUID data2 '{text}': {e}"))?;
    let data3 = u16::from_str_radix(parts[2], 16)
        .map_err(|e| format!("Invalid GUID data3 '{text}': {e}"))?;
    let mut data4 = [0u8; 8];
    let tail = format!("{}{}", parts[3], parts[4]);
    for (i, slot) in data4.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&tail[i * 2..i * 2 + 2], 16)
            .map_err(|e| format!("Invalid GUID data4 '{text}': {e}"))?;
    }
    Ok(Guid {
        data1,
        data2,
        data3,
        data4,
    })
}

/// Maps a Linux `AF_VSOCK` port to Microsoft's `HV_GUID_VSOCK_TEMPLATE` service GUID.
#[must_use]
pub fn vsock_service_guid(port: u32) -> Guid {
    Guid {
        data1: port,
        data2: 0xfacb,
        data3: 0x11e6,
        data4: [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3],
    }
}

/// Owned Windows `AF_HYPERV` stream socket.
pub struct HvSocketStream {
    sock: usize,
}

impl HvSocketStream {
    /// Applies send and receive timeouts to the socket.
    pub fn set_io_timeout(&self, timeout: Duration) {
        let ms = timeout.as_millis().clamp(1, i32::MAX as u128) as u32;
        for opt in [SO_RCVTIMEO, SO_SNDTIMEO] {
            // SAFETY: Winsock `SO_RCVTIMEO`/`SO_SNDTIMEO` take a `DWORD` millisecond value.
            let _ = unsafe {
                setsockopt(
                    self.sock,
                    SOL_SOCKET,
                    opt,
                    (&ms as *const u32).cast(),
                    size_of::<u32>() as i32,
                )
            };
        }
    }

    /// Reads directly from the socket via shared reference (full-duplex relay safe).
    pub fn read_raw(&self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: `buf` is valid writable memory of length `len`; Winsock `recv` is thread-safe.
        let n = unsafe { recv(self.sock, buf.as_mut_ptr(), len, 0) };
        if n == SOCKET_ERROR {
            // SAFETY: Reads thread-local Winsock error code.
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(n as usize)
    }

    /// Writes all bytes via shared reference (full-duplex relay safe).
    pub fn write_all_raw(&self, mut buf: &[u8]) -> io::Result<()> {
        while !buf.is_empty() {
            let len = buf.len().min(i32::MAX as usize) as i32;
            // SAFETY: `buf` is valid readable memory of length `len`; Winsock `send` is thread-safe.
            let n = unsafe { send(self.sock, buf.as_ptr(), len, 0) };
            if n == SOCKET_ERROR {
                // SAFETY: Reads thread-local Winsock error code.
                return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
            }
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "AF_HYPERV send returned 0",
                ));
            }
            buf = &buf[n as usize..];
        }
        Ok(())
    }

    /// Signals full shutdown (`SD_BOTH = 2`) on the socket without closing its handle.
    pub fn shutdown_both(&self) {
        if self.sock != INVALID_SOCKET {
            // SAFETY: `SD_BOTH = 2` wakes blocked `recv`/`send` calls on peer threads.
            let _ = unsafe { shutdown(self.sock, 2) };
        }
    }

    /// Signals write-side shutdown (`SD_SEND = 1`) so the guest sees stdin EOF.
    pub fn shutdown_write(&self) {
        if self.sock != INVALID_SOCKET {
            // SAFETY: `SD_SEND = 1` signals EOF on the send half of the owned socket.
            let _ = unsafe { shutdown(self.sock, 1) };
        }
    }
}

impl Drop for HvSocketStream {
    fn drop(&mut self) {
        if self.sock != INVALID_SOCKET {
            // SAFETY: Owned Winsock handle closed once on drop.
            let _ = unsafe { closesocket(self.sock) };
            self.sock = INVALID_SOCKET;
        }
    }
}

impl Read for HvSocketStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: `buf` is valid writable memory of length `len`.
        let n = unsafe { recv(self.sock, buf.as_mut_ptr(), len, 0) };
        if n == SOCKET_ERROR {
            // SAFETY: Reads thread-local Winsock error code.
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(n as usize)
    }
}

impl Write for HvSocketStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(i32::MAX as usize) as i32;
        // SAFETY: `buf` is valid readable memory of length `len`.
        let n = unsafe { send(self.sock, buf.as_ptr(), len, 0) };
        if n == SOCKET_ERROR {
            // SAFETY: Reads thread-local Winsock error code.
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(n as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Connects to `port` inside the HCS UtilityVM identified by `vm_runtime_id`, retrying until `timeout`.
pub fn connect_hvsock(
    vm_runtime_id: &str,
    port: u32,
    timeout: Duration,
) -> Result<HvSocketStream, String> {
    ensure_wsa()?;
    let vm_id = parse_guid(vm_runtime_id)?;
    let addr = SockAddrHv {
        family: AF_HYPERV as u16,
        reserved: 0,
        vm_id,
        service_id: vsock_service_guid(port),
    };
    let deadline = Instant::now() + timeout;

    loop {
        // SAFETY: Opening an `AF_HYPERV` stream socket with `HV_PROTOCOL_RAW`.
        let sock = unsafe { socket(AF_HYPERV, SOCK_STREAM, HV_PROTOCOL_RAW) };
        if sock == INVALID_SOCKET {
            // SAFETY: Reads thread-local Winsock error code.
            let err = unsafe { WSAGetLastError() };
            return Err(format!("socket(AF_HYPERV) failed (WSA {err})"));
        }
        let stream = HvSocketStream { sock };
        let remaining_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(50, 2_000) as u32;
        // SAFETY: `HVSOCKET_CONNECT_TIMEOUT` takes a `ULONG` millisecond timeout.
        let _ = unsafe {
            setsockopt(
                stream.sock,
                HV_PROTOCOL_RAW,
                HVSOCKET_CONNECT_TIMEOUT,
                (&remaining_ms as *const u32).cast(),
                size_of::<u32>() as i32,
            )
        };
        // SAFETY: `addr` matches `SOCKADDR_HV`.
        let rc = unsafe { connect(stream.sock, &addr, size_of::<SockAddrHv>() as i32) };
        if rc == 0 {
            stream.set_io_timeout(timeout);
            return Ok(stream);
        }
        // SAFETY: Reads thread-local Winsock error code.
        let last_err = unsafe { WSAGetLastError() };
        if Instant::now() >= deadline {
            return Err(format!(
                "AF_HYPERV connect to {vm_runtime_id}:{port} timed out (WSA {last_err})"
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Executes one framed `tinbox-proto` RPC call against `tinbox-guestd` over `AF_HYPERV`.
pub fn rpc_hvsock_call(
    vm_runtime_id: &str,
    req: &GuestRequest,
    timeout: Duration,
) -> Result<GuestResponse, String> {
    let mut stream = connect_hvsock(vm_runtime_id, GUEST_RPC_VSOCK_PORT, timeout)?;
    write_frame(&mut stream, req).map_err(|e| format!("AF_HYPERV write_frame failed: {e}"))?;
    read_frame(&mut stream).map_err(|e| format!("AF_HYPERV read_frame failed: {e}"))
}

fn read_exact_hvsock(stream: &HvSocketStream, buf: &mut [u8]) -> Result<bool, String> {
    let mut off = 0usize;
    while off < buf.len() {
        match stream.read_raw(&mut buf[off..]) {
            Ok(0) => {
                return if off == 0 {
                    Ok(false)
                } else {
                    Err("AF_HYPERV exec stream EOF mid-frame".to_owned())
                };
            }
            Ok(n) => off += n,
            Err(err)
                if err.kind() == io::ErrorKind::Interrupted
                    || err.kind() == io::ErrorKind::TimedOut
                    || err.raw_os_error() == Some(10060) =>
            {
                continue;
            }
            Err(err) => return Err(format!("AF_HYPERV exec recv failed: {err}")),
        }
    }
    Ok(true)
}

/// Connects to `GUEST_EXEC_VSOCK_PORT` inside the HCS UtilityVM and runs `spec`.
pub fn exec_hvsock(
    vm_runtime_id: &str,
    spec: &ExecSpec,
    interactive: bool,
    stream_stdout: bool,
    connect_timeout: Duration,
) -> Result<(String, i32), String> {
    let stream = connect_hvsock(vm_runtime_id, GUEST_EXEC_VSOCK_PORT, connect_timeout)?;
    let mut wire_spec = spec.clone();
    wire_spec.interactive = interactive;
    let payload =
        serde_json::to_vec(&wire_spec).map_err(|e| format!("Failed serializing ExecSpec: {e}"))?;
    stream
        .write_all_raw(&(payload.len() as u32).to_be_bytes())
        .map_err(|e| format!("AF_HYPERV exec header send failed: {e}"))?;
    stream
        .write_all_raw(&payload)
        .map_err(|e| format!("AF_HYPERV exec spec send failed: {e}"))?;
    stream.set_io_timeout(Duration::from_secs(2));

    let _raw_guard = RawTerminalGuard::enter(spec.tty);
    let arc = Arc::new(stream);
    let stdin_thread = interactive.then(|| {
        let writer = Arc::clone(&arc);
        thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => {
                        writer.shutdown_write();
                        break;
                    }
                    Ok(n) => {
                        if writer.write_all_raw(&buf[..n]).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        writer.shutdown_write();
                        break;
                    }
                }
            }
        })
    });

    let mut captured = Vec::new();
    let mut header = [0u8; 5];
    let mut data_buf = Vec::new();
    let mut exit_code: Option<i32> = None;
    while read_exact_hvsock(&arc, &mut header)? {
        let tag = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len > MAX_FRAME_LEN {
            return Err(format!("AF_HYPERV exec frame too large: {len}"));
        }
        match tag {
            EXEC_FRAME_DATA => {
                if len == 0 {
                    continue;
                }
                data_buf.resize(len, 0);
                if !read_exact_hvsock(&arc, &mut data_buf)? {
                    return Err("AF_HYPERV exec EOF inside data frame".to_owned());
                }
                if stream_stdout {
                    let mut out = io::stdout().lock();
                    if let Err(err) = out.write_all(&data_buf).and_then(|()| out.flush()) {
                        eprintln!("exec stdout write error: {err}");
                    }
                }
                captured.extend_from_slice(&data_buf);
            }
            EXEC_FRAME_EXIT => {
                if len != 4 {
                    return Err(format!("invalid AF_HYPERV exec exit frame length: {len}"));
                }
                let mut code_bytes = [0u8; 4];
                if !read_exact_hvsock(&arc, &mut code_bytes)? {
                    return Err("AF_HYPERV exec EOF inside exit frame".to_owned());
                }
                exit_code = Some(i32::from_be_bytes(code_bytes));
                if arc.write_all_raw(&[1]).is_err() {
                    // Peer may already be closing after sending EXEC_FRAME_EXIT.
                }
                break;
            }
            other => return Err(format!("unknown AF_HYPERV exec frame tag: {other}")),
        }
    }
    drop(stdin_thread);
    Ok((
        String::from_utf8_lossy(&captured).into_owned(),
        exit_code.unwrap_or(1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guid_and_maps_vsock_template() {
        let g = parse_guid("{4c68eade-a387-51fd-bcb3-eb761e254a54}").unwrap();
        assert_eq!(g.data1, 0x4c68_eade);
        assert_eq!(g.data2, 0xa387);
        assert_eq!(g.data3, 0x51fd);
        assert_eq!(g.data4, [0xbc, 0xb3, 0xeb, 0x76, 0x1e, 0x25, 0x4a, 0x54]);

        let svc = vsock_service_guid(5201);
        assert_eq!(svc.data1, 5201);
        assert_eq!(svc.data2, 0xfacb);
        assert_eq!(svc.data3, 0x11e6);
        assert_eq!(svc.data4, [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3]);

        assert!(parse_guid("not-a-guid").is_err());
        assert_eq!(size_of::<SockAddrHv>(), 36);
    }
}
