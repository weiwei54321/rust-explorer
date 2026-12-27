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
mod shelf;
mod store;
mod tags;
mod theme;
mod ui;
mod views;
mod widget;

use eframe::egui::{ViewportBuilder, vec2};

fn main() -> eframe::Result {
    use backend::takeover::{self, Request};
    let first = backend::startup::first();
    let request = takeover::request();
    let quiet = matches!(request, Some(Request::Quiet));
    // 已經有視窗的話，登入時就不必再開一個
    if quiet && !first {
        return Ok(());
    }
    let (args, folder) = match request {
        Some(Request::Restore) => std::process::exit(takeover::restore_now()),
        Some(Request::Quiet) => (vec![], None),
        // 後面都是路徑，不可再當成參數
        Some(Request::Open(p)) => (vec![], Some(p)),
        // 名稱可能不是正確的 Unicode，args() 遇到會直接結束
        None => (std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>(), None),
    };
    // 目前資料夾是使用者正在看的地方，一直佔著它就不能改名或刪除
    if folder.is_some()
        && let Some(d) = std::env::current_exe().ok().as_deref().and_then(|e| e.parent())
    {
        let _ = std::env::set_current_dir(d);
    }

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
        .with_min_inner_size(vec2(backend::window::MIN_SIZE.0 as f32, backend::window::MIN_SIZE.1 as f32))
        .with_inner_size(vec2(1280.0, 800.0));
    #[cfg(debug_assertions)]
    if let Some(d) = &dev {
        viewport = viewport.with_inner_size(d.size).with_position([-6000.0, 0.0]).with_active(false).with_taskbar(false);
    }
    // 一般啟動時，第一個非選項參數就是要開啟的資料夾
    let restarted = backend::update::wait_for_old(&args);
    // 「新視窗」開的視窗要錯開一點，不然會完全蓋住原本的
    let cascade = args.iter().any(|a| a == "--cascade");
    let start = match folder {
        Some(p) => app::Start::Folder(p),
        None if quiet => app::Start::Quiet,
        // 測試用：在螢幕外重現登入時的自動啟動
        None if dev.is_some() && args.iter().any(|a| a == "--quiet") => app::Start::Quiet,
        None if dev.is_some() => app::Start::Usual,
        None => args.into_iter().find(|a| !a.starts_with("--")).map_or(app::Start::Usual, app::Start::Text),
    };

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
