//! 設定視窗。直接改 `st.settings`，由 app.rs 發現變動後立即套用，所以不需要「確定」。

use eframe::egui::color_picker::{Alpha, color_edit_button_srgba};
use eframe::egui::{
    self, Align, Align2, Color32, ComboBox, Context, CornerRadius, Frame, Galley, Id, Key, Layout, Margin, Modal, Modifiers,
    Popup, PopupCloseBehavior, Rect, Response, ScrollArea, Sense, Shape, Slider, Stroke, StrokeKind, Ui, UiBuilder, Vec2,
    emath::TSTransform, layers::ShapeIdx, scroll_area::ScrollBarVisibility, pos2, vec2,
};
use std::sync::Arc;

use super::tools::{Moved, button, dim, field, icon_button, text_width, thousands};
use super::text_clipped;
use crate::backend::dialog::Pick;
use crate::backend::fonts;
use crate::i18n::{self, Lang};
use crate::look::{ACCENTS, Back, Fit, Look, Mode, Part, SCHEMES, color_text};
use crate::model::*;
use crate::settings::{Density, SIZE_KEEPS, SaverMode, Settings, ZOOMS};
use crate::theme::{self, g};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Look,
    Back,
    Layout,
    Power,
    Language,
    More,
}

impl Page {
    const ALL: [Page; 6] = [Page::Look, Page::Back, Page::Layout, Page::Power, Page::Language, Page::More];
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Page::Look => (g::PALETTE, tr!("外觀")),
            Page::Back => (g::PICTURE, tr!("背景")),
            Page::Layout => (g::LAYOUT, tr!("版面與檔案")),
            Page::Power => (g::LEAF, tr!("省電")),
            Page::Language => (g::GLOBE, tr!("語言")),
            Page::More => (g::GEAR, tr!("進階")),
        }
    }
}

#[derive(Default)]
pub struct View {
    page: Page,
    /// 第一次需要時才讀
    fonts: Option<Vec<(String, String)>>,
    samples: fonts::Samples,
    picker: Picker,
    /// 按了「全部還原」，等使用者再確認一次
    sure: bool,
}

/// 開著的字型清單
#[derive(Default)]
struct Picker {
    open: bool,
    query: String,
    /// 鍵盤停在第幾列
    at: usize,
    scroll: f32,
}

/// 右側控制項的高度
const H: f32 = 32.0;
const PICK_W: f32 = 200.0;

impl View {
    pub fn advanced() -> Self {
        View { page: Page::More, ..Default::default() }
    }

    pub fn power() -> Self {
        View { page: Page::Power, ..Default::default() }
    }

