//! 「常用」首頁與「本機」頁。填滿傳入的 `ui`。
//!
//! 兩頁共用同一套流程：先把所有可選取的項目排成 `Cell`（畫面順序、內容座標），
//! 再統一處理鍵盤、滑鼠、拖放，最後只畫可見的部分。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use eframe::egui::{
    self, Align2, Color32, Context, DragAndDrop, Event, Id, Key, Modifiers, Order, PointerButton, Popup, Pos2,
    Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;

use super::details_pane::{Probe, stat};
use super::{paint_icon, text_clipped};
use crate::backend::icons::IconCache;
use crate::backend::listing::{format_date, format_size};
use crate::backend::places::{QuickItem, RecentItem};
use crate::plugins::Plugin;
use crate::model::*;
use crate::theme::{self, g};

// ───────────── 版面尺寸（相對於內容區左上角，取自參考截圖）─────────────

const CHEVRON_X: f32 = 33.0;
const TITLE_X: f32 = 60.0;
const CARD_X: f32 = 83.0;
const CARD_PITCH: f32 = 284.0;
const CARD_W: f32 = 276.0;
const CARD_H: f32 = 60.0;
const DRIVE_H: f32 = 72.0;
const ROW_H: f32 = 44.0;
/// 項目區上緣到標題中心、到第一列的距離
const TITLE_CY: f32 = 24.5;
const TITLE_H: f32 = 45.0;
const EMPTY_H: f32 = 48.0;

const DRIVE_FULL: Color32 = Color32::from_rgb(0xda, 0x26, 0x26);

