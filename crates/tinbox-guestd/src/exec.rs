use crate::oci::ContainerManager;
use crate::oci_caps::{apply_user, resolve_user};
use crate::oci_launch::exec_with_path;
use crate::sys::{
    self, close_fd, cstr, decode_wait_status, last_err, last_errno, set_nonblock, setns_fd, PollFd,
    WinSize, CLONE_NEWCGROUP, CLONE_NEWIPC, CLONE_NEWNET, CLONE_NEWNS, CLONE_NEWPID, CLONE_NEWUTS,
    EAGAIN, EINTR, O_CLOEXEC, O_RDONLY, POLLERR, POLLHUP, POLLIN, POLLOUT, TIOCSCTTY, TIOCSWINSZ,
};
use crate::sys_fs::{
    make_pipe, openpty_raw, poll_fds, read_exact_fd, read_fd, serve_vsock_loop, write_all_fd,
};
use std::ffi::CString;
use std::io;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use tinbox_proto::{
    ExecSpec, EXEC_FRAME_DATA, EXEC_FRAME_EXIT, GUEST_EXEC_VSOCK_PORT, MAX_FRAME_LEN,
};

const NS_TYPES: &[(&str, c_int)] = &[
    ("ipc", CLONE_NEWIPC),
    ("uts", CLONE_NEWUTS),
    ("net", CLONE_NEWNET),
    ("pid", CLONE_NEWPID),
    ("cgroup", CLONE_NEWCGROUP),
    ("mnt", CLONE_NEWNS),
];

fn read_exec_spec(fd: c_int) -> Result<ExecSpec, String> {
    let mut len_buf = [0u8; 4];
    read_exact_fd(fd, &mut len_buf).map_err(|e| format!("exec read length: {e}"))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(format!("invalid exec spec length: {len}"));
    }
    let mut buf = vec![0u8; len];
    read_exact_fd(fd, &mut buf).map_err(|e| format!("exec read payload: {e}"))?;
    serde_json::from_slice(&buf).map_err(|e| format!("exec parse json: {e}"))
}