    pub fn show(&mut self, ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
        let screen = ctx.content_rect().size();
        // 視窗很小或放得很大時，四周就不留空
        let room = screen - Vec2::splat(if screen.x < 400.0 { 32.0 } else { 56.0 });
        let size = vec2(860.0, 620.0).min(room);
        let mut close = false;
        let frame = Frame::popup(&ctx.global_style())
            .fill(theme::c().menu)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(14));
        // 遮罩很淡，改了外觀才看得到效果
        let id = Id::unique("settings_window");
        let mut moved = Moved::new(ctx, id);
        let modal = Modal::new(id).area(moved.area()).backdrop_color(Color32::from_black_alpha(36)).frame(frame);
        let r = modal.show(ctx, |ui| {
            ui.set_width(size.x);
            ui.set_height(size.y);
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            close = self.title(ui, size.x, &mut moved);
            let body = ui.available_rect_before_wrap();
            // 視窗很窄時導覽只留圖示
            let nav_w = if size.x < 640.0 { 44.0 } else { 176.0 };
            let nav = body.with_max_x(body.left() + nav_w);
            // 高度不夠時也要按得到最下面的分頁
            let mut side = ui.new_child(UiBuilder::new().max_rect(nav));
            let hidden = ScrollBarVisibility::AlwaysHidden;
            ScrollArea::vertical().id_salt("settings_nav").scroll_bar_visibility(hidden).auto_shrink(false).show(&mut side, |ui| self.nav(ui, nav_w > 100.0));
            let mut page = ui.new_child(UiBuilder::new().max_rect(body.with_min_x(nav.right() + 14.0)));
            ScrollArea::vertical().id_salt(("settings_page", self.page as u8)).auto_shrink(false).show(&mut page, |ui| {
                // 右邊留給捲軸
                ui.set_max_width(ui.available_width() - 12.0);
                match self.page {
                    Page::Look => self.look(ui, &mut st.settings, out),
                    Page::Back => back(ui, st, out),
                    Page::Layout => layout(ui, &mut st.settings, out),
                    Page::Power => power(ui, st),
                    Page::Language => language(ui, &mut st.settings),
                    Page::More => {
                        super::update::section(ui, &mut st.settings, &st.update, out);
                        super::takeover::section(ui, &mut st.takeover, out);
                        sizes(ui, &mut st.settings);
                        head(ui, tr!("主題與資料"));
                        self.more(ui, &mut st.settings, out);
                    }
                }
                ui.add_space(8.0);
            });
        });
        moved.keep(ctx, r.response.rect.size());
        if r.should_close() || close {
            out.push(Action::CloseTool);
        }
    }

    fn title(&self, ui: &mut Ui, w: f32, moved: &mut Moved) -> bool {
        let (r, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
        moved.grab(ui, r);
        let c = theme::c();
        ui.painter().text(pos2(r.left() + 13.0, r.center().y), Align2::CENTER_CENTER, g::GEAR, theme::glyph(16.0), c.accent);
        ui.painter().text(pos2(r.left() + 32.0, r.center().y), Align2::LEFT_CENTER, tr!("設定"), theme::bold(14.0), c.text);
        let x = Rect::from_center_size(pos2(r.right() - 13.0, r.center().y), Vec2::splat(28.0));
        icon_button(ui, x, "settings_close", g::CLOSE, 10.0, true).on_hover_text(tr!("關閉 (Esc)")).clicked()
    }

    fn nav(&mut self, ui: &mut Ui, wide: bool) {
        ui.spacing_mut().item_spacing.y = 2.0;
        for p in Page::ALL {
            let (glyph, label) = p.label();
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
            let on = self.page == p;
            let c = theme::c();
            if on || resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(r, 4.0, theme::overlay(if on { 20 } else { 12 }));
            }
            if on {
                let bar = Rect::from_center_size(pos2(r.left() + 1.5, r.center().y), vec2(3.0, 16.0));
                ui.painter().rect_filled(bar, 1.5, c.accent);
            }
            let x = if wide { r.left() + 22.0 } else { r.center().x };
            ui.painter().text(pos2(x, r.center().y), Align2::CENTER_CENTER, glyph, theme::glyph(16.0), c.text);
            if wide {
                let t = r.with_min_x(r.left() + 42.0).with_max_x(r.right() - 6.0);
                text_clipped(ui, t, Align2::LEFT_CENTER, label, theme::body(), c.text);
            }
            let resp = if wide { resp } else { resp.on_hover_text(label) };
            if resp.clicked() {
                self.page = p;
                self.sure = false;
            }
        }
    }

    // ───────────── 外觀 ─────────────

    fn look(&mut self, ui: &mut Ui, s: &mut Settings, out: &mut Vec<Action>) {
        let modes = [(Mode::Auto, tr!("跟著 Windows")), (Mode::Light, tr!("淺色")), (Mode::Dark, tr!("深色"))];
        let names: Vec<&str> = modes.iter().map(|m| m.1).collect();
        // 配色方案自己決定深淺，選了方案時三個都不算選中
        let now = s.look.scheme().is_none().then(|| modes.iter().position(|m| m.0 == s.look.mode)).flatten();
        if let Some(k) = choose(ui, "mode", tr!("深淺模式"), "", &names, now) {
            s.look.mode = modes[k].0;
            s.look.scheme.clear();
        }

        head(ui, tr!("配色"));
        dim(ui, tr!("選了配色後，下面個別改過的顏色會一起重設。"));
        schemes(ui, &mut s.look);

        head(ui, tr!("強調色"));
        accents(ui, &mut s.look);

        head(ui, tr!("各部位的顏色"));
        let cols = if ui.available_width() > 480.0 { 2 } else { 1 };
        let w = (ui.available_width() - 8.0 * (cols - 1) as f32) / cols as f32;
        for pair in Part::ALL[1..].chunks(cols) {
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
            for (i, p) in pair.iter().enumerate() {
                let at = Rect::from_min_size(r.min + vec2(i as f32 * (w + 8.0), 0.0), vec2(w, r.height()));
                part_color(ui, at, *p, &mut s.look);
            }
        }

        head(ui, tr!("文字與大小"));
        let list = self.fonts.get_or_insert_with(fonts::installed);
        let shown = match list.iter().find(|(_, f)| f.eq_ignore_ascii_case(&s.font)) {
            _ if s.font.is_empty() => tr!("系統預設").to_owned(),
            Some((n, _)) => n.clone(),
            None => s.font.rsplit(['\\', '/']).next().unwrap_or_default().to_owned(),
        };
        let pick_w = text_width(ui, tr!("選擇檔案…")) + 28.0;
        // 太窄時按鈕放到下一列
        let fits = ui.available_width() - 24.0 >= PICK_W + 8.0 + pick_w;
        let mut pick = |ui: &mut Ui| {
            if button(ui, tr!("選擇檔案…"), false, true) {
                out.push(Action::Pick(Pick::Font));
            }
        };
        let w = if fits { PICK_W + 8.0 + pick_w } else { PICK_W };
        line(ui, tr!("字型"), tr!("缺少的字會用原本的字型補上"), w, |ui| {
            font_combo(ui, &shown, list, &mut self.picker, &mut self.samples, &mut s.font);
            if fits {
                pick(ui);
            }
        });
        if !fits {
            line(ui, "", "", pick_w, pick);
        }
        font_preview(ui, &s.font, &mut self.samples);
        self.samples.end_frame(ui.ctx());
        line(ui, tr!("介面大小"), tr!("也可以按 Ctrl 加 + 或 −"), PICK_W, |ui| {
            combo(ui, "zoom", &format!("{}%", s.zoom), PICK_W, |ui| {
                for z in ZOOMS {
                    if ui.selectable_label(s.zoom == z, format!("{z}%")).clicked() {
                        s.zoom = z;
                    }
                }
            });
        });
        let now = Density::ALL.iter().position(|d| *d == s.density);
        if let Some(k) = choose(ui, "density", tr!("清單列高"), "", &Density::ALL.map(Density::name), now) {
            s.density = Density::ALL[k];
        }
    }

    // ───────────── 進階 ─────────────

    fn more(&mut self, ui: &mut Ui, s: &mut Settings, out: &mut Vec<Action>) {
        let mut act = |ui: &mut Ui, title: &str, about: &str, label: &str, a: Action| {
            line(ui, title, about, text_width(ui, label) + 28.0, |ui| {
                if button(ui, label, false, true) {
                    out.push(a);
                }
            });
        };
        let about = tr!("把配色和背景存成檔案，可以備份或分享；背景的圖片和影片只記位置，不包含檔案本身");
        act(ui, tr!("匯出主題"), about, tr!("匯出…"), Action::Pick(Pick::SaveTheme));
        act(ui, tr!("匯入主題"), tr!("會取代目前的配色和背景"), tr!("匯入…"), Action::Pick(Pick::Theme));
        act(ui, tr!("設定資料夾"), tr!("設定檔、檢視記錄和自訂插件都放在這裡"), tr!("開啟"), Action::OpenDataFolder);

        head(ui, tr!("還原##設定"));
        let label = tr!("還原##設定");
        let same = s.look == Look::default();
        line(ui, tr!("還原外觀"), tr!("配色、個別顏色和背景改回預設"), text_width(ui, label) + 28.0, |ui| {
            if button(ui, label, false, !same) {
                s.look = Look::default();
            }
        });
        let (yes, no) = (tr!("確定還原"), tr!("取消"));
        let w = if self.sure { text_width(ui, yes) + text_width(ui, no) + 56.0 + 8.0 } else { text_width(ui, label) + 28.0 };
        line(ui, tr!("還原全部設定"), tr!("插件的開關、視窗位置、開著的分頁、「取代檔案總管」和自動啟動不受影響"), w, |ui| {
            if !self.sure {
                self.sure = button(ui, label, false, true);
                return;
            }
            if button(ui, yes, true, true) {
                let old = std::mem::take(s);
                *s = Settings { window: old.window, plugins: old.plugins, tabs: old.tabs, active_tab: old.active_tab, ..Settings::default() };
                self.sure = false;
            }
            if button(ui, no, false, true) {
                self.sure = false;
            }
        });
    }
}

