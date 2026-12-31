mod dhcp;
mod dns;
mod erofs_extract;
mod exec;
mod init;
mod nat;
mod netlink;
mod oci;
mod oci_caps;
mod oci_helpers;
mod oci_launch;
mod oci_mounts;
mod plan9;
mod proxy;
mod rpc;
mod scsi_fs;
mod sys;
mod sys_ffi;
mod sys_fs;
mod sys_sock;

use oci::ContainerManager;
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;
use std::thread;
use sys::{
    close_fd, ignore_signal, install_signal_handler, last_errno, set_cloexec, set_nonblock,
    waitpid_nohang, ECHILD, SIGCHLD, SIGPIPE,
};
use sys_fs::{drain_pipe_nonblock, make_pipe, poll_readable};

static REAPER_PIPE_WR: AtomicI32 = AtomicI32::new(-1);

extern "C" fn handle_sigchld(_sig: c_int) {
    let fd = REAPER_PIPE_WR.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: write() of 1 byte to a non-blocking pipe is async-signal-safe.
        let _n = unsafe { sys::write(fd, &byte as *const u8 as *const c_void, 1) };
    }
}

fn spawn_reaper(
    mgr: ContainerManager,
    shutdown: Arc<AtomicBool>,
) -> Option<thread::JoinHandle<()>> {
    let (rd, wr) = match make_pipe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[guestd] reaper pipe failed: {e}");
            return None;
        }
    };
    if let Err(e) = set_cloexec(rd) {
        eprintln!("[guestd] reaper rd cloexec: {e}");
    }
    if let Err(e) = set_cloexec(wr) {
        eprintln!("[guestd] reaper wr cloexec: {e}");
    }
    if let Err(e) = set_nonblock(rd) {
        eprintln!("[guestd] reaper rd nonblock: {e}");
    }
    if let Err(e) = set_nonblock(wr) {
        eprintln!("[guestd] reaper wr nonblock: {e}");
    }
    REAPER_PIPE_WR.store(wr, Ordering::Release);
    install_signal_handler(SIGCHLD, handle_sigchld);

    let handle = thread::spawn(move || {
        while !shutdown.load(Ordering::Relaxed) {
            if poll_readable(rd, 250) {
                drain_pipe_nonblock(rd);
            }
            loop {
                match waitpid_nohang(-1) {
                    Ok(Some((pid, status))) => {
                        mgr.on_child_exit(pid, status);
                    }
                    Ok(None) => break,
                    Err(ECHILD) => break,
                    Err(err) => {
                        if err != sys::EINTR {
                            eprintln!("[guestd] waitpid error: {err} (last={})", last_errno());
                        }
                        break;
                    }
                }
            }
        }
        REAPER_PIPE_WR.store(-1, Ordering::Release);
        close_fd(rd);
        close_fd(wr);
    });
    Some(handle)
}

fn main() {
    let pid =
        // SAFETY: getpid() takes no arguments and cannot fail.
        unsafe { sys::getpid() };
    eprintln!("[guestd] tinbox-guestd PID {pid} starting");
    ignore_signal(SIGPIPE);

    if let Err(e) = init::bootstrap() {
        eprintln!("[guestd] bootstrap error: {e}");
    }

    let shutdown = Arc::new(AtomicBool::new(false));
    let dns_table = dns::new_table();
    let mgr = ContainerManager::new(dns_table.clone());

    let reaper_handle = spawn_reaper(mgr.clone(), shutdown.clone());

    let dns_handle = {
        let t = dns_table.clone();
        let s = shutdown.clone();
        thread::spawn(move || dns::serve(t, s))
    };
    let proxy_handle = {
        let s = shutdown.clone();
        thread::spawn(move || {
            if let Err(e) = proxy::serve(s) {
                eprintln!("[guestd] proxy server exited: {e}");
            }
        })
    };
    let exec_handle = {
        let m = mgr.clone();
        let s = shutdown.clone();
        thread::spawn(move || {
            if let Err(e) = exec::serve(m, s) {
                eprintln!("[guestd] exec server exited: {e}");
            }
        })
    };

    if let Err(e) = rpc::serve(mgr.clone(), dns_table, shutdown.clone()) {
        eprintln!("[guestd] rpc server error: {e}");
    }

    shutdown.store(true, Ordering::SeqCst);
    mgr.stop_all();

    if let Err(e) = dns_handle.join() {
        eprintln!("[guestd] dns thread join error: {e:?}");
    }
    if let Err(e) = proxy_handle.join() {
        eprintln!("[guestd] proxy thread join error: {e:?}");
    }
    if let Err(e) = exec_handle.join() {
        eprintln!("[guestd] exec thread join error: {e:?}");
    }
    if let Some(h) = reaper_handle {
        if let Err(e) = h.join() {
            eprintln!("[guestd] reaper thread join error: {e:?}");
        }
    }

    eprintln!("[guestd] shutting down VM");
    sys::power_off();
}
