use crate::sys::{
    self, close_fd, last_err, last_errno, PollFd, SockAddrVm, AF_VSOCK, EAGAIN, EINTR, IPPROTO_TCP,
    POLLIN, SOCK_STREAM, SOL_SOCKET, SO_RCVBUF, SO_REUSEADDR, SO_SNDBUF,
    SO_VM_SOCKETS_BUFFER_MAX_SIZE, SO_VM_SOCKETS_BUFFER_SIZE, TCP_NODELAY, VMADDR_CID_ANY,
    VMADDR_CID_HOST,
};
use std::io;
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const RELAY_SOCK_BUF: c_int = 1024 * 1024;
pub const RELAY_VSOCK_MAX_BUF: u64 = 2 * 1024 * 1024;
pub const RELAY_VSOCK_BUF: u64 = 1024 * 1024;

pub fn poll_fds(fds: &mut [PollFd], timeout_ms: c_int) -> io::Result<usize> {
    loop {
        // SAFETY: fds slice is valid for fds.len() PollFd elements.
        let rc = unsafe { sys::poll(fds.as_mut_ptr(), fds.len() as u64, timeout_ms) };
        if rc < 0 {
            let err = last_errno();
            if err == EINTR {
                continue;
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        return Ok(rc as usize);
    }
}

pub fn set_vsock_bufs(fd: c_int) {
    let max_b: u64 = RELAY_VSOCK_MAX_BUF;
    let buf_b: u64 = RELAY_VSOCK_BUF;
    // SAFETY: AF_VSOCK buffer socket options take u64 pointers of size 8.
    unsafe {
        let _r1 = sys::setsockopt(
            fd,
            AF_VSOCK,
            SO_VM_SOCKETS_BUFFER_MAX_SIZE,
            &max_b as *const u64 as *const c_void,
            std::mem::size_of::<u64>() as u32,
        );
        let _r2 = sys::setsockopt(
            fd,
            AF_VSOCK,
            SO_VM_SOCKETS_BUFFER_SIZE,
            &buf_b as *const u64 as *const c_void,
            std::mem::size_of::<u64>() as u32,
        );
    }
}

pub fn set_tcp_fast(fd: c_int) {
    let one: c_int = 1;
    let buf: c_int = RELAY_SOCK_BUF;
    // SAFETY: Standard integer TCP/socket options.
    unsafe {
        let _r1 = sys::setsockopt(
            fd,
            IPPROTO_TCP,
            TCP_NODELAY,
            &one as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        let _r2 = sys::setsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVBUF,
            &buf as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
        let _r3 = sys::setsockopt(
            fd,
            SOL_SOCKET,
            SO_SNDBUF,
            &buf as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        );
    }
}

pub fn vsock_listen(port: u32, backlog: c_int) -> Result<c_int, String> {
    // SAFETY: Creating AF_VSOCK stream socket.
    let fd = unsafe { sys::socket(AF_VSOCK, SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(last_err(&format!("socket AF_VSOCK port {port}")));
    }
    if let Err(e) = sys::set_cloexec(fd) {
        eprintln!("[guestd] vsock set_cloexec: {e}");
    }
    let one: c_int = 1;
    // SAFETY: SO_REUSEADDR takes a c_int pointer.
    let _r = unsafe {
        sys::setsockopt(
            fd,
            SOL_SOCKET,
            SO_REUSEADDR,
            &one as *const c_int as *const c_void,
            std::mem::size_of::<c_int>() as u32,
        )
    };
    set_vsock_bufs(fd);
    let addr = SockAddrVm {
        svm_family: AF_VSOCK as u16,
        svm_reserved1: 0,
        svm_port: port,
        svm_cid: VMADDR_CID_ANY,
        svm_flags: 0,
        svm_zero: [0u8; 3],
    };
    // SAFETY: addr matches Linux struct sockaddr_vm (16 bytes).
    if unsafe {
        sys::bind(
            fd,
            &addr as *const SockAddrVm as *const c_void,
            std::mem::size_of::<SockAddrVm>() as u32,
        )
    } != 0
    {
        let err = last_err(&format!("bind AF_VSOCK:{port}"));
        close_fd(fd);
        return Err(err);
    }
    // SAFETY: Listening on bound vsock fd.
    if unsafe { sys::listen(fd, backlog) } != 0 {
        let err = last_err(&format!("listen AF_VSOCK:{port}"));
        close_fd(fd);
        return Err(err);
    }
    Ok(fd)
}

pub fn vsock_connect_host(port: u32) -> Result<c_int, String> {
    // SAFETY: Creating AF_VSOCK stream socket to connect to host.
    let fd = unsafe { sys::socket(AF_VSOCK, SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(last_err(&format!("socket AF_VSOCK connect port {port}")));
    }
    if let Err(e) = sys::set_cloexec(fd) {
        eprintln!("[guestd] vsock connect set_cloexec: {e}");
    }
    let addr = SockAddrVm {
        svm_family: AF_VSOCK as u16,
        svm_reserved1: 0,
        svm_port: port,
        svm_cid: VMADDR_CID_HOST,
        svm_flags: 0,
        svm_zero: [0u8; 3],
    };
    // SAFETY: addr matches Linux struct sockaddr_vm (16 bytes).
    if unsafe {
        sys::connect(
            fd,
            &addr as *const SockAddrVm as *const c_void,
            std::mem::size_of::<SockAddrVm>() as u32,
        )
    } != 0
    {
        let err = last_err(&format!("connect AF_VSOCK host:{port}"));
        close_fd(fd);
        return Err(err);
    }
    Ok(fd)
}

pub fn vsock_accept(listen_fd: c_int) -> io::Result<c_int> {
    let mut peer = SockAddrVm {
        svm_family: 0,
        svm_reserved1: 0,
        svm_port: 0,
        svm_cid: 0,
        svm_flags: 0,
        svm_zero: [0u8; 3],
    };
    let mut len = std::mem::size_of::<SockAddrVm>() as u32;
    loop {
        // SAFETY: peer and len are valid writable pointers matching sockaddr_vm.
        let fd = unsafe {
            sys::accept(
                listen_fd,
                &mut peer as *mut SockAddrVm as *mut c_void,
                &mut len,
            )
        };
        if fd < 0 {
            let err = last_errno();
            if err == EINTR {
                continue;
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        if let Err(e) = sys::set_cloexec(fd) {
            eprintln!("[guestd] vsock set_cloexec: {e}");
        }
        set_vsock_bufs(fd);
        return Ok(fd);
    }
}

pub fn drain_pipe_nonblock(fd: c_int) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: buf is valid writable memory.
        let n = unsafe { sys::read(fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n <= 0 {
            if n < 0 && last_errno() == EAGAIN {
                break;
            }
            break;
        }
    }
}

pub fn poll_readable(fd: c_int, timeout_ms: c_int) -> bool {
    let mut pfd = [PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    }];
    matches!(poll_fds(&mut pfd, timeout_ms), Ok(n) if n > 0 && (pfd[0].revents & POLLIN) != 0)
}

pub fn serve_vsock_loop<F>(
    port: u32,
    backlog: c_int,
    label: &str,
    shutdown: &Arc<AtomicBool>,
    mut on_client: F,
) -> Result<(), String>
where
    F: FnMut(c_int),
{
    let mut listen_fd = -1;
    let mut last_err_msg = String::new();
    for attempt in 0..100 {
        if shutdown.load(Ordering::Relaxed) {
            return Ok(());
        }
        match vsock_listen(port, backlog) {
            Ok(fd) => {
                listen_fd = fd;
                break;
            }
            Err(e) => {
                last_err_msg = e;
                if attempt == 0 || attempt % 20 == 19 {
                    eprintln!("[guestd] {label} vsock_listen retry {attempt}: {last_err_msg}");
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    if listen_fd < 0 {
        return Err(last_err_msg);
    }
    eprintln!("[guestd] {label} server listening on AF_VSOCK:{port}");
    while !shutdown.load(Ordering::Relaxed) {
        if !poll_readable(listen_fd, 250) {
            continue;
        }
        let client_fd = match vsock_accept(listen_fd) {
            Ok(fd) => fd,
            Err(e) => {
                eprintln!("[guestd] {label} accept error: {e}");
                continue;
            }
        };
        on_client(client_fd);
    }
    close_fd(listen_fd);
    Ok(())
}
