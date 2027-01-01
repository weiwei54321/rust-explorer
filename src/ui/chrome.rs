//! 視窗頂部：分頁列（自訂標題列）、導覽列（網址列＋搜尋）、指令列；以及底部狀態列。

use std::path::Path;

use eframe::egui::text::{CCursorRange, LayoutJob, TextWrapping};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{
    self, Align2, Color32, Context, CornerRadius, Event, EventFilter, FontId, Frame, Id, ImeEvent, Key, Margin,
    PointerButton, Popup, Pos2, Rect, Response, Sense, Stroke, TextEdit, Ui, ViewportCommand, pos2, vec2,
};

use self::menu::{Item, Mark};
use self::pic::Pic;
use super::{addons, paint_icon, sidebar, text_clipped};
use crate::addons::{Spot, Status};
use crate::backend::dialog::Pick;
use crate::backend::listing::format_size;
use crate::backend::window;
use crate::model::*;
use crate::plugins::Plugin;
use crate::theme::{self, g};

/// 檔案總管網址列用的螢幕圖示
const MONITOR: &str = "\u{E7F4}";

const TAB_MAX_W: f32 = 240.0;
const TAB_MIN_W: f32 = 80.0;
const CAPTION_W: f32 = 46.0;
const SEARCH_DEBOUNCE: f64 = 0.4;

/// 只屬於這個檔案的介面狀態，存在 egui 的暫存資料裡。
#[derive(Clone, Default)]
struct State {
    tab_scroll: f32,
    /// 上次捲到可見範圍時的（作用中分頁, 分頁數）
    tab_shown: Option<(u64, usize)>,
    /// 正在拖曳的分頁與游標相對於分頁左緣的位移
    tab_grab: Option<(u64, f32)>,
    edit: Option<AddressEdit>,
    /// 搜尋文字最後一次變動（分頁, 時間）
    search_dirty: Option<(u64, f64)>,
    composing: bool,
    /// 狀態列「已選取大小」的快取
    size_cache: Option<SizeCache>,
}

#[derive(Clone)]
struct AddressEdit {
    text: String,
    tab: u64,
    loc: Location,
    /// 下一個 frame 要取得焦點並全選
    fresh: bool,
}

#[derive(Clone)]
struct SizeCache {
    key: (u64, usize, usize, Option<std::path::PathBuf>),
    at: f64,
    text: Option<String>,
}

fn state_id() -> Id {
    Id::unique("chrome_state")
}

/// 在 `ui` 內由上而下配置三條橫列。
pub fn show_top(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    guard_popup_keys(&ctx, out);
    let mut s: State = ctx.data(|d| d.get_temp(state_id())).unwrap_or_default();

    // 原版在一般視窗的分頁上方留白，最大化時才貼齊頂端
    let gap = if is_flush(&ctx) { 0.0 } else { theme::TAB_GAP };
    let tabs_h = theme::TABBAR_H + gap;
    let toolbar = st.settings.toolbar;
    let h = tabs_h + theme::NAVBAR_H + if toolbar { theme::CMDBAR_H } else { 0.0 };
    egui::Panel::top("chrome")
        .exact_size(h)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE)
        .show(ui, |ui| {
            let full = ui.max_rect();
            let row = |y: f32, h: f32| Rect::from_min_size(pos2(full.left(), full.top() + y), vec2(full.width(), h));
            // 導覽列先畫，作用中分頁的底部才能蓋住交界線
            navbar(ui, row(tabs_h, theme::NAVBAR_H), st, &mut s, out);
            tabbar(ui, row(0.0, tabs_h), gap, st, &mut s, out);
            if toolbar {
                cmdbar(ui, row(tabs_h + theme::NAVBAR_H, theme::CMDBAR_H), st, out);
            }
        });
    ctx.data_mut(|d| d.insert_temp(state_id(), s));
}

/// 視窗占滿螢幕（最大化或全螢幕）
fn is_flush(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false))
}

/// app.rs 在畫面之前就處理快速鍵；選單開著時按 Delete 之類的鍵不該動到檔案，Esc 則應該關掉選單。
fn guard_popup_keys(ctx: &Context, out: &mut Vec<Action>) {
    if out.is_empty() || !Popup::is_any_open(ctx) {
        return;
    }
    if out.iter().any(|a| matches!(a, Action::SelectNone)) {
        Popup::close_all(ctx);
    }
    out.retain(|a| {
        !matches!(
            a,
            Action::SelectNone
                | Action::SelectAll
                | Action::Delete { .. }
                | Action::Cut
                | Action::Copy
                | Action::Paste
                | Action::StartRename
                | Action::Open(_)
        )
    });
}

// ───────────── 共用小元件 ─────────────

/// 有圓角 hover 底色的可點擊區域。`on` = 保持按下的外觀（選單開啟中、切換鈕開啟）。
fn hot(ui: &Ui, rect: Rect, id: Id, enabled: bool, on: bool) -> Response {
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let alpha = if !enabled {
        0
    } else if resp.is_pointer_button_down_on() {
        10
    } else if on || resp.hovered() || resp.has_focus() {
        16
    } else {
        0
    };
    if alpha > 0 {
        ui.painter().rect_filled(rect, 4.0, theme::overlay(alpha));
    }
    resp
}

/// 有選單開著時不顯示提示，避免蓋住選單。
fn tip(resp: Response, text: &str) -> Response {
    if text.is_empty() || Popup::is_any_open(&resp.ctx) { resp } else { resp.on_hover_text(text) }
}

fn popup_open(ui: &Ui, id: Id) -> bool {
    Popup::is_id_open(ui.ctx(), id.with("popup"))
}

fn glyph_at(ui: &Ui, at: Pos2, glyph: &str, size: f32, color: Color32) {
    ui.painter().text(at, Align2::CENTER_CENTER, glyph, theme::glyph(size), color);
}

fn text_width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_owned(), font, theme::c().text).size().x
}

fn field_frame(ui: &Ui, rect: Rect, editing: bool) {
    let p = ui.painter();
    if editing {
        p.rect_filled(rect, 4.0, theme::c().edit);
        p.rect_stroke(rect, 4.0, Stroke::new(1.0, theme::c().line), egui::StrokeKind::Inside);
        // Win11 編輯中欄位底部的強調線
        let clip = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.max);
        p.with_clip_rect(clip.intersect(ui.clip_rect())).rect_filled(rect, 4.0, theme::c().accent);
    } else {
        p.rect_filled(rect, 4.0, theme::c().field);
    }
}

/// 單行輸入框；Esc 留給呼叫端處理，否則 egui 會先移走焦點、app.rs 再把 Esc 當成取消選取。
fn line_edit(ui: &mut Ui, rect: Rect, id: Id, text: &mut String, select_all: bool) -> Response {
    if select_all {
        ui.memory_mut(|m| m.request_focus(id));
    }
    let edit = TextEdit::singleline(text)
        .id(id)
        .frame(Frame::NONE)
        .margin(Margin::ZERO)
        .font(FontId::proportional(14.0))
        .text_color(theme::c().text)
        .align(Align2::LEFT_CENTER)
        .desired_width(f32::INFINITY)
        .event_filter(EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: true });
    let resp = ui.put(rect, edit);
    if select_all {
        let mut ts = TextEditState::load(ui.ctx(), id).unwrap_or_default();
        ts.cursor.set_char_range(Some(CCursorRange::select_all_str(text)));
        ts.store(ui.ctx(), id);
    }
    resp
}

// ───────────── 分頁列 ─────────────

/// 每個分頁的寬度，以及放得下的總寬。
fn tab_layout(avail: f32, n: usize) -> (f32, f32) {
    let w = (avail / n.max(1) as f32).floor().clamp(TAB_MIN_W, TAB_MAX_W);
    (w, (w * n as f32).min(avail.max(0.0)))
}

fn tabbar(ui: &mut Ui, rect: Rect, gap: f32, st: &mut AppState, s: &mut State, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let base = ui.scope_id().with("tabbar");
    ui.painter().rect_filled(rect, 0.0, theme::c().titlebar);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, theme::c().tab_shadow));

    // 最底層：空白處拖曳移動視窗
    let bg = ui.interact(rect, base.with("bg"), Sense::click_and_drag());
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if bg.double_clicked_by(PointerButton::Primary) {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if bg.drag_started_by(PointerButton::Primary) {
        // 最上緣幾個點是縮放區（由 app.rs 處理）
        let on_edge = !maximized && ctx.input(|i| i.pointer.press_origin()).is_some_and(|p| p.y < rect.top() + 5.0);
        if !on_edge {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
    }

    let caption_left = caption_buttons(ui, rect, base, maximized);
    let rect = rect.with_min_y(rect.top() + gap);

    const PLUS_W: f32 = 44.0;
    /// 分頁再多也保留一小塊可以拖曳視窗的空白
    const GRIP: f32 = 28.0;
    let left = rect.left() + 8.0;
    let avail = (caption_left - left - PLUS_W - GRIP).max(TAB_MIN_W);
    let n = st.tabs.len();
    let (w, view_w) = tab_layout(avail, n);
    let max_scroll = (w * n as f32 - view_w).max(0.0);
    let strip = Rect::from_min_size(pos2(left, rect.top()), vec2(view_w, rect.height()));

    if max_scroll > 0.0 && ui.rect_contains_pointer(strip) {
        let d = ctx.input(|i| i.smooth_scroll_delta());
        s.tab_scroll -= d.x + d.y;
    }
    let shown = Some((st.tab().id, n));
    if s.tab_shown != shown {
        s.tab_shown = shown;
        let x = st.active as f32 * w;
        s.tab_scroll = s.tab_scroll.clamp((x + w - view_w).max(0.0), x);
    }
    s.tab_scroll = s.tab_scroll.clamp(0.0, max_scroll);

    // 拖曳重排：分頁跟著游標走，中心越過鄰居時才真正交換
    let pointer = ctx.input(|i| i.pointer.latest_pos());
    if s.tab_grab.is_some_and(|(id, _)| !ctx.input(|i| i.pointer.primary_down()) || st.tabs.iter().all(|t| t.id != id)) {
        s.tab_grab = None;
    }
    let mut order: Vec<usize> = (0..n).collect();
    if let Some((id, _)) = s.tab_grab {
        // 被拖曳的畫在最上層
        order.sort_by_key(|&i| st.tabs[i].id == id);
    } else {
        order.sort_by_key(|&i| i == st.active);
    }

    let px = (16.0 * ctx.pixels_per_point()).round() as u32;
    let clip = if max_scroll > 0.0 { strip } else { strip.expand2(vec2(6.0, 0.0)) };
    let painter = ui.painter().with_clip_rect(clip);
    let mut hovered = vec![false; n];
    let mut lefts = vec![0.0f32; n];
    for i in order {
        let t = &st.tabs[i];
        let id = base.with(("tab", t.id));
        let slot = i as f32 * w;
        let grabbed = s.tab_grab.filter(|(g, _)| *g == t.id);
        let x = match (grabbed, pointer) {
            (Some((_, off)), Some(p)) => {
                let x = (p.x - off - left + s.tab_scroll).clamp(0.0, (n - 1) as f32 * w);
                let to = ((x + w / 2.0) / w).floor() as usize;
                if to != i && to < n {
                    out.push(Action::MoveTab(i, to));
                }
                // 讓放開時從目前位置開始歸位
                ctx.animate_value_with_time(id.with("x"), x, 0.001)
            }
            _ if s.tab_grab.is_some() => ctx.animate_value_with_time(id.with("x"), slot, 0.12),
            _ => {
                ctx.animate_value_with_time(id.with("x"), slot, 0.001);
                slot
            }
        };
        let r = Rect::from_min_size(pos2(left + x - s.tab_scroll, rect.top()), vec2(w, rect.height()));
        lefts[i] = r.left();
        let hit = r.intersect(strip);
        if !hit.is_positive() {
            continue;
        }
        let resp = ui.interact(hit, id, Sense::click_and_drag());
        let active = i == st.active;
        hovered[i] = resp.contains_pointer() && s.tab_grab.is_none();
        let show_close = w >= 112.0 || active || hovered[i];
        let close_rect = Rect::from_center_size(pos2(r.right() - 20.5, r.top() + 16.0), vec2(24.0, 24.0));

        if active {
            tab_shape(&painter, r);
        } else if hovered[i] {
            painter.rect_filled(r.shrink2(vec2(2.0, 3.0)), 4.0, theme::c().hover);
        }
        let icon_rect = Rect::from_min_size(pos2(r.left() + 8.0, r.top() + 8.0), vec2(16.0, 16.0));
        let key = t.location.icon();
        let title = t.title();
        {
            let tex = st.icons.get(&key, px);
            let mut clipped = ui.new_child(egui::UiBuilder::new().max_rect(r));
            clipped.shrink_clip_rect(clip);
            paint_icon(&clipped, icon_rect, tex, location_glyph(&st.tabs[i].location), 1.0);
            let end = if show_close { close_rect.left() - 2.0 } else { r.right() - 8.0 };
            let text = Rect::from_min_max(pos2(r.left() + 34.0, r.top()), pos2(end, r.bottom()));
            let (font, color) =
                if active { (theme::bold(12.0), theme::c().text) } else { (theme::body(), theme::c().text_dim) };
            text_clipped(&clipped, text, Align2::LEFT_CENTER, &title, font, color);
        }

        // 按下就切換；egui 的點擊事件要等放開才有
        if resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) && !active {
            out.push(Action::ActivateTab(i));
        }
        if resp.drag_started_by(PointerButton::Primary)
            && let Some(o) = ctx.input(|i| i.pointer.press_origin())
        {
            s.tab_grab = Some((st.tabs[i].id, o.x - r.left()));
        }
        if resp.middle_clicked() {
            out.push(Action::CloseTab(i));
        }
        if show_close && close_rect.intersects(strip) {
            let c = hot(ui, close_rect.intersect(strip), id.with("close"), true, false);
            glyph_at(&ui.new_child(clip_to(r, clip)), close_rect.center(), g::CLOSE, 9.0, theme::c().text);
            if c.clicked() || c.middle_clicked() {
                out.push(Action::CloseTab(i));
            }
        }
        let resp = if s.tab_grab.is_none() { tip(resp, &tab_tooltip(&st.tabs[i])) } else { resp };
        tab_menu(&resp, i, st, out);
    }

    // 相鄰的非作用中分頁之間的分隔線
    for i in 0..n {
        let quiet = |k: usize| k != st.active && !hovered[k];
        if s.tab_grab.is_none() && quiet(i) && (i + 1 == n || quiet(i + 1)) {
            painter.vline(lefts[i] + w - 0.5, (rect.top() + 9.0)..=(rect.top() + 23.0), Stroke::new(1.0, theme::c().line));
        }
    }

    let plus = Rect::from_center_size(pos2(strip.right() + 22.5, rect.top() + 16.0), vec2(32.0, 24.0));
    if tip(hot(ui, plus, base.with("plus"), true, false), tr!("新增分頁 (Ctrl+T)")).clicked() {
        out.push(Action::NewTab(None));
    }
    glyph_at(ui, plus.center() + vec2(0.0, 1.0), g::ADD, 12.0, theme::c().text);
}

