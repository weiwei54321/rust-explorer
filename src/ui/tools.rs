//! 插件開的視窗：命令面板、批次重新命名、空間分析、尋找重複檔案、檔案雜湊值。
//!
//! 開啟時先把需要的資料抄一份，之後每個 frame 只畫圖；會碰磁碟的都交給 `scan::Task`。

use std::collections::{HashMap, HashSet};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use eframe::egui::{
    self, Align2, Color32, Context, CornerRadius, Event, Frame, Id, ImeEvent, Key, Margin, Modal, Modifiers, Order,
    Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2, vec2,
};

use super::text_clipped;
use crate::backend::dialog::Pick;
use crate::backend::hash::{self, Algorithm};
use crate::backend::listing::format_size;
use crate::backend::scan::{self, Node, Same, Seen, Task};
use crate::backend::{ops, places, zipfs};
use crate::i18n;
use crate::model::*;
use crate::plugins::{Plugin, Tool};
use crate::tags;
use crate::theme::{self, g};

pub struct OpenTool {
    /// 標題列的圖示與文字；自己畫標題的視窗不用
    head: (&'static str, &'static str),
    state: State,
}

enum State {
    /// 沒有東西可以處理，說明原因
    Nothing(&'static str),
    Palette(Palette),
    Rename(Rename),
    Same(Duplicates),
    Hash(Checksum),
    Settings(super::settings::View),
    Update(super::update::View),
    Takeover(super::takeover::View),
    Addon(super::addons::Review),
    Confirm(super::addons::Confirm),
    Message(super::addons::Message),
    Ask(super::addons::Ask),
    Gate(super::addons::Gate),
}

impl OpenTool {
    fn other(state: State) -> Self {
        OpenTool { head: ("", ""), state }
    }
    pub fn settings() -> Self {
        Self::other(State::Settings(Default::default()))
    }
    pub fn power() -> Self {
        Self::other(State::Settings(super::settings::View::power()))
    }
    pub fn advanced() -> Self {
        Self::other(State::Settings(super::settings::View::advanced()))
    }
    /// 取代檔案總管的確認視窗；`broken`：改成提示登錄指向的程式不見了
    pub fn takeover(broken: Option<crate::backend::takeover::Broken>) -> Self {
        Self::other(State::Takeover(super::takeover::View { broken }))
    }
    pub fn update() -> Self {
        Self::other(State::Update(Default::default()))
    }
    /// 自訂插件的檢查結果
    pub fn addon(r: super::addons::Review) -> Self {
        Self::other(State::Addon(r))
    }
    /// 執行前讓使用者看插件要做什麼
    pub fn confirm(c: super::addons::Confirm) -> Self {
        Self::other(State::Confirm(c))
    }
    pub fn message(m: super::addons::Message) -> Self {
        Self::other(State::Message(m))
    }
    /// 插件問使用者問題
    pub fn ask(a: super::addons::Ask) -> Self {
        Self::other(State::Ask(a))
    }
    /// 插件能讀檔案又能連網，執行前先問
    pub fn gate(g: super::addons::Gate) -> Self {
        Self::other(State::Gate(g))
    }
    /// 關係到安全或設定的視窗；這時插件不能改外觀，警告才不會被弄得看不清楚
    pub fn trusted(&self) -> bool {
        matches!(self.state, State::Settings(_) | State::Update(_) | State::Takeover(_) | State::Addon(_) | State::Confirm(_) | State::Ask(_) | State::Gate(_))
    }

    pub fn new(tool: Tool, ctx: &Context, st: &AppState) -> Self {
        let state = match tool {
            Tool::Palette => State::Palette(Palette::new(st)),
            Tool::BatchRename => Rename::new(st),
            // 可以分析時由 `open_disk` 開浮動視窗，這裡只說明開不了的原因
            Tool::DiskMap => State::Nothing(disk_target(st).err().unwrap_or_default()),
            Tool::Duplicates => match st.tab().location.path() {
                None => State::Nothing(tr!("請先開啟要尋找的資料夾。")),
                Some(p) if !scan::allowed(p) => State::Nothing(tr!("網路位置和壓縮檔裡面不支援這項功能。")),
                Some(p) => State::Same(Duplicates::new(ctx, p.to_path_buf())),
            },
            Tool::Checksum => match file_target(st) {
                None => State::Nothing(tr!("請先選取一個檔案。")),
                Some(p) if zipfs::inside(&p).is_some() => State::Nothing(tr!("請先把檔案從壓縮檔解壓縮出來。")),
                Some(p) => State::Hash(Checksum::new(ctx, p)),
            },
        };
        let p = tool.plugin();
        OpenTool { head: (p.glyph(), p.name()), state }
    }
}

pub fn show(ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
    let Some(mut t) = st.tool.take() else { return };
    let (glyph, title) = t.head;
    match &mut t.state {
        State::Palette(p) => p.show(ctx, out),
        State::Nothing(m) => {
            card(ctx, glyph, title, vec2(380.0, 0.0), out, |ui, _| {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(*m).color(theme::c().text_dim));
                ui.add_space(8.0);
            });
        }
        State::Rename(r) => card(ctx, glyph, title, vec2(720.0, 600.0), out, |ui, out| r.show(ui, out)),
        State::Same(d) => card(ctx, glyph, title, vec2(780.0, 640.0), out, |ui, out| d.show(ui, out)),
        State::Hash(h) => card(ctx, glyph, title, vec2(620.0, 0.0), out, |ui, out| h.show(ui, out)),
        State::Settings(v) => v.show(ctx, st, out),
        State::Update(v) => v.show(ctx, st, out),
        State::Takeover(v) => v.show(ctx, st, out),
        State::Addon(v) => v.show(ctx, st, out),
        State::Confirm(v) => v.show(ctx, st, out),
        State::Message(v) => v.show(ctx, st, out),
        State::Ask(v) => v.show(ctx, st, out),
        State::Gate(v) => v.show(ctx, st, out),
    }
    st.tool = Some(t);
}

// ───────────── 要處理的對象 ─────────────

fn known_folder(st: &AppState, p: &Path) -> bool {
    st.tab().entries.iter().any(|e| e.is_dir() && e.path == p)
        || st.places.quick.iter().any(|q| q.path == p)
        || st.places.drives.iter().any(|d| d.path == p)
}

/// 單獨選取的資料夾，否則是目前所在的資料夾。
fn folder_target(st: &AppState) -> Option<PathBuf> {
    match st.tab().selected_paths().as_slice() {
        [p] if known_folder(st, p) => Some(p.clone()),
        _ => st.tab().location.path().map(Path::to_path_buf),
    }
}

/// 空間分析要看的資料夾，或不能分析的原因
fn disk_target(st: &AppState) -> Result<PathBuf, &'static str> {
    match folder_target(st) {
        None => Err(tr!("請先開啟或選取一個資料夾。")),
        Some(p) if !scan::allowed(&p) => Err(tr!("網路位置和壓縮檔裡面不支援這項功能。")),
        Some(p) => Ok(p),
    }
}

fn file_target(st: &AppState) -> Option<PathBuf> {
    match st.tab().selected_paths().as_slice() {
        [p] if !known_folder(st, p) => Some(p.clone()),
        _ => None,
    }
}

// ───────────── 共用元件 ─────────────

pub(super) fn frame(ctx: &Context) -> Frame {
    Frame::popup(&ctx.global_style()).fill(theme::c().menu).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(18))
}

/// 拖著標題列移動視窗。關掉再開會回到正中央。
#[derive(Clone, Copy)]
pub(super) struct Moved {
    id: Id,
    /// 離正中央多遠
    offset: Vec2,
    /// 開始拖動時的 `offset`
    from: Vec2,
    /// 最後一次畫的時候是第幾輪；中間斷過就是重新打開的
    pass: u64,
}

impl Moved {
    pub fn new(ctx: &Context, id: Id) -> Self {
        let pass = ctx.cumulative_pass_nr();
        match ctx.data(|d| d.get_temp::<Self>(id)) {
            Some(m) if m.pass + 1 >= pass => Moved { pass, ..m },
            _ => Moved { id, offset: Vec2::ZERO, from: Vec2::ZERO, pass },
        }
    }

    pub fn area(&self) -> egui::Area {
        Modal::default_area(self.id).anchor(Align2::CENTER_CENTER, self.offset).constrain(false)
    }

    /// `title` 是標題列；四周的留白也可以拖。要在標題列上的按鈕之前呼叫，按鈕才按得到。
    pub fn grab(&mut self, ui: &Ui, title: Rect) {
        let r = title.expand(14.0).with_max_y(title.bottom());
        let resp = ui.interact(r, self.id.with("title"), Sense::drag());
        if resp.drag_started() {
            self.from = self.offset;
        }
        if let Some(d) = resp.total_drag_delta().filter(|_| resp.dragged()) {
            self.offset = self.from + d;
        }
    }

    pub fn keep(mut self, ctx: &Context, size: Vec2) {
        let offset = reachable(self.offset, size, ctx.content_rect().size());
        if offset != self.offset {
            self.offset = offset;
            ctx.request_repaint();
        }
        ctx.data_mut(|d| d.insert_temp(self.id, self));
    }
}

/// 可以拖出去一部分，但標題列一定要留在看得到、抓得到的地方。
fn reachable(offset: Vec2, size: Vec2, screen: Vec2) -> Vec2 {
    let x = ((screen.x + size.x) / 2.0 - 120.0).max(0.0);
    let top = (size.y - screen.y) / 2.0;
    vec2(offset.x.max(-x).min(x), offset.y.min(top + screen.y - 48.0).max(top))
}

/// 置中的視窗，可以拖著標題列移動。`size.y` 為 0 時高度隨內容。
pub(super) fn card(
    ctx: &Context,
    glyph: &str,
    title: &str,
    size: Vec2,
    out: &mut Vec<Action>,
    content: impl FnOnce(&mut Ui, &mut Vec<Action>),
) {
    let room = ctx.content_rect().size() - Vec2::splat(76.0);
    let (w, h) = (size.x.min(room.x), size.y.min(room.y));
    let mut close = false;
    let id = Id::unique("tool_window");
    let mut moved = Moved::new(ctx, id);
    let r = Modal::new(id).area(moved.area()).frame(frame(ctx)).show(ctx, |ui| {
        ui.set_width(w);
        if h > 0.0 {
            ui.set_height(h);
        }
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        let (r, _) = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover());
        moved.grab(ui, r);
        let c = theme::c();
        ui.painter().text(pos2(r.left() + 9.0, r.center().y), Align2::CENTER_CENTER, glyph, theme::glyph(16.0), c.accent);
        ui.painter().text(pos2(r.left() + 28.0, r.center().y), Align2::LEFT_CENTER, title, theme::bold(14.0), c.text);
        let x = Rect::from_center_size(pos2(r.right() - 13.0, r.center().y), Vec2::splat(28.0));
        close = icon_button(ui, x, "tool_close", g::CLOSE, 10.0, true).on_hover_text(tr!("關閉 (Esc)")).clicked();
        ui.add_space(6.0);
        content(ui, out);
    });
    moved.keep(ctx, r.response.rect.size());
    if r.should_close() || close {
        out.push(Action::CloseTool);
    }
}

pub(super) fn icon_button(ui: &Ui, r: Rect, id: &str, glyph: &str, size: f32, on: bool) -> Response {
    let resp = ui.interact(r, Id::unique("tool_icon").with(id), if on { Sense::click() } else { Sense::hover() });
    if on && resp.hovered() {
        ui.painter().rect_filled(r, 4.0, theme::overlay(if resp.is_pointer_button_down_on() { 10 } else { 18 }));
    }
    let color = if on { theme::c().text } else { theme::c().text_disabled };
    ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, theme::glyph(size), color);
    resp
}

pub(super) fn text_width(ui: &Ui, s: &str) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), theme::body(), Color32::WHITE).size().x
}

pub(super) fn button(ui: &mut Ui, label: &str, primary: bool, on: bool) -> bool {
    let w = text_width(ui, label) + 28.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 32.0), if on { Sense::click() } else { Sense::hover() });
    let c = theme::c();
    let hot = on && resp.hovered();
    let fill = match (primary && on, hot) {
        (true, false) => c.accent,
        (true, true) => c.accent.gamma_multiply(0.85),
        (false, true) => c.pill_hover,
        (false, false) => c.pill,
    };
    ui.painter().rect_filled(r, 4.0, fill);
    if !(primary && on) {
        ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, c.menu_line), StrokeKind::Inside);
    }
    let text = if !on { c.text_disabled } else if primary { c.on_accent } else { c.text };
    ui.painter().text(r.center(), Align2::CENTER_CENTER, label, theme::body(), text);
    resp.clicked()
}

