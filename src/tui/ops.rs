//! Snapshot (`c` / `r`) and interactive exec (`e`) operations for `TuiApp`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::app::TuiApp;
use super::types::{sanitize_log_text, ExecPopupState, InputMode, KernelOrSnapshot, LeftPanel};
use crate::container::ContainerStore;
use crate::exec::{exec_in_container, ExecOptions};
use crate::kernel::resolve_kernel_path;
use crate::oci::store::ImageStore;
use crate::vmm::openvmm_backend::resolve_openvmm_bin;
use crate::vmm::openvmm_snapshot::{
    restore_openvmm_snapshot, save_openvmm_snapshot, SnapshotRestoreConfig, SnapshotSaveConfig,
    DEFAULT_READY_MARKER, DEFAULT_RESTORE_SEND_LINE,
};
use crate::vmm::VmmBackend;

impl TuiApp {
    pub(super) fn action_save_snapshot(&mut self) {
        let Some((image_ref, cpus, memory_mib)) = self.resolve_snapshot_source() else {
            self.set_toast("No local EROFS image available for snapshot save", true);
            return;
        };
        let img_store = ImageStore::new(self.engine_root.join(".cache"));
        let rec = match img_store.find_image(&image_ref) {
            Ok(Some(r)) => r,
            Ok(None) => {
                self.set_toast(
                    format!("Image '{image_ref}' not found in local store"),
                    true,
                );
                return;
            }
            Err(err) => {
                self.set_toast(format!("Image lookup failed: {err}"), true);
                return;
            }
        };
        let kernel = match resolve_kernel_path(&self.engine_root, VmmBackend::OpenVmm, None) {
            Ok(k) => k,
            Err(err) => {
                self.set_toast(format!("OpenVMM kernel missing: {err}"), true);
                return;
            }
        };
        let openvmm_bin = match resolve_openvmm_bin(&self.engine_root, None) {
            Ok(b) => b,
            Err(err) => {
                self.set_toast(format!("openvmm.exe missing: {err}"), true);
                return;
            }
        };
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let clean: String = image_ref
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let out_dir = self
            .engine_root
            .join(".cache")
            .join("snapshots")
            .join(format!("{clean}-{ts}"));
        let cfg = SnapshotSaveConfig {
            openvmm_bin,
            kernel_path: kernel.path,
            rootfs_erofs_path: PathBuf::from(&rec.erofs_path),
            image_ref,
            out_dir,
            cpus,
            memory_mib,
            ready_marker: DEFAULT_READY_MARKER.to_owned(),
            timeout_ms: 20_000,
            stream_console: false,
        };
        match save_openvmm_snapshot(&cfg) {
            Ok(rep) => {
                self.refresh();
                self.set_toast(
                    format!(
                        "Saved snapshot {} (save {:.1} ms, boot {:.1} ms)",
                        rep.snapshot_id, rep.save_ms, rep.boot_to_ready_ms
                    ),
                    false,
                );
            }
            Err(err) => self.set_toast(format!("Snapshot save failed: {err}"), true),
        }
    }

    fn resolve_snapshot_source(&self) -> Option<(String, u32, u64)> {
        match self.focused_panel {
            LeftPanel::Containers => self
                .filtered_containers()
                .get(self.container_idx)
                .map(|c| (c.image.clone(), c.cpus, c.memory_mib))
                .or_else(|| self.images.first().map(|i| (i.reference.clone(), 1, 256))),
            LeftPanel::Images => self
                .filtered_images()
                .get(self.image_idx)
                .map(|i| (i.reference.clone(), 1, 256)),
            _ => self.images.first().map(|i| (i.reference.clone(), 1, 256)),
        }
    }