/// 首頁的介面狀態，只留在記憶體。
#[derive(Clone, Copy, Default)]
struct HomeUi {
    quick_closed: bool,
    list_closed: bool,
    pill: Pill,
    /// 「本機」頁
    folders_closed: bool,
    drives_closed: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Pill {
    #[default]
    Recent,
    Favorites,
    Shared,
}

fn ui_state(ctx: &Context) -> HomeUi {
    ctx.data(|d| d.get_temp(Id::unique("home_ui"))).unwrap_or_default()
}

fn set_ui_state(ctx: &Context, s: HomeUi) {
    ctx.data_mut(|d| d.insert_temp(Id::unique("home_ui"), s));
}

/// 可選取的項目。
struct Cell<'a> {
    path: &'a Path,
    /// 內容座標（未加捲動位移）
    rect: Rect,
    item: Item<'a>,
    is_dir: bool,
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Quick(&'a QuickItem),
    Drive(&'a Entry),
    Row(&'a RecentItem),
}

impl Item<'_> {
    /// 桌面、下載、磁碟這類入口不該被誤刪或誤拖走。
    fn protected(&self) -> bool {
        match self {
            Item::Quick(q) => q.pinned,
            Item::Drive(_) => true,
            Item::Row(_) => false,
        }
    }
    fn draggable(&self) -> bool {
        matches!(self, Item::Row(_))
    }
}

/// 連續的一段項目，每列 `cols` 個；給方向鍵用。
#[derive(Clone, Copy, Debug)]
struct Section {
    start: usize,
    len: usize,
    cols: usize,
}

// ───────────── 對外 ─────────────

/// Location::Home
pub fn show_home(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let mut state = ui_state(&ctx);
    let tab_id = st.tab().id;
    let scroll_id = ("home", tab_id);

    page(ui, scroll_id, |ui, origin, width| {
        let AppState { tabs, active, settings, icons, places, cut, context_menu, tool, preview, .. } = st;
        let tab = &mut tabs[*active];
        let at = |x: f32, y: f32| origin + vec2(x, y);
        let mut cells: Vec<Cell> = Vec::new();
        let mut sections = Vec::new();
        let mut notes: Vec<(Rect, &str)> = Vec::new();

        // 先排版，標題列的互動放在背景之後
        let mut y = TITLE_H;
        if state.quick_closed {
            y += 4.0;
        } else if places.quick.is_empty() {
            notes.push((
                Rect::from_min_size(pos2(CARD_X + 8.0, y), vec2(width - CARD_X - 28.0, EMPTY_H)),
                tr!("您釘選或經常使用的資料夾會顯示在這裡。"),
            ));
            y += EMPTY_H;
        } else {
            y = grid(&mut cells, &mut sections, places.quick.iter().map(|q| (q.path.as_path(), Item::Quick(q))), y, width, CARD_H);
        }
        let pills_y = y + 18.0;
        let header_y = pills_y + 64.0;
        let rows_y = pills_y + 97.0;
        y = pills_y + 31.0 + 16.0;

        let items: &[RecentItem] = match state.pill {
            Pill::Recent => &places.recent,
            Pill::Favorites => &places.favorites,
            Pill::Shared => &[],
        };
        let show_table = !state.list_closed && !items.is_empty();
        if show_table {
            sections.push(Section { start: cells.len(), len: items.len(), cols: 1 });
            for (i, r) in items.iter().enumerate() {
                cells.push(Cell {
                    path: &r.path,
                    rect: Rect::from_min_max(
                        pos2(CARD_X, rows_y + i as f32 * ROW_H),
                        pos2((width - 20.0).max(CARD_X + 80.0), rows_y + (i + 1) as f32 * ROW_H),
                    ),
                    item: Item::Row(r),
                    is_dir: false,
                });
            }
            y = rows_y + items.len() as f32 * ROW_H + 6.0;
        } else if !state.list_closed {
            let text = match state.pill {
                Pill::Recent => tr!("您最近開啟的檔案會顯示在這裡。"),
                Pill::Favorites => tr!("加入我的最愛的檔案會顯示在這裡。\n若要加入，請在檔案上按一下滑鼠右鍵，然後選取 [加入我的最愛]。"),
                Pill::Shared => tr!("這裡還沒有分享的檔案。\n選取檔案後按一下工具列的 [分享]，即可傳送給其他人。"),
            };
            notes.push((Rect::from_min_size(pos2(CARD_X + 8.0, pills_y + 56.0), vec2(width - CARD_X - 28.0, EMPTY_H)), text));
            y = pills_y + 56.0 + EMPTY_H;
        }
        // 需要知道是否為資料夾的只有我的最愛，以及沒有副檔名的項目
        let clip = ui.clip_rect();
        for c in &mut cells {
            match c.item {
                Item::Quick(_) | Item::Drive(_) => c.is_dir = true,
                Item::Row(_) => {
                    let ask = state.pill == Pill::Favorites || c.path.extension().is_none();
                    if ask && clip.intersects(c.rect.translate(origin.to_vec2())) {
                        c.is_dir = matches!(stat(ui.ctx(), c.path), Probe::Found(s) if s.is_dir);
                    }
                }
            }
        }

        let page = Page { tab_id, origin, cells: &cells, sections: &sections, height: y, preview: settings.plugins.on(Plugin::QuickLook), previewing: preview.is_some(), single_click: settings.single_click };
        page.interact(ui, tab, context_menu.is_some() || tool.is_some(), out);

        // ── 標題 ──
        if section_title(ui, origin, 0.0, tr!("快速存取"), state.quick_closed) {
            state.quick_closed ^= true;
        }
        let r = Rect::from_center_size(at(CHEVRON_X, pills_y + 15.5), Vec2::splat(28.0));
        if chevron(ui, r, "list", state.list_closed) {
            state.list_closed ^= true;
        }
        let mut x = TITLE_X - 1.0;
        for (p, glyph, label) in
            [(Pill::Recent, g::CLOCK, tr!("最近使用")), (Pill::Favorites, g::STAR, tr!("我的最愛")), (Pill::Shared, g::PEOPLE, tr!("分享"))]
        {
            let (w, clicked) = pill(ui, at(x, pills_y), glyph, label, state.pill == p);
            if clicked {
                state.pill = p;
                state.list_closed = false;
            }
            x += w + 8.0;
        }

        // ── 表頭 ──
        let cols = Columns::new(width);
        if show_table {
            for (cx, w, label) in
                [(cols.name, cols.name_w, tr!("名稱")), (cols.date, cols.date_w, tr!("存取日期")), (cols.activity, cols.activity_w, tr!("活動"))]
            {
                if w > 0.0 {
                    let r = Rect::from_center_size(at(cx + w / 2.0, header_y), vec2(w, 24.0));
                    text_clipped(ui, r, Align2::LEFT_CENTER, label, egui::FontId::proportional(14.0), theme::c().text);
                }
            }
        }
        for (r, t) in notes {
            let galley = ui.painter().layout(t.to_owned(), theme::body(), theme::c().text_dim, r.width());
            ui.painter().galley(at(r.min.x, r.min.y), galley, theme::c().text_dim);
        }
        page.paint(ui, tab, icons, cut, settings.show_extensions, &cols);
        y
    });
    set_ui_state(&ctx, state);
}

/// Location::ThisPc
pub fn show_this_pc(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let mut state = ui_state(&ctx);
    let tab_id = st.tab().id;
    let scroll_id = ("this_pc", tab_id);

    page(ui, scroll_id, |ui, origin, width| {
        let AppState { tabs, active, settings, icons, places, cut, context_menu, tool, preview, .. } = st;
        let tab = &mut tabs[*active];
        let mut cells: Vec<Cell> = Vec::new();
        let mut sections = Vec::new();

        let has_folders = places.quick.iter().any(|q| q.pinned);
        let mut y = 0.0;
        if has_folders {
            y = TITLE_H;
            if !state.folders_closed {
                let it = places.quick.iter().filter(|q| q.pinned).map(|q| (q.path.as_path(), Item::Quick(q)));
                y = grid(&mut cells, &mut sections, it, y, width, CARD_H);
            }
            y += 10.0;
        }
        let drives_y = y;
        y += TITLE_H;
        if !state.drives_closed {
            let it = places.drives.iter().map(|d| (d.path.as_path(), Item::Drive(d)));
            y = grid(&mut cells, &mut sections, it, y, width, DRIVE_H);
        }
        y += 10.0;
        cells.iter_mut().for_each(|c| c.is_dir = true);

        let page = Page { tab_id, origin, cells: &cells, sections: &sections, height: y, preview: settings.plugins.on(Plugin::QuickLook), previewing: preview.is_some(), single_click: settings.single_click };
        page.interact(ui, tab, context_menu.is_some() || tool.is_some(), out);

        if has_folders && section_title(ui, origin, 0.0, tr!("資料夾"), state.folders_closed) {
            state.folders_closed ^= true;
        }
        if section_title(ui, origin, drives_y, tr!("裝置和磁碟機"), state.drives_closed) {
            state.drives_closed ^= true;
        }
        page.paint(ui, tab, icons, cut, settings.show_extensions, &Columns::new(width));
        y
    });
    set_ui_state(&ctx, state);
}

/// 細長捲軸：平時 2 點寬、滑過變寬；顏色同參考截圖。詳細資料窗格也使用。
pub(super) fn style_scrollbar(ui: &mut Ui) {
    let s = &mut ui.spacing_mut().scroll;
    s.floating = true;
    s.foreground_color = true;
    s.bar_width = 6.0;
    s.floating_width = 2.0;
    s.bar_outer_margin = 3.0;
    s.handle_min_length = 24.0;
    s.fade.strength = 0.0;
    s.dormant_background_opacity = 0.0;
    s.active_background_opacity = 0.0;
    s.interact_background_opacity = 0.0;
    s.dormant_handle_opacity = 1.0;
    s.active_handle_opacity = 1.0;
    s.interact_handle_opacity = 1.0;
    let w = &mut ui.visuals_mut().widgets;
    for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
        v.fg_stroke.color = theme::c().scrollbar;
    }
}

/// 單一垂直捲動區。`add` 拿到內容原點（含捲動位移）與寬度，回傳內容總高。
fn page(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, add: impl FnOnce(&mut Ui, Pos2, f32) -> f32) {
    style_scrollbar(ui);
    let area = ui.max_rect();
    // 上下各留 16 點，如同原生捲軸兩端的箭頭空間
    let track = area.shrink2(vec2(0.0, 16.0_f32.min(area.height() / 4.0)));
    ScrollArea::vertical().id_salt(id).auto_shrink(false).scroll_bar_rect(track).show_viewport(ui, |ui, _| {
        // 原版的內容比面板左緣再往右 1px
        let origin = ui.max_rect().min + vec2(1.0, 0.0);
        let h = add(ui, origin, area.width());
        ui.set_min_size(vec2(area.width(), h));
    });
}

// ───────────── 排版 ─────────────

fn columns_for(width: f32) -> usize {
    // 最後一欄可以比欄距窄，但至少要放得下圖示和文字
    let usable = width - CARD_X - 200.0;
    if usable <= 0.0 { 1 } else { (usable / CARD_PITCH) as usize + 1 }
}

/// 把項目排成格狀，回傳下緣。
fn grid<'a>(
    cells: &mut Vec<Cell<'a>>,
    sections: &mut Vec<Section>,
    items: impl Iterator<Item = (&'a Path, Item<'a>)>,
    y: f32,
    width: f32,
    h: f32,
) -> f32 {
    let cols = columns_for(width);
    let start = cells.len();
    for (i, (path, item)) in items.enumerate() {
        let (c, r) = ((i % cols) as f32, (i / cols) as f32);
        let left = CARD_X + c * CARD_PITCH;
        let w = CARD_W.min(width - left - 12.0).max(80.0);
        cells.push(Cell { path, rect: Rect::from_min_size(pos2(left, y + r * h), vec2(w, h)), item, is_dir: true });
    }
    let len = cells.len() - start;
    if len > 0 {
        sections.push(Section { start, len, cols });
    }
    y + len.div_ceil(cols) as f32 * h
}

