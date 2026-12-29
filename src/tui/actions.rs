//! Lifecycle TUI actions (`s` start/stop container or stack, `d` remove selected resource).

use std::fs;
use std::path::PathBuf;

use super::app::TuiApp;
use super::types::{KernelOrSnapshot, LeftPanel};
use crate::compose::{compose_down, compose_up};
use crate::container::{
    remove_container, start_detached_container, stop_container, ContainerMeta, ContainerStore,
    DetachedLaunchSpec, StoredVolumeMount,
};
use crate::oci::store::{normalize_image_query, ImageStore};
use crate::virtio::fs::FsCacheMode;
use crate::virtio::vsock::PortForwardRule;
use crate::vmm::runner::FsMountConfig;
use crate::vmm::VmmBackend;

impl TuiApp {
    pub(super) fn action_start_stop(&mut self) {
        match self.focused_panel {
            LeftPanel::Containers => self.toggle_selected_container(),
            LeftPanel::Stacks => self.toggle_selected_stack(),
            _ => self.set_toast(
                "Focus [1] Stacks or [2] Containers to start/stop (`s`)",
                true,
            ),
        }
    }

    fn toggle_selected_container(&mut self) {
        let Some(meta) = self
            .filtered_containers()
            .get(self.container_idx)
            .map(|c| (*c).clone())
        else {
            self.set_toast("No container selected", true);
            return;
        };
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        if meta.status == "running" {
            match stop_container(&ctr_store, &meta.id, 5) {
                Ok(stopped) => {
                    self.refresh();
                    self.set_toast(format!("Stopped container '{}'", stopped.name), false);
                }
                Err(err) => self.set_toast(format!("Stop failed: {err}"), true),
            }
            return;
        }
        let spec = build_restart_spec(&meta);
        if let Err(err) = remove_container(&ctr_store, &meta.id, true) {
            self.set_toast(format!("Restart prep failed: {err}"), true);
            return;
        }
        match start_detached_container(&ctr_store, spec) {
            Ok(started) => {
                self.refresh();
                self.set_toast(
                    format!("Started container '{}' ({})", started.name, started.id),
                    false,
                );
            }
            Err(err) => {
                self.refresh();
                self.set_toast(format!("Start failed: {err}"), true);
            }
        }
    }

    fn toggle_selected_stack(&mut self) {
        let Some(stack) = self
            .filtered_stacks()
            .get(self.stack_idx)
            .map(|s| (*s).clone())
        else {
            self.set_toast("No stack selected", true);
            return;
        };
        let (running, _) = self.stack_service_counts(&stack);
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        if running > 0 {
            let mut stopped = 0usize;
            for svc in &stack.services {
                if stop_container(&ctr_store, &svc.container_id, 5).is_ok() {
                    stopped += 1;
                }
            }
            self.refresh();
            self.set_toast(
                format!("Stopped {stopped} service(s) in stack '{}'", stack.project),
                false,
            );
            return;
        }
        let compose_path = PathBuf::from(&stack.compose_file);
        if !compose_path.is_file() {
            self.set_toast(
                format!("Compose file missing: {}", compose_path.display()),
                true,
            );
            return;
        }
        if let Err(err) = compose_down(&self.engine_root, &stack.project) {
            self.set_toast(format!("Stack cleanup failed: {err}"), true);
            return;
        }
        match compose_up(&self.engine_root, &compose_path, &stack.project) {
            Ok(up) => {
                self.refresh();
                self.set_toast(
                    format!(
                        "Started stack '{}' ({} service(s))",
                        up.project,
                        up.services.len()
                    ),
                    false,
                );
            }
            Err(err) => {
                self.refresh();
                self.set_toast(format!("Stack start failed: {err}"), true);
            }
        }
    }

    pub(super) fn action_remove_selected(&mut self) {
        match self.focused_panel {
            LeftPanel::Stacks => self.remove_selected_stack(),
            LeftPanel::Containers => self.remove_selected_container(),
            LeftPanel::Images => self.remove_selected_image(),
            LeftPanel::KernelsAndSnapshots => self.remove_selected_ks(),
        }
    }

    fn remove_selected_stack(&mut self) {
        let Some(project) = self
            .filtered_stacks()
            .get(self.stack_idx)
            .map(|s| s.project.clone())
        else {
            self.set_toast("No stack selected to remove", true);
            return;
        };
        match compose_down(&self.engine_root, &project) {
            Ok(down) => {
                self.refresh();
                self.set_toast(format!("Removed stack '{}'", down.project), false);
            }
            Err(err) => self.set_toast(format!("Stack down failed: {err}"), true),
        }
    }

