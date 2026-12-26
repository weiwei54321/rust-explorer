#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod i18n;

mod addon_host;
mod addons;
mod app;
mod backend;
#[cfg(debug_assertions)]
mod dev;
mod look;
mod model;
mod plugins;
mod script;
mod settings;
mod store;
mod tags;
mod theme;
mod ui;
mod views;
mod widget;

use eframe::egui::{ViewportBuilder, vec2};

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(debug_assertions)]
    let dev = dev::DevScript::from_args(&args);
    #[cfg(not(debug_assertions))]
    let dev: Option<()> = None;

    #[cfg_attr(not(debug_assertions), allow(unused_mut))]
    let mut viewport = ViewportBuilder::default()
        .with_title("RustExplorer")
        .with_decorations(false)
        // 圖示由 backend/window.rs 從執行檔載入，這裡只是不用 eframe 的預設圖
        .with_icon(eframe::egui::IconData::default())
        // 拖放由 backend/drop.rs 自己接收，才知道放開的位置
        .with_drag_and_drop(false)
        .with_min_inner_size(vec2(520.0, 360.0))
        .with_inner_size(vec2(1280.0, 800.0));
    #[cfg(debug_assertions)]
    if let Some(d) = &dev {
        viewport = viewport.with_inner_size(d.size).with_position([-6000.0, 0.0]).with_active(false).with_taskbar(false);
    }
    // 一般啟動時，第一個非選項參數就是要開啟的資料夾
    let restarted = backend::update::wait_for_old(&args);
    let start = if dev.is_none() { args.into_iter().find(|a| !a.starts_with("--")) } else { None };

    // 「新視窗」開的視窗要錯開一點，不然會完全蓋住原本的
    let cascade = std::env::args().any(|a| a == "--cascade");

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
            let app = app::App::new(cc, start, cascade, restarted, dev);
            #[cfg(not(debug_assertions))]
            let app = app::App::new(cc, start, cascade, restarted);
            Ok(Box::new(app))
        }),
    )
}
