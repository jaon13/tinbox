//! Lazydocker-style terminal UI (`tinbox tui`) powered by `ratatui` + `crossterm`.
//!
//! Provides an RAII [`TuiTerminalGuard`] that unconditionally restores raw mode, alternate screen,
//! and cursor visibility on drop, plus [`dump_tui_frame`] (`--dump-frame <cols>x<rows>`) rendering
//! real live `.cache/` store state into a `ratatui::backend::TestBackend` UTF-8 frame.

mod actions;
pub mod app;
mod detail;
mod inspect;
mod ops;
pub mod types;
pub mod ui;

use std::io;
use std::path::Path;
use std::time::Duration;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::Terminal;

pub use app::TuiApp;
pub use types::{InputMode, KernelOrSnapshot, LeftPanel, RightTab, SnapshotItem};

/// RAII terminal guard that enables raw mode + alternate screen on entry and unconditionally
/// restores normal terminal mode on [`Drop`] (even on early returns or errors).
pub struct TuiTerminalGuard {
    active: bool,
}

impl TuiTerminalGuard {
    /// Enters raw mode, switches to the alternate screen, and hides the cursor.
    pub fn enter() -> Result<Self, String> {
        enable_raw_mode().map_err(|e| format!("Failed to enable terminal raw mode: {e}"))?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen, Hide) {
            if let Err(raw_err) = disable_raw_mode() {
                eprintln!("Warning: failed disabling raw mode after enter error: {raw_err}");
            }
            return Err(format!("Failed to enter alternate screen: {err}"));
        }
        Ok(Self { active: true })
    }
}

impl Drop for TuiTerminalGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        if let Err(err) = disable_raw_mode() {
            eprintln!("Warning: failed disabling terminal raw mode on exit: {err}");
        }
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, LeaveAlternateScreen, Show) {
            eprintln!("Warning: failed leaving alternate screen on exit: {err}");
        }
    }
}

/// Parses a `<cols>x<rows>` frame dimension string (e.g. `"120x36"` or `"100x30"`).
pub fn parse_frame_size(spec: &str) -> Result<(u16, u16), String> {
    let lower = spec.trim().to_ascii_lowercase();
    let (c_str, r_str) = lower
        .split_once('x')
        .ok_or_else(|| format!("Invalid --dump-frame size '{spec}': expected <cols>x<rows>"))?;
    let cols = c_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid column count '{c_str}' in '{spec}'"))?;
    let rows = r_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid row count '{r_str}' in '{spec}'"))?;
    if !(40..=500).contains(&cols) || !(12..=200).contains(&rows) {
        return Err(format!(
            "Frame size {cols}x{rows} out of supported range (cols 40..=500, rows 12..=200)"
        ));
    }
    Ok((cols, rows))
}

/// Renders an existing [`TuiApp`] into a `ratatui::backend::TestBackend` and returns plain UTF-8 text.
pub fn render_app_to_string(app: &TuiApp, cols: u16, rows: u16) -> Result<String, String> {
    let backend = TestBackend::new(cols, rows);
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("Failed creating TestBackend terminal: {e}"))?;
    terminal
        .draw(|frame| ui::draw(frame, app))
        .map_err(|e| format!("Failed rendering TUI frame: {e}"))?;

    let buf = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(rows));
    for y in 0..rows {
        let mut row = String::with_capacity(usize::from(cols));
        for x in 0..cols {
            row.push_str(buf[(x, y)].symbol());
        }
        lines.push(row);
    }
    Ok(lines.join("\n"))
}

/// Loads live `.cache/` engine state from `engine_root` and renders a single UTF-8 frame at
/// `cols` x `rows` without touching the live terminal.
pub fn dump_tui_frame(engine_root: &Path, cols: u16, rows: u16) -> Result<String, String> {
    let app = TuiApp::new(engine_root.to_path_buf());
    render_app_to_string(&app, cols, rows)
}

