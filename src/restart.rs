//! Docker-compatible container restart policies, exponential backoff, and background watchdog.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::container::{is_pid_alive, start_existing_container, ContainerMeta, ContainerStore};

const HEALTHY_UPTIME_RESET_MS: u64 = 10_000;
const BACKOFF_STEPS_SECS: [u64; 6] = [1, 2, 4, 8, 16, 30];

/// Parsed container restart policy matching Docker CLI semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartPolicy {
    No,
    Always,
    UnlessStopped,
    OnFailure(Option<u32>),
}

impl RestartPolicy {
    /// Parses a restart policy string (`""`, `"no"`, `"always"`, `"unless-stopped"`,
    /// `"on-failure"`, or `"on-failure:<N>"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" | "no" => Ok(Self::No),
            "always" => Ok(Self::Always),
            "unless-stopped" => Ok(Self::UnlessStopped),
            "on-failure" => Ok(Self::OnFailure(None)),
            other => {
                let Some(limit_str) = other.strip_prefix("on-failure:") else {
                    return Err(format!(
                        "Invalid restart policy '{raw}' (expected: no | always | unless-stopped | on-failure[:max])"
                    ));
                };
                if limit_str.is_empty() || !limit_str.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!(
                        "Invalid restart policy '{raw}': max retries must be a non-negative integer"
                    ));
                }
                let max_retries = limit_str.parse::<u32>().map_err(|_| {
                    format!("Invalid restart policy '{raw}': max retries out of u32 range")
                })?;
                Ok(Self::OnFailure(Some(max_retries)))
            }
        }
    }

    /// Formats the policy into its canonical string representation.
    #[must_use]
    pub fn as_str(&self) -> String {
        match self {
            Self::No => "no".to_owned(),
            Self::Always => "always".to_owned(),
            Self::UnlessStopped => "unless-stopped".to_owned(),
            Self::OnFailure(None) => "on-failure".to_owned(),
            Self::OnFailure(Some(n)) => format!("on-failure:{n}"),
        }
    }

    /// Evaluates whether a non-running container should be restarted right now.
    #[must_use]
    pub fn should_restart(
        &self,
        exit_code: Option<i32>,
        manually_stopped: bool,
        restart_count: u32,
        is_boot_pass: bool,
    ) -> bool {
        match self {
            Self::No => false,
            Self::Always => is_boot_pass || !manually_stopped,
            Self::UnlessStopped => !manually_stopped,
            Self::OnFailure(max) => {
                !manually_stopped
                    && exit_code.is_some_and(|c| c != 0)
                    && max.is_none_or(|m| restart_count < m)
            }
        }
    }
}

/// Returns the exponential backoff delay (`1s -> 2s -> 4s -> 8s -> 16s -> 30s` cap)
/// for a zero-based failure attempt index.
#[must_use]
pub fn backoff_delay_for_attempt(attempt_index: u32) -> Duration {
    let idx = (attempt_index as usize).min(BACKOFF_STEPS_SECS.len() - 1);
    Duration::from_secs(BACKOFF_STEPS_SECS[idx])
}

#[derive(Debug, Clone)]
struct BackoffState {
    next_allowed: Instant,
    attempts: u32,
}

/// Tracks per-container exponential restart backoff state.
#[derive(Debug, Clone, Default)]
pub struct RestartTracker {
    entries: HashMap<String, BackoffState>,
}

impl RestartTracker {
    /// Creates an empty tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if `container_id` is eligible to restart at `now`.
    #[must_use]
    pub fn can_restart(&self, container_id: &str, now: Instant) -> bool {
        self.entries
            .get(container_id)
            .is_none_or(|st| now >= st.next_allowed)
    }

    /// Records a restart attempt, schedules the next backoff window, and returns the 1-based attempt number.
    pub fn record_attempt(&mut self, container_id: &str, now: Instant) -> u32 {
        let entry = self
            .entries
            .entry(container_id.to_owned())
            .or_insert(BackoffState {
                next_allowed: now,
                attempts: 0,
            });
        let delay = backoff_delay_for_attempt(entry.attempts);
        entry.attempts = entry.attempts.saturating_add(1);
        entry.next_allowed = now + delay;
        entry.attempts
    }

    /// Resets backoff state for `container_id` after healthy uptime (> 10s).
    pub fn reset(&mut self, container_id: &str) {
        self.entries.remove(container_id);
    }

    /// Returns the number of consecutive backoff attempts currently recorded.
    #[must_use]
    pub fn attempts(&self, container_id: &str) -> u32 {
        self.entries.get(container_id).map_or(0, |st| st.attempts)
    }