/// 表格欄位的左緣與寬度（內容座標）。寬度 0 = 太窄，不顯示。
#[derive(Debug, PartialEq)]
struct Columns {
    name: f32,
    name_w: f32,
    date: f32,
    date_w: f32,
    activity: f32,
    activity_w: f32,
}

impl Columns {
    fn new(width: f32) -> Self {
        let name = CARD_X + 8.0;
        let total = (width - 11.0 - name).max(60.0);
        // 截圖中三欄為 735 : 461 : 462；太窄時依序犧牲活動、日期欄
        let (n, d, a) = if total >= 560.0 {
            (total * 735.0 / 1658.0, total * 461.0 / 1658.0, total * 462.0 / 1658.0)
        } else if total >= 330.0 {
            (total - 150.0, 150.0, 0.0)
        } else {
            (total, 0.0, 0.0)
        };
        Columns { name, name_w: n, date: name + n, date_w: d, activity: name + n + d, activity_w: a }
    }
}

// ───────────── 標題元件 ─────────────

fn chevron(ui: &Ui, rect: Rect, id: &str, closed: bool) -> bool {
    let resp = ui.interact(rect, Id::unique(("home_chevron", id)), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, theme::c().hover);
    }
    let glyph = if closed { g::CHEVRON_RIGHT } else { g::CHEVRON_DOWN };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, theme::glyph(14.0), theme::c().text);
    resp.clicked()
}

fn section_title(ui: &Ui, origin: Pos2, y: f32, title: &str, closed: bool) -> bool {
    let cy = origin.y + y + TITLE_CY;
    let a = chevron(ui, Rect::from_center_size(pos2(origin.x + CHEVRON_X, cy), Vec2::splat(28.0)), title, closed);
    let r = ui.painter().text(
        pos2(origin.x + TITLE_X, cy - 1.5),
        Align2::LEFT_CENTER,
        title,
        theme::bold(14.0),
        theme::c().text,
    );
    let b = ui.interact(r.expand(4.0), Id::unique(("home_title", title)), Sense::click()).clicked();
    a || b
}

fn pill(ui: &Ui, min: Pos2, glyph: &str, label: &str, on: bool) -> (f32, bool) {
    let color = if on { theme::c().on_accent } else { theme::c().text };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), egui::FontId::proportional(14.0), color);
    let w = (galley.size().x + 48.0).round();
    let rect = Rect::from_min_size(min, vec2(w, 31.0));
    let resp = ui.interact(rect, Id::unique(("home_pill", label)), Sense::click());
    let fill = match (on, resp.hovered()) {
        (true, false) => theme::c().accent,
        (true, true) => theme::c().accent.gamma_multiply(0.9),
        (false, false) => theme::c().pill,
        (false, true) => theme::c().pill_hover,
    };
    ui.painter().rect_filled(rect, 15.5, fill);
    ui.painter().text(pos2(min.x + 20.0, rect.center().y), Align2::CENTER_CENTER, glyph, theme::glyph(16.0), color);
    ui.painter().galley(pos2(min.x + 36.0, (rect.center().y - galley.size().y / 2.0 - 1.5).round()), galley, color);
    (w, resp.clicked())
}