fn clip_to(r: Rect, clip: Rect) -> egui::UiBuilder {
    egui::UiBuilder::new().max_rect(r.intersect(clip))
}

fn tab_tooltip(t: &Tab) -> String {
    t.location.full_path().map(|p| p.display().to_string()).unwrap_or_else(|| t.title())
}

/// 作用中分頁：上方圓角 8，底部向外的小弧線與導覽列相連。
fn tab_shape(p: &egui::Painter, r: Rect) {
    const F: f32 = 4.0;
    let top = CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 };
    // 底色半透明時蓋不出弧線
    let feet = [(r.left() - F, r.left()), (r.right(), r.right() + F)];
    for (x, edge) in feet.into_iter().filter(|_| theme::c().titlebar.is_opaque()) {
        let foot = Rect::from_min_max(pos2(x, r.bottom() - F), pos2(edge, r.bottom()));
        p.rect_filled(foot, 0.0, theme::c().navbar);
        let center = if edge == r.left() { foot.left_top() } else { foot.right_top() };
        p.with_clip_rect(foot.intersect(p.clip_rect())).circle_filled(center, F, theme::c().titlebar);
    }
    p.rect_filled(r, top, theme::c().navbar);
    p.hline((r.left() + 8.0)..=(r.right() - 8.0), r.top() + 0.5, Stroke::new(1.0, theme::c().tab_top));
}

fn tab_menu(resp: &Response, i: usize, st: &AppState, out: &mut Vec<Action>) {
    let n = st.tabs.len();
    menu::context(resp, 200.0, |ui| {
        if menu::item(ui, Item::new(Pic::Glyph(g::CLOSE), tr!("關閉分頁")).keys("Ctrl+W")).clicked() {
            out.push(Action::CloseTab(i));
            ui.close();
        }
        if menu::item(ui, Item::new(Pic::None, tr!("關閉其他分頁")).enabled(n > 1)).clicked() {
            out.extend((0..n).rev().filter(|&k| k != i).map(Action::CloseTab));
            ui.close();
        }
        if menu::item(ui, Item::new(Pic::None, tr!("關閉右側分頁")).enabled(i + 1 < n)).clicked() {
            out.extend((i + 1..n).rev().map(Action::CloseTab));
            ui.close();
        }
        menu::separator(ui);
        if menu::item(ui, Item::new(Pic::None, tr!("複製分頁"))).clicked() {
            out.push(Action::NewTab(Some(st.tabs[i].location.clone())));
            ui.close();
        }
    });
}

/// 回傳三顆按鈕的左緣。
fn caption_buttons(ui: &Ui, rect: Rect, base: Id, maximized: bool) -> f32 {
    let ctx = ui.ctx();
    let buttons = [
        ("close", g::CLOSE, tr!("關閉"), ViewportCommand::Close),
        (
            "max",
            if maximized { g::RESTORE } else { g::MAXIMIZE },
            if maximized { tr!("還原##視窗") } else { tr!("最大化") },
            ViewportCommand::Maximized(!maximized),
        ),
        ("min", g::MINIMIZE, tr!("最小化"), ViewportCommand::Minimized(true)),
    ];
    let mut right = rect.right();
    for (name, glyph, text, cmd) in buttons {
        let r = Rect::from_min_max(pos2(right - CAPTION_W, rect.top()), pos2(right, rect.top() + if maximized { 29.0 } else { 32.0 }));
        right -= CAPTION_W;
        let resp = ui.interact(r, base.with(name), Sense::click());
        // 最大化按鈕交給系統判斷位置，Win11 才會顯示貼齊版面；滑鼠狀態也因此要問它
        let hot = if name == "max" { window::max_button_state() } else { window::Hot::None };
        if name == "max" {
            let ppp = ctx.pixels_per_point();
            window::set_max_button(Some([r.left(), r.top(), r.right(), r.bottom()].map(|v| (v * ppp).round() as i32)));
        }
        let hovered = resp.hovered() || hot != window::Hot::None;
        if hovered {
            let down = resp.is_pointer_button_down_on() || hot == window::Hot::Down;
            let c = match (name, down) {
                ("close", false) => theme::c().close_red,
                ("close", true) => theme::c().close_red.gamma_multiply(0.85),
                (_, false) => theme::overlay(16),
                (_, true) => theme::overlay(10),
            };
            ui.painter().rect_filled(r, 0.0, c);
        }
        // 截圖中最大化與關閉的圖比最小化高、偏左一個像素
        let nudge = if name == "min" { vec2(0.0, 0.0) } else { vec2(-1.0, -1.0) };
        let color = if name == "close" && hovered { Color32::WHITE } else { theme::c().text };
        glyph_at(ui, r.center() + nudge, glyph, 10.0, color);
        if tip(resp, text).clicked() {
            ctx.send_viewport_cmd(cmd);
        }
    }
    right
}

/// 網址列用的單色圖示。
fn location_glyph(loc: &Location) -> &'static str {
    match loc {
        Location::Home => g::HOME,
        Location::Gallery => g::PICTURE,
        Location::Network => g::NETWORK,
        Location::Path(p) if p.to_string_lossy().starts_with(r"\\") => g::NETWORK,
        Location::ThisPc | Location::Path(_) => MONITOR,
        Location::Zip { .. } => g::ZIP,
    }
}

// ───────────── 導覽列 ─────────────

fn navbar(ui: &mut Ui, rect: Rect, st: &mut AppState, s: &mut State, out: &mut Vec<Action>) {
    let base = ui.scope_id().with("navbar");
    ui.painter().rect_filled(rect, 0.0, theme::c().navbar);
    let cy = rect.center().y;
    let button = |ui: &Ui, i: usize, name: &str, enabled: bool| {
        let r = Rect::from_center_size(pos2(rect.left() + 27.0 + 48.0 * i as f32, cy), vec2(40.0, 32.0));
        let id = base.with(name);
        let on = popup_open(ui, id);
        (r.center(), hot(ui, r, id, enabled, on))
    };
    let color = |on: bool| if on { theme::c().text } else { theme::gray(0x75) };

    let t = st.tab();
    let searching = t.search_active.is_some();
    let can_back = searching || !t.back.is_empty();
    let (c, resp) = button(ui, 0, "back", can_back);
    glyph_at(ui, c, g::BACK, 12.0, color(can_back));
    if resp.clicked() {
        out.push(Action::Back);
    }
    // 搜尋中的第一次「上一頁」只會離開搜尋，所以要多退一次
    history_menu(&tip(resp, tr!("上一頁 (Alt+向左鍵)")), &t.back, usize::from(searching), Action::Back, st, out);

    let t = st.tab();
    let can_fwd = !t.forward.is_empty();
    let (c, resp) = button(ui, 1, "forward", can_fwd);
    glyph_at(ui, c, g::FORWARD, 12.0, color(can_fwd));
    if resp.clicked() {
        out.push(Action::Forward);
    }
    history_menu(&tip(resp, tr!("下一頁 (Alt+向右鍵)")), &t.forward, 0, Action::Forward, st, out);

    // 常用頁在截圖中「往上」仍是亮的，但沒有上一層可去
    let has_parent = t.location.parent().is_some();
    let (c, resp) = button(ui, 2, "up", has_parent);
    glyph_at(ui, c, g::UP, 12.0, color(has_parent || t.location == Location::Home));
    if tip(resp, tr!("往上 (Alt+向上鍵)")).clicked() {
        out.push(Action::Up);
    }

    let loading = t.loading;
    let (c, resp) = button(ui, 3, "refresh", true);
    if loading {
        spinner(ui, c, 6.0);
    } else {
        glyph_at(ui, c, g::REFRESH, 12.0, theme::c().text);
    }
    if tip(resp, if loading { tr!("載入中…") } else { tr!("重新整理 (F5)") }).clicked() {
        out.push(Action::Refresh);
    }

    let left = rect.left() + 201.0;
    let right = rect.right() - 10.0;
    let search_w = search_width(right - left);
    let y = (cy - 16.0)..=(cy + 16.0);
    let address_rect = Rect::from_x_y_ranges(left..=(right - search_w - 8.0), y.clone());
    let search_rect = Rect::from_x_y_ranges((right - search_w)..=right, y);
    address(ui, address_rect, base.with("address"), st, s, out);
    search(ui, search_rect, base.with("search"), st, s, out);
}

/// 視窗夠寬時固定約 500，其餘依比例縮小。
fn search_width(avail: f32) -> f32 {
    (avail * 0.35).clamp(110.0, 499.0).round()
}

fn spinner(ui: &Ui, c: Pos2, r: f32) {
    let t = ui.input(|i| i.time) as f32 * 5.0;
    let pts = (0..=20).map(|i| c + egui::Vec2::angled(t + i as f32 / 20.0 * 4.2) * r).collect();
    ui.painter().line(pts, Stroke::new(1.5, theme::c().accent));
    ui.ctx().request_repaint();
}

