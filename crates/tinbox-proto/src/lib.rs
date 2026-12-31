use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const GUEST_RPC_VSOCK_PORT: u32 = 19910;
pub const GUEST_EXEC_VSOCK_PORT: u32 = 19911;
pub const GUEST_PROXY_VSOCK_PORT: u32 = 19912;

pub const GUEST_BRIDGE_NAME: &str = "br0";
pub const GUEST_BRIDGE_IP: &str = "172.20.0.1";
pub const GUEST_BRIDGE_SUBNET: &str = "172.20.0.0/16";
pub const GUEST_ETH0_IP: &str = "10.0.0.2";
pub const GUEST_ETH0_GW: &str = "10.0.0.1";

pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;
pub const PROXY_HEADER_LEN: usize = 6;
pub const EXEC_FRAME_DATA: u8 = 1;
pub const EXEC_FRAME_EXIT: u8 = 2;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct BindMountSpec {
    pub host_guest_path: String,
    pub container_path: String,
    pub readonly: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct VolumeMountSpec {
    pub img_rel_path: String,
    pub container_path: String,
    pub readonly: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ScsiMountSpec {
    pub lun: u32,
    pub container_path: String,
    pub readonly: bool,
    #[serde(default)]
    pub label: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PortSpec {
    pub host_port: u16,
    pub container_port: u16,
    pub protocol: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RlimitSpec {
    pub resource: String,
    pub soft: u64,
    pub hard: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ContainerSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub image: String,
    pub erofs_rel_path: String,
    #[serde(default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub bind_mounts: Vec<BindMountSpec>,
    #[serde(default)]
    pub volume_mounts: Vec<VolumeMountSpec>,
    #[serde(default)]
    pub scsi_mounts: Vec<ScsiMountSpec>,
    #[serde(default)]
    pub ports: Vec<PortSpec>,
    #[serde(default)]
    pub cpus: Option<f64>,
    #[serde(default)]
    pub memory_mib: Option<u64>,
    #[serde(default)]
    pub pids_limit: Option<u64>,
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub cap_drop: Vec<String>,
    #[serde(default)]
    pub rlimits: Vec<RlimitSpec>,
    #[serde(default)]
    pub dns_aliases: Vec<String>,
    #[serde(default)]
    pub tty: bool,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub detached: bool,
    #[serde(default)]
    pub gpu: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct GuestContainerInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub image: String,
    pub ip: String,
    pub status: String,
    pub exit_code: Option<i32>,
    pub pid: Option<u32>,
    pub ports: Vec<PortSpec>,
    pub dns_aliases: Vec<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct GuestVmInfo {
    pub kernel_release: String,
    pub cpus: u32,
    pub mem_total_mib: u64,
    pub mem_avail_mib: u64,
    pub uptime_secs: u64,
    pub container_count: usize,
    pub running_count: usize,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ExecSpec {
    pub container_id: String,
    pub cmd: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub tty: bool,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
}

#[allow(clippy::large_enum_variant)]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", content = "payload")]
pub enum GuestRequest {
    Ping,
    Info,
    RunContainer(ContainerSpec),
    StopContainer {
        id: String,
        timeout_secs: u32,
    },
    RemoveContainer {
        id: String,
        force: bool,
    },
    ListContainers,
    InspectContainer {
        id: String,
    },
    GetLogs {
        id: String,
        tail: usize,
        #[serde(default)]
        offset: Option<u64>,
    },
    DnsUpdate {
        entries: Vec<(String, String)>,
    },
    Shutdown,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "type", content = "payload")]
pub enum GuestResponse {
    Pong,
    Info(GuestVmInfo),
    Container(GuestContainerInfo),
    Containers(Vec<GuestContainerInfo>),
    Logs {
        id: String,
        data: String,
        #[serde(default)]
        next_offset: u64,
    },
    Ok,
    Error(String),
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let payload = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    if payload.len() > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {} > {}", payload.len(), MAX_FRAME_LEN),
        ));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()
}

pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("incoming frame too large: {} > {}", len, MAX_FRAME_LEN),
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    serde_json::from_slice(&payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

pub fn encode_proxy_header(ip: [u8; 4], port: u16) -> [u8; PROXY_HEADER_LEN] {
    let p = port.to_be_bytes();
    [ip[0], ip[1], ip[2], ip[3], p[0], p[1]]
}

pub fn decode_proxy_header(buf: &[u8; PROXY_HEADER_LEN]) -> ([u8; 4], u16) {
    let ip = [buf[0], buf[1], buf[2], buf[3]];
    let port = u16::from_be_bytes([buf[4], buf[5]]);
    (ip, port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_spec() -> ContainerSpec {
        ContainerSpec {
            id: "ctr-001".to_string(),
            name: "web".to_string(),
            image: "nginx:latest".to_string(),
            erofs_rel_path: "images/nginx.erofs".to_string(),
            entrypoint: Some(vec!["/docker-entrypoint.sh".to_string()]),
            cmd: Some(vec![
                "nginx".to_string(),
                "-g".to_string(),
                "daemon off;".to_string(),
            ]),
            env: vec!["ENV=prod".to_string()],
            workdir: Some("/app".to_string()),
            user: Some("1000:1000".to_string()),
            hostname: Some("web-1".to_string()),
            bind_mounts: vec![BindMountSpec {
                host_guest_path: "/mnt/host/d/data".to_string(),
                container_path: "/data".to_string(),
                readonly: true,
            }],
            volume_mounts: vec![VolumeMountSpec {
                img_rel_path: "volumes/pg.img".to_string(),
                container_path: "/var/lib/data".to_string(),
                readonly: false,
            }],
            scsi_mounts: vec![ScsiMountSpec {
                lun: 0,
                container_path: "/models".to_string(),
                readonly: false,
                label: "models".to_string(),
            }],
            ports: vec![PortSpec {
                host_port: 8080,
                container_port: 80,
                protocol: "tcp".to_string(),
            }],
            cpus: Some(1.5),
            memory_mib: Some(512),
            pids_limit: Some(128),
            cap_add: vec!["NET_ADMIN".to_string()],
            cap_drop: vec!["MKNOD".to_string()],
            rlimits: vec![RlimitSpec {
                resource: "nofile".to_string(),
                soft: 4096,
                hard: 8192,
            }],
            dns_aliases: vec!["web".to_string(), "frontend".to_string()],
            tty: false,
            cols: 80,
            rows: 24,
            detached: true,
            gpu: false,
        }
    }

    #[test]
    fn request_response_frame_round_trip() {
        let requests = vec![
            GuestRequest::Ping,
            GuestRequest::Info,
            GuestRequest::RunContainer(sample_spec()),
            GuestRequest::StopContainer {
                id: "ctr-001".to_string(),
                timeout_secs: 10,
            },
            GuestRequest::RemoveContainer {
                id: "ctr-001".to_string(),
                force: true,
            },
            GuestRequest::ListContainers,
            GuestRequest::InspectContainer {
                id: "ctr-001".to_string(),
            },
            GuestRequest::GetLogs {
                id: "ctr-001".to_string(),
                tail: 200,
                offset: Some(128),
            },
            GuestRequest::DnsUpdate {
                entries: vec![("db".to_string(), "172.20.0.11".to_string())],
            },
            GuestRequest::Shutdown,
        ];
        for req in &requests {
            let mut buf = Vec::new();
            write_frame(&mut buf, req).unwrap();
            let decoded: GuestRequest = read_frame(&mut Cursor::new(&buf)).unwrap();
            assert_eq!(&decoded, req);
        }

        let resp = GuestResponse::Info(GuestVmInfo {
            kernel_release: "6.12.123".to_string(),
            cpus: 4,
            mem_total_mib: 2048,
            mem_avail_mib: 1800,
            uptime_secs: 42,
            container_count: 2,
            running_count: 1,
        });
        let mut buf = Vec::new();
        write_frame(&mut buf, &resp).unwrap();
        let decoded: GuestResponse = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(decoded, resp);
    }

    #[test]
    fn exec_spec_round_trip() {
        let spec = ExecSpec {
            container_id: "ctr-001".to_string(),
            cmd: vec!["/bin/sh".to_string(), "-c".to_string(), "id".to_string()],
            env: vec!["TERM=xterm-256color".to_string()],
            workdir: Some("/root".to_string()),
            user: None,
            tty: true,
            interactive: false,
            cols: 120,
            rows: 36,
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &spec).unwrap();
        let decoded: ExecSpec = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(decoded, spec);

        let omitted_json = r#"{"container_id":"c1","cmd":["echo","ok"]}"#;
        let omitted: ExecSpec = serde_json::from_str(omitted_json).unwrap();
        assert!(!omitted.interactive);
    }

    #[test]
    fn rejects_oversized_and_truncated_frames() {
        let oversized = ((MAX_FRAME_LEN as u32) + 1).to_be_bytes();
        let err = read_frame::<_, GuestRequest>(&mut Cursor::new(&oversized)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let truncated = [0u8, 0, 0, 10, b'{', b'"'];
        let err = read_frame::<_, GuestRequest>(&mut Cursor::new(&truncated)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn proxy_header_round_trip() {
        let hdr = encode_proxy_header([172, 20, 0, 10], 8080);
        assert_eq!(hdr, [172, 20, 0, 10, 0x1F, 0x90]);
        let (ip, port) = decode_proxy_header(&hdr);
        assert_eq!(ip, [172, 20, 0, 10]);
        assert_eq!(port, 8080);
    }

    #[test]
    fn image_field_defaults_when_omitted() {
        let spec_json = r#"{"id":"c1","name":"n1","erofs_rel_path":"images/a.erofs"}"#;
        let spec: ContainerSpec = serde_json::from_str(spec_json).unwrap();
        assert_eq!(spec.image, "");

        let info_json = r#"{"id":"c1","name":"n1","ip":"172.20.0.10","status":"running","exit_code":null,"pid":1,"ports":[],"dns_aliases":[],"started_at_ms":0,"finished_at_ms":null}"#;
        let info: GuestContainerInfo = serde_json::from_str(info_json).unwrap();
        assert_eq!(info.image, "");
    }

    #[test]
    fn gpu_field_defaults_false_and_round_trips() {
        let omitted_json = r#"{"id":"c1","name":"n1","erofs_rel_path":"images/a.erofs"}"#;
        let omitted: ContainerSpec = serde_json::from_str(omitted_json).unwrap();
        assert!(!omitted.gpu);

        let mut with_gpu = omitted;
        with_gpu.gpu = true;
        let encoded = serde_json::to_string(&with_gpu).unwrap();
        let decoded: ContainerSpec = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.gpu);
    }

    #[test]
    fn logs_offset_fields_default_when_omitted() {
        let req_json = r#"{"type":"GetLogs","payload":{"id":"c1","tail":50}}"#;
        let req: GuestRequest = serde_json::from_str(req_json).unwrap();
        assert_eq!(
            req,
            GuestRequest::GetLogs {
                id: "c1".to_string(),
                tail: 50,
                offset: None,
            }
        );

        let resp_json = r#"{"type":"Logs","payload":{"id":"c1","data":"hi\n"}}"#;
        let resp: GuestResponse = serde_json::from_str(resp_json).unwrap();
        assert_eq!(
            resp,
            GuestResponse::Logs {
                id: "c1".to_string(),
                data: "hi\n".to_string(),
                next_offset: 0,
            }
        );
    }
}
