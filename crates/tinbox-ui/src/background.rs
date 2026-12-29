//! Embedded background runtime host: Auto-Restart Watchdog + Docker-compatible Named Pipe APIs.

use std::path::PathBuf;
use std::time::Duration;

use tinbox::docker_api::DockerApiServer;
use tinbox::restart::{RestartWatchdog, WatchdogStats};
use tinbox::settings::TinboxSettings;
use tinbox::win_pipe::{current_user_sddl, pipe_exists, DEFAULT_TINBOX_PIPE, DOCKER_COMPAT_PIPE};

const WATCHDOG_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Point-in-time status snapshot rendered in the Settings view and system tray.
#[derive(Debug, Clone)]
pub struct BackgroundStatus {
    pub watchdog_stats: WatchdogStats,
    pub primary_pipe: String,
    pub primary_active: bool,
    pub compat_active: bool,
    pub compat_conflict_msg: Option<String>,
    pub primary_error_msg: Option<String>,
    pub user_sddl: String,
}

/// Manages live lifecycle of `RestartWatchdog` and primary/compatibility `DockerApiServer`s.
pub struct BackgroundHost {
    engine_root: PathBuf,
    watchdog: Option<RestartWatchdog>,
    primary_api: Option<DockerApiServer>,
    compat_api: Option<DockerApiServer>,
    primary_pipe_name: String,
    user_sddl: String,
    pub compat_conflict_msg: Option<String>,
    pub primary_error_msg: Option<String>,
}

impl BackgroundHost {
    /// Creates an idle host bound to `engine_root` (call `apply_settings` to start services).
    #[must_use]
    pub fn new(engine_root: PathBuf) -> Self {
        let user_sddl = current_user_sddl().unwrap_or_else(|e| format!("Unavailable ({e})"));
        Self {
            engine_root,
            watchdog: None,
            primary_api: None,
            compat_api: None,
            primary_pipe_name: DEFAULT_TINBOX_PIPE.to_owned(),
            user_sddl,
            compat_conflict_msg: None,
            primary_error_msg: None,
        }
    }

    /// Resolves the active primary pipe path from user settings.
    #[must_use]
    pub fn resolve_primary_pipe(settings: &TinboxSettings) -> String {
        settings
            .custom_pipe_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| DEFAULT_TINBOX_PIPE.to_owned(), ToOwned::to_owned)
    }

    /// Starts or stops background services live to match `settings`.
    pub fn apply_settings(&mut self, settings: &TinboxSettings) {
        self.reconcile_watchdog(settings.auto_restart_enabled);
        self.reconcile_primary_api(settings);
        self.reconcile_compat_api(settings.docker_compat_pipe);
    }

    fn reconcile_watchdog(&mut self, enabled: bool) {
        if enabled {
            if self.watchdog.is_none() {
                self.watchdog = Some(RestartWatchdog::start(
                    self.engine_root.clone(),
                    WATCHDOG_POLL_INTERVAL,
                ));
            }
        } else if let Some(mut wd) = self.watchdog.take() {
            wd.stop();
        }
    }

    fn reconcile_primary_api(&mut self, settings: &TinboxSettings) {
        let desired_pipe = Self::resolve_primary_pipe(settings);
        self.primary_pipe_name = desired_pipe.clone();

        if !settings.docker_api_enabled {
            if let Some(mut srv) = self.primary_api.take() {
                srv.stop();
            }
            self.primary_error_msg = None;
            return;
        }

        let need_restart = self
            .primary_api
            .as_ref()
            .is_some_and(|srv| srv.pipe_path() != desired_pipe || !srv.is_running());
        if need_restart {
            if let Some(mut srv) = self.primary_api.take() {
                srv.stop();
            }
        }

        if self.primary_api.is_none() {
            if pipe_exists(&desired_pipe) {
                self.primary_error_msg = Some(format!(
                    "Pipe '{desired_pipe}' is already owned by another process."
                ));
                return;
            }
            match DockerApiServer::start(self.engine_root.clone(), desired_pipe) {
                Ok(srv) => {
                    self.primary_api = Some(srv);
                    self.primary_error_msg = None;
                }
                Err(err) => {
                    self.primary_error_msg = Some(err);
                }
            }
        }
    }

    fn reconcile_compat_api(&mut self, enabled: bool) {
        if !enabled {
            if let Some(mut srv) = self.compat_api.take() {
                srv.stop();
            }
            self.compat_conflict_msg = None;
            return;
        }

        if self
            .compat_api
            .as_ref()
            .is_some_and(|srv| !srv.is_running())
        {
            self.compat_api = None;
        }

        if self.compat_api.is_none() {
            if pipe_exists(DOCKER_COMPAT_PIPE) {
                self.compat_conflict_msg = Some(format!(
                    "Docker Desktop (or another daemon) already owns {DOCKER_COMPAT_PIPE}. \
                     Stop Docker Desktop or use {DEFAULT_TINBOX_PIPE} instead."
                ));
                return;
            }
            match DockerApiServer::start(self.engine_root.clone(), DOCKER_COMPAT_PIPE.to_owned()) {
                Ok(srv) => {
                    self.compat_api = Some(srv);
                    self.compat_conflict_msg = None;
                }
                Err(err) => {
                    self.compat_conflict_msg = Some(err);
                }
            }
        }
    }

    /// Captures a live snapshot of watchdog stats, active pipes, errors, and user SDDL.
    #[must_use]
    pub fn status_snapshot(&self) -> BackgroundStatus {
        let watchdog_stats = self
            .watchdog
            .as_ref()
            .map(RestartWatchdog::snapshot_stats)
            .unwrap_or_default();
        let primary_active = self
            .primary_api
            .as_ref()
            .is_some_and(DockerApiServer::is_running);
        let compat_active = self
            .compat_api
            .as_ref()
            .is_some_and(DockerApiServer::is_running);
        BackgroundStatus {
            watchdog_stats,
            primary_pipe: self.primary_pipe_name.clone(),
            primary_active,
            compat_active,
            compat_conflict_msg: self.compat_conflict_msg.clone(),
            primary_error_msg: self.primary_error_msg.clone(),
            user_sddl: self.user_sddl.clone(),
        }
    }

    /// Cleanly stops all running API servers and the auto-restart watchdog.
    pub fn shutdown(&mut self) {
        if let Some(mut srv) = self.compat_api.take() {
            srv.stop();
        }
        if let Some(mut srv) = self.primary_api.take() {
            srv.stop();
        }
        if let Some(mut wd) = self.watchdog.take() {
            wd.stop();
        }
    }
}

impl Drop for BackgroundHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_host_starts_idle_and_toggles_cleanly() {
        let tmp = std::env::temp_dir().join(format!("tinbox_bg_test_{}", std::process::id()));
        let mut host = BackgroundHost::new(tmp);
        let init = host.status_snapshot();
        assert!(!init.primary_active);
        assert!(!init.compat_active);
        assert!(!init.watchdog_stats.active);
        assert!(init.user_sddl.starts_with("D:(A;;GA;;;S-1-"));

        let mut settings = TinboxSettings {
            docker_api_enabled: false,
            docker_compat_pipe: false,
            auto_restart_enabled: true,
            ..TinboxSettings::default()
        };
        host.apply_settings(&settings);
        assert!(host.status_snapshot().watchdog_stats.active);

        settings.auto_restart_enabled = false;
        host.apply_settings(&settings);
        assert!(!host.status_snapshot().watchdog_stats.active);
        host.shutdown();
    }
}