fn history_menu(
    resp: &Response,
    list: &[Location],
    extra: usize,
    step: Action,
    st: &AppState,
    out: &mut Vec<Action>,
) {
    // 停用的按鈕不會收到點擊，所以 list 為空時選單不會打開
    let _ = st;
    if list.is_empty() {
        return;
    }
    menu::context(resp, 240.0, |ui| {
        for (k, loc) in list.iter().rev().take(12).enumerate() {
            if menu::item(ui, Item::new(Pic::Glyph(location_or_folder_glyph(loc)), &loc.title())).clicked() {
                out.extend(std::iter::repeat_n(step.clone(), k + 1 + extra));
                ui.close();
            }
        }
    });
}

fn location_or_folder_glyph(loc: &Location) -> &'static str {
    match loc {
        Location::Path(p) if p.parent().is_some() => g::FOLDER,
        Location::Path(_) => g::DRIVE,
        Location::Zip { inner, .. } if !inner.as_os_str().is_empty() => g::FOLDER,
        l => location_glyph(l),
    }
}

/// 從右邊開始放麵包屑，回傳第一個放得下的索引；至少保留最後一段。
/// 有東西被摺疊時要多留 `ellipsis` 的寬度。
fn fit_crumbs(widths: &[f32], avail: f32, ellipsis: f32) -> usize {
    if widths.iter().sum::<f32>() <= avail {
        return 0;
    }
    let mut used = ellipsis;
    let mut first = widths.len();
    while first > 0 && used + widths[first - 1] <= avail {
        first -= 1;
        used += widths[first];
    }
    first.min(widths.len().saturating_sub(1))
}

fn address(ui: &mut Ui, rect: Rect, base: Id, st: &mut AppState, s: &mut State, out: &mut Vec<Action>) {
    let (tab_id, loc) = (st.tab().id, st.tab().location.clone());
    let start_edit = |s: &mut State| {
        let text = loc.full_path().map(|p| p.display().to_string()).unwrap_or_else(|| loc.title());
        s.edit = Some(AddressEdit { text, tab: tab_id, loc: loc.clone(), fresh: true });
    };
    if std::mem::take(&mut st.focus_address) {
        start_edit(s);
    }
    if s.edit.as_ref().is_some_and(|e| e.tab != tab_id || e.loc != loc) {
        s.edit = None;
    }

    if let Some(e) = &mut s.edit {
        field_frame(ui, rect, true);
        let inner = Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(8.0, 4.0));
        let fresh = std::mem::take(&mut e.fresh);
        let resp = line_edit(ui, inner, base.with("edit"), &mut e.text, fresh);
        let (enter, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
        if esc {
            resp.surrender_focus();
            s.edit = None;
        } else if resp.lost_focus() && !fresh {
            if enter && !e.text.trim().is_empty() {
                out.push(Action::NavigateText(e.text.clone()));
            }
            s.edit = None;
        }
        return;
    }

    field_frame(ui, rect, false);
    let blank = ui.interact(rect, base.with("blank"), Sense::click());
    if blank.clicked() {
        start_edit(s);
        ui.ctx().request_repaint();
    }
    glyph_at(ui, pos2(rect.left() + 21.0, rect.center().y + 1.0), location_glyph(&loc), 16.0, theme::gray(0xd4));

    const CHEV: f32 = 24.0;
    const GAP: f32 = 2.0;
    const PAD: f32 = 7.0;
    let font = FontId::proportional(14.0);
    let crumbs = loc.breadcrumbs();
    // 一段 = 前面的「›」＋文字
    let widths: Vec<f32> =
        crumbs.iter().map(|(name, _)| CHEV + GAP + PAD * 2.0 + text_width(ui, name, font.clone()).ceil()).collect();
    let tail = match &loc {
        Location::ThisPc => true,
        Location::Path(_) => st.tab().search_active.is_some() || st.tab().entries.iter().any(Entry::is_dir),
        _ => false,
    };
    let mut x = rect.left() + 40.0;
    let end = rect.right() - 6.0 - if tail { CHEV } else { 0.0 };
    let first = fit_crumbs(&widths, end - x, CHEV + 4.0);
    let slot = |x: f32, w: f32| Rect::from_min_size(pos2(x, rect.top() + 4.0), vec2(w, rect.height() - 8.0));

    if first > 0 {
        let r = slot(x, CHEV);
        let id = base.with("more");
        let resp = hot(ui, r, id, true, popup_open(ui, id));
        glyph_at(ui, r.center(), g::MORE, 12.0, theme::c().text);
        menu::dropdown(&resp, 260.0, |ui| {
            for (name, l) in crumbs[..first].iter().rev() {
                if menu::item(ui, Item::new(Pic::Glyph(location_or_folder_glyph(l)), name)).clicked() {
                    out.push(Action::NavigateBreadcrumb(l.clone()));
                    ui.close();
                }
            }
        });
        x += CHEV + 4.0;
    }
    for i in first..crumbs.len() {
        let (name, l) = &crumbs[i];
        // 「›」列出它左邊那一層的子資料夾；最前面那個列出最上層的位置
        if !(first > 0 && i == first) || i == 0 || end - x > CHEV + 40.0 {
            let parent = (i > 0).then(|| &crumbs[i - 1].1);
            crumb_chevron(ui, slot(x, CHEV), base.with(("chev", i)), parent, Some(l), st, out);
            x += CHEV + GAP;
        }
        let w = (widths[i] - CHEV - GAP).min(end - x).max(0.0);
        let r = slot(x, w);
        let resp = hot(ui, r, base.with(("seg", i)), w > 8.0, false);
        // 14 點的中文字在行高內偏低，往上修正才和截圖一致
        text_clipped(ui, r.shrink2(vec2(PAD, 0.0)).translate(vec2(0.0, -2.0)), Align2::LEFT_CENTER, name, font.clone(), theme::c().text);
        if resp.clicked() {
            out.push(Action::NavigateBreadcrumb(l.clone()));
        } else if resp.middle_clicked() {
            out.push(Action::NewTab(Some(l.clone())));
        }
        if let Some(p) = l.path() {
            sidebar::drop_target(ui, &resp, p, out);
        }
        x += w;
    }
    if tail {
        crumb_chevron(ui, slot(x, CHEV), base.with("chev_tail"), Some(&loc), None, st, out);
    }
}

