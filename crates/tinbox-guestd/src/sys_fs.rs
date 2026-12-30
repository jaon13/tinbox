pub use crate::sys_sock::*;

use crate::sys::{
    self, close_fd, cstr, last_err, last_errno, EEXIST, EINTR, LOOP_CLR_FD, LOOP_CTL_GET_FREE,
    LOOP_SET_FD, LOOP_SET_STATUS64, LO_FLAGS_READ_ONLY, O_CLOEXEC, O_NOCTTY, O_RDONLY, O_RDWR,
    TIOCGPTN, TIOCSPTLCK,
};
use std::fs;
use std::io;
use std::os::raw::{c_int, c_void};
use std::path::Path;

pub fn mkdir_p(path: &str, mode: u32) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty mkdir path".to_string());
    }
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    let mut cur = String::new();
    for (idx, part) in trimmed.split('/').enumerate() {
        if idx == 0 && part.is_empty() {
            cur.push('/');
            continue;
        }
        if part.is_empty() {
            continue;
        }
        if !cur.ends_with('/') {
            cur.push('/');
        }
        cur.push_str(part);
        let c_dir = cstr(&cur)?;
        // SAFETY: c_dir is valid NUL-terminated path.
        let rc = unsafe { sys::mkdir(c_dir.as_ptr(), mode) };
        if rc != 0 && last_errno() != EEXIST {
            return Err(last_err(&format!("mkdir {cur}")));
        }
    }
    Ok(())
}

pub fn mknod_chr(path: &str, mode: u32, major: u64, minor: u64) -> Result<(), String> {
    let c_path = cstr(path)?;
    let dev = sys::makedev(major, minor);
    // SAFETY: c_path is valid NUL-terminated path; S_IFCHR creates a character device node.
    let rc = unsafe { sys::mknod(c_path.as_ptr(), sys::S_IFCHR | mode, dev) };
    if rc != 0 && last_errno() != EEXIST {
        return Err(last_err(&format!("mknod {path}")));
    }
    Ok(())
}

pub fn mknod_blk(path: &str, mode: u32, major: u64, minor: u64) -> Result<(), String> {
    let c_path = cstr(path)?;
    let dev = sys::makedev(major, minor);
    // SAFETY: c_path is valid NUL-terminated path; S_IFBLK creates a block device node.
    let rc = unsafe { sys::mknod(c_path.as_ptr(), sys::S_IFBLK | mode, dev) };
    if rc != 0 && last_errno() != EEXIST {
        return Err(last_err(&format!("mknod blk {path}")));
    }
    Ok(())
}

pub fn block_device_size_bytes(path: &str) -> Result<u64, String> {
    const BLKGETSIZE64: std::os::raw::c_ulong = 0x8008_1272;
    let c_path = cstr(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated block device path.
    let fd = unsafe { sys::open(c_path.as_ptr(), O_RDONLY | O_CLOEXEC) };
    if fd < 0 {
        return Err(last_err(&format!("open block device {path}")));
    }
    let mut size: u64 = 0;
    // SAFETY: `BLKGETSIZE64` writes a u64 byte size into `size`.
    let rc = unsafe { sys::ioctl(fd, BLKGETSIZE64, &mut size) };
    let err = if rc != 0 {
        Some(last_err(&format!("ioctl BLKGETSIZE64 {path}")))
    } else {
        None
    };
    close_fd(fd);
    if let Some(e) = err {
        return Err(e);
    }
    Ok(size)
}

pub fn symlink_force(target: &str, linkpath: &str) -> Result<(), String> {
    let c_target = cstr(target)?;
    let c_link = cstr(linkpath)?;
    // SAFETY: c_target and c_link are valid NUL-terminated paths.
    let rc = unsafe { sys::symlink(c_target.as_ptr(), c_link.as_ptr()) };
    if rc != 0 && last_errno() != EEXIST {
        return Err(last_err(&format!("symlink {linkpath} -> {target}")));
    }
    Ok(())
}

pub fn chmod_path(path: &str, mode: u32) -> Result<(), String> {
    let c_path = cstr(path)?;
    // SAFETY: c_path is valid NUL-terminated path.
    let rc = unsafe { sys::chmod(c_path.as_ptr(), mode) };
    if rc != 0 {
        return Err(last_err(&format!("chmod {path}")));
    }
    Ok(())
}

pub fn write_file_str(path: &str, content: &str) -> Result<(), String> {
    fs::write(path, content).map_err(|e| format!("write {path}: {e}"))
}

pub fn read_file_str(path: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))
}

