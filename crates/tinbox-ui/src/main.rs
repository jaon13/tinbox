//! Native Windows OrbStack-style desktop GUI binary (`tinbox-ui`).
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod app;
mod autostart;
mod background;
mod capture;
mod i18n;
mod icons;
mod model;
mod ops;
mod ops_actions;
mod ops_gpu;
mod ops_registry;
mod ops_storage;
mod ops_vm;
mod theme;
mod theme_palette;
mod tray;
mod tray_ffi;
mod tray_win;
mod views;
mod win_shell;

use std::path::PathBuf;
use std::process::ExitCode;

use eframe::egui::ViewportBuilder;
use tinbox::container::{run_supervisor, ContainerStore};
use tinbox::oci::store::ImageStore;

use crate::app::WhpxGuiApp;

#[derive(Debug, Default)]
struct CliArgs {
    engine_root: Option<PathBuf>,
    capture_dir: Option<PathBuf>,
    smoke_idle_ms: Option<u64>,
    supervise_id: Option<String>,
    lang: Option<String>,
    theme: Option<String>,
    minimized: bool,
    show_help: bool,
}

fn parse_cli_args(args: &[String]) -> Result<CliArgs, String> {
    let mut parsed = CliArgs::default();
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                parsed.show_help = true;
                i += 1;
            }
            "--minimized" => {
                parsed.minimized = true;
                i += 1;
            }
            "--engine-root" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing path after --engine-root".to_owned())?;
                parsed.engine_root = Some(PathBuf::from(val));
                i += 2;
            }
            "--capture-dir" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing directory path after --capture-dir".to_owned())?;
                parsed.capture_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--smoke-idle-ms" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing milliseconds after --smoke-idle-ms".to_owned())?;
                let ms: u64 = val
                    .parse()
                    .map_err(|_| format!("Invalid --smoke-idle-ms value '{val}'"))?;
                parsed.smoke_idle_ms = Some(ms);
                i += 2;
            }
            "--lang" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing locale code after --lang".to_owned())?;
                parsed.lang = Some(val.clone());
                i += 2;
            }
            "--theme" => {
                let val = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing mode after --theme".to_owned())?;
                parsed.theme = Some(val.clone());
                i += 2;
            }
            "__supervise" => {
                let id = args
                    .get(i + 1)
                    .ok_or_else(|| "Missing container id after __supervise".to_owned())?;
                parsed.supervise_id = Some(id.clone());
                i += 2;
            }
            other => {
                return Err(format!(
                    "Unknown argument '{other}'. Run `tinbox-ui --help` for usage."
                ));
            }
        }
    }
    Ok(parsed)
}

fn print_help() {
    println!(
        "tinbox-ui — OrbStack-style native Windows desktop GUI for tinbox\n\
         Icons: {} ({} License)\n\n\
         USAGE:\n\
           tinbox-ui [--engine-root <dir>] [--lang <code>] [--theme <mode>] [--minimized] [--capture-dir <dir>] [--smoke-idle-ms <ms>]\n\n\
         OPTIONS:\n\
           --engine-root <dir>     Root directory containing .cache/ and artifacts/\n\
           --lang <code>           Override UI language (auto, en, ko, es, zh-CN, ja)\n\
           --theme <mode>          Override UI theme (dark, light, system)\n\
           --minimized             Start hidden in the Windows system tray\n\
           --capture-dir <dir>     Render live views, save 4 PNG screenshots, and exit 0\n\
           --smoke-idle-ms <ms>    Run live idle window for <ms> ms and exit cleanly\n\
           -h, --help              Show this help message",
        icons::PHOSPHOR_FONT_NAME,
        icons::PHOSPHOR_LICENSE
    );
}

fn load_window_icon() -> Option<eframe::egui::IconData> {
    let bytes: &[u8] = include_bytes!("../assets/icons/tinbox-64.png");
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0_u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        _ => return None,
    };
    Some(eframe::egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    })
}

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let parsed = match parse_cli_args(&raw_args) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error: {err}");
            return ExitCode::from(2);
        }
    };

    if parsed.show_help {
        print_help();
        return ExitCode::SUCCESS;
    }

    let engine_root = parsed
        .engine_root
        .unwrap_or_else(ImageStore::default_engine_root);

    if let Some(cid) = parsed.supervise_id {
        let store = ContainerStore::from_engine_root(&engine_root);
        return match run_supervisor(&store, &cid) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Supervisor error: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let is_interactive = parsed.capture_dir.is_none() && parsed.smoke_idle_ms.is_none();
    let _single_instance = if is_interactive {
        match tray_win::SingleInstanceGuard::try_acquire("Local\\TinboxDesktopGuiSingleInstance") {
            Some(guard) => Some(guard),
            None => {
                let _focused = tray_win::focus_existing_window_by_title(
                    "Tinbox — Native Windows MicroVM Containers",
                );
                return ExitCode::SUCCESS;
            }
        }
    } else {
        None
    };

    let saved_settings = tinbox::settings::load_settings(&engine_root);
    let start_minimized = is_interactive && (parsed.minimized || saved_settings.start_minimized);

    let mut viewport = ViewportBuilder::default()
        .with_title("Tinbox — Native Windows MicroVM Containers")
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([980.0, 640.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }
    if start_minimized {
        viewport = viewport.with_visible(false);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..eframe::NativeOptions::default()
    };

    let capture_dir = parsed.capture_dir;
    let smoke_idle_ms = parsed.smoke_idle_ms;
    let lang_override = parsed.lang;
    let theme_override = parsed.theme;
    let res = eframe::run_native(
        "tinbox-ui",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(WhpxGuiApp::new(
                cc,
                engine_root,
                capture_dir,
                smoke_idle_ms,
                start_minimized,
                lang_override,
                theme_override,
            )))
        }),
    );

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("tinbox-ui failed to start: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_capture_and_engine_root_flags() {
        let args = vec![
            "tinbox-ui".to_owned(),
            "--engine-root".to_owned(),
            r"D:\engine".to_owned(),
            "--capture-dir".to_owned(),
            r"D:\shots".to_owned(),
        ];
        let parsed = parse_cli_args(&args).unwrap();
        assert_eq!(parsed.engine_root, Some(PathBuf::from(r"D:\engine")));
        assert_eq!(parsed.capture_dir, Some(PathBuf::from(r"D:\shots")));
        assert!(!parsed.show_help);
    }

    #[test]
    fn rejects_unknown_cli_flag() {
        let args = vec!["tinbox-ui".to_owned(), "--bogus".to_owned()];
        assert!(parse_cli_args(&args).is_err());
    }

    #[test]
    fn parses_minimized_flag() {
        let args = vec!["tinbox-ui".to_owned(), "--minimized".to_owned()];
        let parsed = parse_cli_args(&args).unwrap();
        assert!(parsed.minimized);
    }

    #[test]
    fn parses_theme_flag() {
        let args = vec![
            "tinbox-ui".to_owned(),
            "--theme".to_owned(),
            "light".to_owned(),
        ];
        let parsed = parse_cli_args(&args).unwrap();
        assert_eq!(parsed.theme.as_deref(), Some("light"));
    }
}