    pub(super) fn action_restore_snapshot(&mut self) {
        let target_dir = if self.focused_panel == LeftPanel::KernelsAndSnapshots {
            self.filtered_ks()
                .get(self.ks_idx)
                .and_then(|item| match item {
                    KernelOrSnapshot::Snapshot(s) => Some(s.dir.clone()),
                    KernelOrSnapshot::Kernel(_) => None,
                })
        } else {
            None
        }
        .or_else(|| {
            self.kernels_and_snapshots
                .iter()
                .find_map(|item| match item {
                    KernelOrSnapshot::Snapshot(s) => Some(s.dir.clone()),
                    KernelOrSnapshot::Kernel(_) => None,
                })
        });
        let Some(snapshot_dir) = target_dir else {
            self.set_toast("No snapshot template found in .cache/snapshots/", true);
            return;
        };
        let openvmm_bin = match resolve_openvmm_bin(&self.engine_root, None) {
            Ok(b) => b,
            Err(err) => {
                self.set_toast(format!("openvmm.exe missing: {err}"), true);
                return;
            }
        };
        let cfg = SnapshotRestoreConfig {
            openvmm_bin,
            snapshot_dir,
            keep_inplace: false,
            send_line: DEFAULT_RESTORE_SEND_LINE.to_owned(),
            timeout_ms: 15_000,
            stream_console: false,
        };
        match restore_openvmm_snapshot(&cfg) {
            Ok(rep) if rep.succeeded => {
                self.refresh();
                self.set_toast(
                    format!(
                        "Restored {} (vm {:.1} ms, tx {:.1} ms, immutable={})",
                        rep.snapshot_id,
                        rep.restore_vm_ms,
                        rep.first_post_restore_tx_ms,
                        rep.template_memory_sha256_unchanged
                    ),
                    false,
                );
            }
            Ok(rep) => self.set_toast(
                format!(
                    "Snapshot restore failed: {}",
                    rep.error.unwrap_or_else(|| "unknown".to_owned())
                ),
                true,
            ),
            Err(err) => self.set_toast(format!("Snapshot restore error: {err}"), true),
        }
    }

    pub(super) fn action_open_exec_popup(&mut self) {
        let target = self
            .selected_container_for_context()
            .filter(|c| c.status == "running")
            .or_else(|| {
                self.containers
                    .iter()
                    .find(|c| c.status == "running")
                    .cloned()
            });
        let Some(meta) = target else {
            self.set_toast("No running container available for `e` exec", true);
            return;
        };
        if meta.exec_host_port.is_none() || meta.exec_token.is_none() {
            self.set_toast(
                format!("Container '{}' does not expose exec agent", meta.name),
                true,
            );
            return;
        }
        self.exec_popup = ExecPopupState {
            container_id: meta.id,
            container_name: meta.name,
            input: String::new(),
            last_output: None,
            last_exit_code: None,
            last_rtt_ms: None,
        };
        self.input_mode = InputMode::ExecPopup;
    }

    pub(super) fn execute_exec_popup(&mut self) {
        let cmd_str = self.exec_popup.input.trim().to_owned();
        if cmd_str.is_empty() {
            self.set_toast("Type a command and press Enter to execute", true);
            return;
        }
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        let meta = match ctr_store.resolve(&self.exec_popup.container_id) {
            Ok(m) => m,
            Err(err) => {
                self.set_toast(format!("Exec target unavailable: {err}"), true);
                return;
            }
        };
        let (Some(host_port), Some(token)) = (meta.exec_host_port, meta.exec_token) else {
            self.set_toast("Container missing exec port/token metadata", true);
            return;
        };
        let opts = ExecOptions {
            host_port,
            token,
            cmd: vec!["/bin/sh".to_owned(), "-c".to_owned(), cmd_str],
            env: Vec::new(),
            workdir: None,
            interactive: false,
            tty: false,
            cols: 80,
            rows: 24,
            connect_timeout_ms: 5_000,
            stream_stdout: false,
        };
        match exec_in_container(&opts) {
            Ok(outcome) => {
                let cleaned = sanitize_log_text(&outcome.output);
                let first_line = cleaned.lines().next().unwrap_or("(no output)");
                self.exec_popup.last_output = Some(cleaned.clone());
                self.exec_popup.last_exit_code = Some(outcome.exit_code);
                self.exec_popup.last_rtt_ms = Some(outcome.rtt_ms);
                self.set_toast(
                    format!(
                        "exec exit={} ({:.1} ms): {}",
                        outcome.exit_code, outcome.rtt_ms, first_line
                    ),
                    outcome.exit_code != 0,
                );
            }
            Err(err) => {
                self.exec_popup.last_output = Some(format!("ERROR: {err}"));
                self.exec_popup.last_exit_code = Some(-1);
                self.set_toast(format!("Exec failed: {err}"), true);
            }
        }
    }
}