fn enter_namespaces(ns_pid: i32) -> Result<(), String> {
    let mut fds = Vec::with_capacity(NS_TYPES.len());
    for &(name, nstype) in NS_TYPES {
        let path = format!("/proc/{ns_pid}/ns/{name}");
        let c_path = cstr(&path)?;
        // SAFETY: Opening /proc/<pid>/ns/<type> read-only with O_CLOEXEC.
        let fd = unsafe { sys::open(c_path.as_ptr(), O_RDONLY | O_CLOEXEC) };
        if fd < 0 {
            if name == "cgroup" {
                continue;
            }
            for (open_fd, _) in fds {
                close_fd(open_fd);
            }
            return Err(last_err(&format!("open {path}")));
        }
        fds.push((fd, nstype));
    }
    let mut err_msg = None;
    for &(fd, nstype) in &fds {
        if let Err(e) = setns_fd(fd, nstype) {
            err_msg = Some(e);
            break;
        }
    }
    for (fd, _) in fds {
        close_fd(fd);
    }
    match err_msg {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn write_all_poll_fd(fd: c_int, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: buf is valid readable memory of length buf.len().
        let n = unsafe { sys::write(fd, buf.as_ptr() as *const c_void, buf.len()) };
        if n < 0 {
            let err = last_errno();
            if err == EINTR {
                continue;
            }
            if err == EAGAIN {
                let mut pfd = [PollFd {
                    fd,
                    events: POLLOUT,
                    revents: 0,
                }];
                if poll_fds(&mut pfd, 1000).is_err() {
                    return Err(io::Error::from_raw_os_error(last_errno()));
                }
                if (pfd[0].revents & (POLLERR | POLLHUP)) != 0 {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "vsock closed"));
                }
                continue;
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

fn write_exec_frame(fd: c_int, tag: u8, payload: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 5];
    header[0] = tag;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    write_all_poll_fd(fd, &header)?;
    if !payload.is_empty() {
        write_all_poll_fd(fd, payload)?;
    }
    Ok(())
}

fn send_exec_error(fd: c_int, msg: &str, code: i32) {
    if let Err(e) = write_exec_frame(fd, EXEC_FRAME_DATA, msg.as_bytes()) {
        eprintln!("[guestd] exec error frame write failed: {e}");
    } else if let Err(e) = write_exec_frame(fd, EXEC_FRAME_EXIT, &code.to_be_bytes()) {
        eprintln!("[guestd] exec error exit frame write failed: {e}");
    } else {
        wait_client_close(fd, 2000);
    }
    close_fd(fd);
}

fn wait_client_close(fd: c_int, timeout_ms: c_int) {
    let mut pfd = [PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    }];
    let _p = poll_fds(&mut pfd, timeout_ms);
}

fn relay_exec_io(
    vsock_fd: c_int,
    io_in_wr: c_int,
    io_out_rd: c_int,
    is_pty: bool,
    interactive: bool,
) {
    if let Err(e) = set_nonblock(vsock_fd) {
        eprintln!("[guestd] exec nonblock vsock: {e}");
    }
    if let Err(e) = set_nonblock(io_out_rd) {
        eprintln!("[guestd] exec nonblock out: {e}");
    }
    let mut buf = vec![0u8; 65536];
    let mut in_open = interactive;
    let mut out_open = true;
    while out_open {
        let mut pfds = [
            PollFd {
                fd: if in_open { vsock_fd } else { -1 },
                events: POLLIN,
                revents: 0,
            },
            PollFd {
                fd: io_out_rd,
                events: POLLIN,
                revents: 0,
            },
        ];
        if poll_fds(&mut pfds, 250).is_err() {
            break;
        }
        if in_open && (pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
            match read_fd(vsock_fd, &mut buf) {
                Ok(0) => {
                    in_open = false;
                    if !is_pty {
                        close_fd(io_in_wr);
                    }
                }
                Ok(n) => {
                    if write_all_fd(io_in_wr, &buf[..n]).is_err() {
                        in_open = false;
                    }
                }
                Err(e) if e.raw_os_error() == Some(EAGAIN) => {}
                Err(_) => {
                    in_open = false;
                    if !is_pty {
                        close_fd(io_in_wr);
                    }
                }
            }
        }
        if (pfds[1].revents & (POLLIN | POLLHUP | POLLERR)) != 0 {
            match read_fd(io_out_rd, &mut buf) {
                Ok(0) => out_open = false,
                Ok(n) => {
                    if write_exec_frame(vsock_fd, EXEC_FRAME_DATA, &buf[..n]).is_err() {
                        out_open = false;
                    }
                }
                Err(e) if e.raw_os_error() == Some(EAGAIN) => {}
                Err(_) => out_open = false,
            }
        }
    }
    if in_open && !is_pty {
        close_fd(io_in_wr);
    }
}

fn handle_exec_client(client_fd: c_int, mgr: ContainerManager) {
    let spec = match read_exec_spec(client_fd) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[guestd] exec spec error: {e}");
            close_fd(client_fd);
            return;
        }
    };
    let ns_pid = match mgr.lookup_ns_pid(&spec.container_id) {
        Ok(p) => p,
        Err(e) => {
            send_exec_error(client_fd, &format!("error: {e}\n"), 1);
            return;
        }
    };
    let c_argv: Vec<CString> = match spec
        .cmd
        .iter()
        .map(|s| cstr(s))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(v) if !v.is_empty() => v,
        _ => {
            send_exec_error(client_fd, "error: invalid exec command\n", 1);
            return;
        }
    };
    let mut env = spec.env.clone();
    if !env.iter().any(|e| e.starts_with("PATH=")) {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string());
    }
    let path_env = env
        .iter()
        .find_map(|s| s.strip_prefix("PATH="))
        .unwrap_or("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
        .to_string();
    let c_envp: Vec<CString> = match env.iter().map(|s| cstr(s)).collect() {
        Ok(v) => v,
        Err(_) => {
            send_exec_error(client_fd, "error: invalid exec env\n", 1);
            return;
        }
    };
    let c_workdir = cstr(spec.workdir.as_deref().unwrap_or("/")).ok();

    let (io_in_wr, io_out_rd, child_in, child_out, pty_master) = if spec.tty {
        match openpty_raw() {
            Ok((m, s, _)) => {
                if spec.cols > 0 && spec.rows > 0 {
                    let ws = WinSize {
                        ws_row: spec.rows,
                        ws_col: spec.cols,
                        ws_xpixel: 0,
                        ws_ypixel: 0,
                    };
                    // SAFETY: TIOCSWINSZ takes pointer to valid WinSize struct.
                    let _r = unsafe { sys::ioctl(m, TIOCSWINSZ, &ws) };
                }
                (m, m, s, s, Some(m))
            }
            Err(e) => {
                send_exec_error(client_fd, &format!("error: openpty failed: {e}\n"), 1);
                return;
            }
        }
    } else {
        match (make_pipe(), make_pipe()) {
            (Ok((in_r, in_w)), Ok((out_r, out_w))) => (in_w, out_r, in_r, out_w, None),
            _ => {
                send_exec_error(client_fd, "error: pipe creation failed\n", 1);
                return;
            }
        }
    };
    let (status_rd, status_wr) = match make_pipe() {
        Ok(p) => p,
        Err(_) => {
            if let Some(m) = pty_master {
                close_fd(m);
                close_fd(child_in);
            } else {
                for fd in [io_in_wr, io_out_rd, child_in, child_out] {
                    close_fd(fd);
                }
            }
            send_exec_error(client_fd, "error: status pipe creation failed\n", 1);
            return;
        }
    };

    // SAFETY: Fork helper that enters container namespaces via setns before spawning exec target.
    let helper_pid = unsafe { sys::fork() };
    if helper_pid < 0 {
        close_fd(status_rd);
        close_fd(status_wr);
        if let Some(m) = pty_master {
            close_fd(m);
            close_fd(child_in);
        } else {
            for fd in [io_in_wr, io_out_rd, child_in, child_out] {
                close_fd(fd);
            }
        }
        send_exec_error(client_fd, "error: fork failed\n", 126);
        return;
    }
    if helper_pid == 0 {
        close_fd(status_rd);
        if let Some(m) = pty_master {
            close_fd(m);
        } else {
            close_fd(io_in_wr);
            close_fd(io_out_rd);
        }
        close_fd(client_fd);
        if let Err(e) = enter_namespaces(ns_pid) {
            eprintln!("[guestd] exec setns failed: {e}");
            let _w = write_all_fd(status_wr, &126i32.to_be_bytes());
            close_fd(status_wr);
            // SAFETY: Immediate exit in helper child.
            unsafe { sys::_exit(126) };
        }
        // SAFETY: Fork inside target PID namespace so exec process runs inside container.
        let pid = unsafe { sys::fork() };
        if pid < 0 {
            let _w = write_all_fd(status_wr, &126i32.to_be_bytes());
            close_fd(status_wr);
            // SAFETY: Immediate exit on fork error.
            unsafe { sys::_exit(126) };
        }
        if pid > 0 {
            close_fd(child_in);
            if child_out != child_in {
                close_fd(child_out);
            }
            let mut status: i32 = 0;
            // SAFETY: Helper waits for exec child exit status.
            let _w = unsafe { sys::waitpid(pid, &mut status, 0) };
            let code = decode_wait_status(status);
            let _sw = write_all_fd(status_wr, &code.to_be_bytes());
            close_fd(status_wr);
            // SAFETY: Exit helper with exec child status.
            unsafe { sys::_exit(code) };
        }
        close_fd(status_wr);
        // SAFETY: Wire PTY or pipes as stdin/stdout/stderr and attach controlling terminal.
        unsafe {
            let _s = sys::setsid();
            if spec.tty {
                let _t = sys::ioctl(child_in, TIOCSCTTY, 0);
            }
            let _d0 = sys::dup2(child_in, 0);
            let _d1 = sys::dup2(child_out, 1);
            let _d2 = sys::dup2(child_out, 2);
        }
        if child_in > 2 {
            close_fd(child_in);
        }
        if child_out != child_in && child_out > 2 {
            close_fd(child_out);
        }
        if let Some(ref wd) = c_workdir {
            // SAFETY: wd is valid NUL-terminated path pointer.
            if unsafe { sys::chdir(wd.as_ptr()) } != 0 {
                // SAFETY: Fallback to / if workdir missing.
                let _c = unsafe { sys::chdir(b"/\0".as_ptr() as *const c_char) };
            }
        }
        let identity = resolve_user("", spec.user.as_deref());
        if let Err(e) = apply_user(&identity) {
            eprintln!("[guestd] exec apply_user: {e}");
            // SAFETY: Exit on privilege switch error.
            unsafe { sys::_exit(126) };
        }
        exec_with_path(&c_argv, &c_envp, &path_env);
    }

    close_fd(status_wr);
    close_fd(child_in);
    if child_out != child_in {
        close_fd(child_out);
    }
    if !spec.interactive && !spec.tty {
        close_fd(io_in_wr);
    }
    relay_exec_io(client_fd, io_in_wr, io_out_rd, spec.tty, spec.interactive);
    if let Some(m) = pty_master {
        close_fd(m);
    } else {
        close_fd(io_out_rd);
    }
    // Read exit code via dedicated status pipe so main.rs SIGCHLD reaper (`waitpid(-1, WNOHANG)`)
    // cannot steal `helper_pid`'s exit status and turn it into ECHILD -> rc=1.
    let mut code_buf = [0u8; 4];
    let pipe_code = read_exact_fd(status_rd, &mut code_buf)
        .ok()
        .map(|()| i32::from_be_bytes(code_buf));
    close_fd(status_rd);
    let mut status: i32 = 0;
    // SAFETY: Best-effort reap in case SIGCHLD reaper has not yet collected helper_pid.
    let rc = unsafe { sys::waitpid(helper_pid, &mut status, 0) };
    let exit_code = pipe_code.unwrap_or_else(|| {
        if rc > 0 {
            decode_wait_status(status)
        } else {
            1
        }
    });
    if let Err(e) = write_exec_frame(client_fd, EXEC_FRAME_EXIT, &exit_code.to_be_bytes()) {
        eprintln!("[guestd] exec exit frame write failed: {e}");
    } else {
        // Wait for the Windows host to ACK or close after reading EXEC_FRAME_EXIT so OpenVMM
        // hybrid vsock never discards buffered exit bytes on an eager guest SHUT_WR/RST.
        wait_client_close(client_fd, 2000);
    }
    close_fd(client_fd);
}

pub fn serve(mgr: ContainerManager, shutdown: Arc<AtomicBool>) -> Result<(), String> {
    serve_vsock_loop(GUEST_EXEC_VSOCK_PORT, 32, "Exec", &shutdown, |client_fd| {
        let m = mgr.clone();
        let _h = thread::spawn(move || handle_exec_client(client_fd, m));
    })
}
