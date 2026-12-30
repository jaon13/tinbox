use crate::init::{
    ensure_cache_mounted, ensure_nvdrivers_mounted, ensure_nvlib_effective_dir, CACHE_MOUNT_PATH,
    CTRS_ROOT, NVDRIVERS_MOUNT_PATH,
};
use crate::sys::{
    self, mount_fs, mount_null, pivot_root, umount_detach, MS_BIND, MS_MOVE, MS_NODEV, MS_NOEXEC,
    MS_NOSUID, MS_PRIVATE, MS_RDONLY, MS_REC, MS_REMOUNT,
};
use crate::sys_fs::{
    chmod_path, loop_attach, loop_detach, mkdir_p, mknod_chr, symlink_force, write_file_str,
};
use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use std::thread;
use std::time::Duration;
use tinbox_proto::{BindMountSpec, ContainerSpec};

pub struct ContainerMounts {
    pub ctr_dir: String,
    pub lower_dir: String,
    pub upper_dir: String,
    pub work_dir: String,
    pub merged_dir: String,
    pub loop_devs: Vec<String>,
    pub mounted_paths: Vec<String>,
    pub dxg_rdev: Option<(u64, u64)>,
}

const MASKED_PROC_PATHS: &[&str] = &[
    "/proc/kcore",
    "/proc/keys",
    "/proc/timer_list",
    "/proc/sched_debug",
    "/proc/acpi",
    "/proc/scsi",
];

fn join_cache_path(rel: &str) -> String {
    let trimmed = rel.trim_start_matches(['/', '\\']).replace('\\', "/");
    format!("{CACHE_MOUNT_PATH}/{trimmed}")
}

pub fn prepare_mounts(spec: &ContainerSpec, ip: Ipv4Addr) -> Result<ContainerMounts, String> {
    let ctr_dir = format!("{CTRS_ROOT}/{}", spec.id);
    let lower_dir = format!("{ctr_dir}/lower");
    let upper_dir = format!("{ctr_dir}/upper");
    let work_dir = format!("{ctr_dir}/work");
    let merged_dir = format!("{ctr_dir}/merged");

    for d in [&ctr_dir, &lower_dir, &upper_dir, &work_dir, &merged_dir] {
        mkdir_p(d, 0o755)?;
    }

    let mut cm = ContainerMounts {
        ctr_dir,
        lower_dir,
        upper_dir,
        work_dir,
        merged_dir,
        loop_devs: Vec::new(),
        mounted_paths: Vec::new(),
        dxg_rdev: None,
    };

    if let Err(e) = mount_rootfs_and_volumes(spec, ip, &mut cm) {
        cleanup_mounts(&cm);
        return Err(e);
    }
    Ok(cm)
}

fn mount_rootfs_and_volumes(
    spec: &ContainerSpec,
    ip: Ipv4Addr,
    cm: &mut ContainerMounts,
) -> Result<(), String> {
    ensure_cache_mounted();
    let erofs_path = join_cache_path(&spec.erofs_rel_path);
    if crate::erofs_extract::kernel_supports_erofs() {
        let erofs_loop = loop_attach(&erofs_path, true)?;
        cm.loop_devs.push(erofs_loop.clone());
        mount_fs(&erofs_loop, &cm.lower_dir, "erofs", MS_RDONLY, None)?;
        cm.mounted_paths.push(cm.lower_dir.clone());
    } else {
        eprintln!(
            "[guestd] kernel lacks built-in erofs; extracting {erofs_path} -> {}",
            cm.lower_dir
        );
        crate::erofs_extract::extract_erofs_to_dir(&erofs_path, &cm.lower_dir)?;
    }

    let ovl_opts = format!(
        "lowerdir={},upperdir={},workdir={}",
        cm.lower_dir, cm.upper_dir, cm.work_dir
    );
    mount_fs("overlay", &cm.merged_dir, "overlay", 0, Some(&ovl_opts))?;
    cm.mounted_paths.push(cm.merged_dir.clone());

    // Bind mounts from host virtio-fs paths into merged container root.
    for bm in &spec.bind_mounts {
        apply_bind_mount(bm, cm)?;
    }

    // Named ext4 volumes mounted via loop devices.
    for vm in &spec.volume_mounts {
        let img_path = join_cache_path(&vm.img_rel_path);
        let vol_loop = loop_attach(&img_path, vm.readonly)?;
        cm.loop_devs.push(vol_loop.clone());
        let rel = vm.container_path.trim_start_matches('/');
        let target = format!("{}/{rel}", cm.merged_dir);
        mkdir_p(&target, 0o755)?;
        let flags = if vm.readonly { MS_RDONLY } else { 0 };
        if let Err(e) = mount_fs(&vol_loop, &target, "ext4", flags, None) {
            mount_fs(&vol_loop, &target, "ext2", flags, None)
                .map_err(|e2| format!("volume mount {img_path} failed: {e}; {e2}"))?;
        }
        cm.mounted_paths.push(target);
    }

    // High-speed HCS SCSI VHDX volumes formatted as sparse flex_bg ext2 and mounted via ext4.
    for sm in &spec.scsi_mounts {
        let host_mount = crate::scsi_fs::ensure_scsi_lun_mounted(sm.lun, sm.readonly, &sm.label)?;
        let scsi_bm = BindMountSpec {
            host_guest_path: host_mount,
            container_path: sm.container_path.clone(),
            readonly: sm.readonly,
        };
        apply_bind_mount(&scsi_bm, cm)?;
    }

    // Optional GPU-PV passthrough mounts (`/dev/dxg` and read-only `/usr/lib/wsl/lib`).
    if spec.gpu {
        apply_gpu_mounts(cm)?;
    }

    write_container_etc(spec, ip, &cm.merged_dir)?;
    Ok(())
}