/// 有底色的單行輸入框。
pub(super) fn field(ui: &mut Ui, id: &str, text: &mut String, w: f32, h: f32, hint: &str) -> Response {
    let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    let id = Id::unique("tool_field").with(id);
    let c = theme::c();
    ui.painter().rect_filled(r, 4.0, c.edit);
    let line = if ui.memory(|m| m.has_focus(id)) { c.accent } else { c.menu_line };
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, line), StrokeKind::Inside);
    let edit = TextEdit::singleline(text)
        .id(id)
        .frame(Frame::NONE)
        .margin(Margin::ZERO)
        .hint_text(hint)
        .text_color(c.text)
        .align(Align2::LEFT_CENTER)
        .desired_width(f32::INFINITY);
    ui.put(r.shrink2(vec2(10.0, 2.0)), edit)
}

pub(super) fn paint_check(ui: &Ui, r: Rect, on: bool, hot: bool) {
    let c = theme::c();
    if on {
        ui.painter().rect_filled(r, 3.0, c.accent);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, g::CHECK, theme::glyph(10.0), c.on_accent);
    } else {
        let line = if hot { c.text } else { c.text_dim };
        ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, line), StrokeKind::Inside);
    }
}

pub(super) fn check(ui: &mut Ui, on: &mut bool, label: &str) {
    let w = text_width(ui, label) + 26.0;
    let (r, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
    }
    let b = Rect::from_center_size(pos2(r.left() + 8.0, r.center().y), Vec2::splat(16.0));
    paint_check(ui, b, *on, resp.hovered());
    ui.painter().text(pos2(r.left() + 24.0, r.center().y), Align2::LEFT_CENTER, label, theme::body(), theme::c().text);
}

pub(super) fn dim(ui: &mut Ui, s: &str) {
    ui.label(egui::RichText::new(s).color(theme::c().text_dim));
}

/// 掃描中的說明；數字會一直變，所以要持續重畫。
fn working(ui: &mut Ui, what: &str, detail: &str) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.add(egui::Spinner::new().size(28.0).color(theme::c().accent));
        ui.add_space(10.0);
        ui.label(what);
        dim(ui, detail);
    });
    ui.ctx().request_repaint_after(Duration::from_millis(100));
}

pub(super) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut r = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            r.push(',');
        }
        r.push(c);
    }
    r
}

/// 整列可點的清單列；回傳 (範圍, 回應)。
pub(super) fn row(ui: &mut Ui, h: f32, active: bool) -> (Rect, Response) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    if active || resp.hovered() {
        ui.painter().rect_filled(r, 4.0, theme::overlay(if active { 24 } else { 12 }));
    }
    (r, resp)
}

// ───────────── 命令面板 ─────────────

struct Command {
    glyph: &'static str,
    /// 有標籤顏色的項目畫圓點
    dot: Option<Color32>,
    label: String,
    /// 右側的快速鍵或位置
    detail: String,
    action: Action,
}

struct Palette {
    query: String,
    all: Vec<Command>,
    /// 目前符合的項目：(`all` 的索引)
    hits: Vec<usize>,
    /// 輸入的是路徑
    go: bool,
    at: usize,
    offset: f32,
    composing: bool,
    fresh: bool,
}

const PALETTE_ROW: f32 = 36.0;
const PALETTE_ROWS: usize = 11;

impl Palette {
    fn new(st: &AppState) -> Self {
        let all = commands(st);
        let hits = (0..all.len()).collect();
        Palette { query: String::new(), all, hits, go: false, at: 0, offset: 0.0, composing: false, fresh: true }
    }

    fn len(&self) -> usize {
        self.hits.len() + usize::from(self.go)
    }

    fn search(&mut self) {
        let q = self.query.trim();
        self.go = looks_like_path(q);
        self.at = 0;
        self.offset = 0.0;
        if q.is_empty() {
            self.hits = (0..self.all.len()).collect();
            return;
        }
        let mut v: Vec<(i32, usize)> = self
            .all
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                // 名稱符合的排在只有路徑符合的前面
                let s = score(q, &e.label).or_else(|| score(q, &format!("{} {}", e.label, e.detail)).map(|s| s - 40))?;
                Some((s, i))
            })
            .collect();
        v.sort_by_key(|&(s, i)| (std::cmp::Reverse(s), i));
        self.hits = v.into_iter().map(|(_, i)| i).collect();
    }

    fn action(&self, i: usize) -> Option<Action> {
        match (self.go, i) {
            (true, 0) => Some(Action::NavigateText(self.query.trim().trim_matches('"').to_owned())),
            _ => self.hits.get(i - usize::from(self.go)).map(|&k| self.all[k].action.clone()),
        }
    }

    fn show(&mut self, ctx: &Context, out: &mut Vec<Action>) {
        // 輸入法選字時的方向鍵和 Enter 不是給清單的
        ctx.input(|i| {
            for e in &i.events {
                match e {
                    Event::Ime(ImeEvent::Preedit { text, .. }) => self.composing = !text.is_empty(),
                    Event::Ime(ImeEvent::Commit(_)) => self.composing = false,
                    _ => {}
                }
            }
        });
        let screen = ctx.content_rect();
        let rows = ((screen.height() - 190.0) / PALETTE_ROW).floor().clamp(3.0, PALETTE_ROWS as f32);
        let mut run = None;
        let n = self.len();
        if !self.composing {
            let hit = |k| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k));
            let page = rows as usize - 1;
            let last = n.saturating_sub(1);
            let old = self.at;
            if hit(Key::ArrowDown) {
                self.at = if self.at >= last { 0 } else { self.at + 1 };
            }
            if hit(Key::ArrowUp) {
                self.at = if self.at == 0 { last } else { self.at - 1 };
            }
            if hit(Key::PageDown) {
                self.at = (self.at + page).min(last);
            }
            if hit(Key::PageUp) {
                self.at = self.at.saturating_sub(page);
            }
            if self.at != old {
                let y = self.at as f32 * PALETTE_ROW;
                self.offset = self.offset.clamp((y - page as f32 * PALETTE_ROW).max(0.0), y);
            }
            if hit(Key::Enter) {
                run = self.action(self.at);
            }
        }

        let w = 560.0_f32.min(screen.width() - 60.0);
        let id = Id::unique("tool_palette");
        let area = Modal::default_area(id).anchor(Align2::CENTER_TOP, vec2(0.0, 64.0));
        let r = Modal::new(id).area(area).frame(frame(ctx).inner_margin(Margin::same(16))).show(ctx, |ui| {
            ui.set_width(w);
            // 沒有指定時，egui 最多只給 400 高
            ui.set_max_height(rows * PALETTE_ROW + 60.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let resp = field(ui, "palette", &mut self.query, w, 38.0, tr!("輸入指令、資料夾或路徑"));
            if std::mem::take(&mut self.fresh) {
                resp.request_focus();
            }
            if resp.changed() {
                self.search();
            }
            ui.add_space(10.0);
            let n = self.len();
            if n == 0 {
                dim(ui, tr!("沒有符合的項目。"));
                ui.add_space(6.0);
                return;
            }
            let area = ScrollArea::vertical()
                .id_salt("palette_list")
                .max_height(rows * PALETTE_ROW)
                .auto_shrink([false, true])
                .vertical_scroll_offset(self.offset)
                .show_rows(ui, PALETTE_ROW, n, |ui, range| {
                    for i in range {
                        if self.row(ui, i).clicked() {
                            run = self.action(i);
                        }
                    }
                });
            // 使用者自己捲動時記下新的位置
            self.offset = area.state.clamped_offset().y;
        });
        if r.should_close() {
            out.push(Action::CloseTool);
        } else if let Some(a) = run {
            out.push(Action::CloseTool);
            out.push(a);
        }
    }

    fn row(&self, ui: &mut Ui, i: usize) -> Response {
        let (r, resp) = row(ui, PALETTE_ROW, i == self.at);
        let c = theme::c();
        let cy = r.center().y;
        let icon = pos2(r.left() + 18.0, cy);
        let (glyph, dot, label, detail) = match (self.go, i) {
            (true, 0) => (g::FOLDER_OPEN, None, trf!("前往 {}", self.query.trim()), ""),
            _ => {
                let e = &self.all[self.hits[i - usize::from(self.go)]];
                (e.glyph, e.dot, e.label.clone(), e.detail.as_str())
            }
        };
        match dot {
            Some(d) => _ = ui.painter().circle_filled(icon, 5.0, d),
            None => _ = ui.painter().text(icon, Align2::CENTER_CENTER, glyph, theme::glyph(15.0), c.text),
        }
        let right = r.right() - 12.0;
        let left = r.left() + 38.0;
        let split = (r.width() * 0.45).min(text_width(ui, detail) + 2.0);
        let d = Rect::from_min_max(pos2(right - split, r.top()), pos2(right, r.bottom()));
        text_clipped(ui, d, Align2::RIGHT_CENTER, detail, theme::small(), c.text_dim);
        let l = Rect::from_min_max(pos2(left, r.top()), pos2(d.left() - 12.0, r.bottom()));
        text_clipped(ui, l, Align2::LEFT_CENTER, &label, theme::body(), c.text);
        resp
    }
}

