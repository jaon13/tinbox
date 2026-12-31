//! JSON-line Named Pipe wire protocol and client helper for `TinboxGpuBroker`.

use std::io::{BufRead, BufReader, Write};

use serde::{Deserialize, Serialize};

use super::super::{GpuEnvStatus, DEFAULT_GPU_BROKER_PIPE};
use crate::win_pipe::connect_client;

pub(super) const CLIENT_TIMEOUT_MS: u32 = 3_000;

/// Requests accepted by `TinboxGpuBroker` over `\\.\pipe\tinbox_gpu_broker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GpuBrokerRequest {
    Ping,
    Status,
    ProbeGpu {
        kernel_path: String,
        lxss_lib_dir: String,
        cpus: u32,
        memory_mib: u64,
    },
    EnsureVm {
        kernel_path: String,
        initrd_path: String,
        lxss_lib_dir: String,
        cache_dir: String,
        #[serde(default)]
        host_drives: Vec<char>,
        cpus: u32,
        memory_mib: u64,
    },
    AttachScsiVhdx {
        vhdx_path: String,
        #[serde(default)]
        read_only: bool,
    },
    StopVm,
    VmStatus,
    Shutdown,
}

/// Result returned by [`super::execute_gpu_probe`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuProbeReport {
    pub vm_id: String,
    pub created: bool,
    pub started: bool,
    #[serde(default)]
    pub gpu_attached: bool,
    #[serde(default)]
    pub plan9_attached: bool,
    pub properties_json: Option<String>,
    pub detail: String,
}

/// Responses returned by `TinboxGpuBroker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GpuBrokerResponse {
    Pong {
        elevated: bool,
        pid: u32,
    },
    Env(GpuEnvStatus),
    Probe(GpuProbeReport),
    VmReady {
        vm_id: String,
        runtime_id: String,
        reused: bool,
        #[serde(default)]
        current_memory_mib: u64,
    },
    ScsiAttached {
        lun: u32,
        already_attached: bool,
    },
    VmInfo {
        running: bool,
        vm_id: Option<String>,
        runtime_id: Option<String>,
    },
    Ack,
    Error {
        message: String,
    },
}

/// Sends a single JSON-line request to `pipe_path` and parses the response.
pub fn send_broker_request(
    pipe_path: &str,
    req: &GpuBrokerRequest,
) -> Result<GpuBrokerResponse, String> {
    let mut last_err = String::new();
    let mut stream_opt = None;
    for attempt in 0..5 {
        match connect_client(pipe_path, CLIENT_TIMEOUT_MS) {
            Ok(s) => {
                stream_opt = Some(s);
                break;
            }
            Err(e) => {
                let transient_not_found = e.contains("failed (2)");
                last_err = e;
                if transient_not_found && attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
                break;
            }
        }
    }
    let Some(mut stream) = stream_opt else {
        return Err(format!(
            "Could not connect to TinboxGpuBroker ('{pipe_path}'): {last_err}. \
             Install and start the optional helper once with `tinbox gpu install-service`."
        ));
    };
    let mut line = serde_json::to_string(req)
        .map_err(|e| format!("Failed serializing broker request: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("Failed writing broker request: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("Failed flushing broker request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    let read = reader
        .read_line(&mut reply)
        .map_err(|e| format!("Failed reading broker reply: {e}"))?;
    if read == 0 {
        return Err("TinboxGpuBroker closed connection without replying".to_owned());
    }
    serde_json::from_str(reply.trim()).map_err(|e| format!("Failed decoding broker reply: {e}"))
}

/// Convenience helper targeting [`DEFAULT_GPU_BROKER_PIPE`].
pub fn call_default_broker(req: &GpuBrokerRequest) -> Result<GpuBrokerResponse, String> {
    send_broker_request(DEFAULT_GPU_BROKER_PIPE, req)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_json_round_trip() {
        let req = GpuBrokerRequest::ProbeGpu {
            kernel_path: r"C:\Program Files\WSL\tools\kernel".to_owned(),
            lxss_lib_dir: r"C:\Windows\System32\lxss\lib".to_owned(),
            cpus: 2,
            memory_mib: 1024,
        };
        let enc = serde_json::to_string(&req).unwrap();
        let dec: GpuBrokerRequest = serde_json::from_str(&enc).unwrap();
        assert_eq!(dec, req);

        let scsi_req = GpuBrokerRequest::AttachScsiVhdx {
            vhdx_path: r"D:\tinbox\.cache\gpu_volumes\models.vhdx".to_owned(),
            read_only: false,
        };
        let enc_s = serde_json::to_string(&scsi_req).unwrap();
        let dec_s: GpuBrokerRequest = serde_json::from_str(&enc_s).unwrap();
        assert_eq!(dec_s, scsi_req);

        let scsi_resp = GpuBrokerResponse::ScsiAttached {
            lun: 0,
            already_attached: false,
        };
        let enc_r = serde_json::to_string(&scsi_resp).unwrap();
        let dec_r: GpuBrokerResponse = serde_json::from_str(&enc_r).unwrap();
        assert_eq!(dec_r, scsi_resp);
    }

    #[test]
    fn vm_ready_current_memory_mib_defaults_to_zero_for_older_payloads() {
        let old = r#"{"status":"vm_ready","vm_id":"v1","runtime_id":"r1","reused":true}"#;
        let dec: GpuBrokerResponse = serde_json::from_str(old).unwrap();
        assert_eq!(
            dec,
            GpuBrokerResponse::VmReady {
                vm_id: "v1".to_owned(),
                runtime_id: "r1".to_owned(),
                reused: true,
                current_memory_mib: 0,
            }
        );
    }
}
