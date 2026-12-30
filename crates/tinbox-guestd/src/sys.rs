#![allow(dead_code)]

pub use crate::sys_ffi::*;

use std::ffi::{CStr, CString};
use std::io;
use std::os::raw::{c_char, c_int, c_long, c_ulong, c_void};

pub fn last_errno() -> c_int {
    // SAFETY: __errno_location returns a valid thread-local errno pointer on musl/Linux.
    unsafe { *__errno_location() }
}

pub fn last_err(ctx: &str) -> String {
    let e = io::Error::from_raw_os_error(last_errno());
    format!("{ctx}: {e}")
}

pub fn cstr(s: &str) -> Result<CString, String> {
    CString::new(s).map_err(|_| format!("interior NUL in string: {s:?}"))
}

pub fn makedev(major: u64, minor: u64) -> u64 {
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12) | ((major & !0xfff) << 32)
}

pub fn mount_fs(
    src: &str,
    target: &str,
    fstype: &str,
    flags: c_ulong,
    data: Option<&str>,
) -> Result<(), String> {
    let c_src = cstr(src)?;
    let c_tgt = cstr(target)?;
    let c_fs = if fstype.is_empty() {
        None
    } else {
        Some(cstr(fstype)?)
    };
    let c_data = match data {
        Some(d) => Some(cstr(d)?),
        None => None,
    };
    let fs_ptr = c_fs.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
    let data_ptr = c_data
        .as_ref()
        .map_or(std::ptr::null(), |s| s.as_ptr() as *const c_void);
    // SAFETY: All CString pointers remain valid for the duration of the mount syscall.
    let rc = unsafe { mount(c_src.as_ptr(), c_tgt.as_ptr(), fs_ptr, flags, data_ptr) };
    if rc != 0 {
        return Err(last_err(&format!("mount {src} -> {target} ({fstype})")));
    }
    Ok(())
}