fn commands(st: &AppState) -> Vec<Command> {
    let t = st.tab();
    let on = |p| st.settings.plugins.on(p);
    let sel = t.selected_paths();
    let some = !sel.is_empty();
    let zip = matches!(t.location, Location::Zip { .. });
    let here = t.location.path().map(Path::to_path_buf);
    let real = here.is_some() && t.search_active.is_none();
    let page = t.search_active.is_none() && matches!(t.location, Location::Home | Location::ThisPc);
    let files = some && !zip;
    let mut v: Vec<Command> = vec![];
    let mut cmd = |ok: bool, glyph: &'static str, label: &str, keys: &str, action: Action| {
        if ok {
            v.push(Command { glyph, dot: None, label: label.into(), detail: keys.into(), action });
        }
    };

    cmd(some, g::OPEN, tr!("開啟"), "Enter", Action::Open(sel.clone()));
    cmd(some && on(Plugin::QuickLook), g::EYE, tr!("快速預覽"), tr!("空白鍵"), Action::TogglePreview);
    cmd(some, g::COPY, tr!("複製"), "Ctrl+C", Action::Copy);
    cmd(files && !page, g::CUT, tr!("剪下"), "Ctrl+X", Action::Cut);
    cmd(real && st.can_paste, g::PASTE, tr!("貼上"), "Ctrl+V", Action::Paste);
    cmd(files && !page, g::RENAME, tr!("重新命名"), "F2", Action::StartRename);
    cmd(files && !page, g::DELETE, tr!("刪除"), "Delete", Action::Delete { permanent: false });
    cmd(files && !page, g::ZIP, tr!("壓縮成 ZIP 檔案"), "", Action::Compress);
    if let Location::Zip { file, .. } = &t.location {
        cmd(true, g::FOLDER_OPEN, tr!("全部解壓縮"), "", Action::Extract(file.clone()));
    }
    cmd(some, g::LINK, tr!("複製路徑"), "Ctrl+Shift+C", Action::CopyPathText);
    cmd(files, g::PROPERTIES, tr!("內容"), "Alt+Enter", Action::Properties(sel.clone()));
    cmd(real, g::NEW_FOLDER, tr!("新增資料夾"), "Ctrl+Shift+N", Action::NewFolder);
    cmd(real, g::FILE, tr!("新增文字文件"), "", Action::NewTextFile);
    if let Some(d) = &here {
        cmd(true, g::TERMINAL, tr!("在終端機中開啟"), "", Action::OpenTerminal(d.clone()));
    }
    cmd(st.ops.can_undo(), g::UNDO, tr!("復原"), "Ctrl+Z", Action::Undo);
    cmd(st.ops.can_redo(), g::REDO, tr!("重做"), "Ctrl+Y", Action::Redo);
    cmd(!page, g::SELECT_ALL, tr!("全選"), "Ctrl+A", Action::SelectAll);
    cmd(some, g::SELECT_ALL, tr!("全部不選"), "Esc", Action::SelectNone);
    cmd(!page, g::SELECT_ALL, tr!("反向選擇"), "", Action::InvertSelection);

    for p in Plugin::ALL {
        if let Some(tool) = p.tool().filter(|&t| t != Tool::Palette && on(p)) {
            cmd(true, p.glyph(), p.name(), tr!("插件"), Action::OpenTool(tool));
        }
    }
    if on(Plugin::Shelf) {
        cmd(files, g::SHELF, tr!("加入暫存籃"), "", Action::ShelfAdd(sel.clone()));
        let full = !st.shelf.is_empty();
        cmd(full && real, g::SHELF, tr!("把暫存籃的項目複製到這裡"), "", Action::ShelfPut { copy: true });
        cmd(full && real, g::SHELF, tr!("把暫存籃的項目移動到這裡"), "", Action::ShelfPut { copy: false });
        cmd(full, g::SHELF, tr!("清空暫存籃"), "", Action::ShelfClear);
    }

    cmd(true, g::ADD, tr!("新增分頁"), "Ctrl+T", Action::NewTab(None));
    cmd(true, g::CLOSE, tr!("關閉分頁"), "Ctrl+W", Action::CloseTab(st.active));
    cmd(!t.back.is_empty(), g::BACK, tr!("上一頁"), "Alt+←", Action::Back);
    cmd(!t.forward.is_empty(), g::FORWARD, tr!("下一頁"), "Alt+→", Action::Forward);
    cmd(t.location.parent().is_some(), g::UP, tr!("上一層"), "Alt+↑", Action::Up);
    cmd(true, g::REFRESH, tr!("重新整理"), "F5", Action::Refresh);
    cmd(true, g::MAP_DRIVE, tr!("連線網路磁碟機…"), "", Action::ConnectDrive(None));
    cmd(true, g::UNMAP_DRIVE, tr!("中斷網路磁碟機連線…"), "", Action::DisconnectDrive(None));
    cmd(true, g::DETAILS_PANE, tr!("切換詳細資料窗格"), "Alt+P", Action::ToggleDetailsPane);
    cmd(true, g::EYE, tr!("切換顯示隱藏的項目"), "", Action::ToggleHidden);
    cmd(true, g::FILE, tr!("切換顯示副檔名"), "", Action::ToggleExtensions);
    cmd(true, g::CHECK, tr!("切換項目核取方塊"), "", Action::ToggleCheckboxes);
    if !page {
        for (k, m) in ViewMode::ALL.into_iter().enumerate() {
            let keys = format!("Ctrl+Shift+{}", k + 1);
            cmd(t.view != m, g::GRID, &trf!("檢視：{}", m.label()), &keys, Action::SetView(m));
        }
        for k in SortKey::ALL {
            cmd(t.sort != k, g::SORT, &trf!("排序方式：{}", k.label()), "", Action::SetSort(k));
        }
        cmd(!t.ascending, g::SORT, tr!("排序：遞增"), "", Action::SetAscending(true));
        cmd(t.ascending, g::SORT, tr!("排序：遞減"), "", Action::SetAscending(false));
        cmd(t.group_by.is_some(), g::VIEW, tr!("取消分組"), "", Action::SetGroup(None));
        for k in SortKey::ALL {
            cmd(t.group_by != Some(k), g::VIEW, &trf!("分組方式：{}", k.label()), "", Action::SetGroup(Some(k)));
        }
        cmd(!t.filter.is_empty(), g::FILTER, tr!("清除篩選"), "", Action::ClearFilter);
    }
    if on(Plugin::Tags) && files {
        for (k, (name, _)) in tags::COLORS.iter().enumerate() {
            cmd(true, g::TAG, &trf!("標上{}標籤", i18n::tr(name)), "", Action::SetTag(sel.clone(), Some(k)));
        }
        cmd(sel.iter().any(|p| st.tags.get(p).is_some()), g::TAG, tr!("移除標籤"), "", Action::SetTag(sel.clone(), None));
    }
    for a in st.addons.list.iter().filter(|a| a.on && a.manifest.when.fits(real, some && !zip)) {
        cmd(true, g::PUZZLE, &a.manifest.name, tr!("自訂插件"), Action::AddonRun(a.id.clone()));
    }
    cmd(true, g::GEAR, tr!("設定"), "Ctrl+,", Action::OpenSettings);
    cmd(true, g::ADD, tr!("新增自訂插件…"), "", Action::Pick(Pick::Plugin));
    for p in Plugin::ALL {
        let label = if on(p) { trf!("關閉插件：{}", p.name()) } else { trf!("啟用插件：{}", p.name()) };
        cmd(true, g::PUZZLE, &label, "", Action::TogglePlugin(p));
    }

    // 位置
    let mut seen: HashSet<PathBuf> = here.into_iter().collect();
    for (loc, glyph, name) in [
        (Location::Home, g::HOME, tr!("常用")),
        (Location::Gallery, g::PICTURE, tr!("圖庫")),
        (Location::ThisPc, g::THIS_PC, tr!("本機")),
        (Location::Network, g::NETWORK, tr!("網路")),
    ] {
        if t.location != loc {
            v.push(Command { glyph, dot: None, label: name.into(), detail: String::new(), action: Action::Navigate(loc) });
        }
    }
    let mut folder = |glyph, name: String, p: &Path, action: Action| {
        if seen.insert(p.to_path_buf()) {
            v.push(Command { glyph, dot: None, label: name, detail: p.display().to_string(), action });
        }
    };
    for q in &st.places.quick {
        folder(g::FOLDER, q.name.clone(), &q.path, Action::Navigate(Location::Path(q.path.clone())));
    }
    for d in &st.places.drives {
        folder(g::DRIVE, d.name.clone(), &d.path, Action::Navigate(Location::Path(d.path.clone())));
    }
    for l in t.back.iter().rev() {
        if let Some(p) = l.full_path() {
            folder(g::CLOCK, l.title(), &p, Action::Navigate(l.clone()));
        }
    }
    for r in &st.places.recent {
        if let Some(d) = r.path.parent() {
            folder(g::FOLDER, places::display_name(d), d, Action::Navigate(Location::Path(d.to_path_buf())));
        }
    }
    if on(Plugin::Tags) && !st.tags.is_empty() {
        let mut tagged: Vec<(usize, &PathBuf)> = st.tags.all().collect();
        tagged.sort();
        for (c, p) in tagged {
            let (name, color) = tags::COLORS[c];
            v.push(Command {
                glyph: g::TAG,
                dot: Some(color),
                label: places::display_name(p),
                detail: trf!("{}標籤　{}", i18n::tr(name), p.parent().unwrap_or(p).display()),
                action: Action::RevealInFolder(p.clone()),
            });
        }
    }
    v
}

fn looks_like_path(q: &str) -> bool {
    let q = q.trim_start_matches('"');
    let mut c = q.chars();
    let drive = c.next().is_some_and(|c| c.is_ascii_alphabetic()) && c.next() == Some(':');
    drive || q.starts_with(r"\\") || q.starts_with('%') || q.starts_with("shell:")
}

/// 模糊比對：每個字詞的字元要依序出現在 `text` 裡。連續、或落在字詞開頭的分數較高。
fn score(query: &str, text: &str) -> Option<i32> {
    let t: Vec<char> = text.to_lowercase().chars().take(200).collect();
    let mut sum = 0;
    for word in query.to_lowercase().split_whitespace() {
        sum += word_score(&word.chars().collect::<Vec<_>>(), &t)?;
    }
    Some(sum - t.len() as i32 / 8)
}

fn word_score(q: &[char], t: &[char]) -> Option<i32> {
    let bonus = |j: usize| {
        let c = t[j];
        let wide = |c: char| c as u32 > 0x2e80;
        match j.checked_sub(1).map(|k| t[k]) {
            None => 12,
            Some(p) if !p.is_alphanumeric() => 9,
            // 中英文交界也算字詞開頭
            Some(p) if wide(p) != wide(c) => 9,
            _ => 0,
        }
    };
    // best[j]：目前這個字元剛好對到 t[j] 時的最高分
    let mut best: Vec<Option<i32>> =
        t.iter().enumerate().map(|(j, c)| (Some(c) == q.first()).then(|| 4 + bonus(j) - (j as i32).min(6))).collect();
    for c in q.iter().skip(1) {
        let mut next = vec![None; t.len()];
        // 前面隔著空隙的最佳分數，每多隔一格扣一分
        let mut gap: Option<i32> = None;
        for j in 1..t.len() {
            let near = best[j - 1].map(|s| s + 10);
            if t[j] == *c {
                next[j] = near.max(gap).map(|s| s + 4 + bonus(j));
            }
            gap = gap.max(best[j - 1]).map(|s| s - 1);
        }
        best = next;
    }
    best.into_iter().flatten().max()
}

// ───────────── 批次重新命名 ─────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Case {
    #[default]
    Keep,
    Upper,
    Lower,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Rules {
    /// 整個換成這個名稱；空白 = 沿用原本的
    name: String,
    find: String,
    with: String,
    prefix: String,
    suffix: String,
    number: bool,
    start: String,
    digits: String,
    case: Case,
    extension: bool,
}

struct Target {
    path: PathBuf,
    name: String,
    dir: bool,
}

struct Rename {
    items: Vec<Target>,
    /// 同資料夾裡不改名的其他項目：(資料夾, 小寫名稱)
    others: HashSet<(PathBuf, String)>,
    rules: Rules,
    /// 依 `done` 這組規則算出的結果與問題
    done: Option<Rules>,
    result: Vec<(String, Option<&'static str>)>,
    fresh: bool,
}

impl Rename {
    fn new(st: &AppState) -> State {
        let t = st.tab();
        let usable = |e: &&Entry| e.path.parent().is_some() && zipfs::inside(&e.path).is_none();
        let mut pick: Vec<&Entry> = t.selected_entries();
        if pick.is_empty() && t.selection.set.is_empty() {
            pick = t.visible.iter().map(|&i| &t.entries[i]).collect();
        }
        let items: Vec<Target> = pick
            .into_iter()
            .filter(usable)
            .map(|e| Target {
                path: e.path.clone(),
                // 不用顯示名稱，才會包含副檔名
                name: e.path.file_name().map_or_else(|| e.name.clone(), |n| n.to_string_lossy().into_owned()),
                dir: e.is_dir(),
            })
            .collect();
        if items.is_empty() {
            return State::Nothing(tr!("這裡沒有可以重新命名的項目。請先開啟資料夾並選取檔案。"));
        }
        let own: HashSet<&PathBuf> = items.iter().map(|i| &i.path).collect();
        let others = t.entries.iter().filter(|e| !own.contains(&e.path)).filter_map(|e| place(&e.path)).collect();
        let rules = Rules { start: "1".into(), digits: "2".into(), ..Rules::default() };
        State::Rename(Rename { items, others, rules, done: None, result: vec![], fresh: true })
    }

