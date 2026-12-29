//! OpenVMM `ttrpc` v1 framing and typed `vmservice.VM` RPC client.

use std::path::Path;
use std::time::{Duration, Instant};

use super::protobuf::{PbDecoder, PbEncoder, PbValue};
use super::unix_socket::UnixStream;
use super::vmservice_proto::{VmConfigProto, VmProperties, VmState};

const MESSAGE_TYPE_REQUEST: u8 = 1;
const MESSAGE_TYPE_RESPONSE: u8 = 2;
const MAX_TTRPC_MESSAGE_SIZE: usize = 0x00FF_FFFF;
const VMSERVICE_NAME: &str = "vmservice.VM";

pub(super) fn encode_ttrpc_request(method: &str, payload: &[u8], timeout_ms: u64) -> Vec<u8> {
    let mut enc = PbEncoder::new();
    enc.write_string(1, VMSERVICE_NAME);
    enc.write_string(2, method);
    enc.write_bytes(3, payload);
    enc.write_uint64(4, timeout_ms.saturating_mul(1_000_000));
    enc.into_bytes()
}

fn decode_rpc_status(bytes: &[u8]) -> Result<(i32, String), String> {
    let mut dec = PbDecoder::new(bytes);
    let mut code = 0i32;
    let mut message = String::new();
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (1, PbValue::Varint(v)) => code = v as i32,
            (2, PbValue::Bytes(b)) => message = String::from_utf8_lossy(b).into_owned(),
            _ => {}
        }
    }
    Ok((code, message))
}

pub(super) fn decode_ttrpc_response(
    bytes: &[u8],
) -> Result<Result<Vec<u8>, (i32, String)>, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut status: Option<(i32, String)> = None;
    let mut payload = Vec::new();
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (1, PbValue::Bytes(b)) => status = Some(decode_rpc_status(b)?),
            (2, PbValue::Bytes(b)) => payload = b.to_vec(),
            _ => {}
        }
    }
    if let Some((code, msg)) = status {
        if code != 0 || !msg.is_empty() {
            return Ok(Err((code, msg)));
        }
    }
    Ok(Ok(payload))
}

pub(super) fn decode_snapshot_id_response(bytes: &[u8]) -> Result<String, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut snapshot_id = String::new();
    while let Some((field, val)) = dec.next_field()? {
        if field == 1 {
            if let PbValue::Bytes(b) = val {
                snapshot_id = String::from_utf8_lossy(b).into_owned();
            }
        }
    }
    if snapshot_id.is_empty() {
        return Err("OpenVMM snapshot response did not contain a snapshot_id".to_owned());
    }
    Ok(snapshot_id)
}

pub(super) fn decode_properties_response(bytes: &[u8]) -> Result<VmProperties, String> {
    let mut dec = PbDecoder::new(bytes);
    let mut state = VmState::Uninitialized;
    let mut halt_reason = None;
    while let Some((field, val)) = dec.next_field()? {
        match (field, val) {
            (3, PbValue::Varint(v)) => {
                state = match v {
                    0 => VmState::Uninitialized,
                    1 => VmState::Paused,
                    2 => VmState::Running,
                    3 => VmState::Halted,
                    other => VmState::Unknown(other),
                };
            }
            (4, PbValue::Bytes(b)) => {
                halt_reason = Some(String::from_utf8_lossy(b).into_owned());
            }
            _ => {}
        }
    }
    Ok(VmProperties { state, halt_reason })
}

/// Client for OpenVMM's `vmservice.VM` RPC interface over Windows `AF_UNIX` `ttrpc` v1.
pub struct OpenVmmRpcClient {
    stream: UnixStream,
    next_stream_id: u32,
}