/// 麵包屑之間的「›」：點擊列出 `parent` 的子資料夾，`current` 是目前路徑上的那一個。
fn crumb_chevron(
    ui: &Ui,
    rect: Rect,
    id: Id,
    parent: Option<&Location>,
    current: Option<&Location>,
    st: &mut AppState,
    out: &mut Vec<Action>,
) {
    let open = popup_open(ui, id);
    let resp = hot(ui, rect, id, true, open);
    let glyph = if open { g::CHEVRON_DOWN } else { g::CHEVRON_RIGHT };
    glyph_at(ui, rect.center() - vec2(1.0, 0.0), glyph, 10.0, theme::c().text);
    menu::dropdown(&resp, 260.0, |ui| {
        let nodes = match parent {
            None => Some(top_level(st)),
            Some(p) => st.places.children(p).map(|v| v.into_iter().map(|n| (n.name, n.location)).collect()),
        };
        let Some(nodes): Option<Vec<(String, Location)>> = nodes else {
            menu::note(ui, tr!("載入中…"));
            return;
        };
        if nodes.is_empty() {
            menu::note(ui, tr!("沒有子資料夾"));
            return;
        }
        let px = (16.0 * ui.pixels_per_point()).round() as u32;
        let max_h = (ui.ctx().content_rect().bottom() - rect.bottom() - 40.0).clamp(120.0, 520.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().max_height(max_h).show_rows(ui, menu::ROW_H, nodes.len(), |ui, range| {
            for (name, l) in &nodes[range] {
                let tex = st.icons.get(&l.icon(), px);
                let pic = Pic::Tex(tex, location_or_folder_glyph(l));
                if menu::item(ui, Item::new(pic, name).strong(Some(l) == current)).clicked() {
                    out.push(Action::NavigateBreadcrumb(l.clone()));
                    ui.close();
                }
            }
        });
    });
}

fn top_level(st: &AppState) -> Vec<(String, Location)> {
    let mut v: Vec<Location> = vec![Location::Home, Location::Gallery];
    v.extend(st.places.onedrive.clone().map(Location::Path));
    v.extend([Location::ThisPc, Location::Network]);
    let mut v: Vec<(String, Location)> = v.into_iter().map(|l| (l.title(), l)).collect();
    v.extend(st.places.quick.iter().filter(|q| q.pinned).map(|q| (q.name.clone(), Location::Path(q.path.clone()))));
    v
}

// ───────────── 搜尋 ─────────────

/// 停頓夠久、且不在組字時才自動搜尋。
fn search_due(dirty_at: f64, now: f64, composing: bool) -> bool {
    !composing && now - dirty_at >= SEARCH_DEBOUNCE
}

fn search(ui: &mut Ui, rect: Rect, base: Id, st: &mut AppState, s: &mut State, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let edit_id = base.with("edit");
    let grab = std::mem::take(&mut st.focus_search);
    let focused = grab || ctx.memory(|m| m.has_focus(edit_id));
    field_frame(ui, rect, focused);

    // 組字中的文字也會出現在 search_text 裡，這段期間不可送出
    let ime_now = ctx.input(|i| {
        let mut any = false;
        for e in &i.events {
            if let Event::Ime(ime) = e {
                any = true;
                s.composing = matches!(ime, ImeEvent::Preedit { text, .. } if !text.is_empty());
            }
        }
        any
    });
    s.composing &= focused;

    // 整個框都能點，不只文字本身
    if ui.interact(rect, base.with("bg"), Sense::click()).clicked() {
        ctx.memory_mut(|m| m.request_focus(edit_id));
    }

    let title = st.tab().location.title();
    let content = st.settings.plugins.on(Plugin::ContentSearch);
    let t = st.tab_mut();
    let has_text = !t.search_text.is_empty();
    let mag = pos2(rect.right() - 19.0, rect.center().y);
    let clear_rect = Rect::from_center_size(pos2(rect.right() - 45.0, rect.center().y), vec2(24.0, 24.0));
    let text_right = if has_text { clear_rect.left() - 2.0 } else { rect.right() - 34.0 };
    let inner = Rect::from_min_max(pos2(rect.left() + 15.0, rect.top()), pos2(text_right, rect.bottom() - 4.0));
    if !has_text {
        let hint = if content { trf!("搜尋 {}（也找檔案內容）", title) } else { trf!("搜尋 {}", title) };
        text_clipped(ui, inner, Align2::LEFT_CENTER, &hint, FontId::proportional(14.0), theme::gray(0xcf));
    }
    let resp = line_edit(ui, inner, edit_id, &mut t.search_text, grab);

    let now = ctx.input(|i| i.time);
    let (enter, esc) = ctx.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if resp.changed() || (s.composing && s.search_dirty.is_some()) {
        s.search_dirty = Some((t.id, now));
    }
    let mut clear = false;
    if focused && esc && !ime_now && !s.composing {
        // 第一次 Esc 清除內容，已經空的就離開搜尋框
        clear = true;
        resp.surrender_focus();
    }
    if has_text {
        let r = tip(hot(ui, clear_rect, base.with("clear"), true, false), tr!("清除"));
        glyph_at(ui, clear_rect.center(), g::CLOSE, 10.0, theme::c().text);
        clear |= r.clicked();
    }
    let go = hot(ui, Rect::from_center_size(mag, vec2(26.0, 24.0)), base.with("go"), has_text, false);
    glyph_at(ui, mag - vec2(0.5, 0.5), g::SEARCH, 12.6, theme::c().text);

    if clear {
        t.search_text.clear();
        s.search_dirty = None;
        s.composing = false;
        out.push(Action::Search(String::new()));
        return;
    }
    let submit = go.clicked() || (resp.lost_focus() && enter && !ime_now && !s.composing);
    if let Some((tab, at)) = s.search_dirty {
        if tab != t.id {
            s.search_dirty = None;
        } else if !submit && !search_due(at, now, s.composing) {
            ctx.request_repaint_after_secs((SEARCH_DEBOUNCE - (now - at)).max(0.02) as f32);
            return;
        }
    } else if !submit {
        return;
    }
    s.search_dirty = None;
    // 導覽時 app.rs 會清空文字；內容和目前結果一致就不必重送
    if t.search_text.trim() != t.search_active.as_deref().unwrap_or("") {
        out.push(Action::Search(t.search_text.clone()));
    }
}

// ───────────── 指令列 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd)]
enum Density {
    /// 圖示＋文字
    Full,
    /// 只留圖示
    Icons,
    /// 剪下、複製…收進「…」
    Compact,
}

fn density(avail: f32, full: f32, icons: f32) -> Density {
    if avail >= full {
        Density::Full
    } else if avail >= icons {
        Density::Icons
    } else {
        Density::Compact
    }
}

/// 目前能做哪些檔案操作。
struct Can {
    write: bool,
    cut: bool,
    copy: bool,
    paste: bool,
    rename: bool,
    share: bool,
    delete: bool,
    arrange: bool,
    select: bool,
    archive: Option<std::path::PathBuf>,
    /// 不在 ZIP 裡
    real: bool,
}

fn capabilities(st: &AppState) -> Can {
    let t = st.tab();
    let sel = &t.selection.set;
    let searching = t.search_active.is_some();
    let home = t.location == Location::Home && !searching;
    let drives = t.location == Location::ThisPc && !searching;
    let some = !sel.is_empty();
    // 在常用頁選到快速存取的資料夾時，剪下或刪除會動到真正的資料夾，太容易誤觸
    let on_quick = home && sel.iter().any(|p| st.places.quick.iter().any(|q| q.path == *p));
    let one = if sel.len() == 1 { sel.iter().next() } else { None };
    let is_dir = |p: &Path| t.entries.iter().any(|e| e.path == p && e.is_dir());
    let write = !searching && t.location.path().is_some();
    let zip = if let Location::Zip { file, .. } = &t.location { Some(file) } else { None };
    let real = zip.is_none();
    Can {
        write,
        cut: some && !drives && !on_quick && real,
        copy: some && !drives,
        paste: write && st.can_paste,
        rename: some && !drives && !home && real,
        // 資料夾不能分享；選很多時不逐一檢查
        share: some && real && !drives && !on_quick && (sel.len() > 64 || !sel.iter().any(|p| is_dir(p))),
        delete: some && !drives && !on_quick && real,
        arrange: !home && !drives,
        select: !t.visible.is_empty(),
        archive: zip.or(one.filter(|p| is_zip(p) && !is_dir(p))).cloned(),
        real,
    }
}

fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

const DROP_PAD: f32 = 56.0;
const DROP_ICON_W: f32 = 48.0;

fn cmdbar(ui: &mut Ui, rect: Rect, st: &mut AppState, out: &mut Vec<Action>) {
    let base = ui.scope_id().with("cmdbar");
    let line = Stroke::new(1.0, theme::c().line);
    ui.painter().rect_filled(rect, 0.0, theme::c().bg);
    ui.painter().hline(rect.x_range(), rect.top() + 0.5, line);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, line);

    let can = capabilities(st);
    let label = |t: &str| text_width(ui, t, theme::body()).round();
    let drop_w = |t: &str| label(t) + DROP_PAD;
    let extract_w = if can.archive.is_some() { label(tr!("全部解壓縮")) + 44.0 + 14.0 } else { 0.0 };
    let details_w = label(tr!("詳細資料")) + 44.0;
    let four: f32 = [tr!("新增"), tr!("排序"), tr!("檢視"), tr!("篩選")].iter().map(|t| drop_w(t)).sum();
    let full = 8.0 + four + 14.0 + 6.0 * 48.0 + 14.0 + 18.0 + 14.0 + 36.0 + extract_w + 16.0 + details_w + 10.0;
    let icons = full - four + 4.0 * DROP_ICON_W - details_w + 40.0;
    let d = density(rect.width(), full, icons);
    let extract_w = if d == Density::Compact { 0.0 } else { extract_w };

    let cy = rect.top() + 25.0;
    let mut x = rect.left() + 9.0;
    let sep = |ui: &Ui, x: f32| {
        ui.painter().vline(x + 0.5, (rect.top() + 9.0)..=(rect.top() + 41.0), Stroke::new(1.0, theme::c().separator));
    };
    // 「圖示 文字 ⌄」，寬度回傳給版面
    let drop = |ui: &Ui, x: &mut f32, name: &str, icon: pic::Vec16, enabled: bool| {
        let w = if d == Density::Full { drop_w(name) } else { DROP_ICON_W };
        let r = Rect::from_min_size(pos2(*x, cy - 16.0), vec2(w, 32.0));
        *x += w;
        let id = base.with(name);
        let resp = hot(ui, r, id, enabled, popup_open(ui, id));
        pic::draw(ui.painter(), pos2(r.left() + 7.0, cy - 10.0), icon, enabled);
        if d == Density::Full {
            let c = if enabled { theme::c().text } else { theme::c().text_disabled };
            ui.painter().text(pos2(r.left() + 33.0, cy), Align2::LEFT_CENTER, name, theme::body(), c);
        }
        let c = theme::gray(if enabled { 0xf0 } else { 0x86 });
        glyph_at(ui, pos2(r.right() - 14.5, cy), g::CHEVRON_DOWN, 8.0, c);
        if d == Density::Full { resp } else { tip(resp, name) }
    };

    let resp = drop(ui, &mut x, tr!("新增"), pic::Vec16::New, can.write);
    menu::dropdown(&resp, 240.0, |ui| new_menu(ui, out));
    x += 6.0;
    sep(ui, x);

    if d != Density::Compact {
        x += 7.0;
        for (name, icon, enabled, action) in edit_commands(&can) {
            let r = Rect::from_min_size(pos2(x, cy - 16.0), vec2(40.0, 32.0));
            x += 48.0;
            let resp = hot(ui, r, base.with(name.0), enabled, false);
            pic::draw(ui.painter(), pos2(r.left() + 11.0, cy - 10.0), icon, enabled);
            if tip(resp, &format!("{} {}", name.0, name.1)).clicked() {
                out.push(with_shift(ui, action));
            }
        }
        x -= 2.0;
        sep(ui, x);
    }
    x += 8.0;

    let resp = drop(ui, &mut x, tr!("排序"), pic::Vec16::Sort, can.arrange);
    menu::dropdown(&resp, 220.0, |ui| sort_menu(ui, st.tab(), out));
    x += 9.0;
    let resp = drop(ui, &mut x, tr!("檢視"), pic::Vec16::View, true);
    menu::dropdown(&resp, 260.0, |ui| view_menu(ui, st, out));
    x += 9.0;
    let resp = drop(ui, &mut x, tr!("篩選"), pic::Vec16::Filter, true);
    if !st.tab().filter.is_empty() {
        ui.painter().circle_filled(pos2(resp.rect.left() + 25.0, cy - 7.0), 3.0, theme::c().accent);
    }
    menu::dropdown(&resp, 220.0, |ui| filter_menu(ui, st.tab(), out));
    x += 6.0;
    sep(ui, x);
    x += 7.0;

    if extract_w > 0.0
        && let Some(zip) = &can.archive
    {
        let with_text = rect.width() >= full;
        let w = if with_text { extract_w - 14.0 } else { 40.0 };
        let r = Rect::from_min_size(pos2(x, cy - 16.0), vec2(w, 32.0));
        let resp = hot(ui, r, base.with("extract"), true, false);
        glyph_at(ui, pos2(r.left() + 18.0, cy), g::ZIP, 16.0, theme::gray(0xe0));
        if with_text {
            ui.painter().text(pos2(r.left() + 33.0, cy), Align2::LEFT_CENTER, tr!("全部解壓縮"), theme::body(), theme::c().text);
        }
        if tip(resp, if with_text { "" } else { tr!("全部解壓縮") }).clicked() {
            out.push(Action::Extract(zip.clone()));
        }
        x += w + 6.0;
        sep(ui, x);
        x += 7.0;
    }

    let r = Rect::from_min_size(pos2(x, cy - 16.0), vec2(36.0, 32.0));
    let id = base.with("more");
    let resp = hot(ui, r, id, true, popup_open(ui, id));
    // 三個點逐一對齊像素，字型的點在小尺寸會糊掉
    for dx in [-6.5, 0.0, 6.5] {
        ui.painter().rect_filled(Rect::from_center_size(pos2(r.center().x - 0.5 + dx, cy + 0.5), vec2(3.0, 3.0)), 1.0, theme::c().text);
    }
    menu::dropdown(&tip(resp, tr!("查看更多")), 260.0, |ui| more_menu(ui, st, &can, d == Density::Compact, out));

    x += 36.0 + 8.0;

    let w = if d == Density::Full { details_w } else { 40.0 };
    let r = Rect::from_min_size(pos2(rect.right() - 10.0 - w, cy - 16.0), vec2(w, 32.0));
    // 內建按鈕先排好，插件的按鈕只用剩下的空間
    addon_buttons(ui, x, r.left() - 8.0, cy, 32.0, base.with("addons"), Spot::Toolbar, st, out);
    let resp = hot(ui, r, base.with("details"), true, st.settings.details_pane);
    let icon_x = if d == Density::Full { r.left() + 7.0 } else { r.left() + 10.0 };
    pic::draw(ui.painter(), pos2(icon_x, cy - 10.0), pic::Vec16::Details, true);
    if d == Density::Full {
        ui.painter().text(pos2(r.left() + 33.0, cy), Align2::LEFT_CENTER, tr!("詳細資料"), theme::body(), theme::c().text);
    }
    if tip(resp, tr!("顯示或隱藏詳細資料窗格 (Alt+P)")).clicked() {
        out.push(Action::ToggleDetailsPane);
    }
}

type EditCommand = ((&'static str, &'static str), pic::Vec16, bool, Action);

fn edit_commands(can: &Can) -> [EditCommand; 6] {
    [
        ((tr!("剪下"), "(Ctrl+X)"), pic::Vec16::Cut, can.cut, Action::Cut),
        ((tr!("複製"), "(Ctrl+C)"), pic::Vec16::Copy, can.copy, Action::Copy),
        ((tr!("貼上"), "(Ctrl+V)"), pic::Vec16::Paste, can.paste, Action::Paste),
        ((tr!("重新命名"), "(F2)"), pic::Vec16::Rename, can.rename, Action::StartRename),
        ((tr!("分享"), ""), pic::Vec16::Share, can.share, Action::Share),
        ((tr!("刪除"), "(Delete)"), pic::Vec16::Delete, can.delete, Action::Delete { permanent: false }),
    ]
}

/// 按住 Shift 刪除 = 永久刪除。
fn with_shift(ui: &Ui, a: Action) -> Action {
    match a {
        Action::Delete { .. } => Action::Delete { permanent: ui.input(|i| i.modifiers.shift) },
        a => a,
    }
}

fn new_menu(ui: &mut Ui, out: &mut Vec<Action>) {
    for (pic, name, keys, action) in [
        (g::NEW_FOLDER, tr!("資料夾"), "Ctrl+Shift+N", Action::NewFolder),
        (g::FILE, tr!("文字文件"), "", Action::NewTextFile),
    ] {
        if menu::item(ui, Item::new(Pic::Glyph(pic), name).keys(keys)).clicked() {
            out.push(action);
            ui.close();
        }
    }
}

fn dot(on: bool) -> Mark {
    if on { Mark::Dot } else { Mark::Off }
}
fn check(on: bool) -> Mark {
    if on { Mark::Check } else { Mark::Off }
}