    fn show(&mut self, ui: &mut Ui, out: &mut Vec<Action>) {
        let r = &mut self.rules;
        let w = ui.available_width();
        let half = ((w - 16.0) / 2.0).floor();
        let labelled = |ui: &mut Ui, id: &str, label: &str, text: &mut String, w: f32, hint: &str| {
            const LABEL: f32 = 56.0;
            let (l, _) = ui.allocate_exact_size(vec2(LABEL - 8.0, 30.0), Sense::hover());
            ui.painter().text(l.left_center(), Align2::LEFT_CENTER, label, theme::body(), theme::c().text_dim);
            field(ui, id, text, w - LABEL, 30.0, hint)
        };
        ui.horizontal(|ui| {
            let f = labelled(ui, "find", tr!("尋找"), &mut r.find, half, "");
            if std::mem::take(&mut self.fresh) {
                f.request_focus();
            }
            ui.add_space(8.0);
            labelled(ui, "with", tr!("取代為"), &mut r.with, half, tr!("空白 = 刪掉找到的文字"));
        });
        ui.horizontal(|ui| {
            labelled(ui, "prefix", tr!("前綴"), &mut r.prefix, half, tr!("加在最前面"));
            ui.add_space(8.0);
            labelled(ui, "suffix", tr!("後綴"), &mut r.suffix, half, tr!("加在副檔名之前"));
        });
        ui.horizontal(|ui| {
            labelled(ui, "name", tr!("新名稱"), &mut r.name, half, tr!("空白 = 沿用原本的名稱"));
            ui.add_space(8.0);
            check(ui, &mut r.number, tr!("編號"));
            if r.number {
                for (id, label, text) in [("start", tr!("從"), &mut r.start), ("digits", tr!("位數"), &mut r.digits)] {
                    ui.add_space(4.0);
                    dim(ui, label);
                    field(ui, id, text, 52.0, 30.0, "");
                    text.retain(|c| c.is_ascii_digit());
                    text.truncate(if id == "digits" { 1 } else { 9 });
                }
            }
        });
        ui.horizontal(|ui| {
            dim(ui, tr!("大小寫"));
            ui.add_space(6.0);
            for (c, label) in [(Case::Keep, tr!("不變")), (Case::Upper, tr!("大寫")), (Case::Lower, tr!("小寫"))] {
                let (b, resp) = ui.allocate_exact_size(vec2(52.0, 28.0), Sense::click());
                if resp.clicked() {
                    r.case = c;
                }
                let k = theme::c();
                let on = r.case == c;
                let fill = if on { k.accent } else if resp.hovered() { k.pill_hover } else { k.pill };
                ui.painter().rect_filled(b, 14.0, fill);
                let color = if on { k.on_accent } else { k.text };
                ui.painter().text(b.center(), Align2::CENTER_CENTER, label, theme::body(), color);
            }
            ui.add_space(16.0);
            check(ui, &mut r.extension, tr!("包含副檔名"));
        });

        if self.done.as_ref() != Some(&self.rules) {
            let names = renamed(&self.items, &self.rules);
            let bad = problems(&self.items, &names, &self.others);
            self.result = names.into_iter().zip(bad).collect();
            self.done = Some(self.rules.clone());
        }
        let changed = self.result.iter().zip(&self.items).filter(|((n, _), i)| *n != i.name).count();
        let bad = self.result.iter().filter(|r| r.1.is_some()).count();

        ui.add_space(6.0);
        let c = theme::c();
        let list_h = (ui.available_height() - 48.0).max(60.0);
        Frame::NONE.fill(c.base).corner_radius(6.0).inner_margin(Margin::same(6)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical()
                .id_salt("rename_list")
                .max_height(list_h - 12.0)
                .min_scrolled_height(list_h - 12.0)
                .auto_shrink(false)
                .show_rows(ui, 26.0, self.items.len(), |ui, range| {
                    for i in range {
                        let (old, (new, bad)) = (&self.items[i].name, &self.result[i]);
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
                        let r = r.shrink2(vec2(6.0, 0.0));
                        let mid = r.center().x;
                        let left = r.with_max_x(mid - 16.0);
                        text_clipped(ui, left, Align2::LEFT_CENTER, old, theme::body(), c.text_dim);
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, g::FORWARD, theme::glyph(9.0), c.text_disabled);
                        let mut right = r.with_min_x(mid + 16.0);
                        if let Some(m) = bad {
                            let w = text_width(ui, m).min(right.width() * 0.6);
                            let m_rect = right.with_min_x(right.max.x - w);
                            text_clipped(ui, m_rect, Align2::RIGHT_CENTER, m, theme::body(), c.error);
                            right.max.x -= w + 10.0;
                        }
                        let color = match bad {
                            Some(_) => c.error,
                            None if new != old => c.text,
                            None => c.text_disabled,
                        };
                        let font = if new != old { theme::bold(12.0) } else { theme::body() };
                        text_clipped(ui, right, Align2::LEFT_CENTER, new, font, color);
                    }
                });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if button(ui, &trf!("重新命名 {} 個項目", thousands(changed as u64)), true, changed > 0 && bad == 0) {
                let list = self.items.iter().zip(&self.result).filter(|(i, r)| i.name != r.0);
                out.push(Action::CloseTool);
                out.push(Action::RenameMany(list.map(|(i, r)| (i.path.clone(), r.0.clone())).collect()));
            }
            if bad > 0 {
                ui.colored_label(c.error, trf!("{} 個項目的新名稱有問題", thousands(bad as u64)));
            } else {
                dim(ui, tr!("完成後可以按 Ctrl+Z 整批復原"));
            }
        });
    }
}

/// (所在資料夾, 小寫名稱)，用來判斷撞名
fn place(p: &Path) -> Option<(PathBuf, String)> {
    Some((p.parent()?.to_path_buf(), p.file_name()?.to_string_lossy().to_lowercase()))
}

/// 主檔名與副檔名（含句點）；資料夾和 `.gitignore` 這類沒有副檔名。
fn split_ext(name: &str, dir: bool) -> (&str, &str) {
    match name.rfind('.').filter(|&i| i > 0 && !dir) {
        Some(i) => name.split_at(i),
        None => (name, ""),
    }
}

fn renamed(items: &[Target], r: &Rules) -> Vec<String> {
    let start: u64 = r.start.parse().unwrap_or(1);
    let digits: usize = r.digits.parse().unwrap_or(1);
    let edit = |s: &str| {
        let s = if r.name.is_empty() { s } else { &r.name };
        let s = if r.find.is_empty() { s.to_owned() } else { s.replace(&r.find, &r.with) };
        match r.case {
            Case::Keep => s,
            Case::Upper => s.to_uppercase(),
            Case::Lower => s.to_lowercase(),
        }
    };
    items
        .iter()
        .enumerate()
        .map(|(k, i)| {
            let (stem, ext) = split_ext(&i.name, i.dir);
            // 前後綴和編號永遠加在主檔名，否則會跑到副檔名後面
            let whole = if r.extension { edit(&i.name) } else { edit(stem) + ext };
            let (stem, ext) = if r.extension { split_ext(&whole, i.dir) } else { whole.split_at(whole.len() - ext.len()) };
            let number = if r.number { format!(" {:0digits$}", start + k as u64) } else { String::new() };
            format!("{}{stem}{number}{}{ext}", r.prefix, r.suffix).trim_start().to_owned()
        })
        .collect()
}

fn problems(items: &[Target], names: &[String], others: &HashSet<(PathBuf, String)>) -> Vec<Option<&'static str>> {
    let keys: Vec<(PathBuf, String)> = items
        .iter()
        .zip(names)
        .map(|(i, n)| (i.path.parent().unwrap_or(Path::new("")).to_path_buf(), n.to_lowercase()))
        .collect();
    let mut count: HashMap<&(PathBuf, String), usize> = HashMap::new();
    for k in &keys {
        *count.entry(k).or_default() += 1;
    }
    items
        .iter()
        .zip(names)
        .zip(&keys)
        .map(|((i, n), k)| {
            if *n == i.name {
                // 沒有要改的項目不會是問題，撞上它的那一個才是
                None
            } else if let Some(m) = ops::bad_name(n) {
                Some(m)
            } else if count[k] > 1 {
                Some(tr!("名稱重複"))
            } else if others.contains(k) {
                Some(tr!("資料夾裡已經有這個名稱"))
            } else {
                None
            }
        })
        .collect()
}

// ───────────── 空間分析 ─────────────

/// 空間分析：不擋住檔案清單的浮動視窗。關掉後留著分析結果，再打開時直接顯示。
pub struct Disk {
    root: PathBuf,
    task: Option<Task<Node>>,
    tree: Node,
    /// 從根部往下走到目前顯示的資料夾
    trail: Vec<usize>,
    picked: Option<PathBuf>,
    /// 「資料夾大小」開著時，分析完把大小交給它
    sizes: Option<scan::Sizes>,
    /// 看得到；false = 關掉了，結果留著下次用
    shown: bool,
    /// 重新分析完要回到的資料夾
    back_to: Option<PathBuf>,
}

const HUES: [Color32; 8] = [
    Color32::from_rgb(0x2b, 0x74, 0xb8),
    Color32::from_rgb(0xb0, 0x5a, 0x2c),
    Color32::from_rgb(0x2f, 0x86, 0x55),
    Color32::from_rgb(0x7b, 0x52, 0xab),
    Color32::from_rgb(0xa8, 0x3f, 0x5e),
    Color32::from_rgb(0x8a, 0x76, 0x1e),
    Color32::from_rgb(0x1f, 0x82, 0x8a),
    Color32::from_rgb(0x64, 0x6b, 0x78),
];

impl Disk {
    fn new(ctx: &Context, root: PathBuf, sizes: Option<scan::Sizes>) -> Self {
        let task = Some(Self::start(ctx, &root, sizes.clone()));
        Disk { root, task, tree: Node::default(), trail: vec![], picked: None, sizes, shown: true, back_to: None }
    }

    /// 在背景分析 `root`；分析完把資料夾大小交給「資料夾大小」，清單裡就不必再算
    fn start(ctx: &Context, root: &Path, sizes: Option<scan::Sizes>) -> Task<Node> {
        let p = root.to_path_buf();
        Task::start(ctx, move |progress| {
            let start = std::time::Instant::now();
            let tree = scan::tree(&p, progress);
            // 中途取消的不完整，不能記
            if let Some(s) = sizes
                && progress.keep_going()
            {
                s.learn_tree(&tree, start.elapsed());
            }
            tree
        })
    }

    /// 重新分析，分析完回到現在看的資料夾
    fn again(&mut self, ctx: &Context) {
        self.back_to = self.node().path.clone();
        self.task = Some(Self::start(ctx, &self.root, self.sizes.clone()));
    }

    /// 再打開空間分析：上次的結果裡有 `target` 就直接回到那裡，不必重新分析
    fn reopen(&mut self, target: &Path) -> bool {
        if self.task.is_some() {
            // 還在分析（視窗一定開著，關掉就停了）：同一個資料夾就繼續等
            return self.root.as_path() == target;
        }
        let Some(trail) = trail_to(&self.tree, target) else { return false };
        // 上次太小沒列出細項的資料夾，重新分析才看得到裡面
        let n = trail.iter().fold(&self.tree, |n, &i| &n.children[i]);
        if !trail.is_empty() && n.children.is_empty() && n.bytes > 0 {
            return false;
        }
        (self.trail, self.picked, self.shown) = (trail, None, true);
        true
    }

    fn node(&self) -> &Node {
        self.trail.iter().fold(&self.tree, |n, &i| &n.children[i])
    }

    fn show(&mut self, ui: &mut Ui, out: &mut Vec<Action>) {
        if let Some(t) = &self.task {
            if let Some(n) = t.poll() {
                (self.tree, self.task) = (n, None);
                // 重新分析完回到原本看的資料夾；找不到（刪掉了）就回到最上層
                self.trail = self.back_to.take().and_then(|p| trail_to(&self.tree, &p)).unwrap_or_default();
                self.picked = None;
            } else {
                let (f, b) = (t.progress.files.load(Ordering::Relaxed), t.progress.bytes.load(Ordering::Relaxed));
                let detail = trf!("已讀取 {} 個檔案，共 {}", thousands(f), format_size(b));
                working(ui, &trf!("正在分析「{}」…", places::display_name(&self.root)), &detail);
                return;
            }
        }
        self.breadcrumbs(ui);
        ui.add_space(4.0);

        let node = self.node();
        let c = theme::c();
        let full = ui.available_rect_before_wrap();
        let body = full.with_max_y(full.bottom() - 44.0);
        let list_w = if full.width() > 620.0 { 260.0 } else { 0.0 };
        let map = body.with_max_x(body.right() - if list_w > 0.0 { list_w + 14.0 } else { 0.0 });
        let mut enter = None;
        let mut pick = None;
        ui.painter().rect_filled(map, 6.0, c.base);
        if node.bytes == 0 {
            ui.painter().text(map.center(), Align2::CENTER_CENTER, tr!("這個資料夾沒有佔用空間。"), theme::body(), c.text_dim);
        } else if node.children.is_empty() {
            ui.painter().text(map.center(), Align2::CENTER_CENTER, tr!("檔案都很小，沒有列出細項。"), theme::body(), c.text_dim);
        } else if let Some(i) = treemap(ui, node, map) {
            let n = &node.children[i];
            if n.children.is_empty() { pick = n.path.clone() } else { enter = Some(i) }
        }

        if list_w > 0.0 {
            let area = body.with_min_x(body.right() - list_w);
            let mut ui = ui.new_child(UiBuilder::new().max_rect(area).id_salt("disk_list"));
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical().id_salt(("disk_rows", self.trail.len())).auto_shrink(false).show_rows(
                &mut ui,
                38.0,
                node.children.len(),
                |ui, range| {
                    for i in range {
                        let n = &node.children[i];
                        let on = n.path.is_some() && n.path == self.picked;
                        let (r, resp) = row(ui, 38.0, on);
                        let r = r.shrink2(vec2(8.0, 0.0));
                        let share = n.bytes as f32 / node.bytes.max(1) as f32;
                        let bar = Rect::from_min_size(pos2(r.left(), r.bottom() - 8.0), vec2(r.width(), 3.0));
                        ui.painter().rect_filled(bar, 1.5, c.drive_track);
                        ui.painter().rect_filled(bar.with_max_x(bar.left() + bar.width() * share), 1.5, HUES[i % HUES.len()]);
                        let line = r.with_max_y(r.bottom() - 9.0);
                        let size = format_size(n.bytes);
                        let w = text_width(ui, &size);
                        ui.painter().text(line.right_center(), Align2::RIGHT_CENTER, size, theme::body(), c.text_dim);
                        let label = line.with_max_x(line.right() - w - 10.0);
                        text_clipped(ui, label, Align2::LEFT_CENTER, &n.name, theme::body(), c.text);
                        if resp.clicked() {
                            if n.children.is_empty() { pick = n.path.clone() } else { enter = Some(i) }
                        }
                    }
                },
            );
        }

        let shown = node.path.clone();
        let mut again = false;
        let mut bottom = ui.new_child(UiBuilder::new().max_rect(full.with_min_y(full.bottom() - 34.0)).id_salt("disk_bottom"));
        bottom.horizontal(|ui| {
            again = button(ui, tr!("重新分析"), false, true);
            // 跳過去之後空間分析照樣開著
            if let Some(p) = shown.filter(|_| button(ui, tr!("在檔案總管中開啟這個資料夾"), false, true)) {
                out.push(Action::Navigate(Location::Path(p)));
            }
            if let Some(p) = &self.picked {
                if button(ui, tr!("顯示選取的項目"), false, true) {
                    out.push(Action::RevealInFolder(p.clone()));
                }
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
                text_clipped(ui, r, Align2::LEFT_CENTER, &p.display().to_string(), theme::body(), c.text_dim);
            } else {
                dim(ui, tr!("點資料夾可以往裡面看"));
            }
        });
        if pick.is_some() {
            self.picked = pick;
        }
        if let Some(i) = enter {
            self.trail.push(i);
            self.picked = None;
        }
        if again {
            self.again(ui.ctx());
        }
    }