pub fn read_file_tail(path: &str, tail_lines: usize) -> Result<String, String> {
    if !Path::new(path).exists() {
        return Ok(String::new());
    }
    let data = fs::read(path).map_err(|e| format!("read logs {path}: {e}"))?;
    let text = String::from_utf8_lossy(&data);
    if tail_lines == 0 {
        return Ok(text.into_owned());
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(tail_lines);
    let mut out = lines[start..].join("\n");
    if !out.is_empty() && text.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

pub fn make_pipe() -> Result<(c_int, c_int), String> {
    let mut fds = [-1i32; 2];
    // SAFETY: fds is a valid 2-element writable array for pipe().
    let rc = unsafe { sys::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        return Err(last_err("pipe"));
    }
    Ok((fds[0], fds[1]))
}

pub fn read_fd(fd: c_int, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: buf is valid writable memory of length buf.len().
        let n = unsafe { sys::read(fd, buf.as_mut_ptr() as *mut c_void, buf.len()) };
        if n < 0 {
            let err = last_errno();
            if err == EINTR {
                continue;
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        return Ok(n as usize);
    }
}

pub fn write_all_fd(fd: c_int, mut buf: &[u8]) -> io::Result<()> {
    while !buf.is_empty() {
        // SAFETY: buf is valid readable memory of length buf.len().
        let n = unsafe { sys::write(fd, buf.as_ptr() as *const c_void, buf.len()) };
        if n < 0 {
            let err = last_errno();
            if err == EINTR {
                continue;
            }
            return Err(io::Error::from_raw_os_error(err));
        }
        buf = &buf[n as usize..];
    }
    Ok(())
}

pub fn read_exact_fd(fd: c_int, buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        let n = read_fd(fd, &mut buf[off..])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected eof on fd",
            ));
        }
        off += n;
    }
    Ok(())
}

pub fn openpty_raw() -> Result<(c_int, c_int, String), String> {
    let ptmx = cstr("/dev/ptmx")?;
    // SAFETY: Valid NUL-terminated path with standard flags.
    let master = unsafe { sys::open(ptmx.as_ptr(), O_RDWR | O_NOCTTY | O_CLOEXEC) };
    if master < 0 {
        return Err(last_err("open /dev/ptmx"));
    }
    let unlock: c_int = 0;
    // SAFETY: TIOCSPTLCK expects pointer to c_int (0 to unlock slave pty).
    if unsafe { sys::ioctl(master, TIOCSPTLCK, &unlock) } != 0 {
        let err = last_err("ioctl TIOCSPTLCK");
        close_fd(master);
        return Err(err);
    }
    let mut ptn: u32 = 0;
    // SAFETY: TIOCGPTN writes slave pty number into u32 pointer.
    if unsafe { sys::ioctl(master, TIOCGPTN, &mut ptn) } != 0 {
        let err = last_err("ioctl TIOCGPTN");
        close_fd(master);
        return Err(err);
    }
    let slave_path = format!("/dev/pts/{ptn}");
    let c_slave = cstr(&slave_path)?;
    // SAFETY: Valid NUL-terminated slave pty path.
    let slave = unsafe { sys::open(c_slave.as_ptr(), O_RDWR | O_NOCTTY) };
    if slave < 0 {
        let err = last_err(&format!("open {slave_path}"));
        close_fd(master);
        return Err(err);
    }
    Ok((master, slave, slave_path))
}