fn schemes(ui: &mut Ui, look: &mut Look) {
    const GAP: f32 = 8.0;
    let avail = ui.available_width();
    let cols = ((avail + GAP) / (112.0 + GAP)).floor().max(2.0) as usize;
    let w = (avail - GAP * (cols - 1) as f32) / cols as f32;
    // 第一格是原本的配色
    let n = SCHEMES.len() + 1;
    let (area, _) = ui.allocate_exact_size(vec2(avail, n.div_ceil(cols) as f32 * (72.0 + GAP) - GAP), Sense::hover());
    let c = theme::c();
    for i in 0..n {
        let at = vec2((i % cols) as f32 * (w + GAP), (i / cols) as f32 * (72.0 + GAP));
        let r = Rect::from_min_size(area.min + at, vec2(w, 72.0));
        let s = i.checked_sub(1).map(|k| &SCHEMES[k]);
        let (id, name) = s.map_or(("", tr!("原本的配色")), |s| (s.id, i18n::tr(s.name)));
        let resp = ui.interact(r, Id::unique("scheme").with(i), Sense::click());
        let on = look.scheme == id;
        let top = r.with_max_y(r.bottom() - 24.0);
        let p = ui.painter();
        match s {
            Some(s) => {
                p.rect_filled(top, 6.0, s.bg);
                p.text(pos2(top.left() + 12.0, top.center().y), Align2::LEFT_CENTER, "Aa", theme::bold(15.0), s.text);
                p.circle_filled(pos2(top.right() - 18.0, top.center().y), 7.0, s.accent);
            }
            None => {
                // 一半深一半淺：會跟著上面的深淺模式
                let left = top.with_max_x(top.center().x);
                p.rect_filled(left, CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 }, Color32::from_gray(0x19));
                p.rect_filled(top.with_min_x(left.right()), CornerRadius { ne: 6, se: 6, nw: 0, sw: 0 }, Color32::WHITE);
                p.text(left.center(), Align2::CENTER_CENTER, "Aa", theme::bold(15.0), Color32::WHITE);
                let right = pos2(top.right() - top.width() / 4.0, top.center().y);
                p.text(right, Align2::CENTER_CENTER, "Aa", theme::bold(15.0), Color32::BLACK);
            }
        }
        let edge = if on { Stroke::new(2.0, c.accent) } else if resp.hovered() { Stroke::new(1.0, c.text_dim) } else { Stroke::new(1.0, c.menu_line) };
        p.rect_stroke(top, 6.0, edge, StrokeKind::Outside);
        let label = r.with_min_y(top.bottom() + 4.0);
        text_clipped(ui, label, Align2::CENTER_CENTER, name, theme::small(), if on { c.text } else { c.text_dim });
        if resp.on_hover_text(name).clicked() {
            look.scheme = id.into();
            look.colors = Default::default();
        }
    }
}

fn accents(ui: &mut Ui, look: &mut Look) {
    let now = look.color(Part::Accent);
    let c = theme::c();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        for a in ACCENTS {
            let (r, resp) = ui.allocate_exact_size(Vec2::splat(H), Sense::click());
            ui.painter().circle_filled(r.center(), 12.0, a);
            if now == Some(a) {
                ui.painter().text(r.center(), Align2::CENTER_CENTER, g::CHECK, theme::glyph(11.0), theme::text_on(a));
                ui.painter().circle_stroke(r.center(), 15.0, Stroke::new(2.0, c.accent));
            } else if resp.hovered() || resp.has_focus() {
                ui.painter().circle_stroke(r.center(), 15.0, Stroke::new(1.0, c.text_dim));
            }
            if resp.on_hover_text(color_text(a)).clicked() {
                look.colors[Part::Accent as usize] = Some(a);
            }
        }
        // 色塊包在 scope 裡，不會自己換行
        if ui.available_size_before_wrap().x < 44.0 {
            ui.end_row();
        }
        color(ui, now.unwrap_or(c.accent), |v| look.colors[Part::Accent as usize] = Some(v)).on_hover_text(tr!("自訂顏色"));
        if button(ui, tr!("預設"), false, now.is_some()) {
            look.colors[Part::Accent as usize] = None;
        }
    });
}

/// 目前實際看到的顏色；使用背景時是半透明的，要還原才能拿來改。
fn seen(p: Part) -> Color32 {
    let c = theme::c();
    let v = match p {
        Part::Accent => c.accent,
        Part::Text => c.text,
        Part::Content => c.content,
        Part::Sidebar => c.sidebar,
        Part::Titlebar => c.titlebar,
        Part::Navbar => c.navbar,
        Part::Status => c.status,
        Part::Menu => c.menu,
        Part::Selected => c.selected,
    };
    // 完全透明時還原不出顏色
    if v.a() == 0 { c.base } else { v.to_opaque() }
}

fn part_color(ui: &mut Ui, r: Rect, p: Part, look: &mut Look) {
    ui.painter().rect_filled(r, 6.0, theme::overlay(8));
    let own = look.color(p);
    let undo = Rect::from_center_size(pos2(r.right() - 22.0, r.center().y), Vec2::splat(28.0));
    if own.is_some() && icon_button(ui, undo, p.id(), g::UNDO, 12.0, true).on_hover_text(tr!("改回預設")).clicked() {
        look.colors[p as usize] = None;
    }
    let at = Rect::from_center_size(pos2(r.right() - 62.0, r.center().y), vec2(44.0, 24.0));
    let mut u = ui.new_child(UiBuilder::new().id_salt(("part", p.id())).max_rect(at).layout(Layout::left_to_right(Align::Center)));
    color(&mut u, own.unwrap_or_else(|| seen(p)), |v| look.colors[p as usize] = Some(v)).on_hover_text(p.name());
    let t = r.with_min_x(r.left() + 12.0).with_max_x(at.left() - 8.0);
    text_clipped(ui, t, Align2::LEFT_CENTER, p.name(), theme::body(), theme::c().text);
}

// ───────────── 字型 ─────────────

/// 清單每列的高度
const FONT_H: f32 = 44.0;