// ───────────── 互動 ─────────────

struct Page<'a> {
    tab_id: u64,
    origin: Pos2,
    cells: &'a [Cell<'a>],
    sections: &'a [Section],
    height: f32,
    /// 空白鍵是快速預覽
    preview: bool,
    /// 預覽開著，不顯示提示
    previewing: bool,
    /// 按一下就開啟
    single_click: bool,
}

/// 拖曳是不是從這裡開始的（其他面板也可能放同型別的 payload）
fn drag_flag() -> Id {
    Id::unique("home_drag")
}

impl Page<'_> {
    fn screen(&self, c: &Cell) -> Rect {
        c.rect.translate(self.origin.to_vec2())
    }

    fn cell_id(&self, i: usize) -> Id {
        Id::unique(("home_cell", self.tab_id, i))
    }

    fn interact(&self, ui: &mut Ui, tab: &mut Tab, menu_open: bool, out: &mut Vec<Action>) {
        let ctx = ui.ctx().clone();
        // 看不見的項目不可留在選取裡，否則 Delete 會刪到它
        tab.selection.set.retain(|p| self.cells.iter().any(|c| c.path == p));
        self.rewrite_actions(tab, out);

        if let Some(p) = tab.scroll_to.take()
            && let Some(c) = self.cells.iter().find(|c| c.path == p)
        {
            ui.scroll_to_rect(self.screen(c), None);
        }

        let dragging = DragAndDrop::has_payload_of_type::<Vec<PathBuf>>(&ctx);
        if !menu_open && !Popup::is_any_open(&ctx) && !dragging && tab.rename.is_none() && !ctx.egui_wants_keyboard_input() {
            self.keyboard(ui, &tab.selection, out);
        }

        // 背景先登記，之後的項目會蓋在上面
        let bg = Rect::from_min_size(self.origin, vec2(ui.clip_rect().width(), self.height.max(ui.clip_rect().height())))
            .union(ui.clip_rect());
        let bg = ui.interact(bg, Id::unique(("home_bg", self.tab_id)), Sense::click());
        if (bg.clicked() || bg.secondary_clicked()) && !tab.selection.set.is_empty() {
            out.push(Action::SelectNone);
        }
        // 「本機」的空白處可以連線網路磁碟機；常用頁跟原版一樣沒有背景選單
        if bg.secondary_clicked() && tab.location == Location::ThisPc {
            out.push(Action::ShowMenu(ContextMenu {
                pos: bg.interact_pointer_pos().or(ctx.pointer_latest_pos()).unwrap_or(bg.rect.center()),
                target: MenuTarget::Background,
                opened_frame: ctx.cumulative_frame_nr(),
            }));
        }

        let clip = ui.clip_rect();
        for (i, c) in self.cells.iter().enumerate() {
            let rect = self.screen(c);
            if !clip.intersects(rect) {
                continue;
            }
            let sense = if c.item.draggable() { Sense::click_and_drag() } else { Sense::click() };
            let resp = ui.interact(rect, self.cell_id(i), sense);
            self.cell_input(&ctx, &resp, i, &tab.selection, out);
            if !dragging && !self.previewing {
                resp.on_hover_text(c.path.display().to_string());
            }
        }

        self.drag_overlay(ui, out);
    }

    /// app.rs 的全選／反向選取只認得 `tab.entries`，這兩頁的項目不在裡面，因此在這裡換成明確的選取。
    /// 另外擋下對磁碟與釘選資料夾的刪除、剪下。
    fn rewrite_actions(&self, tab: &Tab, out: &mut Vec<Action>) {
        let sel = &tab.selection;
        let guarded = || self.cells.iter().any(|c| c.item.protected() && sel.contains(c.path));
        out.retain(|a| !matches!(a, Action::Delete { .. } | Action::Cut) || !guarded());
        for a in out.iter_mut() {
            let invert = match a {
                Action::SelectAll => false,
                Action::InvertSelection => true,
                _ => continue,
            };
            let any_row = self.cells.iter().any(|c| c.item.draggable());
            let set: HashSet<PathBuf> = self
                .cells
                .iter()
                .filter(|c| !any_row || c.item.draggable())
                .filter(|c| !invert || !sel.contains(c.path))
                .map(|c| c.path.to_path_buf())
                .collect();
            *a = Action::Select(Selection { set, anchor: sel.anchor.clone(), focus: sel.focus.clone() });
        }
    }

    fn select(&self, sel: &Selection, i: usize, ctrl: bool, shift: bool) -> Selection {
        select(sel, |k| self.cells[k].path, self.cells.len(), i, ctrl, shift)
    }

    fn cell_input(&self, ctx: &Context, resp: &Response, i: usize, sel: &Selection, out: &mut Vec<Action>) {
        let c = &self.cells[i];
        let m = ctx.input(|i| i.modifiers);
        let single = || Action::Select(Selection::single(c.path.to_path_buf()));
        let selected = sel.contains(c.path);

        let echo = self.single_click && super::echo_click(ctx);
        // 按下就選取，放開才處理複選，這樣拖曳多選項目時不會先被取消
        if resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) && !selected && !m.command && !m.shift && !echo
        {
            out.push(single());
        }
        if echo {
        } else if resp.clicked() && !m.command && !m.shift && (self.single_click || is_double_click(ctx, resp.id)) {
            if self.single_click {
                super::opened_by_click(ctx);
            }
            out.push(single());
            out.push(match c.item {
                Item::Row(_) if !c.is_dir => Action::Open(vec![c.path.to_path_buf()]),
                _ => Action::Navigate(Location::Path(c.path.to_path_buf())),
            });
        } else if resp.clicked() {
            out.push(Action::Select(self.select(sel, i, m.command, m.shift)));
        }
        if resp.middle_clicked() && c.is_dir {
            out.push(Action::NewTab(Some(Location::Path(c.path.to_path_buf()))));
        }
        if resp.secondary_clicked() {
            let paths = if selected { self.selected(sel, |_| true) } else { vec![c.path.to_path_buf()] };
            if !selected {
                out.push(single());
            }
            out.push(Action::ShowMenu(ContextMenu {
                pos: resp.interact_pointer_pos().or(ctx.pointer_latest_pos()).unwrap_or(resp.rect.center()),
                target: MenuTarget::Items(paths),
                opened_frame: ctx.cumulative_frame_nr(),
            }));
        }

        if resp.drag_started_by(PointerButton::Primary) && c.item.draggable() {
            let paths = if selected {
                self.selected(sel, |c| c.item.draggable())
            } else {
                out.push(single());
                vec![c.path.to_path_buf()]
            };
            DragAndDrop::set_payload(ctx, paths);
            ctx.data_mut(|d| d.insert_temp(drag_flag(), true));
        }

        // 放到資料夾上
        if c.is_dir
            && let Some(paths) = resp.dnd_hover_payload::<Vec<PathBuf>>()
            && super::sidebar::can_drop(&paths, c.path)
        {
            let copy = drop_copies(&paths, c.path, m);
            crate::backend::drop::offer(copy);
            if resp.dnd_release_payload::<Vec<PathBuf>>().is_some() {
                out.push(Action::DropFiles { paths: paths.to_vec(), dest: c.path.to_path_buf(), copy });
            }
        }
    }

    /// 依畫面順序列出選取的路徑（同一路徑可能同時出現在兩區，只取一次）。
    fn selected(&self, sel: &Selection, keep: impl Fn(&Cell) -> bool) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        self.cells
            .iter()
            .filter(|c| sel.contains(c.path) && keep(c) && seen.insert(c.path))
            .map(|c| c.path.to_path_buf())
            .collect()
    }

    fn drop_target(&self, ctx: &Context) -> Option<&Cell<'_>> {
        let p = ctx.pointer_latest_pos()?;
        self.cells.iter().find(|c| c.is_dir && self.screen(c).contains(p))
    }

    fn drag_overlay(&self, ui: &Ui, out: &mut Vec<Action>) {
        let ctx = ui.ctx();
        let ours = ctx.data(|d| d.get_temp::<bool>(drag_flag())).unwrap_or(false);
        if !ours {
            return;
        }
        let Some(paths) = DragAndDrop::payload::<Vec<PathBuf>>(ctx) else {
            ctx.data_mut(|d| d.remove::<bool>(drag_flag()));
            return;
        };
        if ctx.input(|i| i.pointer.any_released()) {
            return;
        }
        let gone = crate::backend::drop::leaving(ctx);
        let Some(pos) = ctx.pointer_latest_pos().filter(|p| !gone && ctx.content_rect().contains(*p)) else {
            DragAndDrop::clear_payload(ctx);
            ctx.stop_dragging();
            ctx.data_mut(|d| d.remove::<bool>(drag_flag()));
            out.push(Action::DragOut(paths.to_vec()));
            return;
        };
        let what = match paths.as_slice() {
            [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            many => trf!("{} 個項目", many.len()),
        };
        let hint = self.drop_target(ctx).filter(|c| ui.clip_rect().contains(pos) && !paths.iter().any(|p| p == c.path)).map(|c| {
            let copy = drop_copies(&paths, c.path, ctx.input(|i| i.modifiers));
            if copy { trf!("複製到 {}", cell_name(c)) } else { trf!("移動到 {}", cell_name(c)) }
        });
        egui::Area::new(Id::unique("home_ghost")).order(Order::Tooltip).interactable(false).fixed_pos(pos + vec2(14.0, 14.0)).show(
            ctx,
            |ui| {
                egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(8, 6)).corner_radius(4.0).show(ui, |ui| {
                    ui.set_max_width(320.0);
                    ui.add(egui::Label::new(what).truncate());
                    if let Some(h) = hint {
                        ui.colored_label(theme::c().accent, h);
                    }
                });
            },
        );
    }

    fn keyboard(&self, ui: &Ui, sel: &Selection, out: &mut Vec<Action>) {
        const KEYS: [Key; 9] = [
            Key::ArrowUp,
            Key::ArrowDown,
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::Home,
            Key::End,
            Key::PageUp,
            Key::PageDown,
            Key::Space,
        ];
        let hits: Vec<(Key, Modifiers)> = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    Event::Key { key, pressed: true, modifiers, .. } if KEYS.contains(key) && !modifiers.alt => {
                        Some((*key, *modifiers))
                    }
                    _ => None,
                })
                .collect()
        });
        if hits.is_empty() || self.cells.is_empty() {
            return;
        }
        let page_rows = (ui.clip_rect().height() / ROW_H).floor().max(1.0) as usize;
        let mut sel = sel.clone();
        let mut cur = sel.focus.as_ref().and_then(|f| self.cells.iter().position(|c| c.path == f));
        for (key, m) in hits {
            if key == Key::Space {
                if self.preview && m.is_none() && !sel.set.is_empty() {
                    out.push(Action::TogglePreview);
                    continue;
                }
                if let Some(i) = cur
                    && (m.command || !sel.contains(self.cells[i].path))
                {
                    sel = self.select(&sel, i, true, false);
                }
                continue;
            }
            let i = match cur {
                None if key == Key::End => self.cells.len() - 1,
                None => 0,
                Some(i) => step(self.sections, i, key, page_rows),
            };
            cur = Some(i);
            if m.command && !m.shift {
                // Ctrl+方向鍵只移動焦點
                sel.focus = Some(self.cells[i].path.to_path_buf());
            } else {
                sel = self.select(&sel, i, false, m.shift);
            }
        }
        if let Some(i) = cur {
            let mut r = self.screen(&self.cells[i]);
            // 回到最上列時連標題一起露出
            if self.sections.first().is_some_and(|s| i < s.cols) {
                r.min.y = self.origin.y;
            }
            ui.scroll_to_rect(r, None);
        }
        out.push(Action::Select(sel));
    }

    // ───────── 繪製 ─────────

    fn paint(&self, ui: &Ui, tab: &Tab, icons: &mut IconCache, cut: &HashSet<PathBuf>, show_ext: bool, cols: &Columns) {
        let ctx = ui.ctx();
        let clip = ui.clip_rect();
        let ppp = ctx.pixels_per_point();
        let payload = DragAndDrop::payload::<Vec<PathBuf>>(ctx);
        let pointer = ctx.pointer_latest_pos();
        for (i, c) in self.cells.iter().enumerate() {
            let rect = self.screen(c);
            if !clip.intersects(rect) {
                continue;
            }
            let selected = tab.selection.contains(c.path);
            let drop_here = c.is_dir
                && payload.as_ref().is_some_and(|p| !p.iter().any(|p| p == c.path))
                && pointer.is_some_and(|p| rect.contains(p) && clip.contains(p));
            let hovered = payload.is_none() && ctx.read_response(self.cell_id(i)).is_some_and(|r| r.hovered());
            let fill = match (selected || drop_here, hovered) {
                (true, true) => Some(theme::c().selected_hover),
                (true, false) => Some(theme::c().selected),
                (false, true) => Some(theme::c().hover),
                _ => None,
            };
            if let Some(f) = fill {
                ui.painter().rect_filled(rect, 4.0, f);
            }
            if tab.selection.focus.as_deref() == Some(c.path) && !selected {
                ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.0, theme::c().scrollbar), StrokeKind::Inside);
            }
            let alpha = if cut.contains(c.path) { 0.5 } else { 1.0 };
            match c.item {
                Item::Quick(q) => paint_quick(ui, rect, q, icons, ppp, alpha),
                Item::Drive(d) => paint_drive(ui, rect, d, icons, ppp),
                Item::Row(r) => paint_row(ui, rect, r, c.is_dir, icons, ppp, alpha, show_ext, cols, self.origin.x),
            }
        }
    }
}