fn sort_menu(ui: &mut Ui, t: &Tab, out: &mut Vec<Action>) {
    let mut pick = |ui: &mut Ui, on: bool, label: &str, action: Action| {
        if menu::item(ui, Item::new(Pic::None, label).mark(dot(on))).clicked() {
            out.push(action);
            ui.close();
        }
    };
    for k in SortKey::ALL {
        pick(ui, t.sort == k, k.label(), Action::SetSort(k));
    }
    menu::separator(ui);
    pick(ui, t.ascending, tr!("遞增"), Action::SetAscending(true));
    pick(ui, !t.ascending, tr!("遞減"), Action::SetAscending(false));
    menu::separator(ui);
    menu::submenu(ui, Item::new(Pic::None, tr!("分組依據")).mark(Mark::Off), 180.0, |ui| {
        pick(ui, t.group_by.is_none(), tr!("(無)"), Action::SetGroup(None));
        for k in SortKey::ALL {
            pick(ui, t.group_by == Some(k), k.label(), Action::SetGroup(Some(k)));
        }
    });
}

fn view_menu(ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
    for (i, v) in ViewMode::ALL.into_iter().enumerate() {
        let keys = format!("Ctrl+Shift+{}", i + 1);
        let item = Item::new(Pic::View(v), v.label()).keys(&keys).mark(dot(st.tab().view == v));
        if menu::item(ui, item).clicked() {
            out.push(Action::SetView(v));
            ui.close();
        }
    }
    menu::separator(ui);
    let s = &st.settings;
    let pane = Item::new(Pic::Vec(pic::Vec16::Details), tr!("詳細資料窗格")).keys("Alt+P").mark(check(s.details_pane));
    if menu::item(ui, pane).clicked() {
        out.push(Action::ToggleDetailsPane);
        ui.close();
    }
    menu::separator(ui);
    menu::submenu(ui, Item::new(Pic::None, tr!("顯示")).mark(Mark::Off), 200.0, |ui| {
        for (on, name, action) in [
            (s.show_hidden, tr!("隱藏的項目"), Action::ToggleHidden),
            (s.show_extensions, tr!("副檔名"), Action::ToggleExtensions),
            (s.checkboxes, tr!("項目核取方塊"), Action::ToggleCheckboxes),
        ] {
            if menu::item(ui, Item::new(Pic::None, name).mark(check(on))).clicked() {
                out.push(action);
                ui.close();
            }
        }
    });
}

/// 可以一次勾選多個，所以點選後不關閉。
fn filter_menu(ui: &mut Ui, t: &Tab, out: &mut Vec<Action>) {
    for c in FileCategory::ALL {
        if menu::item(ui, Item::new(Pic::None, c.label()).mark(check(t.filter.contains(&c)))).clicked() {
            out.push(Action::ToggleFilter(c));
        }
    }
    menu::separator(ui);
    let clear = Item::new(Pic::None, tr!("清除篩選")).mark(Mark::Off).enabled(!t.filter.is_empty());
    if menu::item(ui, clear).clicked() {
        out.push(Action::ClearFilter);
        ui.close();
    }
}

fn more_menu(ui: &mut Ui, st: &AppState, can: &Can, compact: bool, out: &mut Vec<Action>) {
    let mut row = |ui: &mut Ui, pic: Pic, name: &str, keys: &str, enabled: bool, action: Action| {
        if menu::item(ui, Item::new(pic, name).keys(keys).enabled(enabled)).clicked() {
            out.push(with_shift(ui, action));
            ui.close();
        }
    };
    if compact {
        for ((name, keys), icon, enabled, action) in edit_commands(can) {
            row(ui, Pic::Vec(icon), name, keys.trim_matches(['(', ')']), enabled, action);
        }
        menu::separator(ui);
    }
    if matches!(st.tab().location, Location::ThisPc | Location::Network) {
        row(ui, Pic::Glyph(g::MAP_DRIVE), tr!("連線網路磁碟機…"), "", true, Action::ConnectDrive(None));
        row(ui, Pic::Glyph(g::UNMAP_DRIVE), tr!("中斷網路磁碟機連線…"), "", true, Action::DisconnectDrive(None));
        menu::separator(ui);
    }
    row(ui, Pic::Glyph(g::UNDO), tr!("復原"), "Ctrl+Z", st.ops.can_undo(), Action::Undo);
    row(ui, Pic::Glyph(g::REDO), tr!("重做"), "Ctrl+Y", st.ops.can_redo(), Action::Redo);
    menu::separator(ui);
    let t = st.tab();
    let some = !t.selection.set.is_empty();
    row(ui, Pic::Glyph(g::ZIP), tr!("壓縮成 ZIP 檔案"), "", some && can.write, Action::Compress);
    if let Some(zip) = &can.archive {
        row(ui, Pic::Glyph(g::FOLDER_OPEN), tr!("解壓縮"), "", true, Action::Extract(zip.clone()));
    }
    row(ui, Pic::Glyph(g::LINK), tr!("複製路徑"), "Ctrl+Shift+C", some, Action::CopyPathText);
    menu::separator(ui);
    row(ui, Pic::Glyph(g::SELECT_ALL), tr!("全選"), "Ctrl+A", can.select, Action::SelectAll);
    row(ui, Pic::None, tr!("全部不選"), "", some, Action::SelectNone);
    row(ui, Pic::None, tr!("反向選擇"), "", can.select, Action::InvertSelection);
    menu::separator(ui);
    // 沒有選取時顯示目前資料夾的內容
    let here = t.location.path().map(Path::to_path_buf);
    let enabled = can.real && (some || here.is_some());
    let item = Item::new(Pic::Glyph(g::PROPERTIES), tr!("內容")).keys("Alt+Enter").enabled(enabled);
    if menu::item(ui, item).clicked() {
        out.push(Action::Properties(if some { t.selected_paths() } else { here.into_iter().collect() }));
        ui.close();
    }
}

// ───────────── 狀態列 ─────────────

pub fn show_status(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let gap = if is_flush(ui.ctx()) { 0.0 } else { theme::STATUS_GAP };
    egui::Panel::bottom("status")
        .exact_size(theme::STATUS_H + gap)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(theme::c().status))
        .show(ui, |ui| status(ui, st, out));
}

fn status(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let rect = ui.max_rect();
    let base = ui.scope_id().with("status");
    let cy = rect.top() + 10.5;
    let color = theme::gray(0xde);
    let t = st.tab();
    let searching = t.search_active.is_some();
    let count = match t.location {
        Location::Home if !searching => st.places.quick.len() + st.places.recent.len(),
        Location::ThisPc if !searching => st.places.drives.len(),
        _ => t.visible.len(),
    };

    let mut parts = vec![trf!("{} 個項目", thousands(count))];
    if !t.selection.set.is_empty() {
        let mut p = trf!("已選取 {} 個項目", thousands(t.selection.set.len()));
        if let Some(size) = selected_size(ui.ctx(), t) {
            p.push_str("  ");
            p.push_str(&size);
        }
        parts.push(p);
    }
    if t.loading {
        parts.push(if searching { tr!("正在搜尋…").into() } else { tr!("載入中…").into() });
    }

    let view = t.view;
    // 右側兩顆切換檢視的小鈕；常用與本機頁沒有檢視模式可切換，但設定仍會套用到之後的資料夾
    let mut right = rect.right() - 4.0;
    for (v, pic) in [(ViewMode::Large, ViewMode::Large), (ViewMode::Details, ViewMode::Details)] {
        let r = status_button(rect, right);
        right -= 26.0;
        let on = view == v;
        let resp = hot(ui, r, base.with(v.label()), true, on);
        pic::draw_view(ui.painter(), r.center() - vec2(8.0, 8.0), pic);
        if tip(resp, v.label()).clicked() {
            out.push(Action::SetView(v));
        }
    }

    // 檢視鈕左邊依序是設定、插件、暫存籃
    let r = status_button(rect, right);
    right -= 26.0;
    let resp = hot(ui, r, base.with("settings"), true, false);
    glyph_at(ui, r.center(), g::GEAR, 14.0, theme::gray(0xe0));
    if tip(resp, tr!("設定 (Ctrl+,)")).clicked() {
        out.push(Action::OpenSettings);
    }
    let r = status_button(rect, right);
    right -= 26.0;
    let id = base.with("plugins");
    let resp = hot(ui, r, id, true, popup_open(ui, id));
    glyph_at(ui, r.center(), g::PUZZLE, 14.0, theme::gray(0xe0));
    let waiting = st.host.pending.len();
    if waiting > 0 {
        let at = pos2(r.right() - 5.0, r.top() + 6.0);
        ui.painter().circle_filled(at, 6.0, theme::c().accent);
        let n = if waiting > 9 { "9+".into() } else { waiting.to_string() };
        ui.painter().text(at, Align2::CENTER_CENTER, n, FontId::proportional(8.5), theme::c().on_accent);
    }
    menu::dropdown(&resp, 372.0, |ui| plugin_menu(ui, st, out));
    let text = if waiting > 0 { trf!("插件（有 {} 件事等你確認）", waiting) } else { tr!("插件").into() };
    tip(resp, &text);
    if st.settings.plugins.on(Plugin::Shelf) {
        right = shelf_button(ui, rect, right, base.with("shelf"), st, out);
    }
    right = super::update::badge(ui, rect, right, &st.update, out);
    if st.saving {
        let r = status_button(rect, right);
        right -= 26.0;
        let resp = hot(ui, r, base.with("saver"), true, false);
        glyph_at(ui, r.center(), g::LEAF, 14.0, theme::c().accent);
        if tip(resp, tr!("正在省電，按一下調整")).clicked() {
            out.push(Action::OpenPower);
        }
    }

    // 最多佔一半，項目數量才看得到
    let left = right - (rect.width() * 0.4).min(right - rect.left() - 180.0);
    right = addon_buttons(ui, left, right, rect.top() + 12.0, 22.0, base.with("addons"), Spot::Status, st, out);

    let mut x = rect.left() + 14.0;
    for p in parts {
        let avail = right - x - 8.0;
        if avail < 20.0 {
            break;
        }
        let r = Rect::from_min_max(pos2(x, cy - 10.0), pos2(x + avail, cy + 10.0));
        x += text_clipped(ui, r, Align2::LEFT_CENTER, &p, theme::body(), color).round() + 11.0;
        ui.painter().vline(x + 0.5, (cy - 4.5)..=(cy + 7.5), Stroke::new(1.0, theme::gray(0xf7)));
        x += 12.0;
    }
}

/// 放得下幾個；放不下時要留 `more` 給「其他」按鈕。
fn fit_buttons(widths: &[f32], avail: f32, more: f32) -> usize {
    if widths.iter().sum::<f32>() <= avail {
        return widths.len();
    }
    let mut used = more;
    widths.iter().take_while(|w| { used += **w; used <= avail }).count()
}

