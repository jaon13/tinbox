//! Read-only remote Docker Engine inspector over system `ssh` (single-shot `docker inspect`).

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Instant;

use serde_json::Value;

use crate::settings::RemoteHostConfig;

const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

/// Connectivity probe summary returned by [`test_remote_host`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteHostProbe {
    pub host_name: String,
    pub ssh_target: String,
    pub server_version: String,
    pub platform: String,
    pub rtt_ms: u64,
}

/// One published host-to-container port binding reported by Docker `NetworkSettings.Ports`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePortBinding {
    pub host_ip: String,
    pub host_port: u16,
    pub container_port: u16,
    pub protocol: String,
}

/// One Docker network attachment on a remote container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteNetEndpoint {
    pub network_name: String,
    pub ip_address: String,
}

/// Read-only metadata extracted for a single remote Docker container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub status: String,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    pub depends_on: Vec<String>,
    pub port_bindings: Vec<RemotePortBinding>,
    pub exposed_ports: Vec<u16>,
    pub networks: Vec<RemoteNetEndpoint>,
}

/// Point-in-time container inventory fetched from a remote Docker host over SSH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDockerSnapshot {
    pub host_name: String,
    pub ssh_target: String,
    pub containers: Vec<RemoteContainerInfo>,
}

fn build_ssh_command(cfg: &RemoteHostConfig, remote_cmd: &str) -> Command {
    let mut cmd = Command::new("ssh");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args([
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=4",
        "-o",
        "ServerAliveInterval=5",
        "-o",
        "ServerAliveCountMax=1",
    ]);
    if let Some(port) = cfg.ssh_port {
        cmd.args(["-p", &port.to_string()]);
    }
    if let Some(id_file) = cfg.identity_file.as_deref().map(str::trim) {
        if !id_file.is_empty() {
            cmd.args(["-i", id_file]);
        }
    }
    cmd.arg("--").arg(cfg.ssh_target.trim()).arg(remote_cmd);
    cmd
}

fn docker_env_prefix(cfg: &RemoteHostConfig) -> String {
    let sock = cfg.docker_socket.trim();
    if sock == DEFAULT_DOCKER_SOCKET {
        String::new()
    } else {
        format!("DOCKER_HOST='unix://{sock}' ")
    }
}

fn run_ssh_stdout(cfg: &RemoteHostConfig, remote_cmd: &str) -> Result<String, String> {
    cfg.validate()?;
    let output = build_ssh_command(cfg, remote_cmd)
        .output()
        .map_err(|e| format!("Failed to invoke ssh for '{}': {e}", cfg.name))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            return Err(format!(
                "SSH command to '{}' exited with {}",
                cfg.ssh_target, output.status
            ));
        }
        return Err(format!("SSH '{}' failed: {detail}", cfg.ssh_target));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Probes SSH connectivity and Docker daemon version on `cfg`.
pub fn test_remote_host(cfg: &RemoteHostConfig) -> Result<RemoteHostProbe, String> {
    let prefix = docker_env_prefix(cfg);
    let remote_cmd =
        format!("{prefix}docker version --format '{{{{.Server.Version}}}}|{{{{.Server.Os}}}}/{{{{.Server.Arch}}}}'");
    let start = Instant::now();
    let stdout = run_ssh_stdout(cfg, &remote_cmd)?;
    let rtt_ms = start.elapsed().as_millis() as u64;
    let line = stdout.lines().next().unwrap_or_default().trim();
    let (server_version, platform) = line.split_once('|').unwrap_or((line, "unknown"));
    if server_version.trim().is_empty() {
        return Err(format!(
            "Remote host '{}' returned empty Docker version",
            cfg.name
        ));
    }
    Ok(RemoteHostProbe {
        host_name: cfg.name.clone(),
        ssh_target: cfg.ssh_target.clone(),
        server_version: server_version.trim().to_owned(),
        platform: platform.trim().to_owned(),
        rtt_ms,
    })
}

