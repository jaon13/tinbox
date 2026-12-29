use crate::sys::{
    self, capset_v3, prctl_checked, set_rlimit, CAP_LAST_CAP, PR_CAPBSET_DROP, PR_SET_KEEPCAPS,
    RLIMIT_AS, RLIMIT_CORE, RLIMIT_FSIZE, RLIMIT_MEMLOCK, RLIMIT_NOFILE, RLIMIT_NPROC,
    RLIMIT_STACK,
};
use std::fs;
use tinbox_proto::RlimitSpec;

pub const DEFAULT_DOCKER_CAPS: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FSETID",
    "FOWNER",
    "MKNOD",
    "NET_RAW",
    "SETGID",
    "SETUID",
    "SETFCAP",
    "SETPCAP",
    "NET_BIND_SERVICE",
    "SYS_CHROOT",
    "KILL",
    "AUDIT_WRITE",
];

pub fn cap_number(raw: &str) -> Option<u32> {
    let norm = raw.trim().to_ascii_uppercase();
    let name = norm.strip_prefix("CAP_").unwrap_or(&norm);
    let n = match name {
        "CHOWN" => 0,
        "DAC_OVERRIDE" => 1,
        "DAC_READ_SEARCH" => 2,
        "FOWNER" => 3,
        "FSETID" => 4,
        "KILL" => 5,
        "SETGID" => 6,
        "SETUID" => 7,
        "SETPCAP" => 8,
        "LINUX_IMMUTABLE" => 9,
        "NET_BIND_SERVICE" => 10,
        "NET_BROADCAST" => 11,
        "NET_ADMIN" => 12,
        "NET_RAW" => 13,
        "IPC_LOCK" => 14,
        "IPC_OWNER" => 15,
        "SYS_MODULE" => 16,
        "SYS_RAWIO" => 17,
        "SYS_CHROOT" => 18,
        "SYS_PTRACE" => 19,
        "SYS_PACCT" => 20,
        "SYS_ADMIN" => 21,
        "SYS_BOOT" => 22,
        "SYS_NICE" => 23,
        "SYS_RESOURCE" => 24,
        "SYS_TIME" => 25,
        "SYS_TTY_CONFIG" => 26,
        "MKNOD" => 27,
        "LEASE" => 28,
        "AUDIT_WRITE" => 29,
        "AUDIT_CONTROL" => 30,
        "SETFCAP" => 31,
        "MAC_OVERRIDE" => 32,
        "MAC_ADMIN" => 33,
        "SYSLOG" => 34,
        "WAKE_ALARM" => 35,
        "BLOCK_SUSPEND" => 36,
        "AUDIT_READ" => 37,
        "PERFMON" => 38,
        "BPF" => 39,
        "CHECKPOINT_RESTORE" => 40,
        _ => return None,
    };
    Some(n)
}

fn all_caps_mask() -> u64 {
    (1u64 << (CAP_LAST_CAP + 1)) - 1
}

pub fn compute_cap_mask(cap_add: &[String], cap_drop: &[String]) -> u64 {
    let mut mask = 0u64;
    for name in DEFAULT_DOCKER_CAPS {
        if let Some(bit) = cap_number(name) {
            mask |= 1u64 << bit;
        }
    }
    for drop_name in cap_drop {
        if drop_name.trim().eq_ignore_ascii_case("ALL") {
            mask = 0;
        } else if let Some(bit) = cap_number(drop_name) {
            mask &= !(1u64 << bit);
        }
    }
    for add_name in cap_add {
        if add_name.trim().eq_ignore_ascii_case("ALL") {
            mask = all_caps_mask();
        } else if let Some(bit) = cap_number(add_name) {
            mask |= 1u64 << bit;
        }
    }
    mask
}

pub fn apply_capabilities(mask: u64, is_root: bool) -> Result<(), String> {
    if !is_root {
        // Non-root processes drop bounding set and effective/permitted/inheritable caps.
        for cap in 0..=CAP_LAST_CAP {
            if (mask & (1u64 << cap)) == 0 {
                if let Err(e) = prctl_checked(PR_CAPBSET_DROP, cap as u64, 0) {
                    eprintln!("[guestd] drop capbset {cap}: {e}");
                }
            }
        }
        return capset_v3(0, 0, 0);
    }
    for cap in 0..=CAP_LAST_CAP {
        if (mask & (1u64 << cap)) == 0 {
            if let Err(e) = prctl_checked(PR_CAPBSET_DROP, cap as u64, 0) {
                eprintln!("[guestd] drop capbset {cap}: {e}");
            }
        }
    }
    capset_v3(mask, mask, 0)
}

