//! Implementation of `tinbox cp <ctr>:<path> <host>` / `tinbox cp <host> <ctr>:<path>`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[path = "system_ops_cp_tar.rs"]
mod cp_tar;

use self::cp_tar::{
    build_extract_script, extract_tar_safely, pack_host_to_tar, shell_single_quote,
    split_guest_parent_and_base,
};

use tinbox_proto::{ExecSpec, GuestRequest, GuestResponse};

use tinbox::container::{is_pid_alive, ContainerMeta, ContainerStore};
use tinbox::exec::{exec_in_container, ExecOptions};
use tinbox::gpu::cli_ops::active_gpu_runtime_id;
use tinbox::gpu::hvsock::{exec_hvsock, rpc_hvsock_call};
use tinbox::oci::base64::{decode_standard, encode_standard};
use tinbox::oci::store::ImageStore;
use tinbox::shared_vm::client::SharedVmClient;

const CP_USAGE: &str = "Usage: tinbox cp <ctr>:<path> <host_path> | <host_path> <ctr>:<path>";
const B64_CHUNK_LEN: usize = 16_384;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CpEndpoint {
    Host(PathBuf),
    Container { ctr: String, path: String },
}

fn is_windows_drive_path(raw: &str) -> bool {
    let b = raw.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn parse_cp_endpoint(raw: &str) -> Result<CpEndpoint, String> {
    if raw.is_empty() {
        return Err("Empty cp path argument".to_owned());
    }
    if is_windows_drive_path(raw) || raw.starts_with('/') || raw.starts_with('\\') {
        return Ok(CpEndpoint::Host(PathBuf::from(raw)));
    }
    if let Some((ctr, guest_path)) = raw.split_once(':') {
        if ctr.is_empty() || ctr.contains(['/', '\\']) {
            return Ok(CpEndpoint::Host(PathBuf::from(raw)));
        }
        let validated = validate_guest_cp_path(guest_path)?;
        return Ok(CpEndpoint::Container {
            ctr: ctr.to_owned(),
            path: validated,
        });
    }
    Ok(CpEndpoint::Host(PathBuf::from(raw)))
}

fn validate_guest_cp_path(raw: &str) -> Result<String, String> {
    if !raw.starts_with('/') || raw.contains('\0') {
        return Err(format!(
            "Invalid container path '{raw}': must start with '/' and contain no NUL bytes"
        ));
    }
    for seg in raw.split('/') {
        if seg == ".." {
            return Err(format!("Container path '{raw}' must not contain '..'"));
        }
    }
    Ok(raw.to_owned())
}

fn resolve_bind_mount_host_path(meta: &ContainerMeta, guest_path: &str) -> Option<PathBuf> {
    let normalized = if guest_path == "/" {
        "/"
    } else {
        guest_path.trim_end_matches('/')
    };
    let mut best: Option<(&tinbox::container::StoredVolumeMount, &str)> = None;
    for vol in &meta.volumes {
        let g = vol.guest_dir.trim_end_matches('/');
        let rel = if normalized == g {
            ""
        } else if let Some(rest) = normalized.strip_prefix(&format!("{g}/")) {
            rest
        } else {
            continue;
        };
        if best.is_none_or(|(prev, _)| g.len() > prev.guest_dir.trim_end_matches('/').len()) {
            best = Some((vol, rel));
        }
    }
    let (vol, rel) = best?;
    let mut target = PathBuf::from(&vol.host_dir);
    if !rel.is_empty() {
        for seg in rel.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return None;
            }
            target.push(seg);
        }
    }
    Some(target)
}

fn copy_host_tree(src: &Path, dst: &Path) -> Result<(), String> {
    let meta =
        fs::metadata(src).map_err(|e| format!("Failed reading source '{}': {e}", src.display()))?;
    if meta.is_file() {
        let final_dst = if dst.is_dir() {
            let fname = src
                .file_name()
                .ok_or_else(|| format!("Invalid source filename '{}'", src.display()))?;
            dst.join(fname)
        } else {
            dst.to_path_buf()
        };
        if let Some(parent) = final_dst.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating parent dir '{}': {e}", parent.display()))?;
        }
        let _bytes = fs::copy(src, &final_dst).map_err(|e| {
            format!(
                "Failed copying '{}' -> '{}': {e}",
                src.display(),
                final_dst.display()
            )
        })?;
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)
            .map_err(|e| format!("Failed creating dir '{}': {e}", dst.display()))?;
        for entry in
            fs::read_dir(src).map_err(|e| format!("Failed reading dir '{}': {e}", src.display()))?
        {
            let entry = entry.map_err(|e| format!("Failed reading dir entry: {e}"))?;
            copy_host_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    Err(format!("Unsupported source file type: '{}'", src.display()))
}

