//! Derived right-pane data builders (`Logs`, `Stats`, `Inspect` JSON & `compose.yaml` preview).

use std::fs;
use std::path::Path;

use serde::Serialize;

use super::app::TuiApp;
use super::types::{sanitize_log_text, KernelOrSnapshot, LeftPanel};
use crate::container::{
    collect_container_stats, is_pid_alive, ContainerMeta, ContainerStore, StoredPortForward,
    StoredVolumeMount,
};

const MAX_LOG_TAIL_LINES: usize = 200;

#[derive(Debug, Serialize)]
struct ContainerInspectView<'a> {
    kind: &'static str,
    id: &'a str,
    name: &'a str,
    image: &'a str,
    backend: &'a str,
    status: &'a str,
    running: bool,
    pid: Option<u32>,
    child_pid: Option<u32>,
    cpus: u32,
    memory_mib: u64,
    port_forwards: &'a [StoredPortForward],
    volumes: Vec<StoredVolumeMount>,
    env: &'a [String],
    workdir: Option<&'a str>,
    exec_enabled: bool,
    exec_host_port: Option<u16>,
    cmd: &'a [String],
    kernel_path: &'a str,
    erofs_path: &'a str,
    log_path: String,
    error: Option<&'a str>,
}

impl TuiApp {
    /// Recomputes Logs, Stats, and Inspect data for the currently selected item.
    pub fn refresh_detail_panes(&mut self) {
        let ctr_store = ContainerStore::from_engine_root(&self.engine_root);
        self.refresh_logs_pane(&ctr_store);
        self.refresh_stats_pane();
        self.refresh_inspect_pane(&ctr_store);
    }

    fn refresh_logs_pane(&mut self, ctr_store: &ContainerStore) {
        let Some(meta) = self.selected_container_for_context() else {
            self.log_header = "No container selected".to_owned();
            self.log_tail_lines = vec![
                "Start a detached container (`tinbox run -d alpine:latest`) or".to_owned(),
                "select a container in Panel [2] to tail its live console.log.".to_owned(),
            ];
            return;
        };

        let log_path = ctr_store.log_path(&meta.id);
        self.log_header = format!(
            "{} ({}) [{} | {}] — .cache/containers/{}/console.log",
            meta.name,
            meta.id,
            meta.backend.to_ascii_uppercase(),
            meta.status,
            meta.id
        );
        match fs::read(&log_path) {
            Ok(bytes) if !bytes.is_empty() => {
                let text = sanitize_log_text(&String::from_utf8_lossy(&bytes));
                let all: Vec<String> = text.lines().map(str::to_owned).collect();
                let start = all.len().saturating_sub(MAX_LOG_TAIL_LINES);
                self.log_tail_lines = all[start..].to_vec();
            }
            Ok(_) => self.log_tail_lines = vec!["(console.log is currently empty)".to_owned()],
            Err(_) => self.log_tail_lines = vec!["(console.log not created yet)".to_owned()],
        }
    }

    fn refresh_stats_pane(&mut self) {
        let targets: Vec<ContainerMeta> = match self.focused_panel {
            LeftPanel::Stacks => self
                .filtered_stacks()
                .get(self.stack_idx)
                .copied()
                .map(|stack| {
                    stack
                        .services
                        .iter()
                        .filter_map(|svc| {
                            self.containers
                                .iter()
                                .find(|c| c.id == svc.container_id)
                                .cloned()
                        })
                        .collect()
                })
                .unwrap_or_default(),
            LeftPanel::Containers => self
                .filtered_containers()
                .get(self.container_idx)
                .map(|c| vec![(*c).clone()])
                .unwrap_or_default(),
            LeftPanel::Images | LeftPanel::KernelsAndSnapshots => self
                .containers
                .iter()
                .filter(|c| c.status == "running")
                .cloned()
                .collect(),
        };
        self.selected_stats = targets.iter().map(collect_container_stats).collect();
    }

    fn refresh_inspect_pane(&mut self, ctr_store: &ContainerStore) {
        self.inspect_text = match self.focused_panel {
            LeftPanel::Stacks => self.build_stack_inspect(),
            LeftPanel::Containers => self.build_container_inspect(ctr_store),
            LeftPanel::Images => self.build_image_inspect(),
            LeftPanel::KernelsAndSnapshots => self.build_ks_inspect(),
        };
    }

    fn build_stack_inspect(&self) -> String {
        let Some(stack) = self.filtered_stacks().get(self.stack_idx).copied() else {
            return "No Compose stack selected.\nRun `tinbox compose -f compose.yaml up -d` to register a stack.".to_owned();
        };
        let mut out = serde_json::to_string_pretty(stack)
            .unwrap_or_else(|e| format!("Failed serializing stack: {e}"));
        out.push_str("\n\n--- compose.yaml preview ---\n");
        let path = Path::new(&stack.compose_file);
        match fs::read_to_string(path) {
            Ok(yaml) => out.push_str(&yaml),
            Err(err) => out.push_str(&format!("(unable to read '{}': {err})", path.display())),
        }
        out
    }

    fn build_container_inspect(&self, ctr_store: &ContainerStore) -> String {
        let Some(m) = self.filtered_containers().get(self.container_idx).copied() else {
            return "No container selected.".to_owned();
        };
        let running = m.status == "running" && m.pid.is_some_and(is_pid_alive);
        let volumes = if !m.volumes.is_empty() {
            m.volumes.clone()
        } else {
            m.volume.clone().into_iter().collect()
        };
        let view = ContainerInspectView {
            kind: "container",
            id: &m.id,
            name: &m.name,
            image: &m.image,
            backend: &m.backend,
            status: &m.status,
            running,
            pid: m.pid,
            child_pid: m.child_pid,
            cpus: m.cpus,
            memory_mib: m.memory_mib,
            port_forwards: &m.port_forwards,
            volumes,
            env: &m.env,
            workdir: m.workdir.as_deref(),
            exec_enabled: m.exec_host_port.is_some() && m.exec_token.is_some(),
            exec_host_port: m.exec_host_port,
            cmd: &m.cmd,
            kernel_path: &m.kernel_path,
            erofs_path: &m.erofs_path,
            log_path: ctr_store.log_path(&m.id).to_string_lossy().into_owned(),
            error: m.error.as_deref(),
        };
        serde_json::to_string_pretty(&view)
            .unwrap_or_else(|e| format!("Failed serializing container inspect: {e}"))
    }

    fn build_image_inspect(&self) -> String {
        let Some(img) = self.filtered_images().get(self.image_idx).copied() else {
            return "No local EROFS image selected.\nRun `tinbox pull alpine:latest` to cache an image.".to_owned();
        };
        serde_json::to_string_pretty(img)
            .unwrap_or_else(|e| format!("Failed serializing image: {e}"))
    }

    fn build_ks_inspect(&self) -> String {
        let Some(item) = self.filtered_ks().get(self.ks_idx).copied() else {
            return "No kernel or snapshot selected.".to_owned();
        };
        match item {
            KernelOrSnapshot::Kernel(k) => serde_json::to_string_pretty(k)
                .unwrap_or_else(|e| format!("Failed serializing kernel status: {e}")),
            KernelOrSnapshot::Snapshot(s) => serde_json::to_string_pretty(s)
                .unwrap_or_else(|e| format!("Failed serializing snapshot: {e}")),
        }
    }
}
