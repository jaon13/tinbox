use crate::sys::{
    self, close_fd, last_err, last_errno, set_cloexec, set_nonblock, PollFd, SockAddrIn, AF_INET,
    EAGAIN, EINTR, POLLERR, POLLHUP, POLLIN, POLLOUT, SHUT_WR, SOCK_STREAM,
};
use crate::sys_fs::{poll_fds, read_exact_fd, serve_vsock_loop, set_tcp_fast, set_vsock_bufs};
use std::os::raw::{c_int, c_void};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use tinbox_proto::{decode_proxy_header, GUEST_PROXY_VSOCK_PORT, PROXY_HEADER_LEN};

const RELAY_BUF_SIZE: usize = 256 * 1024;

fn tcp_connect(ip: [u8; 4], port: u16) -> Result<c_int, String> {
    // SAFETY: Creating AF_INET stream socket.
    let fd = unsafe { sys::socket(AF_INET, SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(last_err("proxy socket AF_INET"));
    }
    if let Err(e) = set_cloexec(fd) {
        eprintln!("[guestd] proxy set_cloexec: {e}");
    }
    set_tcp_fast(fd);
    let addr = SockAddrIn {
        sin_family: AF_INET as u16,
        sin_port: port.to_be(),
        sin_addr: ip,
        sin_zero: [0u8; 8],
    };
    // SAFETY: addr matches Linux struct sockaddr_in (16 bytes).
    if unsafe {
        sys::connect(
            fd,
            &addr as *const SockAddrIn as *const c_void,
            std::mem::size_of::<SockAddrIn>() as u32,
        )
    } != 0
    {
        let err = last_err(&format!(
            "proxy connect {}.{}.{}.{}:{port}",
            ip[0], ip[1], ip[2], ip[3]
        ));
        close_fd(fd);
        return Err(err);
    }
    Ok(fd)
}

struct HalfBuf {
    data: Vec<u8>,
    off: usize,
    len: usize,
    eof_in: bool,
    shut_out: bool,
}

impl HalfBuf {
    fn new() -> Self {
        Self {
            data: vec![0u8; RELAY_BUF_SIZE],
            off: 0,
            len: 0,
            eof_in: false,
            shut_out: false,
        }
    }

    fn read_from(&mut self, fd: c_int) {
        while !self.eof_in && self.len < self.data.len() {
            if self.len == 0 {
                self.off = 0;
            } else if self.off > 0 && self.off + self.len == self.data.len() {
                self.data.copy_within(self.off..self.off + self.len, 0);
                self.off = 0;
            }
            let start = self.off + self.len;
            let avail = self.data.len() - start;
            if avail == 0 {
                break;
            }
            // SAFETY: start..start+avail is strictly within self.data allocation.
            let n = unsafe { sys::read(fd, self.data[start..].as_mut_ptr() as *mut c_void, avail) };
            if n > 0 {
                self.len += n as usize;
            } else if n == 0 {
                self.eof_in = true;
            } else {
                let err = last_errno();
                if err == EINTR {
                    continue;
                }
                if err != EAGAIN {
                    self.eof_in = true;
                }
                break;
            }
        }
    }

    fn write_to(&mut self, fd: c_int) -> bool {
        while self.len > 0 {
            let end = self.off + self.len;
            // SAFETY: self.off..end is strictly within self.data allocation.
            let n = unsafe {
                sys::write(
                    fd,
                    self.data[self.off..end].as_ptr() as *const c_void,
                    self.len,
                )
            };
            if n > 0 {
                self.off += n as usize;
                self.len -= n as usize;
                if self.len == 0 {
                    self.off = 0;
                }
            } else if n < 0 {
                let err = last_errno();
                if err == EINTR {
                    continue;
                }
                if err == EAGAIN {
                    return true;
                }
                return false;
            } else {
                return false;
            }
        }
        true
    }
}

fn relay_bidirectional(fd_a: c_int, fd_b: c_int) {
    if let Err(e) = set_nonblock(fd_a) {
        eprintln!("[guestd] proxy nonblock a: {e}");
    }
    if let Err(e) = set_nonblock(fd_b) {
        eprintln!("[guestd] proxy nonblock b: {e}");
    }
    let mut ab = HalfBuf::new();
    let mut ba = HalfBuf::new();

    while !(ab.shut_out && ba.shut_out) {
        let ev_a = (if !ab.eof_in && ab.len < ab.data.len() {
            POLLIN
        } else {
            0
        }) | (if ba.len > 0 { POLLOUT } else { 0 });
        let ev_b = (if !ba.eof_in && ba.len < ba.data.len() {
            POLLIN
        } else {
            0
        }) | (if ab.len > 0 { POLLOUT } else { 0 });
        if ev_a == 0 && ev_b == 0 {
            break;
        }
        let mut pfds = [
            PollFd {
                fd: if ev_a != 0 { fd_a } else { -1 },
                events: ev_a,
                revents: 0,
            },
            PollFd {
                fd: if ev_b != 0 { fd_b } else { -1 },
                events: ev_b,
                revents: 0,
            },
        ];
        if poll_fds(&mut pfds, 1000).is_err() {
            break;
        }
        if (pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
            ab.read_from(fd_a);
        }
        if (pfds[1].revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
            ba.read_from(fd_b);
        }
        if ab.len > 0 && !ab.write_to(fd_b) {
            ab.len = 0;
            ab.eof_in = true;
            ba.eof_in = true;
        }
        if ba.len > 0 && !ba.write_to(fd_a) {
            ba.len = 0;
            ba.eof_in = true;
            ab.eof_in = true;
        }
        if ab.eof_in && ab.len == 0 && !ab.shut_out {
            // SAFETY: Half-close downstream write direction after upstream EOF drained.
            let _s = unsafe { sys::shutdown(fd_b, SHUT_WR) };
            ab.shut_out = true;
        }
        if ba.eof_in && ba.len == 0 && !ba.shut_out {
            // SAFETY: Half-close upstream write direction after downstream EOF drained.
            let _s = unsafe { sys::shutdown(fd_a, SHUT_WR) };
            ba.shut_out = true;
        }
    }
}

fn handle_proxy_client(vsock_fd: c_int) {
    set_vsock_bufs(vsock_fd);
    let mut hdr = [0u8; PROXY_HEADER_LEN];
    if let Err(e) = read_exact_fd(vsock_fd, &mut hdr) {
        eprintln!("[guestd] proxy read header: {e}");
        close_fd(vsock_fd);
        return;
    }
    let (ip, port) = decode_proxy_header(&hdr);
    let tcp_fd = match tcp_connect(ip, port) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("[guestd] {e}");
            close_fd(vsock_fd);
            return;
        }
    };
    relay_bidirectional(vsock_fd, tcp_fd);
    close_fd(tcp_fd);
    close_fd(vsock_fd);
}

pub fn serve(shutdown: Arc<AtomicBool>) -> Result<(), String> {
    serve_vsock_loop(
        GUEST_PROXY_VSOCK_PORT,
        64,
        "Proxy",
        &shutdown,
        |client_fd| {
            let _h = thread::spawn(move || handle_proxy_client(client_fd));
        },
    )
}
