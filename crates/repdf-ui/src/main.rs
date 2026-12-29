#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Entry point for the **RE PDF** Windows desktop application.

mod app;
mod metadata_ui;
mod pages_ui;
mod phase5_ui;
mod phase6_ui;
mod phase7_ui;
mod phase8_ui;
mod phase9_ui;
mod phase10_ui;
mod text_ui;
mod theme;

use anyhow::anyhow;
use app::RePdfApp;
use eframe::egui;
use std::path::PathBuf;
use std::sync::Arc;

const APP_TITLE: &str = "RE PDF";
const WINDOW_ICON_PNG: &[u8] = include_bytes!("../../../assets/logo-256.png");

fn load_window_icon() -> Option<egui::IconData> {
    let img =
        image::load_from_memory_with_format(WINDOW_ICON_PNG, image::ImageFormat::Png).ok()?;
    let rgba = img.to_rgba8();
    Some(egui::IconData {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

fn parse_initial_file() -> Option<PathBuf> {
    std::env::args_os().nth(1).map(PathBuf::from)
}

fn main() -> anyhow::Result<()> {
    let initial_file = parse_initial_file();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        // Use custom frameless titlebar on Windows/Linux; keep native traffic lights on macOS.
        .with_decorations(cfg!(target_os = "macos"))
        .with_transparent(false)
        .with_resizable(true)
        .with_inner_size([1320.0, 840.0])
        .with_min_inner_size([840.0, 520.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = eframe::NativeOptions {
        viewport,
        centered: true,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(move |cc| Ok(Box::new(RePdfApp::new(cc, initial_file)))),
    )
    .map_err(|err| anyhow!("Failed to run RE PDF window: {err}"))
}