/// Fetches a read-only container and network snapshot from `cfg` using a single `docker inspect`.
pub fn fetch_remote_snapshot(cfg: &RemoteHostConfig) -> Result<RemoteDockerSnapshot, String> {
    let prefix = docker_env_prefix(cfg);
    let remote_cmd = format!(
        "ids=$({prefix}docker ps -aq); if [ -n \"$ids\" ]; then {prefix}docker inspect $ids; else printf '[]'; fi"
    );
    let stdout = run_ssh_stdout(cfg, &remote_cmd)?;
    parse_docker_inspect_json(&cfg.name, &cfg.ssh_target, &stdout)
}

/// Parses raw `docker inspect` JSON array text into a [`RemoteDockerSnapshot`].
pub fn parse_docker_inspect_json(
    host_name: &str,
    ssh_target: &str,
    json_text: &str,
) -> Result<RemoteDockerSnapshot, String> {
    let trimmed = json_text.trim();
    if trimmed.is_empty() {
        return Ok(RemoteDockerSnapshot {
            host_name: host_name.to_owned(),
            ssh_target: ssh_target.to_owned(),
            containers: Vec::new(),
        });
    }
    let root: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("Failed to parse docker inspect JSON from '{host_name}': {e}"))?;
    let items = root
        .as_array()
        .ok_or_else(|| format!("Expected JSON array from docker inspect on '{host_name}'"))?;

    let mut containers = Vec::with_capacity(items.len());
    for item in items {
        let full_id = item
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let short_id: String = full_id.chars().take(12).collect();
        let name = item
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or(&short_id)
            .trim_start_matches('/')
            .to_owned();
        let status = item
            .pointer("/State/Status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let image = item
            .pointer("/Config/Image")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();

        let labels = item.pointer("/Config/Labels").and_then(Value::as_object);
        let compose_project = labels
            .and_then(|m| m.get("com.docker.compose.project"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let compose_service = labels
            .and_then(|m| m.get("com.docker.compose.service"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let depends_on = parse_depends_on_label(
            labels
                .and_then(|m| m.get("com.docker.compose.depends_on"))
                .and_then(Value::as_str),
        );

        let exposed_ports = parse_exposed_ports(item.pointer("/Config/ExposedPorts"));
        let port_bindings = parse_port_bindings(item.pointer("/NetworkSettings/Ports"));
        let networks = parse_networks(item.pointer("/NetworkSettings/Networks"));

        containers.push(RemoteContainerInfo {
            id: if short_id.is_empty() {
                name.clone()
            } else {
                short_id
            },
            name,
            image,
            status,
            compose_project,
            compose_service,
            depends_on,
            port_bindings,
            exposed_ports,
            networks,
        });
    }

    Ok(RemoteDockerSnapshot {
        host_name: host_name.to_owned(),
        ssh_target: ssh_target.to_owned(),
        containers,
    })
}

fn parse_depends_on_label(raw: Option<&str>) -> Vec<String> {
    let Some(text) = raw else {
        return Vec::new();
    };
    let mut deps: Vec<String> = text
        .split(',')
        .filter_map(|entry| {
            let svc = entry.split(':').next()?.trim();
            if svc.is_empty() {
                None
            } else {
                Some(svc.to_owned())
            }
        })
        .collect();
    deps.sort();
    deps.dedup();
    deps
}

fn parse_port_key(key: &str) -> Option<(u16, String)> {
    let (port_str, proto) = key.split_once('/').unwrap_or((key, "tcp"));
    let port = port_str.trim().parse::<u16>().ok()?;
    Some((port, proto.trim().to_ascii_lowercase()))
}

fn parse_exposed_ports(value: Option<&Value>) -> Vec<u16> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut ports: Vec<u16> = map
        .keys()
        .filter_map(|k| parse_port_key(k).map(|(p, _)| p))
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

fn parse_port_bindings(value: Option<&Value>) -> Vec<RemotePortBinding> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, bindings_val) in map {
        let Some((container_port, protocol)) = parse_port_key(key) else {
            continue;
        };
        let Some(arr) = bindings_val.as_array() else {
            continue;
        };
        for entry in arr {
            let Some(host_port_str) = entry.get("HostPort").and_then(Value::as_str) else {
                continue;
            };
            let Ok(host_port) = host_port_str.trim().parse::<u16>() else {
                continue;
            };
            let host_ip = entry
                .get("HostIp")
                .and_then(Value::as_str)
                .unwrap_or("0.0.0.0")
                .to_owned();
            out.push(RemotePortBinding {
                host_ip,
                host_port,
                container_port,
                protocol: protocol.clone(),
            });
        }
    }
    out.sort_by_key(|b| (b.host_port, b.container_port));
    out
}

fn parse_networks(value: Option<&Value>) -> Vec<RemoteNetEndpoint> {
    let Some(map) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    let ordered: BTreeMap<&String, &Value> = map.iter().collect();
    ordered
        .into_iter()
        .map(|(name, info)| RemoteNetEndpoint {
            network_name: name.clone(),
            ip_address: info
                .get("IPAddress")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_depends_on_multi_ports_and_bindings() {
        let json = r#"[
          {
            "Id": "11112222333344445555",
            "Name": "/caddy",
            "State": { "Status": "running" },
            "Config": {
              "Image": "caddy:2",
              "Labels": {
                "com.docker.compose.project": "stack-a",
                "com.docker.compose.service": "caddy",
                "com.docker.compose.depends_on": "kellnr:service_started:false,postgres:service_healthy:true"
              },
              "ExposedPorts": { "80/tcp": {}, "443/tcp": {} }
            },
            "NetworkSettings": {
              "Ports": {
                "80/tcp": [{ "HostIp": "0.0.0.0", "HostPort": "80" }],
                "443/tcp": [{ "HostIp": "0.0.0.0", "HostPort": "443" }]
              },
              "Networks": {
                "caddy_net": { "IPAddress": "172.18.0.2" }
              }
            }
          },
          {
            "Id": "aaaa2222333344445555",
            "Name": "/kellnr",
            "State": { "Status": "running" },
            "Config": {
              "Image": "ghcr.io/kellnr/kellnr:5",
              "Labels": {
                "com.docker.compose.project": "stack-a",
                "com.docker.compose.service": "kellnr"
              },
              "ExposedPorts": { "50051/tcp": {}, "8000/tcp": {}, "9090/tcp": {} }
            },
            "NetworkSettings": {
              "Ports": { "8000/tcp": null },
              "Networks": { "caddy_net": { "IPAddress": "172.18.0.3" } }
            }
          }
        ]"#;

        let snap = parse_docker_inspect_json("lab", "ops@lab", json).unwrap();
        assert_eq!(snap.containers.len(), 2);
        let caddy = &snap.containers[0];
        assert_eq!(caddy.id, "111122223333");
        assert_eq!(caddy.name, "caddy");
        assert_eq!(caddy.depends_on, vec!["kellnr", "postgres"]);
        assert_eq!(caddy.port_bindings.len(), 2);
        assert_eq!(caddy.port_bindings[0].host_port, 80);

        let kellnr = &snap.containers[1];
        assert_eq!(kellnr.exposed_ports, vec![8000, 9090, 50051]);
        assert!(kellnr.port_bindings.is_empty());
        assert_eq!(kellnr.networks[0].network_name, "caddy_net");
    }

    #[test]
    fn parses_empty_and_shared_network_only_snapshots() {
        let empty = parse_docker_inspect_json("lab", "lab-ssh", "[]").unwrap();
        assert!(empty.containers.is_empty());

        let json = r#"[
          {
            "Id": "9999888877776666",
            "Name": "/postgres",
            "State": { "Status": "running" },
            "Config": {
              "Image": "postgres:16",
              "ExposedPorts": { "9187/tcp": {}, "5432/tcp": {} }
            },
            "NetworkSettings": {
              "Ports": {},
              "Networks": { "shared_net": { "IPAddress": "172.20.0.4" } }
            }
          }
        ]"#;
        let snap = parse_docker_inspect_json("lab", "lab-ssh", json).unwrap();
        assert_eq!(snap.containers[0].exposed_ports, vec![5432, 9187]);
        assert!(snap.containers[0].depends_on.is_empty());
    }

    #[test]
    fn rejects_invalid_config_before_running_ssh() {
        let bad = RemoteHostConfig {
            name: "bad".to_owned(),
            ssh_target: "-oBad=1".to_owned(),
            ssh_port: None,
            identity_file: None,
            docker_socket: DEFAULT_DOCKER_SOCKET.to_owned(),
            read_only: true,
            enabled: true,
        };
        assert!(test_remote_host(&bad).is_err());
        assert!(fetch_remote_snapshot(&bad).is_err());
    }
}
