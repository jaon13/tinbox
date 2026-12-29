use std::path::PathBuf;
use std::process::ExitCode;

use serde::Serialize;

use tinbox::oci::base64::encode_url_nopad;
use tinbox::virtio::fs::FsCacheMode;
use tinbox::virtio::vsock::PortForwardRule;
use tinbox::vmm::runner::FsMountConfig;
use tinbox::volume::{BlockVolumeMount, VolumeStore};

pub(super) const DEFAULT_VIRTIOFS_TAG: &str = "hostshare";
pub(super) const DEFAULT_MEMORY_MIB: u64 = 256;

pub(super) fn print_json<T: Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(s) => {
            println!("{s}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("JSON serialization error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(super) fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(super) fn build_cmd_override_tokens(cmd: &[String]) -> Vec<String> {
    if cmd.is_empty() {
        return Vec::new();
    }
    if cmd.len() == 3 && (cmd[0] == "/bin/sh" || cmd[0] == "sh") && cmd[1] == "-c" {
        return vec![format!("whpx.sh={}", encode_url_nopad(cmd[2].as_bytes()))];
    }
    cmd.iter()
        .map(|arg| format!("whpx.arg={}", encode_hex(arg.as_bytes())))
        .collect()
}

pub(super) fn parse_volume_spec(spec: &str) -> Result<(PathBuf, String), String> {
    let (host, guest) = spec.rsplit_once(':').ok_or_else(|| {
        format!("Invalid -v volume spec '{spec}': expected <host_dir>:<guest_dir>")
    })?;
    if host.is_empty() {
        return Err(format!("Empty host directory in -v spec '{spec}'"));
    }
    if !guest.starts_with('/') || guest == "/" || guest.contains(char::is_whitespace) {
        return Err(format!(
            "Invalid guest mount path '{guest}' in -v spec '{spec}': must be an absolute non-root Linux path without spaces"
        ));
    }
    Ok((PathBuf::from(host), guest.to_owned()))
}

pub(super) fn parse_port_spec(spec: &str) -> Result<PortForwardRule, String> {
    let (host_str, guest_str) = spec.split_once(':').ok_or_else(|| {
        format!("Invalid -p port spec '{spec}': expected <host_port>:<guest_port>")
    })?;
    let host_port = host_str.parse::<u16>().map_err(|_| {
        format!("Invalid host port '{host_str}' in -p spec '{spec}': expected 1..=65535")
    })?;
    let guest_port = guest_str.parse::<u16>().map_err(|_| {
        format!("Invalid guest port '{guest_str}' in -p spec '{spec}': expected 1..=65535")
    })?;
    if host_port == 0 || guest_port == 0 {
        return Err(format!(
            "Invalid -p port spec '{spec}': host and guest ports must be 1..=65535"
        ));
    }
    Ok(PortForwardRule {
        host_port,
        guest_port,
    })
}

pub(super) fn parse_env_spec(spec: &str) -> Result<Option<String>, String> {
    if spec.is_empty() {
        return Err("Empty value for -e / --env".to_owned());
    }
    if let Some((key, _)) = spec.split_once('=') {
        if key.is_empty() {
            return Err(format!("Invalid -e env spec '{spec}': key cannot be empty"));
        }
        return Ok(Some(spec.to_owned()));
    }
    // Docker-compatible `-e KEY` inherits from host environment if set.
    Ok(std::env::var(spec).ok().map(|v| format!("{spec}={v}")))
}

pub(super) fn validate_workdir(dir: &str) -> Result<String, String> {
    if !dir.starts_with('/') || dir.contains('\0') {
        return Err(format!(
            "Invalid -w / --workdir '{dir}': must be an absolute Linux path starting with '/'"
        ));
    }
    Ok(dir.to_owned())
}

pub(super) fn validate_user_spec(spec: &str) -> Result<String, String> {
    if spec.is_empty()
        || spec.len() > 120
        || spec.contains('\0')
        || spec.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "Invalid -u / --user '{spec}': expected <user|uid>[:<group|gid>] without whitespace"
        ));
    }
    Ok(spec.to_owned())
}

