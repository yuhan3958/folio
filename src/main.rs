#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod compiler;
mod config;
mod document;
mod editor;
mod preview;
mod recovery;

use eframe::egui;

fn main() -> eframe::Result {
    let config = config::Config::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Folio")
        .with_inner_size(config.window_size)
        .with_min_inner_size([520., 340.]);
    if let Some(position) = config.window_pos {
        viewport = viewport.with_position(position);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Folio",
        options,
        Box::new(move |cc| {
            let mut visuals = if config.dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            };
            visuals.text_cursor.blink = false;
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(app::FolioApp::new(config)))
        }),
    )
}