/// 插件加的按鈕，靠右排在 `left`–`right` 之間；工具列則靠左。放不下的收進選單。回傳左緣。
#[allow(clippy::too_many_arguments)]
fn addon_buttons(ui: &Ui, left: f32, right: f32, cy: f32, h: f32, base: Id, spot: Spot, st: &AppState, out: &mut Vec<Action>) -> f32 {
    const MORE: f32 = 30.0;
    let all: Vec<(&str, &str, &str, &str)> = st
        .addons
        .list
        .iter()
        .filter(|a| a.on)
        .flat_map(|a| a.manifest.buttons.iter().map(move |b| (a, b)))
        .filter(|(_, b)| b.place == spot)
        .map(|(a, b)| (a.id.as_str(), a.manifest.name.as_str(), b.function.as_str(), b.label.as_str()))
        .collect();
    if all.is_empty() || right - left < MORE {
        return right;
    }
    let widths: Vec<f32> = all.iter().map(|b| (text_width(ui, b.3, theme::body()).ceil() + 38.0).min(180.0)).collect();
    let n = fit_buttons(&widths, right - left, MORE);
    let used = widths[..n].iter().sum::<f32>() + if n < all.len() { MORE } else { 0.0 };
    let start = if spot == Spot::Toolbar { left } else { right - used };
    let mut x = start;
    let c = theme::c();
    for (i, (id, name, function, label)) in all[..n].iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, cy - h / 2.0), vec2(widths[i] - 4.0, h));
        x += widths[i];
        let resp = hot(ui, r, base.with((id, i)), true, st.host.busy(id));
        glyph_at(ui, pos2(r.left() + 13.0, cy), g::PUZZLE, 12.0, c.text_dim);
        text_clipped(ui, r.with_min_x(r.left() + 25.0).with_max_x(r.right() - 6.0), Align2::LEFT_CENTER, label, theme::body(), c.text);
        // 一律說明是哪個插件加的
        if tip(resp, &trf!("{}（插件「{}」）", label, name)).clicked() {
            out.push(Action::AddonButton((*id).into(), (*function).into()));
        }
    }
    if n < all.len() {
        let r = Rect::from_min_size(pos2(x, cy - h / 2.0), vec2(MORE - 4.0, h));
        let id = base.with("more");
        let resp = hot(ui, r, id, true, popup_open(ui, id));
        glyph_at(ui, r.center(), g::MORE, 12.0, c.text);
        menu::dropdown(&tip(resp, tr!("其他插件按鈕")), 260.0, |ui| {
            for (id, name, function, label) in &all[n..] {
                if menu::item(ui, Item::new(Pic::Glyph(g::PUZZLE), label).keys(name)).clicked() {
                    out.push(Action::AddonButton((*id).into(), (*function).into()));
                    ui.close();
                }
            }
        });
    }
    start
}

/// 狀態列上右緣在 `right` 的 24x22 按鈕
fn status_button(bar: Rect, right: f32) -> Rect {
    Rect::from_min_size(pos2(right - 24.0, bar.top() + 1.0), vec2(24.0, 22.0))
}

/// 拼圖選單：每個插件一列，按一下切換，有視窗的可以直接打開。
fn plugin_menu(ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
    if addons::pending(ui, st, out) {
        ui.close();
    }
    if let Some(id) = st.host.look_by() {
        let item = Item::new(Pic::Glyph(g::PALETTE), tr!("還原插件改過的外觀"));
        if menu::item(ui, item).clicked() {
            out.push(Action::AddonResetLook(id.to_owned()));
        }
    }
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, tr!("插件"), theme::bold(14.0), theme::c().text);
    for p in Plugin::ALL {
        let on = st.settings.plugins.on(p);
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
        if !ui.is_rect_visible(r) {
            continue;
        }
        if resp.hovered() || resp.has_focus() {
            ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), 4.0, theme::overlay(12));
        }
        let color = if on { theme::c().text } else { theme::c().text_dim };
        glyph_at(ui, pos2(r.left() + 22.0, r.center().y), p.glyph(), 16.0, color);
        switch(ui, pos2(r.right() - 32.0, r.center().y), on);
        let mut right = r.right() - 64.0;
        if let Some(t) = p.tool().filter(|_| on) {
            let b = Rect::from_min_max(pos2(right - 46.0, r.center().y - 13.0), pos2(right, r.center().y + 13.0));
            right = b.left() - 8.0;
            let resp = ui.interact(b, resp.id.with("open"), Sense::click());
            let fill = if resp.hovered() { theme::c().pill_hover } else { theme::c().pill };
            ui.painter().rect_filled(b, 4.0, fill);
            ui.painter().rect_stroke(b, 4.0, Stroke::new(1.0, theme::c().menu_line), egui::StrokeKind::Inside);
            ui.painter().text(b.center(), Align2::CENTER_CENTER, tr!("開啟"), theme::body(), theme::c().text);
            if resp.clicked() {
                out.push(Action::OpenTool(t));
                ui.close();
            }
        }
        let text = |dy: f32| {
            Rect::from_center_size(pos2(0.0, r.center().y + dy), vec2(0.0, 18.0)).with_min_x(r.left() + 46.0).with_max_x(right)
        };
        text_clipped(ui, text(-9.0), Align2::LEFT_CENTER, p.name(), theme::bold(12.0), color);
        text_clipped(ui, text(9.0), Align2::LEFT_CENTER, p.about(), theme::small(), theme::c().text_dim);
        if resp.on_hover_text(p.about()).clicked() {
            out.push(Action::TogglePlugin(p));
        }
    }
    menu::separator(ui);
    addon_list(ui, st, out);
    ui.add_space(6.0);
}

/// 使用者自己加的插件：點一列看詳細，開關從關到開會先跳出警告。
fn addon_list(ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
    let c = theme::c();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, tr!("自訂插件"), theme::bold(14.0), c.text);
    if st.addons.list.is_empty() {
        let text = tr!("可以加入自己寫的或別人分享的插件。加入前會先檢查它會做什麼。");
        egui::Frame::NONE.inner_margin(Margin { left: 10, right: 10, top: 0, bottom: 8 }).show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).color(c.text_dim)).wrap());
        });
    }
    let mut act = None;
    for a in &st.addons.list {
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
        if !ui.is_rect_visible(r) {
            continue;
        }
        if resp.hovered() || resp.has_focus() {
            ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), 4.0, theme::overlay(12));
        }
        let color = if a.on { c.text } else { c.text_dim };
        let cy = r.center().y;
        glyph_at(ui, pos2(r.left() + 22.0, cy), g::PUZZLE, 16.0, color);
        let mut right = r.right() - 64.0;
        if a.status != Status::Broken {
            let s = pos2(r.right() - 32.0, cy);
            switch(ui, s, a.on);
            if ui.interact(Rect::from_center_size(s, vec2(52.0, 32.0)), resp.id.with("switch"), Sense::click()).clicked() {
                act = Some((Action::AddonToggle(a.id.clone()), !a.on));
            }
        }
        if a.on {
            let w = text_width(ui, tr!("執行"), theme::body()) + 22.0;
            let b = Rect::from_min_max(pos2(right - w, cy - 13.0), pos2(right, cy + 13.0));
            right = b.left() - 8.0;
            let resp = ui.interact(b, resp.id.with("run"), Sense::click());
            ui.painter().rect_filled(b, 4.0, if resp.hovered() { c.pill_hover } else { c.pill });
            ui.painter().rect_stroke(b, 4.0, Stroke::new(1.0, c.menu_line), egui::StrokeKind::Inside);
            ui.painter().text(b.center(), Align2::CENTER_CENTER, tr!("執行"), theme::body(), c.text);
            if resp.clicked() {
                act = Some((Action::AddonRun(a.id.clone()), true));
            }
        }
        let state = match a.status {
            Status::Ready => None,
            Status::Unreviewed => Some(tr!("需要檢查")),
            Status::Broken => Some(tr!("無法讀取")),
        };
        if let Some(s) = state {
            right = addons::tag(ui, right, cy, s) - 8.0;
        }
        let text = |dy: f32| Rect::from_min_max(pos2(r.left() + 46.0, cy + dy - 9.0), pos2(right, cy + dy + 9.0));
        text_clipped(ui, text(-9.0), Align2::LEFT_CENTER, &a.manifest.name, theme::bold(12.0), color);
        let about = if a.on && !a.hotkey.is_empty() { format!("{}　{}", a.hotkey, a.manifest.about) } else { a.manifest.about.clone() };
        text_clipped(ui, text(9.0), Align2::LEFT_CENTER, &about, theme::small(), c.text_dim);
        if resp.on_hover_text(&a.manifest.about).clicked() && a.status != Status::Broken {
            act = Some((Action::AddonInfo(a.id.clone()), true));
        }
    }
    if menu::item(ui, Item::new(Pic::Glyph(g::ADD), tr!("新增自訂插件…"))).clicked() {
        act = Some((Action::Pick(Pick::Plugin), true));
    }
    if menu::item(ui, Item::new(Pic::Glyph(g::FOLDER_OPEN), tr!("開啟插件資料夾"))).clicked() {
        act = Some((Action::OpenDataFolder, true));
    }
    // 關掉開關時留在選單裡，其餘的都會開別的視窗
    if let Some((a, close)) = act {
        out.push(a);
        if close {
            ui.close();
        }
    }
}

/// Windows 11 的切換開關
fn switch(ui: &Ui, center: Pos2, on: bool) {
    let r = Rect::from_center_size(center, vec2(40.0, 20.0));
    let p = ui.painter();
    if on {
        p.rect_filled(r, 10.0, theme::c().accent);
        p.circle_filled(pos2(r.right() - 10.0, center.y), 6.0, theme::c().on_accent);
    } else {
        p.rect_stroke(r, 10.0, Stroke::new(1.0, theme::c().text_dim), egui::StrokeKind::Inside);
        p.circle_filled(pos2(r.left() + 10.0, center.y), 5.0, theme::c().text_dim);
    }
}

/// 暫存籃：可以把檔案拖到按鈕上，按下去看內容。回傳左緣。
fn shelf_button(ui: &Ui, bar: Rect, right: f32, id: Id, st: &mut AppState, out: &mut Vec<Action>) -> f32 {
    let n = st.shelf.len();
    let label = if n > 0 { thousands(n) } else { String::new() };
    let extra = if n > 0 { text_width(ui, &label, theme::small()) + 5.0 } else { 0.0 };
    let mut r = status_button(bar, right);
    r.min.x -= extra;
    let resp = hot(ui, r, id, true, popup_open(ui, id));
    let c = theme::gray(0xe0);
    glyph_at(ui, pos2(r.left() + 12.0, r.center().y), g::SHELF, 14.0, if n > 0 { theme::c().accent } else { c });
    if n > 0 {
        ui.painter().text(pos2(r.left() + 22.0, r.center().y), Align2::LEFT_CENTER, &label, theme::small(), c);
    }
    shelf_drop(&resp, r, out);
    shelf_drag(ui, out);
    if let Some(panel) = menu::dropdown(&resp, 320.0, |ui| shelf_menu(ui, st, out)) {
        shelf_drop(&panel, panel.rect, out);
    }
    tip(resp, tr!("暫存籃：把檔案拖到這裡，或在檔案上按右鍵加入"));
    r.left() - 2.0
}

fn shelf_drag_id() -> Id {
    Id::unique("shelf_drag")
}