fn cell_name<'a>(c: &'a Cell) -> &'a str {
    match c.item {
        Item::Quick(q) => &q.name,
        Item::Drive(d) => &d.name,
        Item::Row(r) => &r.name,
    }
}

/// 以 `cy` 為中心的一行文字（字型的行框比字面偏下 1 點）
fn line(ui: &Ui, x: f32, cy: f32, w: f32, text: &str, color: Color32) {
    let r = Rect::from_min_size(pos2(x, cy - 9.0), vec2(w, 16.0));
    text_clipped(ui, r, Align2::LEFT_CENTER, text, theme::body(), color);
}

fn paint_quick(ui: &Ui, rect: Rect, q: &QuickItem, icons: &mut IconCache, ppp: f32, alpha: f32) {
    let icon = Rect::from_center_size(pos2(rect.left() + 32.0, rect.center().y + 2.0), Vec2::splat(48.0));
    let tex = icons.get(&IconKey::Path(q.path.clone()), (48.0 * ppp).round() as u32);
    paint_icon(ui, icon, tex, g::FOLDER, alpha);
    let x = rect.left() + 68.0;
    let w = rect.right() - x - 6.0;
    let top = rect.top();
    line(ui, x, top + 16.5, w, &q.name, theme::c().text);
    // 原生檔案總管的說明文字固定截在約 118 點
    line(ui, x, top + 32.5, w.min(118.0), &q.subtitle, theme::c().text_dim);
    if q.pinned {
        ui.painter().text(
            pos2(x + 9.0, top + 49.0),
            Align2::CENTER_CENTER,
            g::PIN_FILL,
            theme::glyph(12.0),
            theme::c().scrollbar,
        );
    }
}

