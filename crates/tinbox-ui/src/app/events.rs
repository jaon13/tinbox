//! Tray event polling, async worker event reduction, keyboard shortcuts, and capture staging.

use eframe::egui;

use crate::ops::WorkerEvent;
use crate::tray::{TrayController, TrayEvent};

use super::WhpxGuiApp;

impl WhpxGuiApp {
    pub(super) fn poll_tray_events(&mut self, ctx: &egui::Context) {
        let events = self
            .tray
            .as_ref()
            .map(TrayController::drain_events)
            .unwrap_or_default();
        for ev in events {
            match ev {
                TrayEvent::ShowWindow => {
                    self.window_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    self.refresh_all();
                }
                TrayEvent::StopAllContainers => self.trigger_stop_all_containers(),
                TrayEvent::Quit => {
                    self.background.shutdown();
                    self.allow_quit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    pub(super) fn poll_worker_events(&mut self) {
        let (gpu_toasts, gpu_refresh) = crate::ops_gpu::lock_gpu_ui().drain_events();
        for (text, is_error) in gpu_toasts {
            self.set_toast(text, is_error);
        }
        if gpu_refresh {
            self.trigger_poll_gpu();
            self.trigger_poll_shared_vm();
        }
        let (storage_toasts, storage_refresh) =
            crate::ops_storage::lock_storage_ui().drain_events();
        for (text, is_error) in storage_toasts {
            self.set_toast(text, is_error);
        }
        if storage_refresh {
            self.trigger_poll_storage();
        }
        for ev in self.worker.drain_events() {
            match ev {
                WorkerEvent::Toast {
                    text,
                    is_error,
                    refresh,
                } => {
                    self.set_toast(text, is_error);
                    if refresh {
                        self.refresh_all();
                    }
                }
                WorkerEvent::ExecFinished {
                    container_id,
                    output,
                    exit_code,
                    rtt_ms,
                    error,
                } => {
                    self.exec_tab.last_container_id = container_id;
                    if let Some(err) = error {
                        self.exec_tab.last_output = format!("ERROR: {err}");
                        self.exec_tab.last_exit_code = None;
                        self.set_toast(err, true);
                    } else {
                        self.exec_tab.last_output = output;
                        self.exec_tab.last_exit_code = exit_code;
                        self.exec_tab.last_rtt_ms = rtt_ms;
                        self.set_toast(
                            format!(
                                "Exec exited {} ({:.1} ms)",
                                exit_code.unwrap_or(-1),
                                rtt_ms.unwrap_or(0.0)
                            ),
                            exit_code != Some(0),
                        );
                    }
                }
                WorkerEvent::SnapshotRestored { report } => match *report {
                    Ok(rep) => {
                        let msg = format!(
                            "Restored '{}' in {:.1} ms (tx {:.1} ms, immutable={})",
                            rep.snapshot_id,
                            rep.restore_vm_ms,
                            rep.first_post_restore_tx_ms,
                            rep.template_memory_sha256_unchanged
                        );
                        self.snapshot_view.last_restore = Some(rep);
                        self.set_toast(msg, false);
                        self.refresh_all();
                    }
                    Err(err) => self.set_toast(format!("Restore failed: {err}"), true),
                },
                WorkerEvent::RemoteHostTested { name, result } => {
                    let entry = self
                        .network_view
                        .remote_cache
                        .entry(name.clone())
                        .or_default();
                    entry.loading = false;
                    match result {
                        Ok(probe) => {
                            let summary =
                                format!("Docker {} ({}ms)", probe.server_version, probe.rtt_ms);
                            entry.probe_summary = Some(summary.clone());
                            entry.error = None;
                            self.set_toast(
                                format!("{name}: {summary} · {}", probe.platform),
                                false,
                            );
                        }
                        Err(err) => {
                            entry.probe_summary = None;
                            entry.error = Some(err.clone());
                            self.set_toast(format!("{name}: {err}"), true);
                        }
                    }
                }
                WorkerEvent::RemoteSnapshotLoaded { name, result } => {
                    let entry = self
                        .network_view
                        .remote_cache
                        .entry(name.clone())
                        .or_default();
                    entry.loading = false;
                    match result {
                        Ok(snap) => {
                            let count = snap.containers.len();
                            entry.snapshot = Some(snap);
                            entry.error = None;
                            self.set_toast(
                                format!("Loaded {count} container(s) from '{name}'"),
                                false,
                            );
                        }
                        Err(err) => {
                            entry.error = Some(err.clone());
                            self.set_toast(format!("{name}: {err}"), true);
                        }
                    }
                }
                WorkerEvent::SharedVmPolled { status, containers } => {
                    self.shared_vm_status = status;
                    self.snapshot.shared_containers = containers;
                    self.sync_tray_status();
                }
                WorkerEvent::SharedVmActionFinished {
                    text,
                    is_error,
                    status,
                } => {
                    self.shared_vm_busy = false;
                    if let Some(s) = status {
                        self.shared_vm_status = s;
                    }
                    self.set_toast(text, is_error);
                    self.trigger_poll_shared_vm();
                }
                WorkerEvent::RegistrySearchFinished {
                    registry,
                    query,
                    result,
                } => {
                    self.registry_search.searching = false;
                    match result {
                        Ok(hits) => {
                            let count = hits.len();
                            self.registry_search.results = hits;
                            self.registry_search.error = None;
                            self.set_toast(
                                format!("Found {count} image(s) for '{query}' on {registry}"),
                                false,
                            );
                        }
                        Err(err) => {
                            self.registry_search.results.clear();
                            self.registry_search.error = Some(err.clone());
                            self.set_toast(err, true);
                        }
                    }
                }
                WorkerEvent::RegistryTagsFinished { repo_key, result } => {
                    if self.registry_search.tags_loading_repo.as_deref() == Some(repo_key.as_str())
                    {
                        self.registry_search.tags_loading_repo = None;
                    }
                    match result {
                        Ok(list) => {
                            if let Some(first) = list.tags.first() {
                                let entry = self
                                    .registry_search
                                    .selected_tag
                                    .entry(repo_key.clone())
                                    .or_insert_with(|| first.clone());
                                if !list.tags.contains(entry) {
                                    *entry = first.clone();
                                }
                            }
                            self.registry_search.tags_cache.insert(repo_key, list.tags);
                        }
                        Err(err) => self.set_toast(format!("Tag lookup failed: {err}"), true),
                    }
                }
                WorkerEvent::RegistryLoginFinished {
                    message,
                    is_error,
                    clear_password,
                    accounts,
                } => {
                    self.registry_login.busy = false;
                    self.registry_login.accounts = accounts;
                    if clear_password {
                        self.registry_login.password.clear();
                    }
                    self.set_toast(message, is_error);
                }
            }
        }
    }

    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let open_palette = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::K));
        if open_palette {
            self.palette.open = !self.palette.open;
            if self.palette.open {
                self.palette.query.clear();
                self.palette.selected_idx = 0;
                self.palette.just_opened = true;
            }
        }
        let do_refresh = ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::R));
        if do_refresh {
            self.refresh_all();
            self.set_toast("Refreshed engine state", false);
        }
    }

    pub(super) fn stage_capture_shot(&mut self, ctx: &egui::Context) {
        if let Some(ctrl) = self.capture.as_mut() {
            ctrl.handle_events(ctx);
            if let Some(shot) = ctrl.current_shot() {
                self.active_view = shot.target_view();
                self.container_tab = shot.container_tab();
                self.palette.open = shot.open_palette();
                if self.palette.open {
                    self.palette.query.clear();
                    self.palette.selected_idx = 0;
                }
            }
        }
    }
}