    fn remove_selected_container(&mut self) {
        let Some((id, name)) = self
            .filtered_containers()
            .get(self.container_idx)
            .map(|c| (c.id.clone(), c.name.clone()))
        else {
            self.set_toast("No container selected to remove", true);
            return;
        };
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        match remove_container(&ctr_store, &id, true) {
            Ok(_) => {
                self.refresh();
                self.set_toast(format!("Removed container '{name}'"), false);
            }
            Err(err) => self.set_toast(format!("Container rm failed: {err}"), true),
        }
    }

    fn remove_selected_image(&mut self) {
        let Some(reference) = self
            .filtered_images()
            .get(self.image_idx)
            .map(|img| img.reference.clone())
        else {
            self.set_toast("No image selected to remove", true);
            return;
        };
        let target_norm = normalize_image_query(&reference);
        if let Some(in_use) = self.containers.iter().find(|c| {
            c.status == "running"
                && (c.image == reference || normalize_image_query(&c.image) == target_norm)
        }) {
            self.set_toast(
                format!(
                    "Image '{}' in use by running container '{}'",
                    reference, in_use.name
                ),
                true,
            );
            return;
        }
        let img_store = ImageStore::new(self.engine_root.join(".cache"));
        match img_store.remove_image(&reference) {
            Ok(rem) => {
                self.refresh();
                self.set_toast(format!("Removed image '{}'", rem.reference), false);
            }
            Err(err) => self.set_toast(format!("Image rmi failed: {err}"), true),
        }
    }

    fn remove_selected_ks(&mut self) {
        let Some(item) = self.filtered_ks().get(self.ks_idx).map(|x| (*x).clone()) else {
            self.set_toast("No snapshot selected to remove", true);
            return;
        };
        match item {
            KernelOrSnapshot::Kernel(_) => {
                self.set_toast("External kernels are managed via `tinbox kernel set`", true);
            }
            KernelOrSnapshot::Snapshot(snap) => {
                let snaps_root = self.engine_root.join(".cache").join("snapshots");
                if !snap.dir.starts_with(&snaps_root) {
                    self.set_toast("Refused deleting path outside .cache/snapshots/", true);
                    return;
                }
                match fs::remove_dir_all(&snap.dir) {
                    Ok(()) => {
                        self.refresh();
                        self.set_toast(format!("Removed snapshot '{}'", snap.name), false);
                    }
                    Err(err) => self.set_toast(format!("Snapshot delete failed: {err}"), true),
                }
            }
        }
    }
}

fn build_restart_spec(meta: &ContainerMeta) -> DetachedLaunchSpec {
    let backend = VmmBackend::parse(&meta.backend).unwrap_or(VmmBackend::Whpx);
    let stored_mounts: Vec<&StoredVolumeMount> = if !meta.volumes.is_empty() {
        meta.volumes.iter().collect()
    } else {
        meta.volume.iter().collect()
    };
    let fs_mounts = stored_mounts
        .into_iter()
        .map(|v| FsMountConfig {
            host_dir: PathBuf::from(&v.host_dir),
            guest_dir: v.guest_dir.clone(),
            tag: v.tag.clone(),
            cache_mode: FsCacheMode::parse(&v.cache_mode).unwrap_or(FsCacheMode::Auto),
        })
        .collect();
    let port_forwards = meta
        .port_forwards
        .iter()
        .map(|p| PortForwardRule {
            host_port: p.host_port,
            guest_port: p.guest_port,
        })
        .collect();
    let mesh_port_forwards = meta
        .mesh_port_forwards
        .iter()
        .map(|p| PortForwardRule {
            host_port: p.host_port,
            guest_port: p.guest_port,
        })
        .collect();
    let block_volumes = meta
        .block_volumes
        .iter()
        .map(|b| crate::volume::BlockVolumeMount {
            volume_name: b.volume_name.clone(),
            image_path: PathBuf::from(&b.image_path),
            guest_dir: b.guest_dir.clone(),
        })
        .collect();
    DetachedLaunchSpec {
        name: Some(meta.name.clone()),
        image: meta.image.clone(),
        backend,
        cpus: meta.cpus,
        memory_mib: meta.memory_mib,
        port_forwards,
        mesh_port_forwards,
        mesh_hosts: meta.mesh_hosts.clone(),
        mesh_tcp_routes: meta.mesh_tcp_routes.clone(),
        fs_mounts,
        block_volumes,
        env: meta.env.clone(),
        workdir: meta.workdir.clone(),
        user: meta.user.clone(),
        auto_remove: meta.auto_remove,
        enable_net: meta.enable_net,
        cmd: meta.cmd.clone(),
        kernel_path: PathBuf::from(&meta.kernel_path),
        erofs_path: PathBuf::from(&meta.erofs_path),
        openvmm_bin: meta.openvmm_bin.as_deref().map(PathBuf::from),
        timeout_ms: meta.timeout_ms,
        restart_policy: meta.restart_policy.clone(),
    }
}