fn sample_key(ui: &Ui, file: &str, name: &str, width: f32) -> fonts::Key {
    let scale = (ui.ctx().pixels_per_point() * 1000.0).round() as u32;
    fonts::Key { file: file.to_owned(), name: name.to_owned(), width: width as u32, color: theme::c().text, scale, lang: i18n::current() }
}

/// 對齊實體像素畫出來；太高的縮小。
fn paint_sample(ui: &Ui, r: Rect, s: &fonts::Sample) {
    let ppp = ui.ctx().pixels_per_point();
    let size = s.image.resolution_vec2() / ppp;
    let size = size * (r.height() / size.y).min(1.0);
    let at = pos2(r.left(), r.center().y - size.y / 2.0);
    let at = pos2((at.x * ppp).round() / ppp, (at.y * ppp).round() / ppp);
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    ui.painter().image(s.image.id(), Rect::from_min_size(at, size), uv, Color32::WHITE);
}

/// 可以搜尋的字型清單，每一列用那個字型自己畫。只畫看得見的列。
fn font_combo(ui: &mut Ui, shown: &str, list: &[(String, String)], p: &mut Picker, samples: &mut fonts::Samples, font: &mut String) {
    let (r, resp) = ui.allocate_exact_size(vec2(PICK_W.min(ui.available_width()), H), Sense::click());
    let c = theme::c();
    let hot = resp.hovered() || resp.has_focus() || p.open;
    ui.painter().rect_filled(r, 4.0, if hot { c.pill_hover } else { c.pill });
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, c.menu_line), StrokeKind::Inside);
    text_clipped(ui, r.shrink2(vec2(8.0, 0.0)).with_max_x(r.right() - 26.0), Align2::LEFT_CENTER, shown, theme::body(), c.text);
    ui.painter().text(pos2(r.right() - 15.0, r.center().y), Align2::CENTER_CENTER, g::CHEVRON_DOWN, theme::glyph(10.0), c.text);

    let screen = ui.ctx().content_rect();
    let w = 560.0_f32.min(screen.width() - 40.0);
    let room = (r.top() - screen.top()).max(screen.bottom() - r.bottom());
    let h = (room - 84.0).clamp(FONT_H * 2.0, FONT_H * 8.0);
    let popup = Popup::from_toggle_button_response(&resp).close_behavior(PopupCloseBehavior::CloseOnClickOutside).width(w);
    let was = std::mem::replace(&mut p.open, popup.is_open());
    let first = p.open && !was;
    popup.show(|ui| {
        ui.set_width(w);
        ui.spacing_mut().item_spacing.y = 6.0;
        if first {
            p.query.clear();
        }
        // 上下鍵與 Enter 要在輸入框拿走以前先收下
        let hit = |k| ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, k));
        let page = (h / FONT_H) as usize - 1;
        let down = hit(Key::ArrowDown) + hit(Key::PageDown) * page;
        let up = hit(Key::ArrowUp) + hit(Key::PageUp) * page;
        let enter = hit(Key::Enter) > 0;
        // 輸入框會要求捲到游標處；包一層才不會捲到後面的設定頁
        let edit = ScrollArea::vertical()
            .id_salt("find")
            .max_height(H)
            .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| field(ui, "fonts", &mut p.query, w, H, tr!("搜尋字型")))
            .inner;
        if first {
            edit.request_focus();
        }

        let query = p.query.trim().to_lowercase();
        let all = std::iter::once((tr!("系統預設"), "")).chain(list.iter().map(|(n, f)| (n.as_str(), f.as_str())));
        let found: Vec<(&str, &str)> = all.filter(|(n, _)| query.is_empty() || n.to_lowercase().contains(&query)).collect();
        if found.is_empty() {
            ui.allocate_ui(vec2(w, h), |ui| {
                ui.set_min_height(h);
                dim(ui, tr!("沒有符合的字型"));
            });
            return;
        }
        let old = p.at;
        if first {
            p.at = found.iter().position(|(_, f)| f.eq_ignore_ascii_case(font)).unwrap_or(0);
            p.scroll = p.at as f32 * FONT_H - (h - FONT_H) / 2.0;
        } else if edit.changed() {
            (p.at, p.scroll) = (0, 0.0);
        }
        p.at = (p.at + down).saturating_sub(up).min(found.len() - 1);
        let mut area = ScrollArea::vertical().id_salt("fonts").max_height(h).auto_shrink(false);
        if first || edit.changed() || old != p.at {
            let y = p.at as f32 * FONT_H;
            p.scroll = p.scroll.clamp((y + FONT_H - h).max(0.0), y);
            area = area.vertical_scroll_offset(p.scroll);
        }
        let mut chosen = enter.then_some(p.at);
        ui.spacing_mut().item_spacing.y = 0.0;
        let out = area.show_rows(ui, FONT_H, found.len(), |ui, rows| {
            for i in rows {
                let (name, file) = found[i];
                let on = file.eq_ignore_ascii_case(font);
                let (clicked, usable) = font_row(ui, name, file, on, i == p.at, samples);
                if clicked {
                    chosen = Some(i);
                }
                // 畫不出來的字型選了只會讓介面缺字
                chosen = chosen.filter(|k| *k != i || usable);
            }
        });
        p.scroll = out.state.clamped_offset().y;
        if let Some(i) = chosen {
            *font = found[i].1.to_owned();
            ui.close();
        }
    });
}

