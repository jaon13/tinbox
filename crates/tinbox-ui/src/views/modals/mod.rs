//! Modal dialogs: `+ New Container`, `Build Dockerfile`, `Kernel Fetch/Set`, and `Ctrl+K` Command Palette.

mod forms;
mod palette;

use eframe::egui;

use crate::app::WhpxGuiApp;

use forms::{
    render_build_image_modal, render_kernel_fetch_modal, render_kernel_set_modal,
    render_new_container_modal,
};
use palette::render_command_palette;

/// Renders all active modal windows (`+ New Container`, `Build`, `Kernel`, `Ctrl+K` Palette).
pub fn render_modals(app: &mut WhpxGuiApp, ctx: &egui::Context) {
    if app.new_container_form.open {
        render_new_container_modal(app, ctx);
    }
    if app.build_image_form.open {
        render_build_image_modal(app, ctx);
    }
    if app.kernel_form.open_fetch {
        render_kernel_fetch_modal(app, ctx);
    }
    if app.kernel_form.open_set {
        render_kernel_set_modal(app, ctx);
    }
    if app.palette.open {
        render_command_palette(app, ctx);
    }
}