/// 從暫存籃拖出來的檔案：在游標旁顯示名稱；離開視窗就改用系統的拖放，可以放到其他程式。
/// 放到資料夾或檔案清單上，由那些地方自己處理。
fn shelf_drag(ui: &Ui, out: &mut Vec<Action>) {
    let ctx = ui.ctx();
    if !ctx.data(|d| d.get_temp::<bool>(shelf_drag_id())).unwrap_or(false) {
        return;
    }
    let Some(paths) = egui::DragAndDrop::payload::<Vec<std::path::PathBuf>>(ctx) else {
        ctx.data_mut(|d| d.remove::<bool>(shelf_drag_id()));
        return;
    };
    if ctx.input(|i| i.pointer.any_released()) {
        return;
    }
    let gone = crate::backend::drop::leaving(ctx);
    let Some(pos) = ctx.pointer_latest_pos().filter(|p| !gone && ctx.content_rect().contains(*p)) else {
        egui::DragAndDrop::clear_payload(ctx);
        ctx.stop_dragging();
        ctx.data_mut(|d| d.remove::<bool>(shelf_drag_id()));
        out.push(Action::DragOut(paths.to_vec()));
        return;
    };
    let name = paths.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    egui::Area::new(shelf_drag_id().with("ghost"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(pos + vec2(14.0, 14.0))
        .show(ctx, |ui| {
            Frame::popup(ui.style()).inner_margin(Margin::symmetric(8, 6)).corner_radius(4.0).show(ui, |ui| {
                ui.set_max_width(320.0);
                ui.add(egui::Label::new(name).truncate());
            });
        });
    ctx.request_repaint();
}

/// 按鈕和打開的面板都可以放檔案進來。
fn shelf_drop(resp: &Response, frame: Rect, out: &mut Vec<Action>) {
    if resp.dnd_hover_payload::<Vec<std::path::PathBuf>>().is_none() {
        return;
    }
    let p = resp.ctx.layer_painter(resp.layer_id);
    p.rect_stroke(frame, 4.0, Stroke::new(1.0, theme::c().accent), egui::StrokeKind::Inside);
    // 只是記下來，來源不會變
    crate::backend::drop::offer(true);
    if let Some(p) = resp.dnd_release_payload::<Vec<std::path::PathBuf>>() {
        out.push(Action::ShelfAdd(p.to_vec()));
    }
}

fn shelf_menu(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    if st.shelf.is_empty() {
        menu::note(ui, tr!("暫存籃是空的。把檔案拖到這裡收集起來。"));
        return;
    }
    let here = st.tab().search_active.is_none() && st.tab().location.path().is_some();
    let mut row = |ui: &mut Ui, pic, text: &str, on: bool, a: Action| {
        if menu::item(ui, Item::new(pic, text).enabled(on)).clicked() {
            out.push(a);
            ui.close();
        }
    };
    row(ui, Pic::Glyph(g::COPY), tr!("全部複製到這個資料夾"), here, Action::ShelfPut { copy: true });
    row(ui, Pic::Glyph(g::CUT), tr!("全部移動到這個資料夾"), here, Action::ShelfPut { copy: false });
    row(ui, Pic::Glyph(g::DELETE), tr!("清空暫存籃（檔案不會被刪除）"), true, Action::ShelfClear);
    menu::separator(ui);
    let px = (16.0 * ui.ctx().pixels_per_point()).round() as u32;
    let max = 200;
    for (p, dir) in st.shelf.iter().take(max) {
        // 圖示由加入時記下的種類和副檔名決定，不為了這份清單去讀磁碟
        let key = if dir {
            IconKey::Folder
        } else {
            IconKey::Ext(p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default())
        };
        let tex = st.icons.get(&key, px);
        let pic = Pic::Tex(tex, if dir { g::FOLDER } else { g::FILE });
        let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
        let (resp, remove) = menu::item_with_button(ui, Item::new(pic, &name).draggable(), tr!("移除"));
        if remove.clicked() {
            out.push(Action::ShelfRemove(p.to_path_buf()));
        }
        let resp = resp.on_hover_text(p.display().to_string());
        if resp.double_clicked() {
            out.push(Action::Open(vec![p.to_path_buf()]));
            ui.close();
        }
        if resp.drag_started_by(PointerButton::Primary) {
            // 收起面板，底下的資料夾才放得到；拖出視窗就交給系統，可以放到其他程式
            egui::DragAndDrop::set_payload(ui.ctx(), vec![p.to_path_buf()]);
            ui.ctx().data_mut(|d| d.insert_temp(shelf_drag_id(), true));
            ui.close();
        }
    }
    if st.shelf.len() > max {
        menu::note(ui, &trf!("…還有 {} 個", st.shelf.len() - max));
    }
}

fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut r = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            r.push(',');
        }
        r.push(c);
    }
    r
}

/// 選取中含有資料夾時與 Windows 一樣不顯示大小。
fn selected_size(ctx: &Context, t: &Tab) -> Option<String> {
    let compute = || {
        let mut total = 0;
        for e in t.selected_entries() {
            total += e.size.filter(|_| !e.is_dir())?;
        }
        (t.visible.len() > 0 && total > 0).then(|| format_size(total))
    };
    if t.entries.len() < 2000 {
        return compute();
    }
    // 數萬筆時每個 frame 都逐一查表太慢，隔一小段時間才重算
    let now = ctx.input(|i| i.time);
    let key = (t.id, t.selection.set.len(), t.entries.len(), t.selection.focus.clone());
    let cached = ctx.data(|d| d.get_temp::<State>(state_id())).and_then(|s| s.size_cache);
    if let Some(c) = cached
        && c.key == key
        && now - c.at < 0.5
    {
        return c.text;
    }
    let text = compute();
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<State>(state_id()).size_cache =
            Some(SizeCache { key, at: now, text: text.clone() });
    });
    text
}

// ───────────── 向量圖示 ─────────────

/// 指令列的雙色小圖示。系統字型只有單色版本，所以依截圖用 1px 線條重畫。
pub mod pic {
    use super::*;

    /// 選單項目左邊的圖。
    pub enum Pic {
        None,
        Glyph(&'static str),
        Vec(Vec16),
        View(ViewMode),
        /// 系統圖示，附上還沒載入時的替代字元
        Tex(Option<IconTex>, &'static str),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Vec16 {
        New,
        Cut,
        Copy,
        Paste,
        Rename,
        Share,
        Delete,
        Sort,
        View,
        Filter,
        Details,
    }

    /// `o` 是 20x20 畫布的左上角，座標直接取自截圖的像素。
    pub fn draw(p: &egui::Painter, o: Pos2, icon: Vec16, enabled: bool) {
        let (gray, blue) = if enabled { theme::c().icon } else { theme::c().icon_off };
        let (gray, blue) = (Stroke::new(1.0, gray), Stroke::new(1.0, blue));
        let at = |&(x, y): &(f32, f32)| o + vec2(x, y);
        let line = |s: Stroke, pts: &[(f32, f32)]| {
            p.line(pts.iter().map(at).collect(), s);
        };
        let closed = |s: Stroke, pts: &[(f32, f32)]| {
            p.add(egui::Shape::closed_line(pts.iter().map(at).collect(), s));
        };
        let ring = |s: Stroke, c: (f32, f32), r: f32| {
            p.circle_stroke(at(&c), r, s);
        };
        let rect = |s: Stroke, a: (f32, f32), b: (f32, f32), r: f32| {
            p.rect_stroke(Rect::from_min_max(at(&a), at(&b)), r, s, egui::StrokeKind::Middle);
        };
        match icon {
            Vec16::New => {
                ring(gray, (9.5, 9.5), 6.7);
                line(blue, &[(6.0, 9.5), (13.0, 9.5)]);
                line(blue, &[(9.5, 6.0), (9.5, 13.0)]);
            }
            Vec16::Cut => {
                line(gray, &[(4.7, 2.7), (10.9, 12.6)]);
                line(gray, &[(13.3, 2.7), (7.1, 12.6)]);
                ring(blue, (5.0, 14.9), 2.4);
                ring(blue, (13.0, 14.9), 2.4);
            }
            Vec16::Copy => {
                line(
                    gray,
                    &[(6.0, 6.5), (4.0, 6.5), (2.9, 7.0), (2.5, 8.0), (2.5, 15.0), (2.9, 16.1), (4.0, 16.5), (9.3, 16.5), (10.5, 15.8)],
                );
                rect(blue, (7.5, 3.5), (15.5, 13.5), 1.6);
            }
            Vec16::Paste => {
                line(gray, &[(7.0, 17.5), (2.5, 17.5), (2.5, 3.5), (5.0, 3.5)]);
                line(gray, &[(11.0, 3.5), (13.5, 3.5), (13.5, 6.0)]);
                rect(gray, (5.5, 2.5), (10.5, 4.5), 1.0);
                rect(blue, (8.5, 7.5), (15.5, 17.5), 0.8);
            }
            Vec16::Rename => {
                line(gray, &[(10.0, 4.5), (3.3, 4.5), (1.9, 5.1), (1.5, 6.3), (1.5, 13.7), (1.9, 14.9), (3.3, 15.5), (10.0, 15.5)]);
                line(gray, &[(13.0, 4.5), (14.7, 4.5), (16.1, 5.1), (16.5, 6.3), (16.5, 13.7), (16.1, 14.9), (14.7, 15.5), (13.0, 15.5)]);
                line(blue, &[(11.5, 2.5), (11.5, 17.5)]);
                line(blue, &[(9.0, 2.5), (14.0, 2.5)]);
                line(blue, &[(9.0, 17.5), (14.0, 17.5)]);
                line(blue, &[(3.4, 13.0), (6.5, 6.2), (9.6, 13.0)]);
                line(blue, &[(4.6, 10.6), (8.4, 10.6)]);
            }
            Vec16::Share => {
                line(
                    gray,
                    &[(8.0, 4.5), (4.2, 4.5), (2.9, 5.0), (2.5, 6.2), (2.5, 14.8), (2.9, 16.0), (4.2, 16.5), (12.8, 16.5), (14.1, 16.0), (14.5, 14.8), (14.5, 13.0)],
                );
                closed(
                    blue,
                    &[(11.6, 3.3), (16.4, 8.2), (11.6, 12.8), (11.6, 10.0), (8.5, 10.4), (5.2, 12.8), (6.2, 9.3), (8.4, 7.1), (11.6, 6.3)],
                );
            }
            Vec16::Delete => {
                line(gray, &[(1.5, 4.5), (16.5, 4.5)]);
                line(gray, &[(7.4, 4.4), (7.6, 3.1), (8.4, 2.5), (10.2, 2.5), (11.0, 3.1), (11.2, 4.4)]);
                line(gray, &[(2.8, 4.5), (4.3, 16.2), (5.5, 17.5), (12.9, 17.5), (14.1, 16.2), (15.6, 4.5)]);
                line(gray, &[(7.5, 8.0), (7.5, 14.0)]);
                line(gray, &[(10.5, 8.0), (10.5, 14.0)]);
            }
            Vec16::Sort => {
                line(gray, &[(6.5, 4.2), (6.5, 16.0)]);
                line(gray, &[(2.6, 8.4), (6.5, 4.5), (10.4, 8.4)]);
                line(blue, &[(13.5, 4.0), (13.5, 15.8)]);
                line(blue, &[(9.6, 11.6), (13.5, 15.5), (17.4, 11.6)]);
            }
            Vec16::View => {
                rect(gray, (2.5, 4.5), (7.5, 8.5), 1.4);
                rect(gray, (2.5, 11.5), (7.5, 15.5), 1.4);
                line(gray, &[(10.3, 5.5), (17.6, 5.5)]);
                line(gray, &[(10.3, 12.5), (17.6, 12.5)]);
            }
            Vec16::Filter => closed(
                gray,
                &[(3.0, 3.5), (17.0, 3.5), (17.5, 4.8), (11.5, 10.6), (11.5, 17.2), (8.5, 15.3), (8.5, 10.6), (2.5, 4.8)],
            ),
            Vec16::Details => {
                line(gray, &[(11.0, 4.5), (4.2, 4.5), (2.9, 5.0), (2.5, 6.2), (2.5, 13.8), (2.9, 15.0), (4.2, 15.5), (11.0, 15.5)]);
                closed(blue, &[(11.5, 4.5), (15.8, 4.5), (17.1, 5.0), (17.5, 6.2), (17.5, 13.8), (17.1, 15.0), (15.8, 15.5), (11.5, 15.5)]);
                for y in [8.5, 10.5, 12.5] {
                    line(blue, &[(13.0, y), (16.0, y)]);
                }
            }
        }
    }

    /// 八種檢視的 16x16 示意圖；`o` 是左上角。
    pub fn draw_view(p: &egui::Painter, o: Pos2, v: ViewMode) {
        let s = Stroke::new(1.0, theme::c().icon.0);
        let boxed = |x: f32, y: f32, w: f32, h: f32| {
            let r = Rect::from_min_size(o + vec2(x + 0.5, y + 0.5), vec2(w - 1.0, h - 1.0));
            p.rect_stroke(r, 1.2, s, egui::StrokeKind::Middle);
        };
        let line = |x0: f32, x1: f32, y: f32| {
            p.hline((o.x + x0)..=(o.x + x1), o.y + y + 0.5, s);
        };
        match v {
            ViewMode::ExtraLarge => boxed(1.0, 1.0, 14.0, 14.0),
            ViewMode::Large => {
                boxed(1.0, 2.0, 14.0, 10.0);
                line(4.0, 12.0, 14.0);
            }
            ViewMode::Medium => {
                for (x, y) in [(1.0, 1.0), (9.0, 1.0), (1.0, 9.0), (9.0, 9.0)] {
                    boxed(x, y, 6.0, 6.0);
                }
            }
            ViewMode::Small => {
                for (x, y) in [(1.0, 1.0), (6.0, 1.0), (11.0, 1.0), (1.0, 6.0), (6.0, 6.0), (11.0, 6.0), (1.0, 11.0), (6.0, 11.0), (11.0, 11.0)] {
                    boxed(x, y, 4.0, 4.0);
                }
            }
            ViewMode::List => {
                for y in [2.0, 6.0, 10.0, 14.0] {
                    line(1.0, 7.0, y);
                    line(9.0, 15.0, y);
                }
            }
            ViewMode::Details => {
                for y in [2.0, 6.0, 10.0, 14.0] {
                    line(1.0, 3.0, y);
                    line(5.0, 15.0, y);
                }
            }
            ViewMode::Tiles => {
                for y in [2.0, 9.0] {
                    boxed(1.0, y, 6.0, 5.0);
                    line(9.0, 15.0, y);
                    line(9.0, 13.0, y + 3.0);
                }
            }
            ViewMode::Content => {
                boxed(1.0, 2.0, 5.0, 12.0);
                for y in [2.0, 6.0, 10.0, 13.0] {
                    line(8.0, 15.0, y);
                }
            }
        }
    }
}

// ───────────── 選單 ─────────────

/// Win11 樣式的下拉選單；sidebar.rs 也用這一套。
pub mod menu {
    use eframe::egui::containers::menu::{MenuState, SubMenu};
    use eframe::egui::{PopupCloseBehavior, SetOpenCommand};