/// 左邊是字型自己畫的範例與名稱，右邊是介面字型寫的名稱，符號字型才認得出來。回傳（按了沒, 能不能用）。
fn font_row(ui: &mut Ui, name: &str, file: &str, on: bool, at: bool, samples: &mut fonts::Samples) -> (bool, bool) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), FONT_H), Sense::click());
    // 清單會多排一兩列，露不出來的不必畫
    if !ui.is_rect_visible(r) {
        return (resp.clicked(), true);
    }
    let mut usable = true;
    let c = theme::c();
    let r = r.with_max_x(r.right() - 10.0);
    if on || at || resp.hovered() {
        ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), 4.0, theme::overlay(if at { 24 } else { 12 }));
    }
    if on {
        ui.painter().rect_filled(Rect::from_center_size(pos2(r.left() + 1.5, r.center().y), vec2(3.0, 18.0)), 1.5, c.accent);
    }
    let split = r.left() + r.width() * 0.6;
    let left = Rect::from_min_max(pos2(r.left() + 12.0, r.top() + 5.0), pos2(split - 12.0, r.bottom() - 5.0));
    let mut right = Rect::from_min_max(pos2(split, r.top()), pos2(r.right() - 8.0, r.bottom()));
    if file.is_empty() {
        text_clipped(ui, left, Align2::LEFT_CENTER, &fonts::row_text(i18n::current(), name), egui::FontId::proportional(18.0), c.text);
    } else {
        let note = match samples.ask(sample_key(ui, file, name, left.width())) {
            None => "",
            Some(None) => {
                usable = false;
                tr!("無法預覽")
            }
            Some(Some(s)) => {
                paint_sample(ui, left, s);
                // 譯文寫的是該語言需要的文字，和 `fonts::needs` 一致
                if s.native { "" } else { tr!("沒有中文字") }
            }
        };
        if !note.is_empty() {
            let below = right.with_min_y(right.center().y + 1.0);
            text_clipped(ui, below, Align2::LEFT_TOP, note, theme::small(), c.text_dim);
            right.max.y = right.center().y + 1.0;
            text_clipped(ui, right, Align2::LEFT_BOTTOM, name, theme::body(), c.text);
            return (resp.clicked(), usable);
        }
    }
    text_clipped(ui, right, Align2::LEFT_CENTER, name, theme::body(), c.text);
    (resp.clicked(), usable)
}

/// 選好的字型實際看起來的樣子。
fn font_preview(ui: &mut Ui, file: &str, samples: &mut fonts::Samples) {
    let c = theme::c();
    let w = ui.available_width();
    // 寬度取整，拖視窗大小時才不會每個像素重畫一次
    let inner = ((w - 24.0) / 40.0).floor() * 40.0;
    let frame = |ui: &mut Ui, h: f32| {
        let (r, _) = ui.allocate_exact_size(vec2(w, h + 24.0), Sense::hover());
        ui.painter().rect_filled(r, 6.0, theme::overlay(8));
        r.shrink(12.0)
    };
    if file.is_empty() {
        let lines: Vec<_> = fonts::lines(i18n::current())
            .iter()
            .map(|(size, s)| ui.painter().layout((*s).to_owned(), egui::FontId::proportional(*size), c.text, inner))
            .collect();
        let r = frame(ui, lines.iter().map(|l| l.size().y + 5.0).sum());
        let mut at = r.min;
        for l in lines {
            let h = l.size().y + 5.0;
            ui.painter().galley(at, l, c.text);
            at.y += h;
        }
        return;
    }
    match samples.ask(sample_key(ui, file, "", inner)) {
        Some(Some(s)) => {
            let h = s.image.resolution_vec2().y / ui.ctx().pixels_per_point();
            let note = if s.native { 0.0 } else { 22.0 };
            let r = frame(ui, h.max(90.0 - note) + note);
            paint_sample(ui, Rect::from_min_size(r.min, vec2(r.width(), h)), s);
            if !s.native {
                text_clipped(ui, r, Align2::LEFT_BOTTOM, tr!("沒有中文字，會用原本的字型補上"), theme::small(), c.text_dim);
            }
        }
        other => {
            let r = frame(ui, 90.0);
            if other.is_some() {
                text_clipped(ui, r, Align2::LEFT_CENTER, tr!("無法預覽"), theme::body(), c.text_dim);
            }
        }
    }
}

// ───────────── 背景 ─────────────

fn back(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    preview(ui, st);
    ui.add_space(6.0);
    let failed = st.backdrop.failed;
    let look = &mut st.settings.look;
    let kinds = [(Back::None, tr!("無")), (Back::Gradient, tr!("漸層")), (Back::Image, tr!("圖片##背景")), (Back::Video, tr!("影片##背景"))];
    let now = kinds.iter().position(|k| k.0 == look.back);
    if let Some(k) = choose(ui, "back", tr!("背景"), "", &kinds.map(|k| k.1), now) {
        look.back = kinds[k].0;
        match look.back {
            Back::Image if look.image.is_empty() => out.push(Action::Pick(Pick::Background)),
            Back::Video if look.video.is_empty() => out.push(Action::Pick(Pick::Video)),
            _ => {}
        }
    }
    match look.back {
        Back::None => return,
        Back::Gradient => {
            line(ui, tr!("漸層的顏色"), "", 44.0 * 2.0 + 8.0 + 8.0 + H, |ui| {
                color(ui, look.from, |v| look.from = v).on_hover_text(tr!("起點"));
                color(ui, look.to, |v| look.to = v).on_hover_text(tr!("終點"));
                let (r, _) = ui.allocate_exact_size(Vec2::splat(H), Sense::hover());
                if icon_button(ui, r, "swap", g::REFRESH, 12.0, true).on_hover_text(tr!("兩色對調")).clicked() {
                    std::mem::swap(&mut look.from, &mut look.to);
                }
            });
            slide(ui, tr!("方向"), "", &mut look.angle, 0..=359, "°");
        }
        Back::Image => {
            let about = if look.image.is_empty() {
                tr!("還沒有選圖片；也可以用 GIF 動畫").to_owned()
            } else if failed {
                trf!("讀不到這張圖片，可能已經移走或格式不支援：{}", look.image)
            } else {
                trf!("{}\n也可以用 GIF 動畫", look.image)
            };
            source(ui, tr!("圖片##背景"), &about, tr!("選擇圖片…"), look.image.is_empty(), Pick::Background, out);
        }
        Back::Video => {
            let about = if look.video.is_empty() {
                tr!("還沒有選影片").to_owned()
            } else if failed {
                trf!("無法開啟這部影片，可能是檔案損壞，或電腦沒有對應的解碼器：{}", look.video)
            } else {
                look.video.clone()
            };
            source(ui, tr!("影片##背景"), &about, tr!("選擇影片…"), look.video.is_empty(), Pick::Video, out);
        }
    }
    if matches!(look.back, Back::Image | Back::Video) {
        let now = Fit::ALL.iter().position(|f| *f == look.fit);
        if let Some(k) = choose(ui, "fit", tr!("擺放方式"), "", &Fit::ALL.map(Fit::name), now) {
            look.fit = Fit::ALL[k];
        }
        slide(ui, tr!("模糊"), "", &mut look.blur, 0..=100, "%");
        toggle(ui, tr!("播放動畫"), tr!("影片和 GIF 會循環播放，固定靜音，會多用一些電力；關掉只顯示第一格"), &mut look.animate);
        if look.animate {
            toggle(ui, tr!("視窗不在前景時暫停"), tr!("切到其他程式時停住，比較省電"), &mut look.rest);
        }
    }
    slide(ui, tr!("介面遮蓋程度"), tr!("越低背景越清楚，越高文字越好讀"), &mut look.cover, 0..=100, "%");
    let k = choose(ui, "whole", tr!("顯示範圍"), "", &[tr!("整個視窗"), tr!("只有檔案區")], Some(usize::from(!look.whole)));
    if let Some(k) = k {
        look.whole = k == 0;
    }
}