    /// Resets backoff when a running container has stayed healthy longer than 10s.
    pub fn observe_running(&mut self, meta: &ContainerMeta, now_ms: u64) {
        if let Some(started_ms) = meta.started_at_unix_ms {
            if now_ms.saturating_sub(started_ms) > HEALTHY_UPTIME_RESET_MS {
                self.reset(&meta.id);
            }
        }
    }

    /// Removes backoff entries for containers that no longer exist in the store.
    pub fn prune_missing(&mut self, live_ids: &HashSet<String>) {
        self.entries.retain(|id, _| live_ids.contains(id));
    }
}

/// Telemetry record emitted whenever the watchdog attempts to restart a container.
#[derive(Debug, Clone)]
pub struct RestartEvent {
    pub container_id: String,
    pub container_name: String,
    pub policy: String,
    pub attempt: u32,
    pub succeeded: bool,
    pub error: Option<String>,
    pub timestamp_ms: u64,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Reconciles all containers in `store` against their restart policies and restarts eligible ones.
pub fn reconcile_restarts(
    store: &ContainerStore,
    tracker: &mut RestartTracker,
    is_boot_pass: bool,
) -> Vec<RestartEvent> {
    let containers = match store.list_reconciled() {
        Ok(list) => list,
        Err(err) => {
            eprintln!("Warning: restart watchdog failed listing containers: {err}");
            return Vec::new();
        }
    };
    let live_ids: HashSet<String> = containers.iter().map(|m| m.id.clone()).collect();
    tracker.prune_missing(&live_ids);

    let (now, now_ms) = (Instant::now(), now_unix_ms());
    let mut events = Vec::new();
    for meta in containers {
        if meta.status == "running" && meta.pid.is_some_and(is_pid_alive) {
            tracker.observe_running(&meta, now_ms);
            continue;
        }
        if meta.status == "created" || meta.auto_remove {
            continue;
        }
        let Ok(policy) = RestartPolicy::parse(&meta.restart_policy) else {
            continue;
        };
        if !policy.should_restart(
            meta.exit_code,
            meta.manually_stopped,
            meta.restart_count,
            is_boot_pass,
        ) {
            continue;
        }
        if !is_boot_pass {
            if let (Some(s), Some(f)) = (meta.started_at_unix_ms, meta.finished_at_unix_ms) {
                if f.saturating_sub(s) > HEALTHY_UPTIME_RESET_MS {
                    tracker.reset(&meta.id);
                }
            }
            if !tracker.can_restart(&meta.id, now) {
                continue;
            }
        }
        let attempt = tracker.record_attempt(&meta.id, now);
        let (succeeded, error) = match start_existing_container(store, &meta.id, true) {
            Ok(_) => (true, None),
            Err(err) => (false, Some(err)),
        };
        events.push(RestartEvent {
            container_id: meta.id,
            container_name: meta.name,
            policy: policy.as_str(),
            attempt,
            succeeded,
            error,
            timestamp_ms: now_ms,
        });
    }
    events
}

/// Snapshot of background watchdog activity for GUI / API status reporting.
#[derive(Debug, Clone, Default)]
pub struct WatchdogStats {
    pub active: bool,
    pub total_restarts: u64,
    pub last_event: Option<RestartEvent>,
}

/// Background thread polling container state and enforcing restart policies.
pub struct RestartWatchdog {
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    stats: Arc<Mutex<WatchdogStats>>,
    handle: Option<JoinHandle<()>>,
}

impl RestartWatchdog {
    /// Starts the background restart watchdog for `engine_root`.
    #[must_use]
    pub fn start(engine_root: PathBuf, poll_interval: Duration) -> Self {
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));
        let stats = Arc::new(Mutex::new(WatchdogStats {
            active: true,
            total_restarts: 0,
            last_event: None,
        }));
        let (signal_w, stats_w) = (Arc::clone(&stop_signal), Arc::clone(&stats));
        let interval = poll_interval.max(Duration::from_millis(50));

        let handle = thread::spawn(move || {
            let store = ContainerStore::from_engine_root(&engine_root);
            let mut tracker = RestartTracker::new();
            let mut is_boot_pass = true;
            loop {
                let events = reconcile_restarts(&store, &mut tracker, is_boot_pass);
                is_boot_pass = false;
                if !events.is_empty() {
                    let mut guard = stats_w.lock().unwrap_or_else(|e| e.into_inner());
                    for ev in events {
                        if ev.succeeded {
                            guard.total_restarts = guard.total_restarts.saturating_add(1);
                        }
                        guard.last_event = Some(ev);
                    }
                }
                let (lock, cvar) = &*signal_w;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
                let (guard, _) = cvar
                    .wait_timeout(guard, interval)
                    .unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
            }
            stats_w.lock().unwrap_or_else(|e| e.into_inner()).active = false;
        });

