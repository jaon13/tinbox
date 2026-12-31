use crate::init::parse_cmdline_u32;
use crate::sys::{self, mount_fs, MS_NODEV, MS_NOSUID, MS_RDONLY};
use crate::sys_fs::mkdir_p;
use std::path::Path;

pub const CACHE_MOUNT_PATH: &str = "/mnt/tinbox-cache";
pub const NVLIB_MOUNT_PATH: &str = "/mnt/nvlib";
pub const NVDRIVERS_MOUNT_PATH: &str = "/mnt/nvdrivers";
pub const NVLIB_PKG_MOUNT_PATH: &str = "/mnt/nvlib_pkg";
pub const NVLIB_MERGED_MOUNT_PATH: &str = "/mnt/nvlib_merged";
pub const HOST_MOUNT_ROOT: &str = "/mnt/host";

/// Mounts an HCS hosted Plan9 share over an `AF_VSOCK` stream connected to the host.
pub fn mount_plan9_vsock(
    port: u32,
    aname: &str,
    target: &str,
    readonly: bool,
) -> Result<(), String> {
    mkdir_p(target, 0o755)?;
    let fd = crate::sys_sock::vsock_connect_host(port)?;
    let opts = format!("msize=65536,trans=fd,rfdno={fd},wfdno={fd},cache=mmap,aname={aname}");
    let flags = if readonly { MS_RDONLY } else { 0 };
    let res = mount_fs(aname, target, "9p", flags, Some(&opts));
    sys::close_fd(fd);
    res
}

fn dir_has_entries(path: &str) -> bool {
    std::fs::read_dir(path)
        .ok()
        .is_some_and(|mut it| it.next().is_some())
}

/// Lazily mounts the Plan9 `tinbox_cache` share when virtio-fs is absent (HCS GPU-PV VM).
pub fn ensure_cache_mounted() {
    if Path::new(CACHE_MOUNT_PATH).join("images").is_dir() || dir_has_entries(CACHE_MOUNT_PATH) {
        return;
    }
    if let Some(port) = parse_cmdline_u32("tinbox.plan9_cache") {
        match mount_plan9_vsock(port, "tinbox_cache", CACHE_MOUNT_PATH, false) {
            Ok(()) => eprintln!("[guestd] mounted 9p tinbox_cache:{port} -> {CACHE_MOUNT_PATH}"),
            Err(e) => eprintln!("[guestd] 9p tinbox_cache:{port} warning: {e}"),
        }
    }
}

/// Lazily mounts the read-only Plan9 `nvlib` share containing host NVIDIA GPU-PV `.so` files.
pub fn ensure_nvlib_mounted() {
    if dir_has_entries(NVLIB_MOUNT_PATH) {
        return;
    }
    let port = parse_cmdline_u32("tinbox.plan9_nvlib").unwrap_or(50001);
    match mount_plan9_vsock(port, "nvlib", NVLIB_MOUNT_PATH, true) {
        Ok(()) => eprintln!("[guestd] mounted 9p nvlib:{port} -> {NVLIB_MOUNT_PATH}"),
        Err(e) => eprintln!("[guestd] 9p nvlib:{port} warning: {e}"),
    }
}

/// Lazily mounts the read-only Plan9 `nvdrivers` share (`DriverStore\FileRepository`).
pub fn ensure_nvdrivers_mounted() {
    if dir_has_entries(NVDRIVERS_MOUNT_PATH) {
        return;
    }
    let port = parse_cmdline_u32("tinbox.plan9_nvdrivers").unwrap_or(50003);
    match mount_plan9_vsock(port, "nvdrivers", NVDRIVERS_MOUNT_PATH, true) {
        Ok(()) => eprintln!("[guestd] mounted 9p nvdrivers:{port} -> {NVDRIVERS_MOUNT_PATH}"),
        Err(e) => eprintln!("[guestd] 9p nvdrivers:{port} warning: {e}"),
    }
}

/// Lazily mounts a host Windows drive Plan9 share (`host_<letter>`) at `/mnt/host/<letter>`.
pub fn ensure_host_drive_mounted(letter: char) {
    let lower = letter.to_ascii_lowercase();
    if !lower.is_ascii_alphabetic() {
        return;
    }
    let target = format!("{HOST_MOUNT_ROOT}/{lower}");
    if dir_has_entries(&target) {
        return;
    }
    let key = format!("tinbox.plan9_host_{lower}");
    if let Some(port) = parse_cmdline_u32(&key) {
        let tag = format!("host_{lower}");
        match mount_plan9_vsock(port, &tag, &target, false) {
            Ok(()) => eprintln!("[guestd] mounted 9p {tag}:{port} -> {target}"),
            Err(e) => eprintln!("[guestd] 9p {tag}:{port} warning: {e}"),
        }
    }
}

/// Ensures `nvlib` (and optional packaged WSL `lib` overlay) are mounted, returning the
/// effective source directory to bind-mount at `/usr/lib/wsl/lib`.
pub fn ensure_nvlib_effective_dir() -> &'static str {
    ensure_nvlib_mounted();
    if dir_has_entries(NVLIB_MERGED_MOUNT_PATH) {
        return NVLIB_MERGED_MOUNT_PATH;
    }
    if let Some(port) = parse_cmdline_u32("tinbox.plan9_nvlib_pkg") {
        if !dir_has_entries(NVLIB_PKG_MOUNT_PATH) {
            match mount_plan9_vsock(port, "nvlib_pkg", NVLIB_PKG_MOUNT_PATH, true) {
                Ok(()) => {
                    eprintln!("[guestd] mounted 9p nvlib_pkg:{port} -> {NVLIB_PKG_MOUNT_PATH}")
                }
                Err(e) => eprintln!("[guestd] 9p nvlib_pkg:{port} warning: {e}"),
            }
        }
        if dir_has_entries(NVLIB_PKG_MOUNT_PATH) && dir_has_entries(NVLIB_MOUNT_PATH) {
            if let Err(e) = mkdir_p(NVLIB_MERGED_MOUNT_PATH, 0o755) {
                eprintln!("[guestd] mkdir {NVLIB_MERGED_MOUNT_PATH}: {e}");
                return NVLIB_MOUNT_PATH;
            }
            let opts = format!("lowerdir={NVLIB_PKG_MOUNT_PATH}:{NVLIB_MOUNT_PATH}");
            match mount_fs(
                "overlay",
                NVLIB_MERGED_MOUNT_PATH,
                "overlay",
                MS_RDONLY | MS_NOSUID | MS_NODEV,
                Some(&opts),
            ) {
                Ok(()) => {
                    eprintln!(
                        "[guestd] mounted overlay nvlib_pkg:nvlib -> {NVLIB_MERGED_MOUNT_PATH}"
                    );
                    return NVLIB_MERGED_MOUNT_PATH;
                }
                Err(e) => eprintln!("[guestd] overlay nvlib_merged warning: {e}"),
            }
        }
    }
    NVLIB_MOUNT_PATH
}