    fn breadcrumbs(&mut self, ui: &mut Ui) {
        let mut names = vec![places::display_name(&self.root)];
        let mut n = &self.tree;
        for &i in &self.trail {
            n = &n.children[i];
            names.push(n.name.clone());
        }
        let total = trf!("{}　{} 個檔案", format_size(n.bytes), thousands(n.files));
        let mut to = None;
        let c = theme::c();
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
            let up = !self.trail.is_empty();
            if icon_button(ui, r, "disk_up", g::BACK, 13.0, up).on_hover_text(tr!("上一層")).clicked() {
                to = Some(self.trail.len() - 1);
            }
            let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
            let w = text_width(ui, &total);
            ui.painter().text(all.right_center(), Align2::RIGHT_CENTER, &total, theme::body(), c.text_dim);
            // 放不下時從左邊開始省略，目前位置一定看得到
            let widths: Vec<f32> = names.iter().map(|n| text_width(ui, n).min(200.0) + 12.0).collect();
            let room = all.width() - w - 24.0;
            let mut first = names.len() - 1;
            let mut used = widths[first];
            while first > 0 && used + widths[first - 1] + 14.0 <= room {
                first -= 1;
                used += widths[first] + 14.0;
            }
            let mut x = all.left();
            for k in first..names.len() {
                if k > first {
                    ui.painter().text(
                        pos2(x + 6.0, all.center().y),
                        Align2::CENTER_CENTER,
                        g::CHEVRON_RIGHT,
                        theme::glyph(9.0),
                        c.text_dim,
                    );
                    x += 14.0;
                }
                let r = Rect::from_min_size(pos2(x, all.top()), vec2(widths[k], all.height()));
                let resp = ui.interact(r, Id::unique("disk_crumb").with(k), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(r, 4.0, theme::overlay(14));
                }
                text_clipped(ui, r.shrink2(vec2(5.0, 0.0)), Align2::LEFT_CENTER, &names[k], theme::body(), c.text);
                if resp.clicked() {
                    to = Some(k);
                }
                x += widths[k];
            }
        });
        if let Some(k) = to {
            self.trail.truncate(k);
            self.picked = None;
        }
    }
}

/// 從分析結果的最上層走到 `target` 要經過的項目；結果裡沒有這個資料夾（在別處，或在太小、沒列出細項的資料夾裡）時回傳 None。
fn trail_to(tree: &Node, target: &Path) -> Option<Vec<usize>> {
    let mut n = tree;
    if !target.starts_with(n.path.as_ref()?) {
        return None;
    }
    let mut trail = vec![];
    while n.path.as_deref() != Some(target) {
        let i = n.children.iter().position(|c| c.dir && c.path.as_deref().is_some_and(|p| target.starts_with(p)))?;
        trail.push(i);
        n = &n.children[i];
    }
    Some(trail)
}

/// 打開空間分析。上次的結果涵蓋要看的資料夾就直接顯示，否則重新分析。
pub fn open_disk(ctx: &Context, st: &mut AppState) {
    let Ok(target) = disk_target(st) else {
        // 說明為什麼開不了
        st.preview = None;
        st.tool = Some(OpenTool::new(Tool::DiskMap, ctx, st));
        return;
    };
    if st.disk.as_mut().is_some_and(|d| d.reopen(&target)) {
        return;
    }
    // 資料夾大小開著的話，分析完的大小清單裡也直接用
    let sizes = st.settings.plugins.on(Plugin::FolderSize).then(|| st.sizes.clone());
    st.disk = Some(Disk::new(ctx, target, sizes));
}

/// 空間分析的浮動視窗。`files` 是檔案清單的範圍，視窗放在裡面；其他插件視窗開著時暫時不能操作。
pub fn show_disk(ctx: &Context, files: Rect, st: &mut AppState, out: &mut Vec<Action>) {
    let free = st.tool.is_none();
    let Some(d) = st.disk.as_mut().filter(|d| d.shown) else { return };
    if disk_window(ctx, files.shrink(4.0), d, free, out) {
        // 停掉還沒做完的分析；分析好的結果留著，下次打開直接看。第一次分析就沒做完的不留
        let first = d.tree.path.is_none();
        if d.task.take().is_some() && first {
            st.disk = None;
        } else {
            (d.shown, d.back_to) = (false, None);
        }
    }
}

/// 畫空間分析的視窗，可以拖動和調整大小；回傳是否按了關閉。`area`：視窗可以放的範圍；`free`：沒有其他插件視窗擋著。
fn disk_window(ctx: &Context, area: Rect, d: &mut Disk, free: bool, out: &mut Vec<Action>) -> bool {
    let size = vec2(1040.0, 720.0).min(area.size());
    let p = Plugin::DiskMap;
    let mut close = false;
    egui::Window::new("")
        .id(Id::unique("disk_window"))
        .title_bar(false)
        .resizable(true)
        .order(Order::Middle)
        .constrain_to(area)
        .default_pos(area.center() - size / 2.0)
        .default_size(size)
        .min_size(vec2(420.0, 320.0).min(area.size()))
        .max_size(area.size())
        .frame(frame(ctx))
        .interactable(free)
        .show(ctx, |ui| {
            if !free {
                ui.disable();
            }
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            // 標題列，拖著它移動視窗
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
            let c = theme::c();
            ui.painter().text(pos2(r.left() + 9.0, r.center().y), Align2::CENTER_CENTER, p.glyph(), theme::glyph(16.0), c.accent);
            ui.painter().text(pos2(r.left() + 28.0, r.center().y), Align2::LEFT_CENTER, p.name(), theme::bold(14.0), c.text);
            let x = Rect::from_center_size(pos2(r.right() - 13.0, r.center().y), Vec2::splat(28.0));
            close = icon_button(ui, x, "disk_close", g::CLOSE, 10.0, true).on_hover_text(tr!("關閉")).clicked();
            ui.add_space(6.0);
            // 在方塊圖上拖不會移動視窗，只有標題列和四周可以
            let body = ui.available_rect_before_wrap();
            let _ = ui.interact(body, Id::unique("disk_body"), Sense::drag());
            d.show(ui, out);
            // 填滿視窗，調整大小時才不會縮回內容的大小
            let _ = ui.allocate_rect(ui.available_rect_before_wrap(), Sense::hover());
        });
    close
}

/// 畫兩層方塊；回傳點到的第一層項目。
fn treemap(ui: &Ui, node: &Node, area: Rect) -> Option<usize> {
    const HEAD: f32 = 20.0;
    let resp = ui.interact(area, Id::unique("disk_map"), Sense::click());
    let pointer = resp.hover_pos();
    let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    let sizes: Vec<u64> = node.children.iter().map(|n| n.bytes).collect();
    let mut hovered = None;
    for (i, (r, n)) in squarify(&sizes, area).into_iter().zip(&node.children).enumerate() {
        let r = r.shrink(1.0);
        if r.width() < 1.0 || r.height() < 1.0 {
            continue;
        }
        let base = HUES[i % HUES.len()];
        let inside = pointer.is_some_and(|q| r.contains(q));
        p.rect_filled(r, 3.0, if inside { base.lerp_to_gamma(Color32::WHITE, 0.12) } else { base });
        if inside {
            hovered = Some((i, n));
        }
        let label = |r: Rect, text: &str| {
            if r.width() > 40.0 && r.height() > 15.0 {
                text_clipped(ui, r.shrink2(vec2(5.0, 0.0)), Align2::LEFT_CENTER, text, theme::small(), Color32::WHITE);
            }
        };
        let nested = !n.children.is_empty() && r.width() > 60.0 && r.height() > 56.0;
        if !nested {
            label(r.with_max_y((r.top() + HEAD).min(r.bottom())), &n.name);
            if r.height() > 40.0 && r.width() > 60.0 {
                label(Rect::from_min_size(pos2(r.left(), r.top() + 17.0), vec2(r.width(), 16.0)), &format_size(n.bytes));
            }
            continue;
        }
        label(r.with_max_y(r.top() + HEAD), &format!("{}　{}", n.name, format_size(n.bytes)));
        let inner = Rect::from_min_max(pos2(r.left() + 3.0, r.top() + HEAD), r.max - Vec2::splat(3.0));
        let sizes: Vec<u64> = n.children.iter().map(|n| n.bytes).collect();
        for (k, (r, m)) in squarify(&sizes, inner).into_iter().zip(&n.children).enumerate() {
            let r = r.shrink(0.5);
            if r.width() < 2.0 || r.height() < 2.0 {
                continue;
            }
            let on = pointer.is_some_and(|q| r.contains(q));
            if on {
                hovered = Some((i, m));
            }
            let shade = Color32::from_black_alpha(if on { 10 } else { 50 + (k % 3) as u8 * 18 });
            p.rect_filled(r, 2.0, shade);
            label(r.with_max_y((r.top() + 17.0).min(r.bottom())), &m.name);
        }
    }
    let clicked = resp.clicked();
    let (i, n) = hovered?;
    resp.on_hover_ui_at_pointer(|ui| {
        ui.set_max_width(480.0);
        ui.label(n.path.as_ref().map_or_else(|| n.name.clone(), |p| p.display().to_string()));
        dim(ui, &trf!("{}，{} 個檔案", format_size(n.bytes), thousands(n.files)));
    });
    clicked.then_some(i)
}

/// 把 `area` 依大小切成盡量接近正方形的方塊。`sizes` 要由大到小；大小為 0 的得到空的方塊。
fn squarify(sizes: &[u64], area: Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(sizes.len());
    let total: f64 = sizes.iter().map(|&s| s as f64).sum();
    let mut rest = area;
    if total <= 0.0 || !area.is_positive() {
        return vec![Rect::from_min_size(area.min, Vec2::ZERO); sizes.len()];
    }
    let scale = area.width() as f64 * area.height() as f64 / total;
    let live = sizes.iter().take_while(|&&s| s > 0).count();
    let mut i = 0;
    while i < live {
        let short = rest.width().min(rest.height()).max(0.001) as f64;
        // 一排裡最扁的那塊有多扁
        let worst = |sum: f64, big: f64, small: f64| {
            let t = sum / short;
            (big / (t * t)).max(t * t / small)
        };
        let big = sizes[i] as f64 * scale;
        let (mut sum, mut end) = (big, i + 1);
        while end < live {
            let a = sizes[end] as f64 * scale;
            if worst(sum + a, big, a) > worst(sum, big, sizes[end - 1] as f64 * scale) {
                break;
            }
            sum += a;
            end += 1;
        }
        let across = rest.width() >= rest.height();
        let long = if across { rest.width() } else { rest.height() };
        // 最後一排吃掉浮點誤差
        let thick = if end == live { long } else { ((sum / short) as f32).min(long) };
        let mut done = 0.0;
        for &s in &sizes[i..end] {
            let from = done / sum;
            done += s as f64 * scale;
            let to = done / sum;
            out.push(if across {
                let y = |f: f64| rest.top() + rest.height() * f as f32;
                Rect::from_min_max(pos2(rest.left(), y(from)), pos2(rest.left() + thick, y(to)))
            } else {
                let x = |f: f64| rest.left() + rest.width() * f as f32;
                Rect::from_min_max(pos2(x(from), rest.top()), pos2(x(to), rest.top() + thick))
            });
        }
        if across { rest.min.x += thick } else { rest.min.y += thick }
        i = end;
    }
    out.resize(sizes.len(), Rect::from_min_size(area.max, Vec2::ZERO));
    out
}