        Self {
            stop_signal,
            stats,
            handle: Some(handle),
        }
    }

    /// Signals the watchdog thread to stop and joins it promptly.
    pub fn stop(&mut self) {
        let (lock, cvar) = &*self.stop_signal;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                eprintln!("Warning: restart watchdog thread panicked during stop");
            }
        }
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).active = false;
    }

    /// Returns a cloned snapshot of current watchdog statistics.
    #[must_use]
    pub fn snapshot_stats(&self) -> WatchdogStats {
        self.stats.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for RestartWatchdog {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_meta(
        id: &str,
        policy: &str,
        exit_code: Option<i32>,
        manually_stopped: bool,
        restart_count: u32,
    ) -> ContainerMeta {
        let json = serde_json::json!({
            "id": id, "name": format!("ctr-{id}"), "image": "alpine:latest",
            "backend": "whpx", "cpus": 1, "memory_mib": 256, "status": "exited",
            "created_at_unix_ms": 1000, "started_at_unix_ms": 1000, "finished_at_unix_ms": 2000,
            "exit_code": exit_code, "restart_policy": policy, "restart_count": restart_count,
            "manually_stopped": manually_stopped, "port_forwards": [], "enable_net": false,
            "cmd": [], "kernel_path": "k", "erofs_path": "e", "timeout_ms": 0
        });
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn parses_and_formats_restart_policies() {
        use RestartPolicy::*;
        for (raw, exp, txt) in [
            ("", No, "no"),
            ("no", No, "no"),
            ("ALWAYS", Always, "always"),
            ("unless-stopped", UnlessStopped, "unless-stopped"),
            ("on-failure", OnFailure(None), "on-failure"),
            ("on-failure:3", OnFailure(Some(3)), "on-failure:3"),
        ] {
            let p = RestartPolicy::parse(raw).unwrap();
            assert_eq!((p.clone(), p.as_str().as_str()), (exp, txt));
        }
        for bad in ["on-failure:-1", "on-failure:", "on-failure:x", "bogus"] {
            assert!(RestartPolicy::parse(bad).is_err(), "bad={bad}");
        }
    }

    #[test]
    fn evaluates_should_restart_matrix() {
        use RestartPolicy::*;
        assert!(!No.should_restart(Some(1), false, 0, false));
        assert!(!No.should_restart(Some(1), false, 0, true));
        assert!(Always.should_restart(Some(0), false, 0, false));
        assert!(!Always.should_restart(Some(0), true, 0, false));
        assert!(Always.should_restart(Some(0), true, 0, true));
        assert!(UnlessStopped.should_restart(Some(0), false, 0, false));
        assert!(!UnlessStopped.should_restart(Some(0), true, 0, false));
        assert!(!UnlessStopped.should_restart(Some(0), true, 0, true));
        assert!(OnFailure(None).should_restart(Some(1), false, 99, false));
        assert!(!OnFailure(None).should_restart(Some(0), false, 0, false));
        assert!(!OnFailure(None).should_restart(None, false, 0, false));
        assert!(!OnFailure(None).should_restart(Some(1), true, 0, false));
        assert!(OnFailure(Some(2)).should_restart(Some(2), false, 1, false));
        assert!(!OnFailure(Some(2)).should_restart(Some(2), false, 2, false));
    }

    #[test]
    fn exponential_backoff_progresses_caps_and_resets() {
        for (idx, secs) in [1u64, 2, 4, 8, 16, 30, 30].iter().enumerate() {
            assert_eq!(
                backoff_delay_for_attempt(idx as u32),
                Duration::from_secs(*secs)
            );
        }
        let (mut tracker, t0) = (RestartTracker::new(), Instant::now());
        assert_eq!(tracker.record_attempt("c1", t0), 1);
        assert!(!tracker.can_restart("c1", t0 + Duration::from_millis(500)));
        assert!(tracker.can_restart("c1", t0 + Duration::from_secs(1)));
        let meta = sample_meta("c1", "always", None, false, 1);
        tracker.observe_running(&meta, 1_000 + HEALTHY_UPTIME_RESET_MS + 1);
        assert_eq!(tracker.attempts("c1"), 0);
    }

    #[test]
    fn reconcile_respects_on_failure_limit_and_manual_stop() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("tbx_rst_{pid}_{}", now_unix_ms()));
        let store = ContainerStore::new(root.clone());
        for (id, pol, code, manual, count) in [
            ("111111111111", "on-failure:1", Some(1), false, 1),
            ("222222222222", "unless-stopped", Some(1), true, 0),
            ("333333333333", "on-failure:1", Some(0), false, 0),
        ] {
            let m = sample_meta(id, pol, code, manual, count);
            store.save_meta(&m).unwrap();
        }
        assert!(reconcile_restarts(&store, &mut RestartTracker::new(), false).is_empty());
        if let Err(err) = std::fs::remove_dir_all(&root) {
            eprintln!("cleanup failed: {err}");
        }
    }
}
