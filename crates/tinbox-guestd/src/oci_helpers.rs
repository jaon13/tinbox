use crate::netlink;
use crate::oci_mounts::{cleanup_mounts, ContainerMounts};
use crate::sys_fs::read_file_tail;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_LOG_CHUNK_BYTES: u64 = 4 * 1024 * 1024;

/// Reads container logs either by tail lines (`offset == None`) or incrementally from a byte
/// offset (`offset == Some(pos)`), returning `(data, next_offset)`.
pub fn read_logs_incremental(
    path: &str,
    tail: usize,
    offset: Option<u64>,
) -> Result<(String, u64), String> {
    let p = Path::new(path);
    if !p.exists() {
        return Ok((String::new(), 0));
    }
    if let Some(pos) = offset {
        let mut file = File::open(p).map_err(|e| format!("open logs {path}: {e}"))?;
        let file_len = file
            .metadata()
            .map_err(|e| format!("stat logs {path}: {e}"))?
            .len();
        if pos >= file_len {
            return Ok((String::new(), file_len));
        }
        file.seek(SeekFrom::Start(pos))
            .map_err(|e| format!("seek logs {path}: {e}"))?;
        let mut buf = Vec::new();
        file.take(MAX_LOG_CHUNK_BYTES)
            .read_to_end(&mut buf)
            .map_err(|e| format!("read logs {path}: {e}"))?;
        let next_offset = pos.saturating_add(buf.len() as u64);
        return Ok((String::from_utf8_lossy(&buf).into_owned(), next_offset));
    }
    let file_len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let data = read_file_tail(path, tail)?;
    Ok((data, file_len))
}

/// Cleans up optional veth link, mounts, cgroup directory, and log file for a removed container.
pub fn cleanup_container_resources(
    veth_host: Option<&str>,
    mounts: &ContainerMounts,
    cgroup_dir: &str,
    log_path: &str,
) {
    if let Some(veth) = veth_host {
        if let Err(e) = netlink::del_link(veth) {
            eprintln!("[guestd] del_link {veth}: {e}");
        }
    }
    cleanup_mounts(mounts);
    if !cgroup_dir.is_empty() {
        if let Err(e) = fs::remove_dir(cgroup_dir) {
            if Path::new(cgroup_dir).exists() {
                eprintln!("[guestd] rmdir {cgroup_dir}: {e}");
            }
        }
    }
    if let Err(e) = fs::remove_file(log_path) {
        if Path::new(log_path).exists() {
            eprintln!("[guestd] rm {log_path}: {e}");
        }
    }
}

/// Appends `/usr/lib/wsl/lib` to `LD_LIBRARY_PATH` and `PATH` for GPU-PV containers.
pub fn inject_gpu_env(envp: &mut Vec<String>) {
    const WSL_LIB: &str = "/usr/lib/wsl/lib";
    if let Some(entry) = envp
        .iter_mut()
        .find(|kv| kv.starts_with("LD_LIBRARY_PATH="))
    {
        if !entry
            .split(':')
            .any(|p| p == WSL_LIB || p == format!("LD_LIBRARY_PATH={WSL_LIB}"))
        {
            entry.push(':');
            entry.push_str(WSL_LIB);
        }
    } else {
        envp.push(format!("LD_LIBRARY_PATH={WSL_LIB}"));
    }
    if let Some(entry) = envp.iter_mut().find(|kv| kv.starts_with("PATH=")) {
        if !entry.split(':').any(|p| p == WSL_LIB) {
            entry.push(':');
            entry.push_str(WSL_LIB);
        }
    } else {
        envp.push(format!(
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:{WSL_LIB}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn reads_logs_incrementally_and_handles_missing_and_eof() {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("tinbox_log_inc_{}_{ns}.log", std::process::id()));
        let p_str = path.to_string_lossy().into_owned();

        assert_eq!(
            read_logs_incremental(&p_str, 0, Some(0)).unwrap(),
            (String::new(), 0)
        );

        fs::write(&path, b"line1\nline2\n").unwrap();
        let (all, total_len) = read_logs_incremental(&p_str, 0, None).unwrap();
        assert_eq!(all, "line1\nline2\n");
        assert_eq!(total_len, 12);

        let (tail1, tail_len) = read_logs_incremental(&p_str, 1, None).unwrap();
        assert_eq!(tail1, "line2\n");
        assert_eq!(tail_len, 12);

        let (chunk1, off1) = read_logs_incremental(&p_str, 0, Some(0)).unwrap();
        assert_eq!(chunk1, "line1\nline2\n");
        assert_eq!(off1, 12);

        fs::write(&path, b"line1\nline2\nline3\n").unwrap();
        let (chunk2, off2) = read_logs_incremental(&p_str, 0, Some(off1)).unwrap();
        assert_eq!(chunk2, "line3\n");
        assert_eq!(off2, 18);

        let (eof, off3) = read_logs_incremental(&p_str, 0, Some(off2 + 10)).unwrap();
        assert!(eof.is_empty());
        assert_eq!(off3, 18);

        fs::remove_file(&path).unwrap();
    }
}