// ───────────── 尋找重複檔案 ─────────────

struct Duplicates {
    root: PathBuf,
    task: Option<Task<Vec<Same>>>,
    groups: Vec<Copies>,
    /// 清單的每一列：(第幾組, 第幾個檔案)；None = 該組的標題
    rows: Vec<(usize, Option<usize>)>,
    /// 丟掉之前再確認一次；結果是可以處理的組
    checking: Option<Task<HashSet<usize>>>,
    note: String,
}

struct Copies {
    size: u64,
    files: Vec<(Seen, bool)>,
}

impl Copies {
    /// 每組至少留一個，所以最後一個沒勾的不能勾
    fn toggle(&mut self, i: usize) {
        let kept = self.files.iter().filter(|f| !f.1).count();
        if self.files[i].1 || kept > 1 {
            self.files[i].1 = !self.files[i].1;
        }
    }
    fn ticked(&self) -> usize {
        self.files.iter().filter(|f| f.1).count()
    }
}

impl Duplicates {
    fn new(ctx: &Context, root: PathBuf) -> Self {
        let p = root.clone();
        let task = Task::start(ctx, move |progress| scan::duplicates(&p, progress));
        Duplicates { root, task: Some(task), groups: vec![], rows: vec![], checking: None, note: String::new() }
    }

    fn layout(&mut self) {
        self.rows.clear();
        for (g, x) in self.groups.iter().enumerate() {
            self.rows.push((g, None));
            self.rows.extend((0..x.files.len()).map(|f| (g, Some(f))));
        }
    }

    fn check(&mut self, ctx: &Context) {
        let ticked = self.groups.iter().enumerate().filter(|(_, g)| g.ticked() > 0);
        let list: Vec<(usize, Vec<(Seen, bool)>)> = ticked.map(|(i, g)| (i, g.files.clone())).collect();
        self.note.clear();
        self.checking = Some(Task::start(ctx, move |p| {
            list.into_iter().filter(|(_, f)| p.keep_going() && scan::still_same(f)).map(|(i, _)| i).collect()
        }));
    }

    /// 拿掉已勾選的並回傳它們；確認時發現有變動的組整組略過。
    fn take_ticked(&mut self, good: &HashSet<usize>) -> Vec<PathBuf> {
        let mut gone = vec![];
        let mut changed = 0;
        for (i, g) in self.groups.iter_mut().enumerate().filter(|(_, g)| g.ticked() > 0) {
            if !good.contains(&i) {
                changed += 1;
                g.files.clear();
            }
            g.files.retain(|(f, on)| {
                if *on {
                    gone.push(f.path.clone());
                }
                !on
            });
        }
        if changed > 0 {
            self.note = trf!("有 {} 組檔案在掃描後變動過，已略過沒有刪除。", thousands(changed));
        }
        self.groups.retain(|g| g.files.len() > 1);
        self.layout();
        gone
    }

    fn show(&mut self, ui: &mut Ui, out: &mut Vec<Action>) {
        if let Some(t) = &self.task {
            if let Some(v) = t.poll() {
                self.task = None;
                self.groups = v
                    .into_iter()
                    .map(|s| Copies { size: s.size, files: s.files.into_iter().map(|f| (f, false)).collect() })
                    .collect();
                self.layout();
            } else {
                let (f, b) = (t.progress.files.load(Ordering::Relaxed), t.progress.bytes.load(Ordering::Relaxed));
                let detail = trf!("已找到 {} 個檔案，比對了 {}", thousands(f), format_size(b));
                working(ui, &trf!("正在尋找「{}」裡的重複檔案…", places::display_name(&self.root)), &detail);
                return;
            }
        }
        if let Some(good) = self.checking.as_ref().and_then(Task::poll) {
            self.checking = None;
            let gone = self.take_ticked(&good);
            if !gone.is_empty() {
                out.push(Action::Recycle(gone));
            }
        }
        let c = theme::c();
        if !self.note.is_empty() {
            ui.colored_label(c.error, &self.note);
        }
        if self.groups.is_empty() {
            dim(ui, tr!("沒有內容相同的檔案。"));
            return;
        }
        // 確認期間不能再改勾選，否則確認的和刪除的會不一樣
        let idle = self.checking.is_none();
        let waste: u64 = self.groups.iter().map(|g| g.size * (g.files.len() as u64 - 1)).sum();
        let (n, free) = self.groups.iter().fold((0, 0), |a, g| (a.0 + g.ticked(), a.1 + g.size * g.ticked() as u64));
        ui.horizontal(|ui| {
            let text = trf!("{} 組相同的檔案，多佔了 {}", thousands(self.groups.len() as u64), format_size(waste));
            ui.label(text);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, tr!("全部不選"), false, idle && n > 0) {
                    self.groups.iter_mut().flat_map(|g| &mut g.files).for_each(|f| f.1 = false);
                }
                if button(ui, tr!("每組保留一個"), false, idle) {
                    self.groups.iter_mut().for_each(|g| g.files.iter_mut().enumerate().for_each(|(i, f)| f.1 = i > 0));
                }
            });
        });
        ui.add_space(4.0);
        let list_h = (ui.available_height() - 48.0).max(60.0);
        let mut toggle = None;
        Frame::NONE.fill(c.base).corner_radius(6.0).inner_margin(Margin::same(6)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical()
                .id_salt("same_list")
                .max_height(list_h - 12.0)
                .auto_shrink(false)
                .show_rows(ui, 28.0, self.rows.len(), |ui, range| {
                    for k in range {
                        let (g, f) = self.rows[k];
                        let group = &self.groups[g];
                        let Some(f) = f else {
                            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                            let text = trf!("{} 個檔案，每個 {}", group.files.len(), format_size(group.size));
                            let at = pos2(r.left() + 6.0, r.center().y + 2.0);
                            ui.painter().text(at, Align2::LEFT_CENTER, text, theme::bold(12.0), c.text);
                            continue;
                        };
                        let (Seen { path, .. }, on) = &group.files[f];
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                        let id = Id::unique("same_row").with((g, f));
                        let tick = ui.interact(r.with_max_x(r.left() + 36.0), id.with("tick"), Sense::click());
                        let b = Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), Vec2::splat(16.0));
                        paint_check(ui, b, *on, tick.hovered());
                        if tick.clicked() {
                            toggle = Some((g, f));
                        }
                        let link = r.with_min_x(r.left() + 38.0);
                        let resp = ui.interact(link, id, Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(link, 4.0, theme::overlay(12));
                        }
                        let text = path.strip_prefix(&self.root).unwrap_or(path).display().to_string();
                        let color = if *on { c.text_disabled } else { c.text };
                        text_clipped(ui, link.shrink2(vec2(6.0, 0.0)), Align2::LEFT_CENTER, &text, theme::body(), color);
                        if resp.on_hover_text(trf!("在資料夾中顯示\n{}", path.display())).clicked() {
                            out.push(Action::CloseTool);
                            out.push(Action::RevealInFolder(path.clone()));
                        }
                    }
                });
        });
        if let Some((g, f)) = toggle.filter(|_| idle) {
            self.groups[g].toggle(f);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if button(ui, &trf!("把勾選的 {} 個檔案丟到資源回收筒", thousands(n as u64)), true, idle && n > 0) {
                self.check(ui.ctx());
            }
            dim(ui, &if !idle { tr!("正在確認檔案沒有變動…").into() } else if n > 0 { trf!("可以空出 {}", format_size(free)) } else { tr!("每組至少會保留一個檔案").into() });
        });
    }
}

// ───────────── 檔案雜湊值 ─────────────

struct Checksum {
    path: PathBuf,
    task: Option<Task<Result<Vec<String>, String>>>,
    /// 檔案大小；背景讀到之前是 0
    size: Arc<AtomicU64>,
    result: Result<Vec<String>, String>,
    expected: String,
    copied: Option<usize>,
}

impl Checksum {
    fn new(ctx: &Context, path: PathBuf) -> Self {
        let size = Arc::new(AtomicU64::new(0));
        let (p, s) = (path.clone(), size.clone());
        let task = Task::start(ctx, move |progress| {
            if places::wsl_missing(&p) {
                return Err(tr!("找不到這個檔案。").into());
            }
            let m = std::fs::metadata(&p).map_err(|e| ops::io_message(&e))?;
            if m.is_dir() {
                return Err(tr!("資料夾沒有雜湊值，請選取檔案。").into());
            }
            // 內容只在雲端，讀取會觸發下載
            if m.file_attributes() & (0x1000 | 0x4_0000 | 0x40_0000) != 0 {
                return Err(tr!("這個檔案只存在雲端，下載後才能計算。").into());
            }
            s.store(m.len(), Ordering::Relaxed);
            let tick = |n| {
                progress.bytes.fetch_add(n, Ordering::Relaxed);
                progress.keep_going()
            };
            hash::file(&p, &Algorithm::ALL, u64::MAX, tick).map(|v| v.iter().map(|h| hash::hex(h)).collect())
        });
        Checksum { path, task: Some(task), size, result: Ok(vec![]), expected: String::new(), copied: None }
    }