fn source(ui: &mut Ui, title: &str, about: &str, label: &str, first: bool, what: Pick, out: &mut Vec<Action>) {
    line(ui, title, about, text_width(ui, label) + 28.0, |ui| {
        if button(ui, label, first, true) {
            out.push(Action::Pick(what));
        }
    });
}

/// 縮小的視窗，用的是和真正視窗一樣的顏色與背景。
fn preview(ui: &mut Ui, st: &mut AppState) {
    // 外框畫在外面，貼齊頂端會被捲動區裁掉
    ui.add_space(2.0);
    let screen = ui.ctx().content_rect().size();
    let h = 132.0;
    let size = vec2((h * screen.x / screen.y.max(1.0)).clamp(120.0, ui.available_width()), h);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let r = Rect::from_center_size(r.center(), size);
    let c = theme::c();
    let top = r.with_max_y(r.top() + 20.0);
    let side = Rect::from_min_max(pos2(r.left(), top.bottom()), pos2(r.left() + r.width() * 0.22, r.bottom()));
    let main = Rect::from_min_max(side.right_top(), r.max);
    ui.painter().rect_filled(r, 0.0, c.base);
    let hold = st.saves(|s| s.still);
    let look = &st.settings.look;
    if look.back != Back::None {
        shrunk(ui, if look.whole { r } else { main }, r.height() / screen.y.max(1.0), |ui, r| st.backdrop.paint(ui, r, look, hold));
    }
    let p = ui.painter();
    p.rect_filled(top, 0.0, c.navbar);
    p.rect_filled(side, 0.0, c.sidebar);
    p.rect_filled(main, 0.0, c.content);
    let bar = |x: f32, y: f32, w: f32, color: Color32| _ = p.rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, 4.0)), 2.0, color);
    bar(r.left() + 10.0, top.center().y - 2.0, r.width() * 0.4, c.text_dim);
    for i in 0..6 {
        let y = side.top() + 10.0 + i as f32 * 16.0;
        bar(side.left() + 8.0, y, side.width() - 20.0, c.text_dim);
        if i == 1 {
            p.rect_filled(Rect::from_min_max(pos2(main.left() + 6.0, y - 5.0), pos2(main.right() - 6.0, y + 9.0)), 3.0, c.selected);
        }
        bar(main.left() + 14.0, y, main.width() * 0.35, c.text);
        bar(main.left() + main.width() * 0.6, y, main.width() * 0.25, c.text_dim);
    }
    p.rect_stroke(r, 0.0, Stroke::new(1.0, c.menu_line), StrokeKind::Outside);
}

/// 照視窗原本的大小畫，再縮進 `r`；並排與置中的比例才會跟視窗一樣。
fn shrunk(ui: &Ui, r: Rect, k: f32, paint: impl FnOnce(&Ui, Rect)) {
    let next = || ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx().0);
    let start = next();
    paint(ui, Rect::from_min_size(r.min, r.size() / k));
    let end = next();
    let to = TSTransform::new(r.min.to_vec2() * (1.0 - k), k);
    let clip = r.intersect(ui.clip_rect());
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        let shapes: Vec<Shape> = list.all_entries().skip(start).map(|s| s.shape.clone()).collect();
        for (i, mut shape) in (start..end).zip(shapes) {
            shape.transform(to);
            list.set(ShapeIdx(i), clip, shape);
        }
    });
}

// ───────────── 版面與檔案 ─────────────

fn layout(ui: &mut Ui, s: &mut Settings, out: &mut Vec<Action>) {
    head(ui, tr!("版面"));
    toggle(ui, tr!("側邊欄"), "", &mut s.sidebar);
    toggle(ui, tr!("工具列"), tr!("網址列下面的新增、剪下、排序、檢視那一排"), &mut s.toolbar);
    toggle(ui, tr!("詳細資料窗格"), "Alt+P", &mut s.details_pane);

    head(ui, tr!("檔案清單"));
    let views = ViewMode::ALL;
    line(ui, tr!("預設檢視"), tr!("沒有個別調整過的資料夾都用這個"), PICK_W, |ui| {
        combo(ui, "view", s.folder_view.label(), PICK_W, |ui| {
            for v in views {
                if ui.selectable_label(s.folder_view == v, v.label()).clicked() {
                    s.folder_view = v;
                }
            }
        });
    });
    toggle(ui, tr!("按一下就開啟"), tr!("不必按兩下；要選取時按住 Ctrl 或拖曳框選"), &mut s.single_click);
    toggle(ui, tr!("顯示隱藏的項目"), "", &mut s.show_hidden);
    toggle(ui, tr!("顯示副檔名"), "", &mut s.show_extensions);
    toggle(ui, tr!("顯示項目核取方塊"), "", &mut s.checkboxes);
    let k = choose(ui, "date", tr!("日期格式"), "", &[tr!("跟著語言"), "2026-12-25 19:38"], Some(usize::from(s.iso_date)));
    if let Some(k) = k {
        s.iso_date = k == 1;
    }

    head(ui, tr!("啟動與新分頁"));
    let known = [("", Location::Home), ("::pc", Location::ThisPc), ("::gallery", Location::Gallery)];
    let folder = !known.iter().any(|(t, _)| *t == s.start);
    let shown = match known.iter().find(|(t, _)| *t == s.start) {
        Some((_, l)) => l.title(),
        // 每個 frame 都會執行，不可以為了名稱去碰磁碟
        None => s.start.clone(),
    };
    line(ui, tr!("起始位置"), tr!("開啟程式或新增分頁時顯示"), PICK_W, |ui| {
        combo(ui, "start", &shown, PICK_W, |ui| {
            for (t, l) in &known {
                if ui.selectable_label(s.start == *t, l.title()).clicked() {
                    s.start = (*t).into();
                }
            }
            if ui.selectable_label(folder, tr!("選擇資料夾…")).clicked() {
                out.push(Action::Pick(Pick::StartFolder));
            }
        });
    });
}