fn paint_drive(ui: &Ui, rect: Rect, d: &Entry, icons: &mut IconCache, ppp: f32) {
    let icon = Rect::from_center_size(pos2(rect.left() + 32.0, rect.center().y), Vec2::splat(48.0));
    let tex = icons.get(&IconKey::Path(d.path.clone()), (48.0 * ppp).round() as u32);
    paint_icon(ui, icon, tex, g::DRIVE, 1.0);
    let x = rect.left() + 68.0;
    let w = rect.right() - x - 8.0;
    match &d.drive {
        Some(info) if info.total > 0 => {
            line(ui, x, rect.top() + 17.0, w, &d.name, theme::c().text);
            let bar = Rect::from_min_size(pos2(x, rect.top() + 28.0), vec2(w.min(196.0), 14.0));
            capacity_bar(ui, bar, info);
            line(ui, x, rect.top() + 53.0, w, &capacity_text(info), theme::c().text_dim);
        }
        _ => {
            line(ui, x, rect.center().y - 8.0, w, &d.name, theme::c().text);
            line(ui, x, rect.center().y + 8.0, w, &d.type_name, theme::c().text_dim);
        }
    }
}

pub(super) fn capacity_text(d: &DriveInfo) -> String {
    trf!("{} 可用，共 {}", format_size(d.free), format_size(d.total))
}

