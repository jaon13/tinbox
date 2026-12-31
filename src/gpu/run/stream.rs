//! Mount resolution, boot readiness checks, and O(N) incremental log streaming for GPU-PV runs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use tinbox_proto::{BindMountSpec, GuestRequest, GuestResponse};

use super::super::hvsock::rpc_hvsock_call;
use super::super::vhdx::{ensure_dynamic_vhdx, gpu_volume_vhdx_path, DEFAULT_GPU_VOLUME_SIZE_GIB};
use crate::shared_vm::windows_path_to_guest_bind;
use crate::volume::VolumeStore;

const MAX_LOG_CHUNKS_PER_TICK: usize = 16;

pub(super) struct PendingScsiMount {
    pub(super) vol_name: String,
    pub(super) vhdx_path: PathBuf,
    pub(super) container_path: String,
}

pub(super) fn resolve_gpu_mounts(
    engine_root: &Path,
    volumes: &[(PathBuf, String)],
) -> Result<(Vec<BindMountSpec>, Vec<PendingScsiMount>), String> {
    let mut bind_mounts = Vec::new();
    let mut pending_scsi = Vec::new();
    for (host_part, guest_dir) in volumes {
        let host_str = host_part.to_string_lossy();
        if VolumeStore::is_named_volume_token(&host_str) {
            VolumeStore::validate_name(&host_str)?;
            let vhdx_path = gpu_volume_vhdx_path(engine_root, &host_str);
            ensure_dynamic_vhdx(&vhdx_path, DEFAULT_GPU_VOLUME_SIZE_GIB)?;
            pending_scsi.push(PendingScsiMount {
                vol_name: host_str.into_owned(),
                vhdx_path,
                container_path: guest_dir.clone(),
            });
            continue;
        }
        let host_guest_path = windows_path_to_guest_bind(host_part)?;
        bind_mounts.push(BindMountSpec {
            host_guest_path,
            container_path: guest_dir.clone(),
            readonly: false,
        });
    }
    Ok((bind_mounts, pending_scsi))
}

fn format_console_tail(console_log_path: &Path) -> String {
    let Ok(bytes) = std::fs::read(console_log_path) else {
        return String::new();
    };
    if bytes.is_empty() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(25);
    format!(
        "\n--- last console output ({}) ---\n{}",
        console_log_path.display(),
        lines[start..].join("\n")
    )
}

pub(super) fn wait_for_guest_ping(
    runtime_id: &str,
    timeout: Duration,
    console_log_path: &Path,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match rpc_hvsock_call(runtime_id, &GuestRequest::Ping, Duration::from_secs(2)) {
            Ok(GuestResponse::Pong) => return Ok(()),
            Ok(other) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "Unexpected guest response waiting for Pong: {other:?}{}",
                        format_console_tail(console_log_path)
                    ));
                }
            }
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "GPU guest daemon did not respond on AF_HYPERV: {e}{}",
                        format_console_tail(console_log_path)
                    ));
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn drain_incremental_logs(runtime_id: &str, id: &str, log_offset: &mut u64) {
    for _ in 0..MAX_LOG_CHUNKS_PER_TICK {
        let prev = *log_offset;
        let Ok(GuestResponse::Logs {
            data, next_offset, ..
        }) = rpc_hvsock_call(
            runtime_id,
            &GuestRequest::GetLogs {
                id: id.to_owned(),
                tail: 0,
                offset: Some(prev),
            },
            Duration::from_secs(5),
        )
        else {
            break;
        };
        if !data.is_empty() {
            let mut out = std::io::stdout().lock();
            if let Err(err) = out.write_all(data.as_bytes()).and_then(|()| out.flush()) {
                eprintln!("stdout write error: {err}");
            }
        }
        if next_offset > prev {
            *log_offset = next_offset;
        }
        if data.is_empty() || next_offset <= prev {
            break;
        }
    }
}

pub(super) fn follow_gpu_container(runtime_id: &str, id: &str, stream_logs: bool) -> i32 {
    let mut log_offset = 0u64;
    loop {
        if stream_logs {
            drain_incremental_logs(runtime_id, id, &mut log_offset);
        }
        match rpc_hvsock_call(
            runtime_id,
            &GuestRequest::InspectContainer { id: id.to_owned() },
            Duration::from_secs(5),
        ) {
            Ok(GuestResponse::Container(info)) if info.status != "running" => {
                if stream_logs {
                    drain_incremental_logs(runtime_id, id, &mut log_offset);
                }
                return info.exit_code.unwrap_or(0);
            }
            Ok(GuestResponse::Container(_)) => {}
            _ => return 1,
        }
        thread::sleep(Duration::from_millis(80));
    }
}