pub fn mount_null(target: &str, flags: c_ulong) -> Result<(), String> {
    let c_tgt = cstr(target)?;
    // SAFETY: c_tgt is valid NUL-terminated; NULL source/fstype/data are valid for remount/propagation.
    let rc = unsafe {
        mount(
            std::ptr::null(),
            c_tgt.as_ptr(),
            std::ptr::null(),
            flags,
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(last_err(&format!("mount flags {flags:#x} on {target}")));
    }
    Ok(())
}

pub fn umount_detach(target: &str) -> Result<(), String> {
    let c_tgt = cstr(target)?;
    // SAFETY: c_tgt is valid NUL-terminated path.
    let rc = unsafe { umount2(c_tgt.as_ptr(), MNT_DETACH) };
    if rc != 0 {
        return Err(last_err(&format!("umount2 {target}")));
    }
    Ok(())
}

pub fn pivot_root(new_root: &str, put_old: &str) -> Result<(), String> {
    let c_new = cstr(new_root)?;
    let c_old = cstr(put_old)?;
    // SAFETY: SYS_pivot_root takes two valid NUL-terminated directory paths.
    let rc = unsafe { syscall(SYS_PIVOT_ROOT, c_new.as_ptr(), c_old.as_ptr()) };
    if rc != 0 {
        return Err(last_err(&format!("pivot_root {new_root} {put_old}")));
    }
    Ok(())
}

pub fn setns_fd(fd: c_int, nstype: c_int) -> Result<(), String> {
    // SAFETY: fd is an open namespace fd and nstype is a valid CLONE_NEW* flag or 0.
    let rc = unsafe { syscall(SYS_SETNS, fd, nstype) };
    if rc != 0 {
        return Err(last_err(&format!("setns(fd={fd}, nstype={nstype:#x})")));
    }
    Ok(())
}

pub fn capset_v3(eff: u64, perm: u64, inh: u64) -> Result<(), String> {
    let hdr = CapHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let data = [
        CapData {
            effective: eff as u32,
            permitted: perm as u32,
            inheritable: inh as u32,
        },
        CapData {
            effective: (eff >> 32) as u32,
            permitted: (perm >> 32) as u32,
            inheritable: (inh >> 32) as u32,
        },
    ];
    // SAFETY: hdr and data match Linux capability v3 ABI layout (2 elements of CapData).
    let rc = unsafe { syscall(SYS_CAPSET, &hdr as *const CapHeader, data.as_ptr()) };
    if rc != 0 {
        return Err(last_err("capset"));
    }
    Ok(())
}

pub fn prctl_checked(option: c_int, arg2: c_ulong, arg3: c_ulong) -> Result<(), String> {
    // SAFETY: Caller supplies valid PR_* option and integer arguments.
    let rc = unsafe { prctl(option, arg2, arg3, 0, 0) };
    if rc != 0 {
        return Err(last_err(&format!("prctl({option}, {arg2})")));
    }
    Ok(())
}

pub fn set_rlimit(resource: c_int, soft: u64, hard: u64) -> Result<(), String> {
    let rl = RLimit {
        rlim_cur: soft,
        rlim_max: hard,
    };
    // SAFETY: rl is a valid stack-allocated RLimit matching Linux ABI.
    let rc = unsafe { setrlimit(resource, &rl) };
    if rc != 0 {
        return Err(last_err(&format!("setrlimit({resource})")));
    }
    Ok(())
}

pub fn ignore_signal(sig: c_int) {
    // SAFETY: SIG_IGN is a valid signal disposition constant.
    let _prev = unsafe { signal(sig, SIG_IGN) };
}

pub fn install_signal_handler(sig: c_int, handler: SigHandler) {
    // SAFETY: handler has extern "C" fn(c_int) ABI and performs only async-signal-safe work.
    let _prev = unsafe { signal(sig, handler as usize) };
}

pub fn waitpid_nohang(pid: c_int) -> Result<Option<(c_int, c_int)>, c_int> {
    let mut status: c_int = 0;
    // SAFETY: status points to valid writable c_int.
    let rc = unsafe { waitpid(pid, &mut status, WNOHANG) };
    if rc < 0 {
        return Err(last_errno());
    }
    if rc == 0 {
        return Ok(None);
    }
    Ok(Some((rc, status)))
}

pub fn decode_wait_status(status: c_int) -> i32 {
    if (status & 0x7f) == 0 {
        (status >> 8) & 0xff
    } else {
        128 + (status & 0x7f)
    }
}

pub fn kill_pid(pid: c_int, sig: c_int) -> Result<(), String> {
    // SAFETY: Standard POSIX kill syscall.
    let rc = unsafe { kill(pid, sig) };
    if rc != 0 {
        return Err(last_err(&format!("kill({pid}, {sig})")));
    }
    Ok(())
}

pub fn close_fd(fd: c_int) {
    if fd >= 0 {
        // SAFETY: fd is non-negative and caller transfers ownership to close.
        let rc = unsafe { close(fd) };
        if rc != 0 {
            let err = last_errno();
            if err != EINTR {
                eprintln!("[guestd] close({fd}) errno={err}");
            }
        }
    }
}

pub fn set_nonblock(fd: c_int) -> Result<(), String> {
    // SAFETY: F_GETFL/F_SETFL on a valid open fd.
    let flags = unsafe { fcntl(fd, F_GETFL) };
    if flags < 0 {
        return Err(last_err("fcntl F_GETFL"));
    }
    // SAFETY: Adding O_NONBLOCK preserves existing status flags.
    let rc = unsafe { fcntl(fd, F_SETFL, flags | O_NONBLOCK) };
    if rc < 0 {
        return Err(last_err("fcntl F_SETFL O_NONBLOCK"));
    }
    Ok(())
}

pub fn set_cloexec(fd: c_int) -> Result<(), String> {
    // SAFETY: F_GETFD/F_SETFD on a valid open fd.
    let flags = unsafe { fcntl(fd, F_GETFD) };
    if flags < 0 {
        return Err(last_err("fcntl F_GETFD"));
    }
    // SAFETY: Setting FD_CLOEXEC prevents fd leakage across execve.
    let rc = unsafe { fcntl(fd, F_SETFD, flags | FD_CLOEXEC) };
    if rc < 0 {
        return Err(last_err("fcntl F_SETFD FD_CLOEXEC"));
    }
    Ok(())
}

pub fn set_hostname(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    // SAFETY: bytes is a valid immutable slice for the duration of the syscall.
    let rc = unsafe { sethostname(bytes.as_ptr() as *const c_char, bytes.len()) };
    if rc != 0 {
        return Err(last_err(&format!("sethostname({name})")));
    }
    Ok(())
}

pub fn online_cpus() -> u32 {
    // SAFETY: sysconf(_SC_NPROCESSORS_ONLN) takes no pointers.
    let n = unsafe { sysconf(_SC_NPROCESSORS_ONLN) };
    if n > 0 {
        n as u32
    } else {
        1
    }
}

pub fn current_time_ms() -> u64 {
    let mut ts = TimeSpec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: CLOCK_REALTIME = 0, ts is valid writable TimeSpec.
    if unsafe { clock_gettime(0, &mut ts) } != 0 {
        return 0;
    }
    (ts.tv_sec.max(0) as u64) * 1000 + (ts.tv_nsec.max(0) as u64) / 1_000_000
}

pub fn power_off() -> ! {
    // SAFETY: PID 1 sync + direct SYS_reboot syscall (musl reboot() wrapper takes only 1 arg).
    unsafe {
        sync();
        let rc = syscall(
            SYS_REBOOT,
            LINUX_REBOOT_MAGIC1 as c_long,
            LINUX_REBOOT_MAGIC2 as c_long,
            LINUX_REBOOT_CMD_POWER_OFF as c_long,
            std::ptr::null_mut::<c_void>(),
        );
        if rc != 0 {
            eprintln!(
                "[guestd] SYS_reboot(POWER_OFF) failed: {}; trying RESTART",
                last_errno()
            );
            let rc2 = syscall(
                SYS_REBOOT,
                LINUX_REBOOT_MAGIC1 as c_long,
                LINUX_REBOOT_MAGIC2 as c_long,
                LINUX_REBOOT_CMD_RESTART as c_long,
                std::ptr::null_mut::<c_void>(),
            );
            if rc2 != 0 {
                eprintln!("[guestd] SYS_reboot(RESTART) failed: {}", last_errno());
            }
        }
        _exit(0);
    }
}

pub fn if_index(name: &str) -> Result<u32, String> {
    let c_name = cstr(name)?;
    // SAFETY: c_name is valid NUL-terminated interface name.
    let idx = unsafe { if_nametoindex(c_name.as_ptr()) };
    if idx == 0 {
        return Err(last_err(&format!("if_nametoindex({name})")));
    }
    Ok(idx)
}

pub fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller passes a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
}