fn used_ratio(d: &DriveInfo) -> f32 {
    if d.total == 0 {
        return 0.0;
    }
    (d.total.saturating_sub(d.free) as f64 / d.total as f64) as f32
}

pub(super) fn capacity_bar(ui: &Ui, rect: Rect, d: &DriveInfo) {
    let used = used_ratio(d);
    ui.painter().rect_filled(rect, 2.0, theme::c().drive_track);
    if used > 0.0 {
        let mut r = rect;
        r.set_width((rect.width() * used).max(2.0));
        ui.painter().rect_filled(r, 2.0, if used > 0.9 { DRIVE_FULL } else { theme::c().accent });
    }
}

#[expect(clippy::too_many_arguments)]
fn paint_row(
    ui: &Ui,
    rect: Rect,
    r: &RecentItem,
    is_dir: bool,
    icons: &mut IconCache,
    ppp: f32,
    alpha: f32,
    show_ext: bool,
    cols: &Columns,
    x0: f32,
) {
    let x = x0 + cols.name;
    let icon = Rect::from_min_size(pos2(x, rect.top() + 6.0), Vec2::splat(32.0));
    let (tex, fallback) = row_icon(r, is_dir, icons, (32.0 * ppp).round() as u32);
    paint_icon(ui, icon, tex, fallback, alpha);
    let w = cols.name_w - 44.0 - 12.0;
    line(ui, x + 44.0, rect.top() + 14.5, w, shown_name(&r.name, is_dir, show_ext), theme::c().text);
    line(ui, x + 44.0, rect.top() + 30.5, w, &r.location, theme::c().text_dim);
    if cols.date_w > 0.0
        && let Some(t) = r.accessed
    {
        line(ui, x0 + cols.date, rect.top() + 22.5, cols.date_w - 12.0, &format_date(t), theme::c().text_dim);
    }
}

fn row_icon(r: &RecentItem, is_dir: bool, icons: &mut IconCache, px: u32) -> (Option<IconTex>, &'static str) {
    if is_dir {
        return (icons.get(&IconKey::Path(r.path.clone()), px), g::FOLDER);
    }
    let ext = r.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    // 沒有修改時間可用；重新開啟過的檔案存取時間會變，足以讓縮圖更新
    let stamp = r.accessed.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let (own, fallback) = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "avif" => {
            (Some(IconKey::Thumb(r.path.clone(), stamp)), g::PICTURE)
        }
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "flv" => {
            (Some(IconKey::Thumb(r.path.clone(), stamp)), g::FILE)
        }
        "exe" | "lnk" | "url" | "msi" | "scr" => (Some(IconKey::Path(r.path.clone())), g::FILE),
        _ => (None, g::FILE),
    };
    let tex = own.and_then(|k| icons.get(&k, px));
    (tex.or_else(|| icons.get(&IconKey::Ext(ext), px)), fallback)
}

fn shown_name(name: &str, is_dir: bool, show_ext: bool) -> &str {
    let is_lnk = Path::new(name).extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    if is_dir || (show_ext && !is_lnk) {
        return name;
    }
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

// ───────────── 純邏輯 ─────────────

/// 點選第 `i` 個項目後的選取狀態。
fn select<'a>(
    sel: &Selection,
    path: impl Fn(usize) -> &'a Path,
    len: usize,
    i: usize,
    ctrl: bool,
    shift: bool,
) -> Selection {
    let p = path(i).to_path_buf();
    if shift {
        let anchor = sel.anchor.as_ref().and_then(|a| (0..len).find(|&k| path(k) == a)).unwrap_or(i);
        let mut set: HashSet<PathBuf> = (anchor.min(i)..=anchor.max(i)).map(|k| path(k).to_path_buf()).collect();
        if ctrl {
            set.extend(sel.set.iter().cloned());
        }
        return Selection { set, anchor: Some(path(anchor).to_path_buf()), focus: Some(p) };
    }
    if ctrl {
        let mut set = sel.set.clone();
        if !set.remove(&p) {
            set.insert(p.clone());
        }
        return Selection { set, anchor: Some(p.clone()), focus: Some(p) };
    }
    Selection::single(p)
}

/// 方向鍵移動。`page` = PageUp／PageDown 的列數。
fn step(sections: &[Section], cur: usize, key: Key, page: usize) -> usize {
    let total: usize = sections.iter().map(|s| s.len).sum();
    let Some(si) = sections.iter().position(|s| (s.start..s.start + s.len).contains(&cur)) else { return 0 };
    let s = sections[si];
    let pos = cur - s.start;
    let col = pos % s.cols;
    match key {
        Key::Home => 0,
        Key::End => total - 1,
        Key::PageUp | Key::PageDown => {
            let k = if key == Key::PageUp { Key::ArrowUp } else { Key::ArrowDown };
            (0..page).fold(cur, |c, _| step(sections, c, k, 1))
        }
        Key::ArrowLeft if s.cols > 1 && pos > 0 => cur - 1,
        Key::ArrowRight if s.cols > 1 && pos + 1 < s.len => cur + 1,
        Key::ArrowDown => {
            if pos + s.cols < s.len {
                cur + s.cols
            } else if pos / s.cols < (s.len - 1) / s.cols {
                s.start + s.len - 1
            } else if let Some(n) = sections.get(si + 1) {
                n.start + col.min(n.cols - 1).min(n.len - 1)
            } else {
                cur
            }
        }
        Key::ArrowUp => {
            if pos >= s.cols {
                cur - s.cols
            } else if let Some(p) = si.checked_sub(1).map(|k| sections[k]) {
                let last_row = (p.len - 1) / p.cols * p.cols;
                p.start + (last_row + col.min(p.cols - 1)).min(p.len - 1)
            } else {
                cur
            }
        }
        _ => cur,
    }
}