pub fn keep_caps_for_user_switch(enable: bool) {
    if let Err(e) = prctl_checked(PR_SET_KEEPCAPS, u64::from(enable), 0) {
        eprintln!("[guestd] PR_SET_KEEPCAPS({enable}): {e}");
    }
}

pub fn parse_rlimits(specs: &[RlimitSpec]) -> Vec<(i32, u64, u64)> {
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let name = spec.resource.trim().to_ascii_lowercase();
        let res = match name.strip_prefix("rlimit_").unwrap_or(&name) {
            "nofile" => RLIMIT_NOFILE,
            "nproc" => RLIMIT_NPROC,
            "stack" => RLIMIT_STACK,
            "core" => RLIMIT_CORE,
            "as" => RLIMIT_AS,
            "memlock" => RLIMIT_MEMLOCK,
            "fsize" => RLIMIT_FSIZE,
            _ => continue,
        };
        out.push((res, spec.soft, spec.hard));
    }
    out
}

pub fn apply_rlimits(rlimits: &[(i32, u64, u64)]) -> Result<(), String> {
    for &(res, soft, hard) in rlimits {
        set_rlimit(res, soft, hard)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserIdentity {
    pub uid: u32,
    pub gid: u32,
}

pub fn resolve_user(rootfs: &str, raw_user: Option<&str>) -> UserIdentity {
    let spec = match raw_user {
        Some(s) if !s.trim().is_empty() => s.trim(),
        _ => return UserIdentity { uid: 0, gid: 0 },
    };
    let (user_part, group_part) = match spec.split_once(':') {
        Some((u, g)) => (u.trim(), Some(g.trim())),
        None => (spec, None),
    };
    let (uid, default_gid) = if let Ok(n) = user_part.parse::<u32>() {
        (n, n)
    } else {
        lookup_passwd(rootfs, user_part).unwrap_or((0, 0))
    };
    let gid = match group_part {
        Some(g) if !g.is_empty() => g
            .parse::<u32>()
            .ok()
            .or_else(|| lookup_group(rootfs, g))
            .unwrap_or(default_gid),
        _ => default_gid,
    };
    UserIdentity { uid, gid }
}

fn lookup_passwd(rootfs: &str, username: &str) -> Option<(u32, u32)> {
    let content = fs::read_to_string(format!("{rootfs}/etc/passwd")).ok()?;
    for line in content.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _pw = fields.next()?;
        let uid = fields.next()?.parse::<u32>().ok()?;
        let gid = fields.next()?.parse::<u32>().ok()?;
        if name == username {
            return Some((uid, gid));
        }
    }
    None
}

fn lookup_group(rootfs: &str, groupname: &str) -> Option<u32> {
    let content = fs::read_to_string(format!("{rootfs}/etc/group")).ok()?;
    for line in content.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _pw = fields.next()?;
        let gid = fields.next()?.parse::<u32>().ok()?;
        if name == groupname {
            return Some(gid);
        }
    }
    None
}

pub fn apply_user(id: &UserIdentity) -> Result<(), String> {
    if id.uid == 0 && id.gid == 0 {
        return Ok(());
    }
    // SAFETY: Standard POSIX identity switch inside forked container child before execve.
    unsafe {
        if sys::setgroups(1, &id.gid) != 0 {
            return Err(sys::last_err("setgroups"));
        }
        if sys::setgid(id.gid) != 0 {
            return Err(sys::last_err("setgid"));
        }
        if sys::setuid(id.uid) != 0 {
            return Err(sys::last_err("setuid"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_mask_add_and_drop() {
        let base = compute_cap_mask(&[], &[]);
        assert_ne!(base & (1u64 << cap_number("NET_RAW").unwrap()), 0);
        assert_eq!(base & (1u64 << cap_number("SYS_ADMIN").unwrap()), 0);

        let added = compute_cap_mask(&["NET_ADMIN".to_string()], &["MKNOD".to_string()]);
        assert_ne!(added & (1u64 << cap_number("NET_ADMIN").unwrap()), 0);
        assert_eq!(added & (1u64 << cap_number("MKNOD").unwrap()), 0);

        let dropped = compute_cap_mask(&["CAP_CHOWN".to_string()], &["ALL".to_string()]);
        assert_eq!(dropped, 1u64 << 0);
    }
}
