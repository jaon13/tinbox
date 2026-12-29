//! Live framebuffer screenshot sequencer (`--capture-dir <dir>`) for real GUI visual QA.
//!
//! Steps the live OpenGL (`glow`) window across 3 curated views, captures crisp RGBA->RGB
//! PNGs via `egui::ViewportCommand::Screenshot`, writes them to disk, and exits cleanly.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use eframe::egui;

use crate::model::{ContainerTab, NavView};

/// Named capture targets required for live GUI visual verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureShot {
    Containers,
    ComposeSplit,
    Network,
    SnapshotsPalette,
    Images,
    Settings,
}

impl CaptureShot {
    pub const ALL: [Self; 6] = [
        Self::Containers,
        Self::ComposeSplit,
        Self::Network,
        Self::SnapshotsPalette,
        Self::Images,
        Self::Settings,
    ];

    #[must_use]
    pub const fn filename(self) -> &'static str {
        match self {
            Self::Containers => "gui_containers.png",
            Self::ComposeSplit => "gui_compose_split.png",
            Self::Network => "gui_network.png",
            Self::SnapshotsPalette => "gui_snapshots_palette.png",
            Self::Images => "gui_images.png",
            Self::Settings => "gui_settings.png",
        }
    }

    #[must_use]
    pub const fn target_view(self) -> NavView {
        match self {
            Self::Containers => NavView::Containers,
            Self::ComposeSplit => NavView::Stacks,
            Self::Network => NavView::Network,
            Self::SnapshotsPalette => NavView::Snapshots,
            Self::Images => NavView::Images,
            Self::Settings => NavView::Settings,
        }
    }

    #[must_use]
    pub const fn open_palette(self) -> bool {
        matches!(self, Self::SnapshotsPalette)
    }

    #[must_use]
    pub const fn container_tab(self) -> ContainerTab {
        ContainerTab::Info
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShotPhase {
    Warmup(u8),
    AwaitScreenshot,
    Done,
}

/// Drives deterministic multi-shot PNG capture in `--capture-dir` mode.
pub struct CaptureController {
    out_dir: PathBuf,
    shot_idx: usize,
    phase: ShotPhase,
    captured: Vec<PathBuf>,
    last_error: Option<String>,
}

impl CaptureController {
    #[must_use]
    pub fn new(out_dir: PathBuf) -> Self {
        Self {
            out_dir,
            shot_idx: 0,
            phase: ShotPhase::Warmup(8),
            captured: Vec::new(),
            last_error: None,
        }
    }

    /// Returns the active shot being staged, if capture is still in progress.
    #[must_use]
    pub fn current_shot(&self) -> Option<CaptureShot> {
        CaptureShot::ALL.get(self.shot_idx).copied()
    }

    /// Returns true once all screenshots have been written or a fatal error occurred.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.phase == ShotPhase::Done
    }

    /// Returns any fatal capture error.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Processes any incoming `egui::Event::Screenshot` from the previous frame.
    pub fn handle_events(&mut self, ctx: &egui::Context) {
        if self.phase != ShotPhase::AwaitScreenshot {
            return;
        }
        let received = ctx.input(|i| {
            i.events.iter().find_map(|ev| match ev {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        let Some(image) = received else {
            return;
        };
        let Some(shot) = self.current_shot() else {
            self.phase = ShotPhase::Done;
            return;
        };

        let out_path = self.out_dir.join(shot.filename());
        match save_color_image_png(&out_path, &image) {
            Ok(()) => {
                self.captured.push(out_path);
                self.shot_idx += 1;
                if self.shot_idx >= CaptureShot::ALL.len() {
                    self.phase = ShotPhase::Done;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    self.phase = ShotPhase::Warmup(6);
                }
            }
            Err(err) => {
                self.last_error = Some(err);
                self.phase = ShotPhase::Done;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Advances warmup frames and requests a framebuffer screenshot when ready.
    pub fn step_frame(&mut self, ctx: &egui::Context) {
        match self.phase {
            ShotPhase::Warmup(rem) => {
                if rem <= 1 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::UserData::default(),
                    ));
                    self.phase = ShotPhase::AwaitScreenshot;
                } else {
                    self.phase = ShotPhase::Warmup(rem - 1);
                }
                ctx.request_repaint();
            }
            ShotPhase::AwaitScreenshot => {
                ctx.request_repaint();
            }
            ShotPhase::Done => {}
        }
    }
}

/// Encodes an `egui::ColorImage` to a crisp lossless RGB PNG file.
pub fn save_color_image_png(path: &Path, image: &egui::ColorImage) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating screenshot dir '{}': {e}", parent.display()))?;
    }
    let width = u32::try_from(image.size[0])
        .map_err(|_| format!("Screenshot width overflow: {}", image.size[0]))?;
    let height = u32::try_from(image.size[1])
        .map_err(|_| format!("Screenshot height overflow: {}", image.size[1]))?;
    if width == 0 || height == 0 {
        return Err("Refusing to write empty 0x0 screenshot".to_owned());
    }

    let mut rgb = Vec::with_capacity(image.pixels.len() * 3);
    for px in &image.pixels {
        rgb.push(px.r());
        rgb.push(px.g());
        rgb.push(px.b());
    }

    let file = File::create(path)
        .map_err(|e| format!("Failed creating screenshot '{}': {e}", path.display()))?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder
        .write_header()
        .map_err(|e| format!("Failed writing PNG header '{}': {e}", path.display()))?;
    png_writer
        .write_image_data(&rgb)
        .map_err(|e| format!("Failed encoding PNG pixels '{}': {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn encodes_valid_png_signature() {
        let img = egui::ColorImage::new([4, 3], egui::Color32::from_rgb(30, 60, 90));
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = std::env::temp_dir().join(format!("whpx_ui_test_{ts}.png"));
        save_color_image_png(&tmp, &img).unwrap();
        let bytes = fs::read(&tmp).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let _rm = fs::remove_file(&tmp).ok();
    }
}