/// egui 的連按判斷會把「先點別處、再連按兩下」算成三連按，時限也比系統設定短，所以自己記。
fn is_double_click(ctx: &Context, cell: Id) -> bool {
    let key = Id::unique("home_last_click");
    let now = ctx.input(|i| i.time);
    let limit = unsafe { GetDoubleClickTime() } as f64 / 1000.0;
    let double = ctx.data(|d| d.get_temp::<(Id, f64)>(key)).is_some_and(|(id, t)| id == cell && now - t <= limit);
    ctx.data_mut(|d| {
        if double {
            // 第三下重新起算，避免連開兩次
            d.remove::<(Id, f64)>(key);
        } else {
            d.insert_temp(key, (cell, now));
        }
    });
    double
}

/// 放開時該複製還是移動：Ctrl 強制複製、Shift 強制移動，否則同磁碟移動、不同磁碟複製。
fn drop_copies(paths: &[PathBuf], dest: &Path, m: Modifiers) -> bool {
    super::sidebar::drop_is_copy(paths, dest, m.ctrl || m.command, m.shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<PathBuf> {
        (0..6).map(|i| PathBuf::from(format!(r"C:\a\{i}"))).collect()
    }
    fn click(s: &Selection, i: usize, ctrl: bool, shift: bool) -> Selection {
        let n = names();
        select(s, |k| n[k].as_path(), n.len(), i, ctrl, shift)
    }
    fn picked(s: &Selection) -> Vec<usize> {
        let mut v: Vec<usize> = names().iter().enumerate().filter(|(_, p)| s.contains(p)).map(|(i, _)| i).collect();
        v.sort();
        v
    }

    #[test]
    fn click_selection() {
        let s = click(&Selection::default(), 2, false, false);
        assert_eq!(picked(&s), [2]);
        let r = click(&s, 4, false, true);
        assert_eq!(picked(&r), [2, 3, 4]);
        // 起點不變，可以反向延伸
        assert_eq!(picked(&click(&r, 0, false, true)), [0, 1, 2]);
        let c = click(&r, 3, true, false);
        assert_eq!(picked(&c), [2, 4]);
        assert_eq!(picked(&click(&c, 5, true, true)), [2, 3, 4, 5]);
        assert_eq!(picked(&click(&Selection::default(), 1, false, true)), [1]);
    }

    #[test]
    fn arrows_cross_sections() {
        // 8 張卡片排 6 欄，接著 20 列表格
        let s = [Section { start: 0, len: 8, cols: 6 }, Section { start: 8, len: 20, cols: 1 }];
        let go = |c, k| step(&s, c, k, 5);
        assert_eq!(go(0, Key::ArrowRight), 1);
        assert_eq!(go(0, Key::ArrowLeft), 0);
        assert_eq!(go(1, Key::ArrowDown), 7);
        assert_eq!(go(4, Key::ArrowDown), 7); // 下一列沒有這一欄
        assert_eq!(go(7, Key::ArrowDown), 8);
        assert_eq!(go(8, Key::ArrowUp), 6);
        assert_eq!(go(8, Key::ArrowRight), 8);
        assert_eq!(go(27, Key::ArrowDown), 27);
        assert_eq!(go(8, Key::PageDown), 13);
        assert_eq!(go(10, Key::Home), 0);
        assert_eq!(go(0, Key::End), 27);
    }

    #[test]
    fn columns_match_reference() {
        let c = Columns::new(1760.0);
        assert!((c.name + 159.0 - 250.0).abs() < 1.0);
        assert!((c.date + 159.0 - 985.0).abs() < 1.0);
        assert!((c.activity + 159.0 - 1446.5).abs() < 1.0);
        assert_eq!(columns_for(1760.0), 6);
        assert_eq!(columns_for(200.0), 1);
        assert_eq!(Columns::new(500.0).activity_w, 0.0);
        assert_eq!(Columns::new(300.0).date_w, 0.0);
    }

    #[test]
    fn copy_or_move() {
        let p = [PathBuf::from(r"C:\x\a.txt")];
        assert!(!drop_copies(&p, Path::new(r"c:\y"), Modifiers::NONE));
        assert!(drop_copies(&p, Path::new(r"D:\y"), Modifiers::NONE));
        assert!(drop_copies(&p, Path::new(r"C:\y"), Modifiers::CTRL));
        assert!(!drop_copies(&p, Path::new(r"D:\y"), Modifiers::SHIFT));
    }

    #[test]
    fn names_and_ratio() {
        assert_eq!(shown_name("a.b.txt", false, false), "a.b");
        assert_eq!(shown_name("a.lnk", false, true), "a");
        assert_eq!(shown_name(".gitignore", false, false), ".gitignore");
        assert_eq!(shown_name("v1.2", true, false), "v1.2");
        let d = DriveInfo { total: 100, free: 5, filesystem: String::new() };
        assert!((used_ratio(&d) - 0.95).abs() < 1e-6);
        assert_eq!(used_ratio(&DriveInfo::default()), 0.0);
    }
}