impl OpenVmmRpcClient {
    /// Connects to an OpenVMM `--rpc path=<sock>,transport=ttrpc` listener, retrying until `timeout`.
    pub fn connect(socket_path: &Path, timeout: Duration) -> Result<Self, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match UnixStream::connect(socket_path) {
                Ok(stream) => {
                    return Ok(Self {
                        stream,
                        next_stream_id: 1,
                    });
                }
                Err(err) => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out connecting to OpenVMM RPC socket '{}': {err}",
                            socket_path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// Sends a single `ttrpc` v1 request and decodes the matching response.
    pub fn call(
        &mut self,
        method: &str,
        payload: &[u8],
        timeout_ms: u64,
    ) -> Result<Vec<u8>, String> {
        let stream_id = self.next_stream_id;
        // OpenVMM mesh_rpc requires odd client stream IDs (1, 3, 5, ...).
        self.next_stream_id = self.next_stream_id.wrapping_add(2) | 1;

        let sock_timeout = Duration::from_millis(timeout_ms.max(1_000));
        self.stream.set_write_timeout(Some(sock_timeout))?;
        self.stream.set_read_timeout(Some(sock_timeout))?;

        let req_bytes = encode_ttrpc_request(method, payload, timeout_ms);
        if req_bytes.len() > MAX_TTRPC_MESSAGE_SIZE {
            return Err(format!(
                "ttrpc request '{method}' length {} exceeds max {MAX_TTRPC_MESSAGE_SIZE}",
                req_bytes.len()
            ));
        }

        let mut frame = Vec::with_capacity(10 + req_bytes.len());
        frame.extend_from_slice(&(req_bytes.len() as u32).to_be_bytes());
        frame.extend_from_slice(&stream_id.to_be_bytes());
        frame.push(MESSAGE_TYPE_REQUEST);
        frame.push(0);
        frame.extend_from_slice(&req_bytes);
        self.stream.write_all(&frame)?;

        let mut hdr = [0u8; 10];
        self.stream.read_exact(&mut hdr)?;
        let resp_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let resp_stream = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let resp_type = hdr[8];

        if resp_type != MESSAGE_TYPE_RESPONSE {
            return Err(format!(
                "ttrpc '{method}': unexpected message type {resp_type} (expected {MESSAGE_TYPE_RESPONSE})"
            ));
        }
        if resp_stream != stream_id {
            return Err(format!(
                "ttrpc '{method}': mismatched stream_id {resp_stream} (expected {stream_id})"
            ));
        }
        if resp_len > MAX_TTRPC_MESSAGE_SIZE {
            return Err(format!(
                "ttrpc '{method}': response length {resp_len} exceeds max {MAX_TTRPC_MESSAGE_SIZE}"
            ));
        }

        let mut resp_buf = vec![0u8; resp_len];
        self.stream.read_exact(&mut resp_buf)?;

        match decode_ttrpc_response(&resp_buf)? {
            Ok(data) => Ok(data),
            Err((code, msg)) => Err(format!("OpenVMM RPC {method} error (code={code}): {msg}")),
        }
    }

    /// Calls `vmservice.VM/CreateVM`.
    pub fn create_vm(
        &mut self,
        config: &VmConfigProto,
        log_id: &str,
        timeout_ms: u64,
    ) -> Result<(), String> {
        let mut req = PbEncoder::new();
        req.write_bytes_always(1, &config.encode());
        req.write_string(2, log_id);
        let _resp = self.call("CreateVM", &req.into_bytes(), timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/ResumeVM`.
    pub fn resume_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("ResumeVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/PauseVM`.
    pub fn pause_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("PauseVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/SaveVM` and returns the OpenVMM-generated `snapshot_id`.
    pub fn save_vm(&mut self, destination_dir: &Path, timeout_ms: u64) -> Result<String, String> {
        let mut req = PbEncoder::new();
        req.write_string(1, &destination_dir.to_string_lossy());
        let resp = self.call("SaveVM", &req.into_bytes(), timeout_ms)?;
        decode_snapshot_id_response(&resp)
    }

    /// Calls `vmservice.VM/RestoreVM` and returns the manifest `snapshot_id`.
    pub fn restore_vm(
        &mut self,
        source_dir: &Path,
        config: &VmConfigProto,
        expected_snapshot_id: Option<&str>,
        resume: bool,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let mut req = PbEncoder::new();
        req.write_string(1, &source_dir.to_string_lossy());
        req.write_bytes_always(2, &config.encode());
        if let Some(id) = expected_snapshot_id {
            if !id.is_empty() {
                req.write_string(3, id);
            }
        }
        req.write_bool(4, resume);
        let resp = self.call("RestoreVM", &req.into_bytes(), timeout_ms)?;
        decode_snapshot_id_response(&resp)
    }

    /// Calls `vmservice.VM/PropertiesVM`.
    pub fn properties_vm(&mut self, timeout_ms: u64) -> Result<VmProperties, String> {
        let resp = self.call("PropertiesVM", &[], timeout_ms)?;
        decode_properties_response(&resp)
    }

    /// Calls `vmservice.VM/WaitVM`.
    pub fn wait_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("WaitVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/TeardownVM`.
    pub fn teardown_vm(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("TeardownVM", &[], timeout_ms)?;
        Ok(())
    }

    /// Calls `vmservice.VM/Quit`.
    pub fn quit(&mut self, timeout_ms: u64) -> Result<(), String> {
        let _resp = self.call("Quit", &[], timeout_ms)?;
        Ok(())
    }
}
