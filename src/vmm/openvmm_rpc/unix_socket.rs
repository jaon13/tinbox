//! RAII Windows `AF_UNIX` stream and listener wrappers built on WinSock2.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::winsock::{
    accept, bind, build_sockaddr_un, closesocket, connect, ensure_winsock, listen, recv, select,
    send, set_socket_buf_size, set_socket_timeout, shutdown, socket, wsa_last_error, FdSet,
    TimeVal, AF_UNIX, INVALID_SOCKET, SD_BOTH, SD_SEND, SOCKET_ERROR, SOCK_STREAM, SO_RCVBUF,
    SO_RCVTIMEO, SO_SNDBUF, SO_SNDTIMEO, WSAETIMEDOUT,
};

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