    fn show(&mut self, ui: &mut Ui, out: &mut Vec<Action>) {
        let c = theme::c();
        let w = ui.available_width();
        let (r, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
        text_clipped(ui, r, Align2::LEFT_CENTER, &places::display_name(&self.path), theme::bold(12.0), c.text);
        let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
        let folder = self.path.parent().unwrap_or(&self.path).display().to_string();
        text_clipped(ui, r, Align2::LEFT_CENTER, &folder, theme::body(), c.text_dim);
        ui.add_space(8.0);
        if let Some(t) = &self.task {
            if let Some(v) = t.poll() {
                (self.result, self.task) = (v, None);
            } else {
                let (all, done) = (self.size.load(Ordering::Relaxed), t.progress.bytes.load(Ordering::Relaxed));
                let (r, _) = ui.allocate_exact_size(vec2(w, 6.0), Sense::hover());
                ui.painter().rect_filled(r, 3.0, c.drive_track);
                let part = if all > 0 { (done as f32 / all as f32).min(1.0) } else { 0.0 };
                ui.painter().rect_filled(r.with_max_x(r.left() + r.width() * part), 3.0, c.accent);
                ui.add_space(4.0);
                dim(ui, &trf!("正在計算… {} / {}", format_size(done), format_size(all)));
                ui.ctx().request_repaint_after(Duration::from_millis(60));
                return;
            }
        }
        let hashes = match &self.result {
            Ok(v) => v,
            Err(m) => {
                ui.colored_label(c.error, m);
                return;
            }
        };
        let expected = parse_expected(&self.expected);
        for (i, (a, h)) in Algorithm::ALL.into_iter().zip(hashes).enumerate() {
            ui.horizontal(|ui| {
                let (l, _) = ui.allocate_exact_size(vec2(58.0, 32.0), Sense::hover());
                ui.painter().text(l.left_center(), Align2::LEFT_CENTER, a.label(), theme::body(), c.text_dim);
                let (r, _) = ui.allocate_exact_size(vec2(w - 58.0 - 8.0 - 84.0, 32.0), Sense::hover());
                ui.painter().rect_filled(r, 4.0, c.base);
                let hit = expected.as_deref() == Some(h);
                let color = if hit { c.accent } else { c.text };
                text_clipped(ui, r.shrink2(vec2(8.0, 0.0)), Align2::LEFT_CENTER, h, egui::FontId::monospace(11.0), color);
                if button(ui, if self.copied == Some(i) { tr!("已複製") } else { tr!("複製") }, false, true) {
                    self.copied = Some(i);
                    out.push(Action::CopyText(h.clone()));
                }
            });
        }
        ui.add_space(8.0);
        dim(ui, tr!("與網站提供的值比對"));
        field(ui, "expected", &mut self.expected, w, 32.0, tr!("貼上 MD5、SHA-1 或 SHA-256"));
        if self.expected.trim().is_empty() {
            return;
        }
        ui.add_space(4.0);
        let same = expected.as_ref().map(|e| hashes.iter().any(|h| h == e));
        let (glyph, color, text) = match same {
            Some(true) => (g::CHECK, Color32::from_rgb(0x3f, 0xb0, 0x5a), tr!("相符，檔案內容正確。")),
            Some(false) => (g::WARNING, c.error, tr!("不相符！這個檔案和提供的值不一樣。")),
            None => (g::INFO, c.text_dim, tr!("這看起來不是 MD5、SHA-1 或 SHA-256。")),
        };
        let (r, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
        ui.painter().text(pos2(r.left() + 9.0, r.center().y), Align2::CENTER_CENTER, glyph, theme::glyph(14.0), color);
        ui.painter().text(pos2(r.left() + 26.0, r.center().y), Align2::LEFT_CENTER, text, theme::bold(12.0), color);
    }
}

/// 從貼上的文字找出雜湊值：不管大小寫、中間的空白，以及前後的檔名或演算法名稱。
fn parse_expected(s: &str) -> Option<String> {
    let fits = |n: usize| matches!(n, 32 | 40 | 64);
    let is_hex = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit());
    let s = s.to_ascii_lowercase();
    let words: Vec<&str> = s.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if let Some(w) = words.iter().find(|w| is_hex(w) && fits(w.len())) {
        return Some((*w).to_owned());
    }
    // 「AB CD EF …」這種分段寫法：把連續的十六進位片段接起來
    words.split(|w| !is_hex(w)).map(<[&str]>::concat).find(|t| fits(t.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 內建工具的標題固定，測試只需要指定是哪一個
    fn card(ctx: &Context, tool: Tool, size: Vec2, out: &mut Vec<Action>, content: impl FnOnce(&mut Ui, &mut Vec<Action>)) {
        super::card(ctx, tool.plugin().glyph(), tool.plugin().name(), size, out, content);
    }

    #[test]
    fn fuzzy() {
        assert!(score("nf", "New Folder").is_some());
        assert!(score("fn", "New Folder").is_none());
        assert!(score("新資", "新增資料夾").is_some());
        assert!(score("資新", "新增資料夾").is_none());
        // 每個字詞各自比對，順序不拘
        assert!(score("tiles 檢視", "檢視：Tiles").is_some());
        assert!(score("doc", "Documents") > score("doc", "old records"));
        assert!(score("重新命名", "重新命名") > score("重新命名", "批次重新命名"));
        assert!(score("下載", "下載") > score("下載", "下一個載入"));
        assert!(score("sr", "src root") > score("sr", "misread"));
        assert!(score("a", "").is_none());
        assert!(looks_like_path(r"c:\x") && looks_like_path(r"\\nas\a") && looks_like_path("%temp%") && !looks_like_path("cd"));
    }

    fn targets(names: &[&str]) -> Vec<Target> {
        // 結尾是「\」的當成資料夾
        let make = |n: &&str| {
            let name = n.trim_end_matches('\\').to_owned();
            Target { path: Path::new(r"C:\d").join(&name), dir: n.ends_with('\\'), name }
        };
        names.iter().map(make).collect()
    }
    fn rules() -> Rules {
        Rules { start: "1".into(), digits: "2".into(), ..Rules::default() }
    }

    #[test]
    fn rename_rules() {
        let t = targets(&["IMG_1.JPG", ".env", "v1.2\\"]);
        assert_eq!(renamed(&t, &rules()), ["IMG_1.JPG", ".env", "v1.2"]);
        let r = Rules { find: "IMG".into(), with: "照片".into(), prefix: "a-".into(), suffix: "-z".into(), ..rules() };
        assert_eq!(renamed(&t, &r), ["a-照片_1-z.JPG", "a-.env-z", "a-v1.2-z"]);
        let r = Rules { name: "旅行".into(), number: true, start: "9".into(), ..rules() };
        assert_eq!(renamed(&t, &r), ["旅行 09.JPG", "旅行 10", "旅行 11"]);
        let r = Rules { case: Case::Lower, ..rules() };
        assert_eq!(renamed(&t, &r)[0], "img_1.JPG");
        let r = Rules { case: Case::Lower, extension: true, number: true, ..rules() };
        assert_eq!(renamed(&t, &r)[0], "img_1 01.jpg");
        let r = Rules { find: ".JPG".into(), with: ".png".into(), extension: true, ..rules() };
        assert_eq!(renamed(&t, &r)[0], "IMG_1.png");
        // 沒有勾「包含副檔名」時，副檔名完全不動
        let r = Rules { find: "JPG".into(), ..rules() };
        assert_eq!(renamed(&t, &r)[0], "IMG_1.JPG");
    }

    #[test]
    fn rename_problems() {
        let t = targets(&["1.txt", "2.txt", "3.txt"]);
        let none = HashSet::new();
        let names = |v: [&str; 3]| v.map(str::to_owned);
        // 彼此接龍是可以的
        assert_eq!(problems(&t, &names(["2.txt", "3.txt", "4.txt"]), &none), [None; 3]);
        // 撞上沒有要改的項目：只有要改的那個有問題
        assert_eq!(problems(&t, &names(["2.TXT", "2.txt", "3.txt"]), &none), [Some("名稱重複"), None, None]);
        let p = problems(&t, &names(["x", "X", "a?"]), &none);
        assert!(p.iter().all(Option::is_some));
        let others = HashSet::from([(PathBuf::from(r"C:\d"), "z.txt".to_owned())]);
        assert!(problems(&t, &names(["Z.txt", "2.txt", "3.txt"]), &others)[0].is_some());
        let far = HashSet::from([(PathBuf::from(r"C:\e"), "z.txt".to_owned())]);
        assert_eq!(problems(&t, &names(["Z.txt", "2.txt", "3.txt"]), &far), [None; 3]);
        // 只改大小寫
        assert_eq!(problems(&t, &names(["1.TXT", "2.txt", "3.txt"]), &none), [None; 3]);
    }

    #[test]
    fn treemap_covers_without_overlap() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(640.0, 400.0));
        for sizes in [
            vec![5],
            vec![6, 6, 4, 3, 2, 2, 1],
            (1..=60).rev().map(|n| n * n).collect::<Vec<u64>>(),
            vec![1 << 40, 1000, 1, 0, 0],
        ] {
            let total: u64 = sizes.iter().sum();
            let r = squarify(&sizes, area);
            assert_eq!(r.len(), sizes.len());
            let sum: f32 = r.iter().map(|r| r.area()).sum();
            assert!((sum - area.area()).abs() < area.area() * 0.001, "{sum}");
            for (i, a) in r.iter().enumerate() {
                assert!(area.expand(0.01).contains_rect(*a) && a.width() >= 0.0 && a.height() >= 0.0);
                let want = sizes[i] as f32 / total as f32 * area.area();
                assert!((a.area() - want).abs() < area.area() * 0.001);
                for b in &r[i + 1..] {
                    let o = a.intersect(*b);
                    assert!(o.width() <= 0.01 || o.height() <= 0.01, "{a} {b}");
                }
            }
        }
        assert_eq!(squarify(&[0, 0], area).len(), 2);
        assert_eq!(squarify(&[3, 1], Rect::from_min_size(pos2(0.0, 0.0), Vec2::ZERO)).len(), 2);
        assert!(squarify(&[], area).is_empty());
    }

    #[test]
    fn expected_hash() {
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        assert_eq!(parse_expected(md5).as_deref(), Some(md5));
        assert_eq!(parse_expected(&format!("  {} *a file.zip\n", md5.to_uppercase())).as_deref(), Some(md5));
        assert_eq!(parse_expected(&format!("MD5 (abc.txt) = {md5}")).as_deref(), Some(md5));
        assert_eq!(parse_expected("90015098 3cd24fb0 D6963F7D 28e17f72").as_deref(), Some(md5));
        assert_eq!(parse_expected("90:01:50:98:3c:d2:4f:b0:d6:96:3f:7d:28:e1:7f:72").as_deref(), Some(md5));
        assert_eq!(parse_expected("hello"), None);
        assert_eq!(parse_expected("abcd"), None);
    }

    #[test]
    fn a_group_never_loses_every_copy() {
        let mut d = copies(&["a", "b", "c"].map(PathBuf::from));
        for i in [0, 1, 2] {
            d.groups[0].toggle(i);
        }
        assert_eq!(d.groups[0].ticked(), 2);
        assert_eq!(d.take_ticked(&HashSet::from([0])), [PathBuf::from("a"), PathBuf::from("b")]);
        assert!(d.groups.is_empty() && d.rows.is_empty() && d.note.is_empty());

        // 有變動的組不刪，還要說明
        let mut d = copies(&["a", "b"].map(PathBuf::from));
        d.groups[0].toggle(1);
        assert!(d.take_ticked(&HashSet::new()).is_empty());
        assert!(d.groups.is_empty() && d.note.contains("1 組"));
    }

    fn copies(paths: &[PathBuf]) -> Duplicates {
        let seen = |p: &PathBuf| {
            let m = std::fs::metadata(p).ok();
            let modified = m.as_ref().and_then(|m| m.modified().ok());
            (Seen { path: p.clone(), size: m.map_or(0, |m| m.len()), modified }, false)
        };
        let groups = vec![Copies { size: 9, files: paths.iter().map(seen).collect() }];
        let mut d =
            Duplicates { root: PathBuf::new(), task: None, groups, rows: vec![], checking: None, note: String::new() };
        d.layout();
        d
    }

    /// 不開視窗，只在記憶體裡排版。
    struct Stage {
        ctx: Context,
        time: f64,
    }
    impl Stage {
        fn new() -> Self {
            let ctx = Context::default();
            theme::install_fonts(&ctx, None);
        theme::apply(&ctx, &Default::default(), false);
            Stage { ctx, time: 0.0 }
        }
        /// 跑一個 frame，回傳畫出來的文字
        fn frame(&mut self, events: Vec<Event>, mut f: impl FnMut(&Context)) -> Vec<(String, Rect)> {
            self.time += 0.1;
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0));
            let input = egui::RawInput { screen_rect: Some(screen), time: Some(self.time), events, ..Default::default() };
            let mut out = self.ctx.run_ui(input, |ui| f(ui.ctx()));
            fn texts(s: &egui::Shape, v: &mut Vec<(String, Rect)>) {
                match s {
                    egui::Shape::Text(t) => v.push((t.galley.text().to_owned(), t.visual_bounding_rect())),
                    egui::Shape::Vec(l) => l.iter().for_each(|s| texts(s, v)),
                    _ => {}
                }
            }
            let mut v = vec![];
            out.textures_delta.clear();
            out.shapes.drain(..).for_each(|s| texts(&s.shape, &mut v));
            v
        }
        /// 在寫著 `label` 的地方按一下
        fn click(&mut self, label: &str, mut f: impl FnMut(&Context)) {
            self.frame(vec![], &mut f);
            let t = self.frame(vec![], &mut f);
            let at = t.iter().find(|t| t.0.contains(label)).unwrap_or_else(|| panic!("沒有「{label}」：{t:?}")).1.center();
            let button = |pressed| Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(at)], &mut f);
            self.frame(vec![button(true)], &mut f);
            self.frame(vec![button(false)], &mut f);
        }
    }
    fn press(key: Key) -> Vec<Event> {
        let e = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        vec![e(true), e(false)]
    }

    #[test]
    fn palette_keyboard() {
        let mut s = Stage::new();
        let command = |label: &str, action| Command { glyph: g::FILE, dot: None, label: label.into(), detail: "x".into(), action };
        let mut all = vec![command("重新整理", Action::Refresh), command("上一頁", Action::Back), command("上一層", Action::Up)];
        all.extend((0..50).map(|i| command(&format!("item {i}"), Action::ActivateTab(i))));
        let hits = (0..all.len()).collect();
        let mut p =
            Palette { query: String::new(), all, hits, go: false, at: 0, offset: 0.0, composing: false, fresh: true };
        let mut out = vec![];
        for _ in 0..3 {
            s.frame(vec![], |c| p.show(c, &mut out));
        }
        // 往上會繞到最後一個，而且要捲得到
        s.frame(press(Key::ArrowUp), |c| p.show(c, &mut out));
        s.frame(vec![], |c| p.show(c, &mut out));
        assert!(s.frame(vec![], |c| p.show(c, &mut out)).iter().any(|t| t.0 == "item 49"));
        s.frame(vec![Event::Text("上一".into())], |c| p.show(c, &mut out));
        assert_eq!((p.query.as_str(), p.hits.len(), p.at), ("上一", 2, 0));
        s.frame(press(Key::ArrowDown), |c| p.show(c, &mut out));
        assert!(out.is_empty());
        s.frame(press(Key::Enter), |c| p.show(c, &mut out));
        assert!(matches!(out[..], [Action::CloseTool, Action::Up]), "{out:?}");
        out.clear();
        s.frame(press(Key::Escape), |c| p.show(c, &mut out));
        assert!(matches!(out[..], [Action::CloseTool]), "{out:?}");
        out.clear();
        s.click("上一頁", |c| p.show(c, &mut out));
        assert!(matches!(out[..], [Action::CloseTool, Action::Back]), "{out:?}");
    }

    #[test]
    fn windows_can_be_dragged() {
        let mut s = Stage::new();
        let mut out = vec![];
        let size = vec2(720.0, 600.0);
        let mut show = |c: &Context| card(c, Tool::DiskMap, size, &mut out, |ui, _| _ = ui.label("內容"));
        let at = |t: Vec<(String, Rect)>, what: &str| t.into_iter().find(|t| t.0 == what).unwrap().1.center();
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut drag = |s: &mut Stage, from: egui::Pos2, by: Vec2| {
            s.frame(vec![Event::PointerMoved(from)], &mut show);
            s.frame(vec![button(from, true)], &mut show);
            s.frame(vec![Event::PointerMoved(from + by / 2.0)], &mut show);
            s.frame(vec![Event::PointerMoved(from + by)], &mut show);
            s.frame(vec![button(from + by, false)], &mut show);
            s.frame(vec![], &mut show);
            at(s.frame(vec![], &mut show), "空間分析")
        };
        let home = drag(&mut s, pos2(5.0, 5.0), Vec2::ZERO);
        // 在標題列上拖才會動
        assert_eq!(drag(&mut s, home + vec2(0.0, 300.0), vec2(80.0, 50.0)), home);
        let by = vec2(-150.0, 60.0);
        let moved = drag(&mut s, home, by);
        assert!((moved - home - by).length() < 1.0, "{home} {moved}");
        // 拖到底也抓得回來
        let far = drag(&mut s, moved, vec2(-3000.0, -3000.0));
        let title = Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0));
        assert!(far.y > title.top() && far.x + size.x > 100.0, "{far}");
        let low = drag(&mut s, far + vec2(size.x - 90.0, 0.0), vec2(3000.0, 3000.0));
        assert!(title.contains(low), "{low}");
        assert!((drag(&mut s, low, home - low) - home).length() < 1.0);
        // 移動之後關閉鈕還按得到；再打開會回到中央
        drag(&mut s, home, by);
        assert!(out.is_empty(), "{out:?}");
        s.click(g::CLOSE, |c| card(c, Tool::DiskMap, size, &mut out, |ui, _| _ = ui.label("內容")));
        assert!(matches!(out[..], [Action::CloseTool]), "{out:?}");
        s.frame(vec![], |_| {});
        let mut again = |c: &Context| card(c, Tool::DiskMap, size, &mut out, |ui, _| _ = ui.label("內容"));
        s.frame(vec![], &mut again);
        assert_eq!(at(s.frame(vec![], &mut again), "空間分析"), home);
    }

    /// 測試用的分析結果：C:\r 底下有 sub（裡面有 deep 和一個檔案）和一個檔案
    fn disk_tree() -> Node {
        let node = |p: &str, bytes: u64, dir: bool, children: Vec<Node>| Node {
            name: p.rsplit('\\').next().unwrap_or(p).into(),
            path: Some(p.into()),
            bytes,
            files: 1,
            dir,
            children,
            ..Node::default()
        };
        let sub = node(r"C:\r\sub", 700, true, vec![node(r"C:\r\sub\deep", 600, true, vec![]), node(r"C:\r\sub\er", 100, false, vec![])]);
        node(r"C:\r", 1000, true, vec![sub, node(r"C:\r\file", 300, false, vec![])])
    }

    /// 已經分析完的空間分析
    fn finished(tree: Node) -> Disk {
        let root = tree.path.clone().unwrap_or_default();
        Disk { root, task: None, tree, trail: vec![], picked: None, sizes: None, shown: true, back_to: None }
    }

    /// 畫一個 frame：左上角是代表檔案清單的按鈕，加上空間分析的視窗。回傳是否按了關閉
    fn disk_frame(c: &Context, d: &mut Disk, out: &mut Vec<Action>, behind: &mut bool, free: bool) -> bool {
        egui::Area::new(Id::new("behind")).order(Order::Background).fixed_pos(pos2(10.0, 10.0)).show(c, |ui| {
            *behind |= ui.button("後面的按鈕").clicked();
        });
        let area = Rect::from_min_size(egui::Pos2::ZERO, vec2(1200.0, 800.0)).shrink(4.0);
        disk_window(c, area, d, free, out)
    }

    #[test]
    fn disk_finds_folders_again() {
        let tree = disk_tree();
        assert_eq!(trail_to(&tree, Path::new(r"C:\r")), Some(vec![]));
        assert_eq!(trail_to(&tree, Path::new(r"C:\r\sub")), Some(vec![0]));
        assert_eq!(trail_to(&tree, Path::new(r"C:\r\sub\deep")), Some(vec![0, 0]));
        // 不在結果裡、在別處、或是檔案
        assert_eq!(trail_to(&tree, Path::new(r"C:\r\sub\deep\more")), None);
        assert_eq!(trail_to(&tree, Path::new(r"C:\other")), None);
        assert_eq!(trail_to(&tree, Path::new(r"C:\r\file")), None);
        // 關掉後再打開：結果裡有的資料夾直接回到那裡，不重新分析
        let mut d = finished(tree);
        d.shown = false;
        assert!(d.reopen(Path::new(r"C:\r\sub")));
        assert_eq!((d.trail.clone(), d.shown), (vec![0], true));
        assert!(d.reopen(Path::new(r"C:\r")));
        assert!(d.trail.is_empty());
        // 上次沒列出細項的資料夾、不在結果裡的資料夾：要重新分析
        assert!(!d.reopen(Path::new(r"C:\r\sub\deep")));
        assert!(!d.reopen(Path::new(r"D:\")));
    }

    #[test]
    fn disk_window_floats_and_resizes() {
        let mut s = Stage::new();
        let mut d = finished(disk_tree());
        let mut out = vec![];
        let mut behind = false;
        // 不擋住後面的檔案清單
        s.click("後面的按鈕", |c| _ = disk_frame(c, &mut d, &mut out, &mut behind, true));
        assert!(behind, "空間分析不能擋住檔案清單");
        s.click("deep", |c| _ = disk_frame(c, &mut d, &mut out, &mut false, true));
        assert_eq!(d.trail, [0]);
        // 跳到資料夾後視窗還開著
        out.clear();
        s.click("在檔案總管中開啟", |c| _ = disk_frame(c, &mut d, &mut out, &mut false, true));
        let [Action::Navigate(l)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(*l, Location::Path(r"C:\r\sub".into()));
        // 其他插件視窗開著時不能操作
        d.trail.clear();
        s.click("deep", |c| _ = disk_frame(c, &mut d, &mut out, &mut false, false));
        assert!(d.trail.is_empty());

        // 拖右下角調整大小，左上角不動
        let id = Id::unique("disk_window");
        let before = s.ctx.memory(|m| m.area_rect(id)).unwrap();
        let from = before.right_bottom() - vec2(3.0, 3.0);
        let by = vec2(-300.0, -200.0);
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for e in [
            Event::PointerMoved(from),
            button(from, true),
            Event::PointerMoved(from + by / 2.0),
            Event::PointerMoved(from + by),
            button(from + by, false),
        ] {
            s.frame(vec![e], |c| _ = disk_frame(c, &mut d, &mut out, &mut false, true));
        }
        s.frame(vec![], |c| _ = disk_frame(c, &mut d, &mut out, &mut false, true));
        let after = s.ctx.memory(|m| m.area_rect(id)).unwrap();
        assert!(after.width() < before.width() - 250.0 && after.height() < before.height() - 150.0, "{before:?} {after:?}");
        assert!((after.min - before.min).length() < 2.0, "{before:?} {after:?}");
        let mut close = false;
        s.click(g::CLOSE, |c| close |= disk_frame(c, &mut d, &mut out, &mut false, true));
        assert!(close);
    }

    #[test]
    fn disk_reanalysis_keeps_place() {
        let dir = std::env::temp_dir().join(format!("explorer-disk-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let b = dir.join("a").join("b");
        std::fs::create_dir_all(&b).unwrap();
        // 很小的資料夾不列出內容，要夠大才看得到下一層
        std::fs::write(b.join("big.bin"), vec![1u8; 300 << 10]).unwrap();
        let mut s = Stage::new();
        let mut d = Disk::new(&s.ctx, dir.clone(), None);
        let mut out = vec![];
        let wait = |s: &mut Stage, d: &mut Disk, out: &mut Vec<Action>| {
            for _ in 0..500 {
                s.frame(vec![], |c| _ = disk_frame(c, d, out, &mut false, true));
                if d.task.is_none() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("分析一直沒完成");
        };
        wait(&mut s, &mut d, &mut out);
        assert!(d.reopen(&b));
        assert_eq!(d.trail, [0, 0]);
        d.again(&s.ctx);
        wait(&mut s, &mut d, &mut out);
        // 重新分析完回到原本看的資料夾
        assert_eq!(d.node().path.as_deref(), Some(b.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_work() {
        let mut s = Stage::new();
        let size = vec2(720.0, 600.0);

        let rules = Rules { prefix: "a-".into(), ..rules() };
        let items = targets(&["1.txt", "a-2.txt"]);
        let mut r = Rename { items, others: HashSet::new(), rules, done: None, result: vec![], fresh: true };
        let mut out = vec![];
        s.click("重新命名 2 個項目", |c| card(c, Tool::BatchRename, size, &mut out, |ui, out| r.show(ui, out)));
        let [Action::CloseTool, Action::RenameMany(v)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(v[1], (PathBuf::from(r"C:\d\a-2.txt"), "a-a-2.txt".to_owned()));
        // 有問題時按鈕沒有作用
        let mut out = vec![];
        r.rules.prefix = "?".into();
        s.click("重新命名 2 個項目", |c| card(c, Tool::BatchRename, size, &mut out, |ui, out| r.show(ui, out)));
        assert!(out.is_empty(), "{out:?}");

        let leaf = |n: &str, bytes| Node { name: n.into(), path: Some(n.into()), bytes, files: 1, ..Node::default() };
        let sub = Node { children: vec![leaf("deep", 600), leaf("er", 100)], ..leaf("sub", 700) };
        let tree = Node { children: vec![sub, leaf("file", 300)], ..leaf("root", 1000) };
        let mut d = Disk { root: "root".into(), tree, ..finished(Node::default()) };
        let mut out = vec![];
        s.click("deep", |c| card(c, Tool::DiskMap, vec2(1040.0, 720.0), &mut out, |ui, out| d.show(ui, out)));
        assert_eq!(d.trail, [0]);
        s.click("在檔案總管中開啟", |c| card(c, Tool::DiskMap, vec2(1040.0, 720.0), &mut out, |ui, out| d.show(ui, out)));
        // 跳過去之後空間分析照樣開著
        let [Action::Navigate(l)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(*l, Location::Path("sub".into()));
        s.click("root", |c| card(c, Tool::DiskMap, vec2(1040.0, 720.0), &mut vec![], |ui, out| d.show(ui, out)));
        assert!(d.trail.is_empty());

        let dir = std::env::temp_dir().join(format!("explorer-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = ["a", "b", "c"].map(|n| dir.join(n));
        paths.iter().for_each(|p| std::fs::write(p, "same").unwrap());
        let mut d = copies(&paths);
        let mut out = vec![];
        s.click("每組保留一個", |c| card(c, Tool::Duplicates, size, &mut out, |ui, out| d.show(ui, out)));
        s.click("丟到資源回收筒", |c| card(c, Tool::Duplicates, size, &mut out, |ui, out| d.show(ui, out)));
        for _ in 0..200 {
            if d.checking.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
            s.frame(vec![], |c| card(c, Tool::Duplicates, size, &mut out, |ui, out| d.show(ui, out)));
        }
        std::fs::remove_dir_all(&dir).unwrap();
        let [Action::Recycle(v)] = &out[..] else { panic!("{out:?}") };
        assert_eq!(v[..], paths[1..]);

        let result = Ok(vec!["0".repeat(32), "1".repeat(40), "2".repeat(64)]);
        let size = Arc::new(AtomicU64::new(0));
        let mut h = Checksum { path: "f".into(), task: None, size, result, expected: "3".repeat(64), copied: None };
        let mut out = vec![];
        let mut draw = |h: &mut Checksum, out: &mut Vec<Action>| {
            s.click("複製", |c| card(c, Tool::Checksum, vec2(620.0, 0.0), out, |ui, out| h.show(ui, out)));
            s.frame(vec![], |c| card(c, Tool::Checksum, vec2(620.0, 0.0), out, |ui, out| h.show(ui, out)))
        };
        assert!(draw(&mut h, &mut out).iter().any(|t| t.0.starts_with("不相符")));
        assert!(matches!(&out[..], [Action::CopyText(t)] if *t == "0".repeat(32)), "{out:?}");
        h.expected = format!("{} *f", "2".repeat(64));
        assert!(draw(&mut h, &mut out).iter().any(|t| t.0.starts_with("相符")));
    }
}