    use super::*;

    pub const ROW_H: f32 = 32.0;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Mark {
        /// 這個選單沒有勾選欄
        None,
        Off,
        Dot,
        Check,
    }

    pub struct Item<'a> {
        pic: Pic,
        label: &'a str,
        keys: &'a str,
        mark: Mark,
        enabled: bool,
        strong: bool,
        drag: bool,
    }

    impl<'a> Item<'a> {
        pub fn new(pic: Pic, label: &'a str) -> Self {
            Item { pic, label, keys: "", mark: Mark::None, enabled: true, strong: false, drag: false }
        }
        pub fn keys(mut self, k: &'a str) -> Self {
            self.keys = k;
            self
        }
        pub fn mark(mut self, m: Mark) -> Self {
            self.mark = m;
            self
        }
        pub fn enabled(mut self, e: bool) -> Self {
            self.enabled = e;
            self
        }
        pub fn strong(mut self, s: bool) -> Self {
            self.strong = s;
            self
        }
        /// 可以拖曳（例如把暫存籃裡的檔案拖出去）
        pub fn draggable(mut self) -> Self {
            self.drag = true;
            self
        }
    }

    /// 點擊 `resp` 開關的下拉選單。打開時回傳整個面板。
    pub fn dropdown(resp: &Response, width: f32, content: impl FnOnce(&mut Ui)) -> Option<Response> {
        show(Popup::menu(resp).gap(4.0), width, content)
    }

    /// 在 `resp` 上按右鍵打開，位置固定在按下的地方。
    pub fn context(resp: &Response, width: f32, content: impl FnOnce(&mut Ui)) {
        let set = resp.secondary_clicked().then_some(SetOpenCommand::Bool(true));
        show(Popup::menu(resp).open_memory(set).at_pointer_fixed(), width, content);
    }

    fn show(popup: Popup<'_>, width: f32, content: impl FnOnce(&mut Ui)) -> Option<Response> {
        let r = popup.close_behavior(PopupCloseBehavior::CloseOnClickOutside).show(|ui| body(ui, width, content));
        r.map(|r| r.response)
    }

    fn body(ui: &mut Ui, width: f32, content: impl FnOnce(&mut Ui)) {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        // 視窗太矮時整個選單可以捲動，不會有項目落在畫面外
        let max_h = (ui.ctx().content_rect().height() - 20.0).max(ROW_H);
        // egui 的彈出視窗預設最高只有 400
        ui.set_max_height(max_h);
        egui::ScrollArea::vertical().max_height(max_h).auto_shrink([false, true]).show(ui, content);
    }

    pub fn item(ui: &mut Ui, it: Item) -> Response {
        row(ui, it, false, None).0
    }

    /// 右邊多一顆小按鈕的項目。回傳（整列, 按鈕）。
    pub fn item_with_button(ui: &mut Ui, it: Item, button: &str) -> (Response, Response) {
        let (resp, b) = row(ui, it, false, Some(button));
        let b = b.unwrap_or_else(|| resp.clone());
        (resp, b)
    }

    fn row(ui: &mut Ui, it: Item, sub: bool, button: Option<&str>) -> (Response, Option<Response>) {
        let sense = match (it.enabled, it.drag) {
            (false, _) => Sense::hover(),
            (true, false) => Sense::click(),
            (true, true) => Sense::click_and_drag(),
        };
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), sense);
        // 按鈕疊在整列上面，後登記的才接得到滑鼠
        let button = button.map(|label| {
            let w = text_width(ui, label, theme::small()) + 20.0;
            let b = Rect::from_min_size(pos2(r.right() - 6.0 - w, r.center().y - 11.0), vec2(w, 22.0));
            (label, b, ui.interact(b, resp.id.with("button"), if it.enabled { Sense::click() } else { Sense::hover() }))
        });
        if !ui.is_rect_visible(r) {
            return (resp, button.map(|b| b.2));
        }
        let open = sub
            && MenuState::from_ui(ui, |s, _| s.open_item == Some(SubMenu::id_from_widget_id(resp.id)));
        let on_button = button.as_ref().is_some_and(|b| b.2.hovered());
        if it.enabled && (resp.hovered() || resp.has_focus() || open || on_button) {
            let a = if resp.is_pointer_button_down_on() { 10 } else { 16 };
            ui.painter().rect_filled(r.shrink2(vec2(0.0, 1.0)), 4.0, theme::overlay(a));
        }
        let cy = r.center().y;
        let color = if it.enabled { theme::c().text } else { theme::c().text_disabled };
        let mut x = r.left() + 6.0;
        match it.mark {
            Mark::None => {}
            Mark::Off => x += 22.0,
            Mark::Dot => {
                ui.painter().circle_filled(pos2(x + 9.0, cy), 2.5, color);
                x += 22.0;
            }
            Mark::Check => {
                glyph_at(ui, pos2(x + 9.0, cy), g::CHECK, 12.0, color);
                x += 22.0;
            }
        }
        let c = pos2(x + 13.0, cy);
        let has_pic = !matches!(it.pic, Pic::None);
        match it.pic {
            Pic::None => {}
            // 叉號的字形會撐滿整個格子，同樣字級看起來太大
            Pic::Glyph(s) => glyph_at(ui, c, s, if s == g::CLOSE { 11.0 } else { 16.0 }, color),
            Pic::Vec(v) => pic::draw(ui.painter(), c - vec2(10.0, 10.0), v, it.enabled),
            Pic::View(v) => pic::draw_view(ui.painter(), c - vec2(8.0, 8.0), v),
            Pic::Tex(t, fallback) => paint_icon(ui, Rect::from_center_size(c, vec2(16.0, 16.0)), t, fallback, 1.0),
        }
        // 沒有勾選欄的選單，沒圖示的項目也要和有圖示的對齊
        x += if has_pic || it.mark == Mark::None { 32.0 } else { 4.0 };

        let mut right = r.right() - 12.0;
        if let Some((label, b, br)) = &button {
            let a = if br.is_pointer_button_down_on() {
                8
            } else if br.hovered() || br.has_focus() {
                28
            } else {
                12
            };
            ui.painter().rect_filled(*b, 4.0, theme::overlay(a));
            ui.painter().rect_stroke(*b, 4.0, Stroke::new(1.0, theme::c().menu_line), egui::StrokeKind::Inside);
            ui.painter().text(b.center(), Align2::CENTER_CENTER, *label, theme::small(), color);
            right = b.left() - 8.0;
        }
        if sub {
            glyph_at(ui, pos2(right - 2.0, cy), g::CHEVRON_RIGHT, 9.0, color);
            right -= 16.0;
        }
        if !it.keys.is_empty() {
            let c = theme::gray(if it.enabled { 0x9d } else { 0x5a });
            let w = text_width(ui, it.keys, theme::small());
            ui.painter().text(pos2(right, cy), Align2::RIGHT_CENTER, it.keys, theme::small(), c);
            right -= w + 12.0;
        }
        let font = if it.strong { theme::bold(12.0) } else { theme::body() };
        let text = Rect::from_min_max(pos2(x, r.top()), pos2(right.max(x), r.bottom()));
        let mut job = LayoutJob::simple_singleline(it.label.to_owned(), font, color);
        job.wrap = TextWrapping::truncate_at_width(text.width());
        let galley = ui.painter().layout_job(job);
        let cut = galley.elided;
        ui.painter().galley(pos2(x, cy - galley.size().y / 2.0), galley, color);
        let resp = if cut { resp.on_hover_text(it.label) } else { resp };
        (resp, button.map(|b| b.2))
    }

    pub fn submenu(ui: &mut Ui, it: Item, width: f32, content: impl FnOnce(&mut Ui)) {
        let resp = row(ui, it, true, None).0;
        SubMenu::new().show(ui, &resp, |ui| body(ui, width, content));
    }

    /// 不能點的說明文字，例如「載入中…」。
    pub fn note(ui: &mut Ui, text: &str) {
        item(ui, Item::new(Pic::None, text).enabled(false));
    }

    pub fn separator(ui: &mut Ui) {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
        ui.painter().hline(r.expand2(vec2(4.0, 0.0)).x_range(), r.center().y, Stroke::new(1.0, theme::c().menu_line));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_addon_buttons_go_into_a_menu() {
        assert_eq!(fit_buttons(&[50.0, 50.0], 100.0, 30.0), 2);
        assert_eq!(fit_buttons(&[50.0, 50.0, 50.0], 130.0, 30.0), 2);
        assert_eq!(fit_buttons(&[50.0, 50.0, 50.0], 129.0, 30.0), 1);
        assert_eq!(fit_buttons(&[50.0], 40.0, 30.0), 0);
    }

    #[test]
    fn crumbs_collapse_from_left() {
        let w = [50.0, 60.0, 70.0, 80.0];
        assert_eq!(fit_crumbs(&w, 260.0, 28.0), 0);
        assert_eq!(fit_crumbs(&w, 259.0, 28.0), 1);
        assert_eq!(fit_crumbs(&w, 180.0, 28.0), 2);
        // 再窄也保留最後一段（之後以「…」截斷）
        assert_eq!(fit_crumbs(&w, 20.0, 28.0), 3);
        assert_eq!(fit_crumbs(&[], 20.0, 28.0), 0);
    }

    #[test]
    fn tabs_shrink_then_scroll() {
        assert_eq!(tab_layout(1000.0, 1), (240.0, 240.0));
        assert_eq!(tab_layout(1000.0, 5), (200.0, 1000.0));
        assert_eq!(tab_layout(1000.0, 50), (80.0, 1000.0));
    }

    #[test]
    fn density_steps() {
        assert_eq!(density(900.0, 800.0, 600.0), Density::Full);
        assert_eq!(density(700.0, 800.0, 600.0), Density::Icons);
        assert_eq!(density(500.0, 800.0, 600.0), Density::Compact);
    }

    #[test]
    fn search_waits_for_ime() {
        assert!(!search_due(0.0, 0.3, false));
        assert!(search_due(0.0, 0.4, false));
        assert!(!search_due(0.0, 9.0, true));
    }

    #[test]
    fn search_box_matches_reference() {
        assert_eq!(search_width(1909.0 - 201.0), 499.0);
        assert!(search_width(309.0) < 130.0);
    }

    #[test]
    fn thousands_separator() {
        assert_eq!(thousands(28), "28");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn zip_only() {
        assert!(is_zip(Path::new(r"C:\a.ZIP")));
        assert!(!is_zip(Path::new(r"C:\zip")));
    }
}
