//! 介面。每個 `show` 只讀取狀態並把 `Action` 推進 `out`。
pub mod chrome;
pub mod context_menu;
pub mod details_pane;
pub mod files;
pub mod home;
pub mod preview;
pub mod sidebar;
pub mod tools;

use eframe::egui::{Align2, Color32, Rect, Ui, pos2};

use crate::model::IconTex;
use crate::theme;

/// 把圖示畫進 `rect`，保持比例置中；`alpha` 給剪下／隱藏項目用（1.0 = 不透明）。
/// 還沒載入（None）時畫替代字元。
pub fn paint_icon(ui: &Ui, rect: Rect, tex: Option<IconTex>, fallback: &str, alpha: f32) {
    match tex {
        Some(t) => {
            let scale = (rect.width() / t.size.x).min(rect.height() / t.size.y);
            let r = Rect::from_center_size(rect.center(), t.size * scale);
            // 對齊像素格避免模糊
            let ppp = ui.ctx().pixels_per_point();
            let min = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
            let r = Rect::from_min_size(min, r.size());
            ui.painter().image(
                t.id,
                r,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE.gamma_multiply(alpha),
            );
        }
        None => {
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                fallback,
                theme::glyph(rect.height() * 0.8),
                theme::c().text_disabled,
            );
        }
    }
}

/// 單行文字，超出寬度以「…」截斷。回傳實際寬度。
pub fn text_clipped(
    ui: &Ui,
    rect: Rect,
    align: eframe::egui::Align2,
    text: &str,
    font: eframe::egui::FontId,
    color: Color32,
) -> f32 {
    let mut job = eframe::egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = eframe::egui::text::TextWrapping::truncate_at_width(rect.width().max(0.0));
    let galley = ui.painter().layout_job(job);
    let pos = align.align_size_within_rect(galley.size(), rect).min;
    let w = galley.size().x;
    ui.painter().galley(pos, galley, color);
    w
}
