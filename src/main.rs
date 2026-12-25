#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backend;
#[cfg(debug_assertions)]
mod dev;
mod model;
mod settings;
mod theme;
mod ui;

use eframe::egui::{ViewportBuilder, vec2};

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(debug_assertions)]
    let dev = dev::DevScript::from_args(&args);
    #[cfg(not(debug_assertions))]
    let dev: Option<()> = None;

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut viewport = ViewportBuilder::default()
        .with_title("檔案總管")
        .with_decorations(false)
        .with_drag_and_drop(true)
        .with_min_inner_size(vec2(520.0, 360.0))
        .with_inner_size(vec2(1280.0, 800.0));
    #[cfg(debug_assertions)]
    if let Some(d) = &dev {
        viewport = viewport.with_inner_size(d.size).with_position([-6000.0, 0.0]).with_active(false).with_taskbar(false);
    }
    // 一般啟動時，第一個非選項參數就是要開啟的資料夾
    let start = if dev.is_none() { args.into_iter().find(|a| !a.starts_with("--")) } else { None };

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: false,
        // Ctrl+C/X/V 由 app.rs 自行處理，才能區分「檔案」與「文字」剪貼簿
        clipboard_shortcuts: false,
        ..Default::default()
    };
    eframe::run_native(
        "RustExplorer",
        options,
        Box::new(move |cc| {
            #[cfg(debug_assertions)]
            let app = app::App::new(cc, start, dev);
            #[cfg(not(debug_assertions))]
            let app = app::App::new(cc, start);
            Ok(Box::new(app))
        }),
    )
}