pub fn stat_rdev(path: &str) -> Option<(u64, u64)> {
    let c_path = cstr(path).ok()?;
    let mut st = Stat::zeroed();
    // SAFETY: `c_path` is NUL-terminated and `st` matches Linux target-arch struct stat.
    if unsafe { stat(c_path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let rdev = st.st_rdev;
    let major = ((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff);
    let minor = (rdev & 0xff) | ((rdev >> 12) & !0xff);
    Some((major, minor))
}

pub fn chroot_path(path: &str) -> Result<(), String> {
    let c_path = cstr(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated directory path.
    if unsafe { chroot(c_path.as_ptr()) } != 0 {
        return Err(last_err(&format!("chroot {path}")));
    }
    Ok(())
}

pub fn chdir_path(path: &str) -> Result<(), String> {
    let c_path = cstr(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated directory path.
    if unsafe { chdir(c_path.as_ptr()) } != 0 {
        return Err(last_err(&format!("chdir {path}")));
    }
    Ok(())
}

pub fn hard_link(old_path: &str, new_path: &str) -> Result<(), String> {
    let c_old = cstr(old_path)?;
    let c_new = cstr(new_path)?;
    // SAFETY: `c_old` and `c_new` are valid NUL-terminated paths.
    if unsafe { link(c_old.as_ptr(), c_new.as_ptr()) } != 0 {
        return Err(last_err(&format!("link {old_path} -> {new_path}")));
    }
    Ok(())
}

pub fn lchown_path(path: &str, uid: u32, gid: u32) -> Result<(), String> {
    let c_path = cstr(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated path.
    if unsafe { lchown(c_path.as_ptr(), uid, gid) } != 0 {
        return Err(last_err(&format!("lchown {path}")));
    }
    Ok(())
}
