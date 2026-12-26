//! 介面。每個 `show` 只讀取狀態並把 `Action` 推進 `out`。
pub mod addons;
pub mod backdrop;
pub mod chrome;
pub mod context_menu;
pub mod details_pane;
pub mod files;
pub mod home;
pub mod preview;
pub mod settings;
pub mod sidebar;
pub mod takeover;
pub mod tools;
pub mod update;

use eframe::egui::{Align2, Color32, Context, Id, Pos2, Rect, Ui, pos2};

use crate::model::IconTex;
use crate::theme;

/// 「按一下就開啟」時，習慣性連按的第二下。
#[derive(Clone, Copy)]
struct Opened {
    at: f64,
    pos: Pos2,
    echo: bool,
}

fn opened_id() -> Id {
    Id::unique("opened_by_click")
}

/// 剛用一下點擊開啟了項目。
fn opened_by_click(ctx: &Context) {
    if let Some((at, pos)) = ctx.input(|i| i.pointer.interact_pos().map(|p| (i.time, p))) {
        ctx.data_mut(|d| d.insert_temp(opened_id(), Opened { at, pos, echo: false }));
    }
}

/// 這次按下只是剛才那一下的連按，要忽略：畫面可能已經換成新資料夾，會開到游標下剛好出現的項目。
fn echo_click(ctx: &Context) -> bool {
    let Some(mut o) = ctx.data(|d| d.get_temp::<Opened>(opened_id())) else { return false };
    let press = ctx.input(|i| i.pointer.primary_pressed().then(|| (i.time, i.pointer.interact_pos())));
    if let Some((now, pos)) = press {
        let limit = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as f64 / 1000.0;
        o.echo = now - o.at <= limit && pos.is_some_and(|p| p.distance(o.pos) < 8.0);
        ctx.data_mut(|d| d.insert_temp(opened_id(), o));
    }
    o.echo
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, RawInput};

    #[test]
    fn a_double_click_opens_once() {
        let ctx = Context::default();
        let click = |t: f64, x: f32, pressed: bool| {
            let pos = pos2(x, 5.0);
            let ev = Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            let raw = RawInput { time: Some(t), events: vec![Event::PointerMoved(pos), ev], ..Default::default() };
            let mut echo = false;
            let mut drawn = ctx.run_ui(raw, |ui| {
                echo = echo_click(ui.ctx());
                if !pressed && !echo {
                    opened_by_click(ui.ctx());
                }
            });
            drawn.textures_delta.clear();
            echo
        };
        assert!(!click(1.0, 5.0, true) && !click(1.05, 5.0, false));
        // 連按的第二下，按下和放開都不算
        assert!(click(1.2, 6.0, true) && click(1.25, 6.0, false));
        // 別的位置，或隔了一陣子，是新的一下
        assert!(!click(1.3, 90.0, true) && !click(1.35, 90.0, false));
        assert!(!click(9.0, 90.0, true) && !click(9.1, 90.0, false));
    }
}