fn exec_shell_in_container(
    engine_root: &Path,
    ctr: &str,
    script: &str,
) -> Result<(i32, String), String> {
    let cmd = vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()];
    if SharedVmClient::is_running() {
        if let Ok(info) = SharedVmClient::inspect_container(ctr) {
            let spec = ExecSpec {
                container_id: info.id,
                cmd,
                env: Vec::new(),
                workdir: None,
                user: None,
                tty: false,
                interactive: false,
                cols: 80,
                rows: 24,
            };
            let out = SharedVmClient::exec_container(&spec, false, false)?;
            return Ok((out.exit_code, out.stdout));
        }
    }
    if let Some(runtime_id) = active_gpu_runtime_id() {
        if let Ok(GuestResponse::Container(info)) = rpc_hvsock_call(
            &runtime_id,
            &GuestRequest::InspectContainer { id: ctr.to_owned() },
            Duration::from_secs(5),
        ) {
            let spec = ExecSpec {
                container_id: info.id,
                cmd,
                env: Vec::new(),
                workdir: None,
                user: None,
                tty: false,
                interactive: false,
                cols: 80,
                rows: 24,
            };
            let (stdout, code) =
                exec_hvsock(&runtime_id, &spec, false, false, Duration::from_secs(5))?;
            return Ok((code, stdout));
        }
    }
    let store = ContainerStore::from_engine_root(engine_root);
    let meta = store.resolve(ctr)?;
    if meta.status != "running" || !meta.pid.is_some_and(is_pid_alive) {
        return Err(format!(
            "Container '{}' ({}) is not running and target path is not on a host bind mount",
            meta.name, meta.id
        ));
    }
    let (Some(host_port), Some(token)) = (meta.exec_host_port, meta.exec_token) else {
        return Err(format!(
            "Container '{}' ({}) has no exec agent metadata",
            meta.name, meta.id
        ));
    };
    let out = exec_in_container(&ExecOptions {
        host_port,
        token,
        cmd,
        env: Vec::new(),
        workdir: None,
        interactive: false,
        tty: false,
        cols: 80,
        rows: 24,
        connect_timeout_ms: 8_000,
        stream_stdout: false,
    })?;
    Ok((out.exit_code, out.output))
}

fn copy_host_to_container(
    engine_root: &Path,
    src: &Path,
    ctr: &str,
    guest_dst: &str,
) -> Result<(), String> {
    if !src.exists() {
        return Err(format!("Host source '{}' does not exist", src.display()));
    }
    let store = ContainerStore::from_engine_root(engine_root);
    if let Ok(meta) = store.resolve(ctr) {
        if let Some(host_target) = resolve_bind_mount_host_path(&meta, guest_dst) {
            return copy_host_tree(src, &host_target);
        }
    }
    let tar_bytes = pack_host_to_tar(src)?;
    let b64 = encode_standard(&tar_bytes);
    let tmp_tar = format!("/tmp/.tinbox_cp_{}.tar", std::process::id());
    let quoted_tmp = shell_single_quote(&tmp_tar);
    let src_name = src.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let mut offset = 0usize;
    let mut first = true;
    while offset < b64.len() || first {
        let end = (offset + B64_CHUNK_LEN).min(b64.len());
        let chunk = &b64[offset..end];
        let redir = if first { ">" } else { ">>" };
        let script = format!("printf '%s' '{chunk}' | base64 -d {redir} {quoted_tmp}");
        let (code, _) = exec_shell_in_container(engine_root, ctr, &script)?;
        if code != 0 {
            return Err(format!(
                "Failed uploading tar chunk to container (exit={code})"
            ));
        }
        offset = end;
        first = false;
    }
    let extract_script = build_extract_script(src.is_file(), src_name, guest_dst, &tmp_tar);
    let (code, out) = exec_shell_in_container(engine_root, ctr, &extract_script)?;
    if code != 0 {
        return Err(format!(
            "Failed extracting tar in container (exit={code}): {out}"
        ));
    }
    Ok(())
}

fn copy_container_to_host(
    engine_root: &Path,
    ctr: &str,
    guest_src: &str,
    dst: &Path,
) -> Result<(), String> {
    let store = ContainerStore::from_engine_root(engine_root);
    if let Ok(meta) = store.resolve(ctr) {
        if let Some(host_src) = resolve_bind_mount_host_path(&meta, guest_src) {
            return copy_host_tree(&host_src, dst);
        }
    }
    let (parent, base) = split_guest_parent_and_base(guest_src);
    let script = format!(
        "tar -cf - -C {} {} | base64",
        shell_single_quote(parent),
        shell_single_quote(base)
    );
    let (code, out) = exec_shell_in_container(engine_root, ctr, &script)?;
    if code != 0 {
        return Err(format!(
            "Failed reading '{guest_src}' from container (exit={code}): {out}"
        ));
    }
    let tar_bytes = decode_standard(&out)
        .map_err(|e| format!("Failed decoding base64 tar stream from container: {e}"))?;
    extract_tar_safely(&tar_bytes, dst)
}