pub fn loop_attach(img_path: &str, readonly: bool) -> Result<String, String> {
    let c_ctl = cstr("/dev/loop-control")?;
    // SAFETY: Opening kernel loop control device.
    let ctl = unsafe { sys::open(c_ctl.as_ptr(), O_RDWR | O_CLOEXEC) };
    if ctl < 0 {
        return Err(last_err("open /dev/loop-control"));
    }
    // SAFETY: LOOP_CTL_GET_FREE returns free loop device index >= 0.
    let num = unsafe { sys::ioctl(ctl, LOOP_CTL_GET_FREE) };
    close_fd(ctl);
    if num < 0 {
        return Err(last_err("ioctl LOOP_CTL_GET_FREE"));
    }
    let loop_path = format!("/dev/loop{num}");
    let c_loop = cstr(&loop_path)?;
    // SAFETY: Opening the allocated loop block device.
    let loop_fd = unsafe { sys::open(c_loop.as_ptr(), O_RDWR | O_CLOEXEC) };
    if loop_fd < 0 {
        return Err(last_err(&format!("open {loop_path}")));
    }
    let c_img = cstr(img_path)?;
    let img_flags = if readonly { O_RDONLY } else { O_RDWR } | O_CLOEXEC;
    // SAFETY: Opening backing image file path.
    let img_fd = unsafe { sys::open(c_img.as_ptr(), img_flags) };
    if img_fd < 0 {
        let err = last_err(&format!("open {img_path}"));
        close_fd(loop_fd);
        return Err(err);
    }
    // SAFETY: LOOP_SET_FD binds img_fd to loop_fd.
    if unsafe { sys::ioctl(loop_fd, LOOP_SET_FD, img_fd) } != 0 {
        let err = last_err(&format!("LOOP_SET_FD {loop_path} <- {img_path}"));
        close_fd(img_fd);
        close_fd(loop_fd);
        return Err(err);
    }
    let mut info = sys::LoopInfo64 {
        lo_device: 0,
        lo_inode: 0,
        lo_rdevice: 0,
        lo_offset: 0,
        lo_sizelimit: 0,
        lo_number: num as u32,
        lo_encrypt_type: 0,
        lo_encrypt_key_size: 0,
        lo_flags: if readonly { LO_FLAGS_READ_ONLY } else { 0 },
        lo_file_name: [0u8; 64],
        lo_crypt_name: [0u8; 64],
        lo_encrypt_key: [0u8; 32],
        lo_init: [0u64; 2],
    };
    let name_bytes = img_path.as_bytes();
    let copy_len = name_bytes.len().min(63);
    info.lo_file_name[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
    // SAFETY: info matches Linux struct loop_info64 layout (232 bytes).
    if unsafe { sys::ioctl(loop_fd, LOOP_SET_STATUS64, &info) } != 0 {
        eprintln!(
            "[guestd] LOOP_SET_STATUS64 {loop_path} warning: {}",
            last_errno()
        );
    }
    close_fd(img_fd);
    close_fd(loop_fd);
    Ok(loop_path)
}

pub fn loop_detach(loop_path: &str) {
    let Ok(c_loop) = cstr(loop_path) else {
        return;
    };
    // SAFETY: Opening loop device to issue LOOP_CLR_FD.
    let fd = unsafe { sys::open(c_loop.as_ptr(), O_RDWR | O_CLOEXEC) };
    if fd < 0 {
        return;
    }
    // SAFETY: LOOP_CLR_FD clears backing file association on loop device.
    let rc = unsafe { sys::ioctl(fd, LOOP_CLR_FD, 0) };
    if rc != 0 {
        let err = last_errno();
        if err != sys::ENOENT && err != 6 {
            eprintln!("[guestd] LOOP_CLR_FD {loop_path} errno={err}");
        }
    }
    close_fd(fd);
}