fn apply_gpu_mounts(cm: &mut ContainerMounts) -> Result<(), String> {
    let nvlib_src = ensure_nvlib_effective_dir();
    ensure_nvdrivers_mounted();
    // Wait up to 3s for HCS GPU-PV `dxgkrnl` device node to appear in host `/dev`.
    for _ in 0..60 {
        if let Some(rdev) = sys::stat_rdev("/dev/dxg") {
            cm.dxg_rdev = Some(rdev);
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if cm.dxg_rdev.is_none() {
        eprintln!("[guestd] warning: /dev/dxg not present after waiting 3s");
    }
    if Path::new(nvlib_src).is_dir() {
        let nv_bm = BindMountSpec {
            host_guest_path: nvlib_src.to_owned(),
            container_path: "/usr/lib/wsl/lib".to_owned(),
            readonly: true,
        };
        apply_bind_mount(&nv_bm, cm)?;
    }
    if Path::new(NVDRIVERS_MOUNT_PATH).is_dir() {
        let drv_bm = BindMountSpec {
            host_guest_path: NVDRIVERS_MOUNT_PATH.to_owned(),
            container_path: "/usr/lib/wsl/drivers".to_owned(),
            readonly: true,
        };
        apply_bind_mount(&drv_bm, cm)?;
    }
    Ok(())
}

fn apply_bind_mount(bm: &BindMountSpec, cm: &mut ContainerMounts) -> Result<(), String> {
    if let Some(rest) = bm.host_guest_path.strip_prefix("/mnt/host/") {
        if let Some(letter) = rest.chars().next() {
            crate::init::ensure_host_drive_mounted(letter);
        }
    }
    let rel = bm.container_path.trim_start_matches('/');
    let target = format!("{}/{rel}", cm.merged_dir);
    if Path::new(&bm.host_guest_path).is_file() {
        if let Some(parent) = Path::new(&target).parent() {
            if let Some(p) = parent.to_str() {
                mkdir_p(p, 0o755)?;
            }
        }
        if !Path::new(&target).exists() {
            write_file_str(&target, "")?;
        }
    } else {
        mkdir_p(&target, 0o755)?;
    }
    mount_fs(&bm.host_guest_path, &target, "", MS_BIND | MS_REC, None)?;
    cm.mounted_paths.push(target.clone());
    if bm.readonly {
        mount_null(&target, MS_BIND | MS_REMOUNT | MS_RDONLY)?;
    }
    Ok(())
}

fn write_container_etc(spec: &ContainerSpec, ip: Ipv4Addr, merged: &str) -> Result<(), String> {
    let etc_dir = format!("{merged}/etc");
    mkdir_p(&etc_dir, 0o755)?;
    let hostname = spec.hostname.as_deref().unwrap_or(&spec.name);
    let mut hosts = format!("127.0.0.1\tlocalhost\n::1\tlocalhost\n{ip}\t{hostname}");
    if spec.name != hostname {
        hosts.push('\t');
        hosts.push_str(&spec.name);
    }
    hosts.push('\n');
    write_file_str(&format!("{etc_dir}/hosts"), &hosts)?;
    let dns = crate::init::effective_container_dns();
    let resolv = if !crate::init::should_isolate_container_net() && dns != "1.1.1.1" {
        format!("nameserver {dns}\nnameserver 1.1.1.1\noptions ndots:0\n")
    } else {
        format!("nameserver {dns}\noptions ndots:0\n")
    };
    write_file_str(&format!("{etc_dir}/resolv.conf"), &resolv)?;
    write_file_str(&format!("{etc_dir}/hostname"), &format!("{hostname}\n"))?;
    Ok(())
}

pub fn enter_container_rootfs(
    merged_dir: &str,
    dxg_rdev: Option<(u64, u64)>,
) -> Result<(), String> {
    // Isolate mount propagation before root switch.
    mount_null("/", MS_REC | MS_PRIVATE)?;
    mount_fs(merged_dir, merged_dir, "", MS_BIND | MS_REC, None)?;

    let put_old = format!("{merged_dir}/.pivot_old");
    mkdir_p(&put_old, 0o700)?;
    match pivot_root(merged_dir, &put_old) {
        Ok(()) => {
            sys::chdir_path("/")?;
            if let Err(e) = umount_detach("/.pivot_old") {
                eprintln!("[guestd] umount /.pivot_old warning: {e}");
            }
            if let Err(e) = fs::remove_dir("/.pivot_old") {
                eprintln!("[guestd] rmdir /.pivot_old warning: {e}");
            }
        }
        Err(e) if e.contains("Invalid argument") => {
            // initramfs rootfs does not support pivot_root; use canonical MS_MOVE + chroot.
            if let Err(re) = fs::remove_dir(&put_old) {
                eprintln!("[guestd] rmdir {put_old} warning: {re}");
            }
            sys::chdir_path(merged_dir)?;
            mount_fs(".", "/", "", MS_MOVE, None)?;
            sys::chroot_path(".")?;
            sys::chdir_path("/")?;
        }
        Err(e) => return Err(e),
    }

    setup_container_dev_and_proc(dxg_rdev)?;
    Ok(())
}

fn setup_container_dev_and_proc(dxg_rdev: Option<(u64, u64)>) -> Result<(), String> {
    mkdir_p("/dev", 0o755)?;
    mount_fs(
        "tmpfs",
        "/dev",
        "tmpfs",
        MS_NOSUID,
        Some("mode=755,size=65536k"),
    )?;
    mknod_chr("/dev/null", 0o666, 1, 3)?;
    mknod_chr("/dev/zero", 0o666, 1, 5)?;
    mknod_chr("/dev/full", 0o666, 1, 7)?;
    mknod_chr("/dev/random", 0o666, 1, 8)?;
    mknod_chr("/dev/urandom", 0o666, 1, 9)?;
    mknod_chr("/dev/tty", 0o666, 5, 0)?;
    if let Some((major, minor)) = dxg_rdev {
        mknod_chr("/dev/dxg", 0o666, major, minor)?;
        if let Err(e) = chmod_path("/dev/dxg", 0o666) {
            eprintln!("[guestd] chmod /dev/dxg: {e}");
        }
    }

    mkdir_p("/dev/pts", 0o755)?;
    mount_fs(
        "devpts",
        "/dev/pts",
        "devpts",
        MS_NOSUID | MS_NOEXEC,
        Some("newinstance,ptmxmode=0666,mode=620,gid=5"),
    )?;
    if let Err(e) = symlink_force("/dev/pts/ptmx", "/dev/ptmx") {
        eprintln!("[guestd] symlink /dev/ptmx: {e}");
    }

    mkdir_p("/dev/shm", 0o1777)?;
    mount_fs(
        "tmpfs",
        "/dev/shm",
        "tmpfs",
        MS_NOSUID | MS_NODEV | MS_NOEXEC,
        Some("mode=1777,size=65536k"),
    )?;
    if let Err(e) = chmod_path("/dev/shm", 0o1777) {
        eprintln!("[guestd] chmod /dev/shm: {e}");
    }

    mkdir_p("/proc", 0o555)?;
    mount_fs(
        "proc",
        "/proc",
        "proc",
        MS_NOSUID | MS_NODEV | MS_NOEXEC,
        None,
    )?;
    if let Err(e) = symlink_force("/proc/self/fd", "/dev/fd") {
        eprintln!("[guestd] symlink /dev/fd: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/0", "/dev/stdin") {
        eprintln!("[guestd] symlink /dev/stdin: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/1", "/dev/stdout") {
        eprintln!("[guestd] symlink /dev/stdout: {e}");
    }
    if let Err(e) = symlink_force("/proc/self/fd/2", "/dev/stderr") {
        eprintln!("[guestd] symlink /dev/stderr: {e}");
    }
    mkdir_p("/sys", 0o555)?;
    if let Err(e) = mount_fs(
        "sysfs",
        "/sys",
        "sysfs",
        MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC,
        None,
    ) {
        eprintln!("[guestd] mount /sys warning: {e}");
    }

    mask_sensitive_proc();
    Ok(())
}

fn mask_sensitive_proc() {
    for target in MASKED_PROC_PATHS {
        let p = Path::new(target);
        if !p.exists() {
            continue;
        }
        let res = if p.is_dir() {
            mount_fs(
                "tmpfs",
                target,
                "tmpfs",
                MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC,
                Some("size=0"),
            )
        } else {
            mount_fs("/dev/null", target, "", MS_BIND, None)
        };
        if let Err(e) = res {
            eprintln!("[guestd] mask {target} warning: {e}");
        }
    }
}

pub fn cleanup_mounts(cm: &ContainerMounts) {
    for target in cm.mounted_paths.iter().rev() {
        if let Err(e) = umount_detach(target) {
            eprintln!("[guestd] cleanup umount {target}: {e}");
        }
    }
    for dev in cm.loop_devs.iter().rev() {
        loop_detach(dev);
    }
    if let Err(e) = fs::remove_dir_all(&cm.ctr_dir) {
        if Path::new(&cm.ctr_dir).exists() {
            eprintln!("[guestd] cleanup remove_dir_all {}: {e}", cm.ctr_dir);
        }
    }
}
