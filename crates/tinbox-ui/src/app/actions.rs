//! Background worker action triggers and `Ctrl+K` command palette dispatcher.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use tinbox::settings::RemoteHostConfig;

use crate::model::{
    BuildImageForm, GpuStatusView, KernelForm, NewContainerForm, PaletteCommand, SharedVmStatusView,
};
use crate::ops::{
    action_build_image, action_fetch_kernel, action_fetch_remote_snapshot, action_list_tags,
    action_pull_image, action_registry_login, action_registry_logout, action_remove_container,
    action_remove_image, action_restore_snapshot, action_save_snapshot, action_search_registry,
    action_set_kernel, action_stop_container, action_stop_stack, action_test_remote_host,
    action_vm_restart, action_vm_start, action_vm_stop, deploy_compose_via_cli,
    launch_detached_via_cli, locate_cli_binary, query_shared_vm_containers, query_shared_vm_status,
    run_exec_command, WorkerEvent,
};
use crate::ops_gpu::{
    action_gpu_fetch_kernel, action_gpu_install_service, action_gpu_probe, action_gpu_stop_vm,
    action_gpu_uninstall_service, is_gpu_broker_cached_live, lock_gpu_ui, spawn_gpu_poll,
    GpuWorkerEvent,
};
use crate::ops_storage::{
    action_create_volume, action_prune_system, action_remove_volume, lock_storage_ui,
    spawn_storage_poll, StorageWorkerEvent,
};
use crate::win_shell::open_container_terminal;

use super::WhpxGuiApp;

type VmLifecycleOp = fn(&std::path::Path) -> Result<(String, Option<SharedVmStatusView>), String>;
type GpuLifecycleOp = fn(&std::path::Path) -> Result<(String, Option<GpuStatusView>), String>;

impl WhpxGuiApp {
    pub fn trigger_test_remote_host(&mut self, cfg: RemoteHostConfig) {
        let entry = self
            .network_view
            .remote_cache
            .entry(cfg.name.clone())
            .or_default();
        entry.loading = true;
        entry.error = None;
        self.set_toast(format!("Testing SSH host '{}'...", cfg.name), false);
        action_test_remote_host(&self.worker, cfg);
    }

    pub fn trigger_refresh_remote_host(&mut self, cfg: RemoteHostConfig) {
        let entry = self
            .network_view
            .remote_cache
            .entry(cfg.name.clone())
            .or_default();
        entry.loading = true;
        entry.error = None;
        action_fetch_remote_snapshot(&self.worker, cfg);
    }

    pub(super) fn trigger_stop_all_containers(&mut self) {
        let ids: Vec<String> = self
            .snapshot
            .containers
            .iter()
            .filter(|c| c.status == "running")
            .map(|c| c.id.clone())
            .collect();
        if ids.is_empty() {
            self.set_toast("No running containers to stop", false);
            return;
        }
        let root = self.engine_root.clone();
        self.set_toast(
            format!("Stopping {} running container(s)...", ids.len()),
            false,
        );
        self.worker.spawn_toast(move || {
            let mut stopped = 0usize;
            for id in &ids {
                if action_stop_container(&root, id).is_ok() {
                    stopped += 1;
                }
            }
            Ok(format!("Stopped {stopped}/{} container(s)", ids.len()))
        });
    }

    pub fn trigger_launch_container(&mut self, form: NewContainerForm) {
        let root = self.engine_root.clone();
        self.set_toast("Starting detached container...", false);
        self.worker
            .spawn_toast(move || launch_detached_via_cli(&root, &form));
    }

    pub fn trigger_stop_container(&mut self, id: &str) {
        let root = self.engine_root.clone();
        let target = id.to_owned();
        self.set_toast(format!("Stopping container {target}..."), false);
        self.worker
            .spawn_toast(move || action_stop_container(&root, &target));
    }

    pub fn trigger_remove_container(&mut self, id: &str) {
        let root = self.engine_root.clone();
        let target = id.to_owned();
        self.set_toast(format!("Removing container {target}..."), false);
        self.worker
            .spawn_toast(move || action_remove_container(&root, &target));
    }