pub(super) fn build_extra_cmdline_tokens(
    env: &[String],
    workdir: Option<&str>,
    user: Option<&str>,
    guest_cmd: &[String],
) -> Vec<String> {
    let mut tokens = Vec::new();
    for kv in env {
        tokens.push(format!("whpx.env={}", encode_url_nopad(kv.as_bytes())));
    }
    if let Some(wd) = workdir {
        tokens.push(format!("whpx.workdir={}", encode_url_nopad(wd.as_bytes())));
    }
    if let Some(u) = user {
        tokens.push(format!("whpx.user={u}"));
    }
    tokens.extend(build_cmd_override_tokens(guest_cmd));
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PullPolicy {
    Missing,
    Always,
    Never,
}

impl PullPolicy {
    pub(super) fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "missing" => Ok(Self::Missing),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(format!(
                "Invalid value '{other}' for --pull (expected: missing | always | never)"
            )),
        }
    }
}

pub(super) fn resolve_volume_mounts(
    volumes: &[(PathBuf, String)],
    cache_mode: FsCacheMode,
    vol_store: &VolumeStore,
) -> Result<(Vec<FsMountConfig>, Vec<BlockVolumeMount>), String> {
    let mut fs_mounts = Vec::new();
    let mut block_volumes = Vec::new();
    for (host_part, guest_dir) in volumes {
        let host_str = host_part.to_string_lossy();
        if VolumeStore::is_named_volume_token(&host_str) {
            if let Some(rec) = vol_store.find(&host_str)? {
                block_volumes.push(BlockVolumeMount {
                    volume_name: rec.name,
                    image_path: PathBuf::from(rec.path),
                    guest_dir: guest_dir.clone(),
                });
                continue;
            }
            if !host_part.is_dir() {
                return Err(format!(
                    "Volume or host directory '{}' not found. Create a persistent volume with `tinbox volume create {}` or pass an existing host directory path.",
                    host_str, host_str
                ));
            }
        }
        fs_mounts.push(FsMountConfig {
            host_dir: host_part.clone(),
            guest_dir: guest_dir.clone(),
            tag: DEFAULT_VIRTIOFS_TAG.to_owned(),
            cache_mode,
        });
    }
    Ok((fs_mounts, block_volumes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_sh_and_arbitrary_argv_overrides() {
        let sh_cmd = vec!["/bin/sh".to_owned(), "-c".to_owned(), "echo hi".to_owned()];
        assert_eq!(
            build_cmd_override_tokens(&sh_cmd),
            vec!["whpx.sh=ZWNobyBoaQ".to_owned()]
        );

        let raw_cmd = vec!["/bin/uname".to_owned(), "-a".to_owned()];
        assert_eq!(
            build_cmd_override_tokens(&raw_cmd),
            vec![
                "whpx.arg=2f62696e2f756e616d65".to_owned(),
                "whpx.arg=2d61".to_owned(),
            ]
        );
    }

    #[test]
    fn parses_windows_drive_volume_specs() {
        let (host, guest) = parse_volume_spec(r"C:\Temp\share:/work").unwrap();
        assert_eq!(host, PathBuf::from(r"C:\Temp\share"));
        assert_eq!(guest, "/work");

        let (host2, guest2) = parse_volume_spec("D:/a/b:/mnt/data").unwrap();
        assert_eq!(host2, PathBuf::from("D:/a/b"));
        assert_eq!(guest2, "/mnt/data");

        assert!(parse_volume_spec(r"C:\Temp\share:/").is_err());
        assert!(parse_volume_spec(r"C:\Temp\share:work").is_err());
        assert!(parse_volume_spec("no_colon").is_err());
    }
}