// ───────────── 資料夾大小 ─────────────

/// 資料夾大小插件最多存幾個資料夾
fn sizes(ui: &mut Ui, s: &mut Settings) {
    head(ui, tr!("資料夾大小"));
    let names = SIZE_KEEPS.map(|n| thousands(n as u64));
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let about = tr!("算好的大小會存起來，重開程式時先顯示；記越多，佔的記憶體和硬碟空間越多");
    let now = SIZE_KEEPS.iter().position(|n| *n == s.size_keep);
    if let Some(k) = choose(ui, "size_keep", tr!("最多記住幾個資料夾"), about, &names, now) {
        s.size_keep = SIZE_KEEPS[k];
    }
}

// ───────────── 省電 ─────────────

fn power(ui: &mut Ui, st: &mut AppState) {
    let now = match st.power {
        p if p.saver => tr!("Windows 的省電模式開著"),
        p if p.battery => tr!("正在使用電池"),
        _ => tr!("接著電源"),
    };
    let state = if st.saving { trf!("{}，正在省電", now) } else { trf!("{}，沒有省電", now) };
    let s = &mut st.settings.saver;
    let modes = SaverMode::ALL;
    let k = choose(ui, "saver", tr!("省電模式"), &state, &modes.map(SaverMode::name), modes.iter().position(|m| *m == s.mode));
    if let Some(k) = k {
        s.mode = modes[k];
    }
    dim(ui, tr!("「使用電池時」也包括 Windows 開啟省電模式的時候，接上電源並關掉 Windows 的省電模式就會恢復。"));

    head(ui, tr!("省電時"));
    toggle(ui, tr!("背景停在目前這一格"), tr!("GIF 和影片背景先不播放"), &mut s.still);
    toggle(ui, tr!("關閉介面動畫"), tr!("選單、提示不淡入淡出，捲動到某個項目時直接跳過去"), &mut s.calm);
    toggle(ui, tr!("每秒最多畫 30 次"), tr!("捲動、拖曳和動畫時少畫一些，反應會稍微慢一點"), &mut s.cap);
    toggle(ui, tr!("暫停插件的定時執行"), tr!("每隔幾分鐘執行的插件先停下，不省電時補跑一次"), &mut s.timers);
    toggle(ui, tr!("不重新計算資料夾大小"), tr!("已經算好的照樣顯示，不會為了更新而讀取所有子資料夾"), &mut s.sizes);
}

// ───────────── 語言 ─────────────

fn language(ui: &mut Ui, s: &mut Settings) {
    let system = trf!("跟著 Windows（{}）", i18n::system().name());
    let mut all: Vec<(Option<Lang>, &str)> = vec![(None, &system)];
    all.extend(Lang::ALL.map(|l| (Some(l), l.name())));
    for (l, name) in all {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
        let on = s.lang == l;
        let c = theme::c();
        ui.painter().rect_filled(r, 6.0, theme::overlay(if on || resp.hovered() { 16 } else { 8 }));
        let dot = pos2(r.left() + 22.0, r.center().y);
        if on {
            ui.painter().circle_filled(dot, 8.0, c.accent);
            ui.painter().circle_filled(dot, 3.5, c.on_accent);
        } else {
            ui.painter().circle_stroke(dot, 7.5, Stroke::new(1.0, c.text_dim));
        }
        text_clipped(ui, r.with_min_x(r.left() + 44.0).with_max_x(r.right() - 10.0), Align2::LEFT_CENTER, name, theme::body(), c.text);
        if resp.clicked() {
            s.lang = l;
        }
    }
    ui.add_space(4.0);
    dim(ui, tr!("檔案類型的說明和右鍵選單的「顯示更多選項」由 Windows 提供，仍會是系統的語言。"));
}

// ───────────── 共用元件 ─────────────

pub(super) fn head(ui: &mut Ui, s: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(s).font(theme::bold(12.0)));
}

/// 一列設定：左邊說明，右邊寬 `w` 的控制項；放不下時控制項移到下一行。
pub(super) fn line(ui: &mut Ui, title: &str, about: &str, w: f32, control: impl FnOnce(&mut Ui)) {
    card(ui, title, about, w, Sense::hover(), |ui, at| {
        let b = UiBuilder::new().id_salt(title).max_rect(at).layout(Layout::left_to_right(Align::Center));
        control(&mut ui.new_child(b));
    });
}

fn card(ui: &mut Ui, title: &str, about: &str, w: f32, sense: Sense, control: impl FnOnce(&mut Ui, Rect)) -> Response {
    let c = theme::c();
    let inner = ui.available_width() - 24.0;
    let w = w.min(inner);
    let below = w + 16.0 + 130.0 > inner;
    let tw = if below { inner } else { inner - w - 16.0 };
    let text = |ui: &Ui, s: &str, font, color| -> Arc<Galley> { ui.painter().layout(s.to_owned(), font, color, tw) };
    let t = text(ui, title, theme::body(), c.text);
    let a = (!about.is_empty()).then(|| text(ui, about, theme::small(), c.text_dim));
    let th = t.size().y + a.as_ref().map_or(0.0, |a| a.size().y + 2.0);
    let h = if below { th + 8.0 + H } else { th.max(H) } + 16.0;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
    let hot = resp.sense.senses_click() && (resp.hovered() || resp.has_focus());
    ui.painter().rect_filled(r, 6.0, theme::overlay(if hot { 14 } else { 8 }));
    let mut at = pos2(r.left() + 12.0, if below { r.top() + 8.0 } else { r.center().y - th / 2.0 });
    let step = t.size().y + 2.0;
    ui.painter().galley(at, t, c.text);
    if let Some(a) = a {
        at.y += step;
        ui.painter().galley(at, a, c.text_dim);
    }
    let y = if below { r.bottom() - 8.0 - H / 2.0 } else { r.center().y };
    let x = if below { r.left() + 12.0 } else { r.right() - 12.0 - w };
    control(ui, Rect::from_min_size(pos2(x, y - H / 2.0), vec2(w, H)));
    resp
}