    pub fn trigger_exec(&mut self, container_id: &str, command: String) {
        let root = self.engine_root.clone();
        let cid = container_id.to_owned();
        let tx = self.worker.sender();
        self.set_toast(format!("Running exec in {cid}..."), false);
        std::thread::spawn(move || {
            let ev = match run_exec_command(&root, &cid, &command) {
                Ok((output, exit_code, rtt_ms)) => WorkerEvent::ExecFinished {
                    container_id: cid,
                    output,
                    exit_code: Some(exit_code),
                    rtt_ms: Some(rtt_ms),
                    error: None,
                },
                Err(err) => WorkerEvent::ExecFinished {
                    container_id: cid,
                    output: String::new(),
                    exit_code: None,
                    rtt_ms: None,
                    error: Some(err),
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI exec channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_deploy_stack(&mut self, project: String, compose_file: PathBuf) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Deploying stack '{project}'..."), false);
        self.worker
            .spawn_toast(move || deploy_compose_via_cli(&root, &project, &compose_file));
    }

    pub fn trigger_stop_stack(&mut self, project: String) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Stopping stack '{project}'..."), false);
        self.worker
            .spawn_toast(move || action_stop_stack(&root, &project));
    }

    pub fn trigger_save_snapshot(&mut self, image_ref: String, cpus: u32, memory_mib: u64) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Saving OpenVMM snapshot for {image_ref}..."), false);
        self.worker
            .spawn_toast(move || action_save_snapshot(&root, &image_ref, cpus, memory_mib));
    }

    pub fn trigger_restore_snapshot(&mut self, snapshot_dir: PathBuf) {
        let root = self.engine_root.clone();
        let tx = self.worker.sender();
        self.set_toast("Restoring OpenVMM snapshot (~33-46 ms)...", false);
        std::thread::spawn(move || {
            let report = Box::new(action_restore_snapshot(&root, &snapshot_dir));
            if let Err(send_err) = tx.send(WorkerEvent::SnapshotRestored { report }) {
                eprintln!("GUI restore channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_pull_image(&mut self, reference: String) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Pulling '{reference}' & building EROFS..."), false);
        self.worker
            .spawn_toast(move || action_pull_image(&root, &reference));
    }

    pub fn trigger_registry_search(&mut self, registry: String, query: String) {
        self.registry_search.searching = true;
        self.registry_search.error = None;
        action_search_registry(&self.worker, registry, query);
    }

    pub fn trigger_registry_tags(&mut self, repo_key: String, image_ref: String) {
        self.registry_search.tags_loading_repo = Some(repo_key.clone());
        action_list_tags(&self.worker, repo_key, image_ref);
    }

    pub fn trigger_registry_login(&mut self, registry: String, username: String, password: String) {
        self.registry_login.busy = true;
        self.set_toast(format!("Verifying login for '{registry}'..."), false);
        action_registry_login(&self.worker, registry, username, password);
    }

    pub fn trigger_registry_logout(&mut self, registry: String) {
        self.registry_login.busy = true;
        action_registry_logout(&self.worker, registry);
    }

    pub fn trigger_build_image(&mut self, form: BuildImageForm) {
        let root = self.engine_root.clone();
        self.set_toast(format!("Building '{}'...", form.tag), false);
        self.worker
            .spawn_toast(move || action_build_image(&root, &form));
    }

    pub fn trigger_remove_image(&mut self, reference: String) {
        let root = self.engine_root.clone();
        self.worker
            .spawn_toast(move || action_remove_image(&root, &reference));
    }

    pub fn trigger_set_kernel(&mut self, form: KernelForm) {
        let root = self.engine_root.clone();
        self.worker
            .spawn_toast(move || action_set_kernel(&root, &form));
    }

    pub fn trigger_fetch_kernel(&mut self, form: KernelForm) {
        let root = self.engine_root.clone();
        self.set_toast("Fetching & verifying signed kernel manifest...", false);
        self.worker
            .spawn_toast(move || action_fetch_kernel(&root, &form));
    }

    /// Polls `tinbox.exe vm status --json` (and `ps -a --json` if already running) off the UI thread.
    pub fn trigger_poll_shared_vm(&mut self) {
        if self
            .shared_vm_poll_inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.last_vm_poll = Instant::now();
        let root = self.engine_root.clone();
        let tx = self.worker.sender();
        let flag = Arc::clone(&self.shared_vm_poll_inflight);
        std::thread::spawn(move || {
            let status = query_shared_vm_status(&root).unwrap_or_default();
            let containers = if status.running || is_gpu_broker_cached_live() {
                query_shared_vm_containers(&root)
            } else {
                Vec::new()
            };
            flag.store(false, Ordering::Release);
            if let Err(send_err) = tx.send(WorkerEvent::SharedVmPolled { status, containers }) {
                eprintln!("GUI shared VM poll channel closed: {send_err}");
            }
        });
    }

    /// Polls `tinbox.exe gpu status --json` off the UI thread without waking the GPU VM.
    pub fn trigger_poll_gpu(&mut self) {
        spawn_gpu_poll(&self.engine_root);
    }

    /// Polls storage usage and volumes off the UI thread without waking any VM.
    pub fn trigger_poll_storage(&mut self) {
        spawn_storage_poll(&self.engine_root);
    }

    fn spawn_storage_action<F>(&mut self, toast: String, op: F)
    where
        F: FnOnce(&std::path::Path) -> Result<String, String> + Send + 'static,
    {
        let tx = {
            let mut ctrl = lock_storage_ui();
            if ctrl.busy {
                return;
            }
            ctrl.busy = true;
            ctrl.sender()
        };
        self.set_toast(toast, false);
        let root = self.engine_root.clone();
        std::thread::spawn(move || {
            let ev = match op(&root) {
                Ok(text) => StorageWorkerEvent::ActionFinished {
                    text,
                    is_error: false,
                    refresh: true,
                },
                Err(err) => StorageWorkerEvent::ActionFinished {
                    text: err,
                    is_error: true,
                    refresh: false,
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI storage action channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_create_volume(&mut self, name: String, size_mib: u64) {
        let msg = format!("Creating volume '{name}' ({size_mib} MiB)...");
        self.spawn_storage_action(msg, move |root| action_create_volume(root, &name, size_mib));
    }

    pub fn trigger_remove_volume(&mut self, name: String, force: bool) {
        let msg = format!("Removing volume '{name}'...");
        self.spawn_storage_action(msg, move |root| action_remove_volume(root, &name, force));
    }

    pub fn trigger_prune_system(&mut self, include_volumes: bool) {
        let msg = "Pruning unused resources...".to_owned();
        self.spawn_storage_action(msg, move |root| action_prune_system(root, include_volumes));
    }

    fn spawn_gpu_lifecycle(&mut self, label: &str, op: GpuLifecycleOp, refresh: bool) {
        let tx = {
            let mut ctrl = lock_gpu_ui();
            if ctrl.busy {
                return;
            }
            ctrl.busy = true;
            ctrl.sender()
        };
        self.set_toast(format!("{label}..."), false);
        let root = self.engine_root.clone();
        std::thread::spawn(move || {
            let ev = match op(&root) {
                Ok((text, status)) => GpuWorkerEvent::ActionFinished {
                    text,
                    is_error: false,
                    status,
                    refresh,
                },
                Err(err) => GpuWorkerEvent::ActionFinished {
                    text: err,
                    is_error: true,
                    status: None,
                    refresh: false,
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI GPU action channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_gpu_install_service(&mut self) {
        self.spawn_gpu_lifecycle(
            "Requesting TinboxGpuBroker install",
            action_gpu_install_service,
            true,
        );
    }

    pub fn trigger_gpu_uninstall_service(&mut self) {
        self.spawn_gpu_lifecycle(
            "Requesting TinboxGpuBroker removal",
            action_gpu_uninstall_service,
            true,
        );
    }

    pub fn trigger_gpu_fetch_kernel(&mut self) {
        self.spawn_gpu_lifecycle(
            "Fetching signed GPU-PV kernel",
            action_gpu_fetch_kernel,
            true,
        );
    }

    pub fn trigger_gpu_probe(&mut self) {
        self.spawn_gpu_lifecycle("Probing GPU-PV UtilityVM", action_gpu_probe, false);
    }

    pub fn trigger_gpu_stop_vm(&mut self) {
        self.spawn_gpu_lifecycle("Stopping GPU-PV UtilityVM", action_gpu_stop_vm, true);
    }

    fn spawn_vm_lifecycle(&mut self, label: &str, op: VmLifecycleOp) {
        if self.shared_vm_busy {
            return;
        }
        self.shared_vm_busy = true;
        self.set_toast(format!("{label} Shared VM..."), false);
        let root = self.engine_root.clone();
        let tx = self.worker.sender();
        std::thread::spawn(move || {
            let ev = match op(&root) {
                Ok((text, status)) => WorkerEvent::SharedVmActionFinished {
                    text,
                    is_error: false,
                    status,
                },
                Err(err) => WorkerEvent::SharedVmActionFinished {
                    text: err,
                    is_error: true,
                    status: None,
                },
            };
            if let Err(send_err) = tx.send(ev) {
                eprintln!("GUI shared VM action channel closed: {send_err}");
            }
        });
    }

    pub fn trigger_vm_start(&mut self) {
        self.spawn_vm_lifecycle("Starting", action_vm_start);
    }

    pub fn trigger_vm_stop(&mut self) {
        self.spawn_vm_lifecycle("Stopping", action_vm_stop);
    }

    pub fn trigger_vm_restart(&mut self) {
        self.spawn_vm_lifecycle("Restarting", action_vm_restart);
    }

    pub fn execute_palette_command(&mut self, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::SwitchView(view) => self.active_view = view,
            PaletteCommand::OpenNewContainer => self.new_container_form.open = true,
            PaletteCommand::OpenBuildImage => self.build_image_form.open = true,
            PaletteCommand::RefreshAll => {
                self.refresh_all();
                self.set_toast("Refreshed all .cache/ stores", false);
            }
            PaletteCommand::StopContainer(id) => self.trigger_stop_container(&id),
            PaletteCommand::RemoveContainer(id) => self.trigger_remove_container(&id),
            PaletteCommand::OpenTerminal(id) => {
                let cli = locate_cli_binary(&self.engine_root);
                if let Err(err) = open_container_terminal(&cli, &self.engine_root, &id) {
                    self.set_toast(err, true);
                }
            }
            PaletteCommand::SaveSnapshot(img) => self.trigger_save_snapshot(img, 1, 256),
            PaletteCommand::RestoreSnapshot(dir) => self.trigger_restore_snapshot(dir),
            PaletteCommand::PullAlpine => self.trigger_pull_image("alpine:latest".to_owned()),
        }
    }
}
