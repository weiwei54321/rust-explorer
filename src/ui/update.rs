//! 更新：設定裡的區塊、狀態列的提示、更新視窗。

use eframe::egui::{self, Color32, Context, Label, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::settings::{choose, head, line};
use super::tools::{button, card, dim, icon_button, text_width};
use crate::backend::listing::{format_date, format_size};
use crate::backend::update::{Ask, Mode, Phase, Updater, Version, progress};
use crate::model::*;
use crate::settings::Settings;
use crate::theme;

const GLYPH: &str = "\u{E896}";

/// 設定頁的「更新」區塊
pub fn section(ui: &mut Ui, s: &mut Settings, u: &Updater, out: &mut Vec<Action>) {
    head(ui, tr!("更新"));
    let about = match s.update {
        Mode::Off => tr!("只在你按「立即檢查」時才連線"),
        Mode::Notify => tr!("每天最多檢查一次，有新版時在狀態列提示"),
        Mode::Auto => tr!("每天最多檢查一次，在背景下載並核對，下次啟動時就是新版"),
    };
    let now = Mode::ALL.iter().position(|m| *m == s.update);
    if let Some(k) = choose(ui, "update", tr!("自動檢查更新"), about, &Mode::ALL.map(Mode::name), now) {
        s.update = Mode::ALL[k];
    }

    let title = trf!("目前版本 {}", Version::running());
    let mut about = match u.last_check() {
        Some(t) => trf!("上次檢查：{}", format_date(t)),
        None => tr!("還沒有檢查過").to_owned(),
    };
    if let Some(Ok(m) | Err(m)) = &u.result {
        about = format!("{about}\n{m}");
    }
    let (label, ask) = match &u.phase {
        Phase::Checking => (tr!("正在檢查…"), None),
        Phase::Installing(..) => (tr!("正在更新…"), Some(Ask::Show)),
        Phase::Ready(_) => (tr!("重新啟動…"), Some(Ask::Show)),
        Phase::Idle if u.found.is_some() => (tr!("查看新版…"), Some(Ask::Show)),
        Phase::Idle => (tr!("立即檢查"), Some(Ask::Check)),
    };
    line(ui, &title, &about, text_width(ui, label) + 28.0, |ui| {
        if button(ui, label, u.found.is_some(), ask.is_some())
            && let Some(a) = ask
        {
            out.push(Action::Update(a));
        }
    });
    let page = tr!("前往下載頁");
    line(ui, tr!("更新來源"), "github.com/weiwei54321/rust-explorer", text_width(ui, page) + 28.0, |ui| {
        if button(ui, page, false, true) {
            out.push(Action::Update(Ask::Page));
        }
    });
}

/// 狀態列上右緣在 `right` 的提示；沒有事情時不佔位置。回傳新的右緣。
pub fn badge(ui: &Ui, bar: Rect, right: f32, u: &Updater, out: &mut Vec<Action>) -> f32 {
    let text = match (&u.phase, &u.found) {
        (Phase::Ready(v), _) => trf!("{} 已經準備好，重新啟動後生效", v),
        (Phase::Installing(..), _) => tr!("正在更新…").to_owned(),
        (_, Some(r)) => trf!("有新版 {}", r.version),
        _ => return right,
    };
    let r = Rect::from_min_size(pos2(right - 24.0, bar.top() + 1.0), vec2(24.0, 22.0));
    let resp = icon_button(ui, r, "update", GLYPH, 14.0, true);
    ui.painter().circle_filled(pos2(r.right() - 5.0, r.top() + 5.0), 3.5, theme::c().accent);
    if resp.on_hover_text(text).clicked() {
        out.push(Action::Update(Ask::Show));
    }
    right - 26.0
}

/// 更新視窗
#[derive(Default)]
pub struct View {
    /// 按了「更新並重新啟動」；視窗還開著才會真的重新啟動，免得打斷使用者
    restart: bool,
}

impl View {
    pub fn show(&mut self, ctx: &Context, st: &AppState, out: &mut Vec<Action>) {
        let u = &st.update;
        // 檔案處理到一半不能關閉程式
        let wait = st.ops.is_busy();
        if self.restart && !u.busy() {
            if matches!(u.phase, Phase::Ready(_)) {
                if !wait {
                    self.restart = false;
                    out.push(Action::Update(Ask::Restart));
                }
            } else {
                self.restart = false;
            }
        }
        let title = match (&u.phase, &u.found) {
            (Phase::Ready(v), _) => trf!("{} 已經準備好", v),
            (_, Some(r)) => trf!("有新版 {}", r.version),
            _ => tr!("更新").to_owned(),
        };
        card(ctx, GLYPH, &title, vec2(520.0, 0.0), out, |ui, out| {
            if let Phase::Ready(_) = u.phase {
                ui.label(tr!("重新啟動後就是新版，開著的分頁會留著。也可以先繼續使用，下次啟動時生效。"));
                buttons(ui, |ui| {
                    if button(ui, tr!("立即重新啟動"), true, !wait) {
                        out.push(Action::Update(Ask::Restart));
                    }
                });
                waiting(ui, wait);
                return;
            }
            let Some(r) = &u.found else {
                dim(ui, tr!("已經是最新版"));
                return;
            };
            dim(ui, &trf!("目前版本 {}", Version::running()));
            ui.add_space(4.0);
            let room = (ctx.content_rect().height() - 380.0).clamp(80.0, 300.0);
            egui::Frame::NONE.fill(theme::overlay(8)).corner_radius(6.0).inner_margin(12.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ScrollArea::vertical().max_height(room).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // 純文字，裡面的連結和格式都不處理
                    let text = if r.notes.is_empty() { tr!("這一版沒有附說明。") } else { &r.notes };
                    ui.add(Label::new(text).wrap());
                });
            });
            ui.add_space(4.0);
            match &r.asset {
                None => warn(ui, tr!("認不出這一版的哪個附件是程式，請到下載頁自己下載。")),
                Some(a) => {
                    dim(ui, &format!("{}  ·  {}", a.name, format_size(a.size)));
                    if a.sha256.is_none() {
                        warn(ui, tr!("GitHub 沒有提供這個檔案的 SHA-256，無法核對內容。"));
                    }
                }
            }
            if let Some(Err(m)) = &u.result {
                warn(ui, m);
            }
            if let Phase::Installing(seen, size) = &u.phase {
                bar(ui, progress(seen, *size));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            let idle = !u.busy();
            buttons(ui, |ui| {
                if r.asset.is_some() {
                    let label = if idle { tr!("更新並重新啟動") } else { tr!("正在更新…") };
                    if button(ui, label, true, idle && !wait) {
                        self.restart = true;
                        out.push(Action::Update(Ask::Install));
                    }
                }
                if button(ui, tr!("前往下載頁"), r.asset.is_none(), true) {
                    out.push(Action::Update(Ask::Page));
                }
                if button(ui, tr!("略過這一版"), false, idle) {
                    out.push(Action::Update(Ask::Skip));
                    out.push(Action::CloseTool);
                }
            });
            waiting(ui, wait);
        });
    }
}

fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(8.0);
    ui.horizontal_wrapped(add);
}

fn waiting(ui: &mut Ui, on: bool) {
    if on {
        dim(ui, tr!("檔案處理完才能重新啟動。"));
    }
}

fn warn(ui: &mut Ui, s: &str) {
    ui.add(Label::new(RichText::new(s).color(theme::c().text)).wrap());
}

fn bar(ui: &mut Ui, part: f32) {
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let c = theme::c();
    ui.painter().rect(r, 3.0, theme::overlay(20), Stroke::new(0.0, Color32::TRANSPARENT), StrokeKind::Inside);
    ui.painter().rect_filled(r.with_max_x(r.left() + r.width() * part), 3.0, c.accent);
}