/// Runs the interactive `tinbox tui` event loop backed by `crossterm` + `ratatui`.
pub fn run_tui(engine_root: &Path) -> Result<(), String> {
    let _guard = TuiTerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal =
        Terminal::new(backend).map_err(|e| format!("Failed initializing TUI terminal: {e}"))?;
    let mut app = TuiApp::new(engine_root.to_path_buf());

    loop {
        terminal
            .draw(|frame| ui::draw(frame, &app))
            .map_err(|e| format!("TUI draw error: {e}"))?;

        if event::poll(Duration::from_millis(250))
            .map_err(|e| format!("TUI event poll error: {e}"))?
        {
            if let Event::Key(key) =
                event::read().map_err(|e| format!("TUI event read error: {e}"))?
            {
                app.handle_key(key);
            }
        }
        if app.should_quit {
            break;
        }
        app.tick_refresh(Duration::from_secs(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::compose::{StackServiceState, StackState, StackStore};
    use crate::container::{ContainerMeta, ContainerStore, StoredPortForward};
    use crate::oci::store::{ImageStore, LocalImageRecord};
    use crate::vmm::openvmm_snapshot::{SnapshotMetadata, SNAPSHOT_META_FILENAME};

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_temp_engine_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinbox_tui_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(dir.join(".cache").join("snapshots")).unwrap();
        dir
    }

    fn seed_fixture_store(root: &Path) {
        // 1. Seed OCI EROFS images
        let img_store = ImageStore::new(root.join(".cache"));
        img_store
            .save_image(LocalImageRecord {
                reference: "alpine:latest".to_owned(),
                resolved_registry: "registry-1.docker.io".to_owned(),
                resolved_repository: "library/alpine".to_owned(),
                tag_or_digest: "latest".to_owned(),
                manifest_digest: "sha256:aaaa1111".to_owned(),
                config_digest: "sha256:bbbb2222".to_owned(),
                layer_digests: vec!["sha256:cccc3333".to_owned()],
                erofs_path: root
                    .join(".cache")
                    .join("images")
                    .join("alpine_latest.erofs")
                    .to_string_lossy()
                    .into_owned(),
                erofs_size_bytes: 10_665_984,
                erofs_sha256: "deadbeef".to_owned(),
                inode_count: 528,
                block_count: 2604,
                init_injected: true,
                init_sha256: None,
                default_entrypoint: vec![],
                default_cmd: vec!["/bin/sh".to_owned()],
                default_env: vec!["PATH=/bin".to_owned()],
                working_dir: "/".to_owned(),
            })
            .unwrap();
        img_store
            .save_image(LocalImageRecord {
                reference: "busybox:1.36".to_owned(),
                resolved_registry: "registry-1.docker.io".to_owned(),
                resolved_repository: "library/busybox".to_owned(),
                tag_or_digest: "1.36".to_owned(),
                manifest_digest: "sha256:dddd4444".to_owned(),
                config_digest: "sha256:eeee5555".to_owned(),
                layer_digests: vec!["sha256:ffff6666".to_owned()],
                erofs_path: root
                    .join(".cache")
                    .join("images")
                    .join("busybox_1.36.erofs")
                    .to_string_lossy()
                    .into_owned(),
                erofs_size_bytes: 4_096_000,
                erofs_sha256: "cafebabe".to_owned(),
                inode_count: 210,
                block_count: 1000,
                init_injected: true,
                init_sha256: None,
                default_entrypoint: vec![],
                default_cmd: vec!["/bin/sh".to_owned()],
                default_env: vec![],
                working_dir: "/".to_owned(),
            })
            .unwrap();

        // 2. Seed containers (1 running with current test PID so reconciliation keeps it alive,
        //    1 stopped openvmm container)
        let ctr_store = ContainerStore::from_engine_root(root);
        let running_meta = ContainerMeta {
            id: "a1b2c3d4e5f6".to_owned(),
            name: "web-api".to_owned(),
            image: "alpine:latest".to_owned(),
            backend: "whpx".to_owned(),
            cpus: 1,
            memory_mib: 256,
            status: "running".to_owned(),
            pid: Some(std::process::id()),
            child_pid: None,
            created_at_unix_ms: 2_000,
            started_at_unix_ms: Some(2_010),
            finished_at_unix_ms: None,
            exit_code: None,
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
            port_forwards: vec![StoredPortForward {
                host_port: 18080,
                guest_port: 8080,
            }],
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: vec!["APP_ENV=prod".to_owned()],
            workdir: Some("/app".to_owned()),
            user: None,
            auto_remove: false,
            exec_host_port: Some(50123),
            exec_guest_port: Some(19001),
            exec_token: Some("0123456789abcdef0123456789abcdef".to_owned()),
            enable_net: true,
            cmd: vec!["/bin/sh".to_owned(), "-c".to_owned(), "sleep 60".to_owned()],
            kernel_path: "vmlinux-engine.elf".to_owned(),
            erofs_path: "alpine_latest.erofs".to_owned(),
            openvmm_bin: None,
            timeout_ms: 0,
            last_stop: None,
            error: None,
        };
        ctr_store.save_meta(&running_meta).unwrap();
        fs::write(
            ctr_store.log_path(&running_meta.id),
            "[init] tinbox boot complete\nHTTP listening on :8080\n",
        )
        .unwrap();

        let stopped_meta = ContainerMeta {
            id: "112233445566".to_owned(),
            name: "worker-ovmm".to_owned(),
            image: "busybox:1.36".to_owned(),
            backend: "openvmm".to_owned(),
            cpus: 2,
            memory_mib: 512,
            status: "stopped".to_owned(),
            pid: None,
            child_pid: None,
            created_at_unix_ms: 1_000,
            started_at_unix_ms: Some(1_010),
            finished_at_unix_ms: Some(1_500),
            exit_code: Some(0),
            restart_policy: "no".to_owned(),
            restart_count: 0,
            manually_stopped: false,
            port_forwards: Vec::new(),
            mesh_port_forwards: Vec::new(),
            mesh_hosts: Vec::new(),
            mesh_tcp_routes: Vec::new(),
            volume: None,
            volumes: Vec::new(),
            block_volumes: Vec::new(),
            env: Vec::new(),
            workdir: None,
            user: None,
            auto_remove: false,
            exec_host_port: None,
            exec_guest_port: None,
            exec_token: None,
            enable_net: false,
            cmd: vec![],
            kernel_path: "vmlinux-openvmm.elf".to_owned(),
            erofs_path: "busybox_1.36.erofs".to_owned(),
            openvmm_bin: Some("openvmm.exe".to_owned()),
            timeout_ms: 0,
            last_stop: None,
            error: None,
        };
        ctr_store.save_meta(&stopped_meta).unwrap();

        // 3. Seed Compose stack + compose.yaml
        let compose_yaml_path = root.join("demo-compose.yaml");
        fs::write(
            &compose_yaml_path,
            "services:\n  web:\n    image: alpine:latest\n    ports:\n      - \"18080:8080\"\n",
        )
        .unwrap();
        let stack_store = StackStore::from_engine_root(root);
        stack_store
            .save(&StackState {
                project: "demo-stack".to_owned(),
                compose_file: compose_yaml_path.to_string_lossy().into_owned(),
                created_at_unix_ms: 2_000,
                services: vec![StackServiceState {
                    service: "web".to_owned(),
                    container_id: "a1b2c3d4e5f6".to_owned(),
                    container_name: "web-api".to_owned(),
                    image: "alpine:latest".to_owned(),
                    backend: "whpx".to_owned(),
                    ports: vec![StoredPortForward {
                        host_port: 18080,
                        guest_port: 8080,
                    }],
                    expose: Vec::new(),
                    depends_on: Vec::new(),
                    virtual_ip: None,
                    mesh_ports: Vec::new(),
                }],
            })
            .unwrap();

        // 4. Seed OpenVMM snapshot template
        let snap_dir = root.join(".cache").join("snapshots").join("alpine-warm");
        fs::create_dir_all(&snap_dir).unwrap();
        let snap_meta = SnapshotMetadata {
            schema_version: 1,
            snapshot_id: "snap-alpine-warm".to_owned(),
            image_ref: "alpine:latest".to_owned(),
            cpus: 2,
            memory_mib: 256,
            kernel_path: "vmlinux-openvmm.elf".to_owned(),
            disk_path: "alpine_latest.erofs".to_owned(),
            disk_format: "raw-erofs".to_owned(),
            cmdline: "console=ttyS0".to_owned(),
            ready_marker: "[WHPX-SNAP-READY]".to_owned(),
            created_at_utc: "2026-12-28T10:00:00Z".to_owned(),
            save_ms: 512.4,
            boot_to_ready_ms: 280.1,
            state_bytes: 128_000,
            manifest_bytes: 2_048,
            memory_bytes: 268_435_456,
            memory_sha256: "0123456789abcdef".to_owned(),
        };
        fs::write(
            snap_dir.join(SNAPSHOT_META_FILENAME),
            serde_json::to_string_pretty(&snap_meta).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn parses_frame_size_and_rejects_invalid_specs() {
        assert_eq!(parse_frame_size("120x36").unwrap(), (120, 36));
        assert_eq!(parse_frame_size("100X30").unwrap(), (100, 30));
        assert!(parse_frame_size("120").is_err());
        assert!(parse_frame_size("10x5").is_err());
        assert!(parse_frame_size("abcx36").is_err());
    }

    #[test]
    fn renders_all_four_panels_and_tabs_at_120x36_and_100x30() {
        let root = make_temp_engine_root("panels_tabs");
        seed_fixture_store(&root);
        let mut app = TuiApp::new(root.clone());

        // Default frame at 120x36: all 4 left panels + Logs tab + header counts + footer hotkeys
        let frame_120 = render_app_to_string(&app, 120, 36).unwrap();
        assert_eq!(frame_120.lines().count(), 36);
        assert!(frame_120.contains("tinbox"));
        assert!(frame_120.contains("Stacks:1  Run:1/2  Img:2  Snap:1"));
        assert!(frame_120.contains("[1] Stacks (Compose) (1)"));
        assert!(frame_120.contains("demo-stack"));
        assert!(frame_120.contains("[2] Containers (1/2)"));
        assert!(frame_120.contains("web-api"));
        assert!(frame_120.contains("WHPX"));
        assert!(frame_120.contains("OVMM"));
        assert!(frame_120.contains(":18080"));
        assert!(frame_120.contains("[3] Images (EROFS) (2)"));
        assert!(frame_120.contains("alpine:latest"));
        assert!(frame_120.contains("528i"));
        assert!(frame_120.contains("[4] Kernels & Snapshots (3)"));
        assert!(frame_120.contains("alpine-warm"));
        assert!(frame_120.contains("HTTP listening on :8080"));
        assert!(frame_120.contains("q:Quit"));

        // Compact 100x30 frame: zero clipping on header, panels, and footer
        let frame_100 = render_app_to_string(&app, 100, 30).unwrap();
        assert_eq!(frame_100.lines().count(), 30);
        assert!(frame_100.contains("tinbox"));
        assert!(frame_100.contains("q:Quit"));
        assert!(frame_100.contains("web-api"));

        // Switch through all 4 right tabs using `]` and verify content
        app.handle_key(press(KeyCode::Char(']')));
        assert_eq!(app.active_tab, RightTab::Stats);
        let stats_frame = render_app_to_string(&app, 120, 36).unwrap();
        assert!(stats_frame.contains("Stats (Live Win32 RAM / CPU)"));
        assert!(stats_frame.contains("Memory"));
        assert!(stats_frame.contains("CPU Time"));
        assert!(stats_frame.contains("MiB"));

        app.handle_key(press(KeyCode::Char(']')));
        assert_eq!(app.active_tab, RightTab::Inspect);
        let inspect_ctr = render_app_to_string(&app, 120, 36).unwrap();
        assert!(inspect_ctr.contains("Inspect (JSON / compose.yaml)"));
        assert!(inspect_ctr.contains("\"web-api\""));
        assert!(inspect_ctr.contains("\"exec_enabled\": true"));

        // Focus Panel 1 (Stacks) -> Inspect shows compose.yaml preview
        app.handle_key(press(KeyCode::Char('1')));
        assert_eq!(app.focused_panel, LeftPanel::Stacks);
        let inspect_stack = render_app_to_string(&app, 120, 36).unwrap();
        assert!(inspect_stack.contains("compose.yaml preview"));
        assert!(inspect_stack.contains("services:"));

        // Switch to Help tab
        app.handle_key(press(KeyCode::Char(']')));
        assert_eq!(app.active_tab, RightTab::Help);
        let help_frame = render_app_to_string(&app, 120, 36).unwrap();
        assert!(help_frame.contains("Help (Shortcuts)"));
        assert!(help_frame.contains("Live filter all 4 panels"));

        // Wrap back with `[`
        app.handle_key(press(KeyCode::Char('[')));
        assert_eq!(app.active_tab, RightTab::Inspect);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn handles_filter_help_overlay_exec_popup_and_navigation_hotkeys() {
        let root = make_temp_engine_root("hotkeys");
        seed_fixture_store(&root);
        let mut app = TuiApp::new(root.clone());

        // Navigation via Tab / Shift+Tab / 1-4 / j / k
        assert_eq!(app.focused_panel, LeftPanel::Containers);
        app.handle_key(press(KeyCode::Char('j')));
        assert_eq!(app.container_idx, 1);
        app.handle_key(press(KeyCode::Char('k')));
        assert_eq!(app.container_idx, 0);

        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.focused_panel, LeftPanel::Images);
        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.focused_panel, LeftPanel::Containers);
        app.handle_key(press(KeyCode::Char('4')));
        assert_eq!(app.focused_panel, LeftPanel::KernelsAndSnapshots);
        app.handle_key(press(KeyCode::Char('2')));
        assert_eq!(app.focused_panel, LeftPanel::Containers);

        // Live filter `/` mode + header filter badge + Enter lock + Esc clear
        app.handle_key(press(KeyCode::Char('/')));
        assert_eq!(app.input_mode, InputMode::Filter);
        for ch in "ovmm".chars() {
            app.handle_key(press(KeyCode::Char(ch)));
        }
        assert_eq!(app.filtered_containers().len(), 1);
        assert_eq!(app.filtered_containers()[0].name, "worker-ovmm");
        let filtered_frame = render_app_to_string(&app, 120, 36).unwrap();
        assert!(filtered_frame.contains("[Filter: ovmm_]"));
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert_eq!(app.filter_query, "ovmm");

        // Clear filter via `/` then Esc
        app.handle_key(press(KeyCode::Char('/')));
        app.handle_key(press(KeyCode::Esc));
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(app.filter_query.is_empty());
        assert_eq!(app.filtered_containers().len(), 2);

        // `?` help overlay toggle
        app.handle_key(press(KeyCode::Char('?')));
        assert!(app.show_help_overlay);
        let overlay_frame = render_app_to_string(&app, 120, 36).unwrap();
        assert!(overlay_frame.contains("tinbox TUI Help"));
        assert!(overlay_frame.contains("Press ? or Esc to close help overlay"));
        app.handle_key(press(KeyCode::Esc));
        assert!(!app.show_help_overlay);
        assert!(!app.should_quit);

        // `e` exec popup opens for running container, accepts typing, Esc closes
        app.handle_key(press(KeyCode::Char('e')));
        assert_eq!(app.input_mode, InputMode::ExecPopup);
        assert_eq!(app.exec_popup.container_name, "web-api");
        for ch in "uname -a".chars() {
            app.handle_key(press(KeyCode::Char(ch)));
        }
        let exec_frame = render_app_to_string(&app, 120, 36).unwrap();
        assert!(exec_frame.contains("Exec in web-api (a1b2c3d4e5f6)"));
        assert!(exec_frame.contains("$ uname -a_"));
        app.handle_key(press(KeyCode::Esc));
        assert_eq!(app.input_mode, InputMode::Normal);

        // `R` refresh toast
        app.handle_key(press(KeyCode::Char('R')));
        assert!(app.toast.as_ref().is_some_and(|t| !t.is_error));

        // `d` removes stopped container cleanly and updates count
        app.handle_key(press(KeyCode::Char('j')));
        assert_eq!(
            app.filtered_containers()[app.container_idx].name,
            "worker-ovmm"
        );
        app.handle_key(press(KeyCode::Char('d')));
        assert_eq!(app.containers.len(), 1);
        assert!(app
            .toast
            .as_ref()
            .is_some_and(|t| !t.is_error && t.message.contains("worker-ovmm")));

        // `q` quits cleanly
        app.handle_key(press(KeyCode::Char('q')));
        assert!(app.should_quit);

        // Verify help overlay also fits cleanly at compact 100x30 without clipping close hint
        app.should_quit = false;
        app.show_help_overlay = true;
        let compact_overlay = render_app_to_string(&app, 100, 30).unwrap();
        assert!(compact_overlay.contains("Press ? or Esc to close help overlay"));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn strips_ansi_escapes_from_guest_console_logs() {
        let raw = "\x1b[32mOK\x1b[0m\r\nline2\tcol2\n";
        assert_eq!(types::sanitize_log_text(raw), "OK\nline2    col2\n");
    }
}