pub(super) fn toggle(ui: &mut Ui, title: &str, about: &str, on: &mut bool) {
    let now = *on;
    // 開關很小，放不下的情況不會發生，所以整列都可以按
    let resp = card(ui, title, about, 40.0, Sense::click(), |ui, at| {
        let c = theme::c();
        let r = Rect::from_center_size(at.center(), vec2(40.0, 20.0));
        if now {
            ui.painter().rect_filled(r, 10.0, c.accent);
            ui.painter().circle_filled(pos2(r.right() - 10.0, r.center().y), 6.0, c.on_accent);
        } else {
            ui.painter().rect_stroke(r, 10.0, Stroke::new(1.0, c.text_dim), StrokeKind::Inside);
            ui.painter().circle_filled(pos2(r.left() + 10.0, r.center().y), 5.0, c.text_dim);
        }
    });
    if resp.clicked() {
        *on = !now;
    }
}

/// 並排的選項；太寬時改成下拉選單。回傳剛選的那一個。
pub(super) fn choose(ui: &mut Ui, id: &str, title: &str, about: &str, options: &[&str], now: Option<usize>) -> Option<usize> {
    let widths: Vec<f32> = options.iter().map(|o| text_width(ui, o).ceil() + 24.0).collect();
    let w: f32 = widths.iter().sum();
    let mut picked = None;
    if w > ui.available_width() - 24.0 {
        line(ui, title, about, PICK_W, |ui| {
            combo(ui, id, now.map_or("", |k| options[k]), PICK_W, |ui| {
                for (k, o) in options.iter().enumerate() {
                    if ui.selectable_label(now == Some(k), *o).clicked() {
                        picked = Some(k);
                    }
                }
            });
        });
        return picked;
    }
    line(ui, title, about, w, |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let c = theme::c();
        let all = ui.max_rect();
        ui.painter().rect_filled(all, 5.0, c.pill);
        ui.painter().rect_stroke(all, 5.0, Stroke::new(1.0, c.menu_line), StrokeKind::Inside);
        for (k, (o, w)) in options.iter().zip(widths).enumerate() {
            let (r, resp) = ui.allocate_exact_size(vec2(w, H), Sense::click());
            let on = now == Some(k);
            if on {
                ui.painter().rect_filled(r.shrink(3.0), 3.0, c.accent);
            } else if resp.hovered() || resp.has_focus() {
                ui.painter().rect_filled(r.shrink(3.0), 3.0, theme::overlay(14));
            }
            let color = if on { c.on_accent } else { c.text };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, *o, theme::body(), color);
            if resp.clicked() && !on {
                picked = Some(k);
            }
        }
    });
    picked
}

/// 一般樣式的未選取底色是透明的，下拉選單和滑桿在這裡要看得見。
fn visible(ui: &mut Ui) {
    let c = theme::c();
    let v = &mut ui.visuals_mut().widgets;
    for (w, fill) in [(&mut v.inactive, c.pill), (&mut v.hovered, c.pill_hover), (&mut v.active, c.pill_hover), (&mut v.open, c.pill_hover)] {
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, c.menu_line);
    }
}

fn combo(ui: &mut Ui, id: &str, shown: &str, w: f32, list: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        visible(ui);
        ui.spacing_mut().interact_size.y = H;
        ComboBox::from_id_salt(("settings", id)).selected_text(shown).width(w.min(ui.available_width())).height(280.0).truncate().show_ui(ui, |ui| {
            ui.spacing_mut().interact_size.y = 28.0;
            list(ui);
        });
    });
}

fn slide<T: egui::emath::Numeric>(ui: &mut Ui, title: &str, about: &str, v: &mut T, range: std::ops::RangeInclusive<T>, unit: &str) {
    line(ui, title, about, 240.0, |ui| {
        visible(ui);
        let c = theme::c();
        ui.visuals_mut().selection.bg_fill = c.accent;
        ui.visuals_mut().widgets.inactive.bg_fill = c.scrollbar;
        ui.spacing_mut().slider_width = (ui.available_width() - 50.0).clamp(20.0, 190.0);
        ui.add(Slider::new(&mut *v, range).show_value(false).trailing_fill(true));
        let r = ui.available_rect_before_wrap();
        ui.painter().text(r.right_center(), Align2::RIGHT_CENTER, format!("{}{unit}", v.to_f64()), theme::body(), c.text);
    });
}

fn color(ui: &mut Ui, now: Color32, set: impl FnOnce(Color32)) -> Response {
    ui.scope(|ui| {
        visible(ui);
        ui.spacing_mut().interact_size = vec2(44.0, 24.0);
        // egui 拿底色當外框；和旁邊一樣白的色塊才看得出範圍
        let c = theme::c();
        let v = &mut ui.visuals_mut().widgets;
        for w in [&mut v.inactive, &mut v.hovered, &mut v.active, &mut v.open] {
            w.bg_fill = c.text_disabled;
        }
        let mut v = now;
        let r = color_edit_button_srgba(ui, &mut v, Alpha::Opaque);
        if r.changed() && v != now {
            set(v.to_opaque());
        }
        r
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 視窗很小又放得很大時，選項不能跑到按不到的地方
    #[test]
    fn controls_stay_inside_narrow_windows() {
        use eframe::egui::Rangef;
        let ctx = Context::default();
        theme::install_fonts(&ctx, None);
        for width in [90.0, 134.0, 300.0] {
            let limit = Rangef::new(10.0, 10.0 + width);
            let raw = || egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 600.0))), ..Default::default() };
            let mut seen = 0;
            // 字型要下一個 frame 才有
            for _ in 0..3 {
                let mut out = ctx.run_ui(raw(), |ui| {
                    let at = Rect::from_x_y_ranges(limit, 0.0..=600.0);
                    let ui = &mut ui.new_child(UiBuilder::new().max_rect(at));
                    choose(ui, "mode", "深淺模式", "", &["跟著 Windows", "淺色", "深色"], Some(0));
                    slide(ui, "模糊", "", &mut 5.0_f32, 0.0..=10.0, "%");
                    toggle(ui, "側邊欄", "", &mut true);
                });
                out.textures_delta.clear();
                seen = 0;
                for s in &out.shapes {
                    let r = s.shape.visual_bounding_rect();
                    if r.is_finite() && r.width() < 900.0 {
                        seen += 1;
                        assert!(r.left() >= limit.min - 1.0 && r.right() <= limit.max + 1.0, "{width}：{r:?}");
                    }
                }
            }
            assert!(seen > 6, "{seen}");
        }
    }
}