/// CLI handler for `tinbox cp <ctr>:<path> <host_path> | <host_path> <ctr>:<path>`.
pub(crate) fn cmd_cp(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{CP_USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.len() != 2 {
        eprintln!("{CP_USAGE}");
        return ExitCode::FAILURE;
    }
    let src = match parse_cp_endpoint(&args[0]) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let dst = match parse_cp_endpoint(&args[1]) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::FAILURE;
        }
    };
    let engine_root = ImageStore::default_engine_root();
    let res = match (src, dst) {
        (CpEndpoint::Host(h), CpEndpoint::Container { ctr, path }) => {
            copy_host_to_container(&engine_root, &h, &ctr, &path)
        }
        (CpEndpoint::Container { ctr, path }, CpEndpoint::Host(h)) => {
            copy_container_to_host(&engine_root, &ctr, &path, &h)
        }
        _ => Err("Exactly one side of `tinbox cp` must be <container>:<path>".to_owned()),
    };
    if let Err(err) = res {
        eprintln!("tinbox cp failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_and_container_cp_endpoints() {
        assert_eq!(
            parse_cp_endpoint(r"C:\Temp\foo.txt").unwrap(),
            CpEndpoint::Host(PathBuf::from(r"C:\Temp\foo.txt"))
        );
        assert_eq!(
            parse_cp_endpoint("web:/etc/nginx.conf").unwrap(),
            CpEndpoint::Container {
                ctr: "web".to_owned(),
                path: "/etc/nginx.conf".to_owned(),
            }
        );
        assert!(parse_cp_endpoint("web:relative/path").is_err());
        assert!(parse_cp_endpoint("web:/etc/../shadow").is_err());
    }

    #[test]
    fn build_extract_script_handles_single_file_and_dir_targets() {
        let file_to_file = build_extract_script(true, "host.txt", "/tmp/in.txt", "/tmp/.t.tar");
        assert!(file_to_file.contains("if [ -d '/tmp/in.txt' ]"));
        assert!(file_to_file.contains("mv -f '/tmp/.t.tar.d'/'host.txt' '/tmp/in.txt'"));
        assert!(file_to_file.contains("rm -rf '/tmp/.t.tar.d' '/tmp/.t.tar'"));

        let file_to_slash = build_extract_script(true, "host.txt", "/tmp/", "/tmp/.t.tar");
        assert!(file_to_slash.starts_with("mkdir -p '/tmp/'"));
        assert!(!file_to_slash.contains("mv -f"));

        let dir_to_dst = build_extract_script(false, "mydir", "/tmp/out", "/tmp/.t.tar");
        assert!(dir_to_dst.starts_with("mkdir -p '/tmp/out'"));
        assert!(!dir_to_dst.contains("mv -f"));
    }

    fn make_tar_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut buf);
            for (name, data) in entries {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                builder.append_data(&mut hdr, *name, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        buf
    }

    #[test]
    fn extract_tar_safely_matches_docker_single_file_and_dir_parity() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("tinbox_cp_tar_{}_{ns}", std::process::id()));
        fs::create_dir_all(&root).unwrap();

        let single = make_tar_bytes(&[("in.txt", b"hello-single")]);
        let out_file = root.join("renamed.txt");
        extract_tar_safely(&single, &out_file).unwrap();
        assert!(out_file.is_file());
        assert_eq!(fs::read(&out_file).unwrap(), b"hello-single");

        let out_dir = root.join("existing_dir");
        fs::create_dir_all(&out_dir).unwrap();
        extract_tar_safely(&single, &out_dir).unwrap();
        assert_eq!(fs::read(out_dir.join("in.txt")).unwrap(), b"hello-single");

        let multi = make_tar_bytes(&[("a.txt", b"one"), ("sub/b.txt", b"two")]);
        let multi_dir = root.join("multi_out");
        extract_tar_safely(&multi, &multi_dir).unwrap();
        assert_eq!(fs::read(multi_dir.join("a.txt")).unwrap(), b"one");
        assert_eq!(fs::read(multi_dir.join("sub/b.txt")).unwrap(), b"two");

        let mut bad_hdr = tar::Header::new_gnu();
        let bad_name = b"../escape.txt";
        bad_hdr.as_mut_bytes()[..bad_name.len()].copy_from_slice(bad_name);
        bad_hdr.set_size(4);
        bad_hdr.set_mode(0o644);
        bad_hdr.set_entry_type(tar::EntryType::Regular);
        bad_hdr.set_cksum();
        let mut bad = Vec::new();
        bad.extend_from_slice(bad_hdr.as_bytes());
        bad.extend_from_slice(b"nope");
        bad.resize(bad.len() + 508 + 1024, 0);
        assert!(extract_tar_safely(&bad, &root.join("bad_out")).is_err());

        fs::remove_dir_all(&root).unwrap();
    }
}
