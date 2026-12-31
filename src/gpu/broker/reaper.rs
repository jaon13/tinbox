//! Idle UtilityVM auto-shutdown reaper for `TinboxGpuBroker`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tinbox_proto::{GuestRequest, GuestResponse};

use super::super::hvsock::rpc_hvsock_call;
use super::vm::{append_broker_log, ActiveGpuVm};

const IDLE_REAP_POLL_INTERVAL: Duration = Duration::from_secs(15);

/// Resolves the GPU UtilityVM idle shutdown timeout (`seconds`; `0` disables auto-shutdown).
#[must_use]
pub fn resolve_gpu_idle_timeout_secs(engine_root: &Path) -> u64 {
    if let Ok(raw) = std::env::var("TINBOX_GPU_IDLE_SECS") {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            return secs;
        }
    }
    crate::settings::load_settings(engine_root)
        .shared_vm
        .idle_shutdown_secs
}

pub(super) fn spawn_idle_reaper(
    engine_root: PathBuf,
    active_vm: Arc<Mutex<Option<ActiveGpuVm>>>,
    stop_flag: Arc<AtomicBool>,
    wake: Arc<(Mutex<bool>, Condvar)>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let (lock, cvar) = &*wake;
        while !stop_flag.load(Ordering::SeqCst) {
            if let Ok(guard) = lock.lock() {
                if !*guard {
                    let _res = cvar.wait_timeout(guard, IDLE_REAP_POLL_INTERVAL);
                }
            }
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let idle_secs = resolve_gpu_idle_timeout_secs(&engine_root);
            if idle_secs == 0 {
                continue;
            }
            let threshold = Duration::from_secs(idle_secs);
            let candidate = active_vm.lock().ok().and_then(|guard| {
                let vm = guard.as_ref()?;
                if vm.last_active_at.elapsed() >= threshold {
                    Some((
                        vm.vm_id.clone(),
                        vm.runtime_id.clone(),
                        vm.cache_dir.clone(),
                    ))
                } else {
                    None
                }
            });
            let Some((vm_id, runtime_id, cache_dir)) = candidate else {
                continue;
            };
            let has_running_ctr = matches!(
                rpc_hvsock_call(
                    &runtime_id,
                    &GuestRequest::ListContainers,
                    Duration::from_secs(2),
                ),
                Ok(GuestResponse::Containers(list)) if list.iter().any(|c| c.status == "running")
            );
            if has_running_ctr {
                if let Ok(mut guard) = active_vm.lock() {
                    if let Some(vm) = guard.as_mut().filter(|v| v.vm_id == vm_id) {
                        vm.last_active_at = Instant::now();
                    }
                }
                continue;
            }
            let stale = active_vm.lock().ok().and_then(|mut guard| {
                let matches = guard
                    .as_ref()
                    .is_some_and(|v| v.vm_id == vm_id && v.last_active_at.elapsed() >= threshold);
                if matches {
                    guard.take()
                } else {
                    None
                }
            });
            if let Some(vm) = stale {
                let msg = format!(
                    "GPU VM '{}' idle for >= {idle_secs}s with 0 running containers; shutting down",
                    vm.vm_id
                );
                append_broker_log(cache_dir.as_deref(), &msg);
                eprintln!("[gpu-broker] {msg}");
                vm.terminate_quietly();
            }
        }
    })
}
