//! 左側導覽窗格。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align2, CursorIcon, Frame, Id, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2,
    vec2,
};

use super::chrome::menu::{self, Item};
use super::chrome::pic::Pic;
use super::tools::text_width;
use super::{paint_icon, text_clipped};
use crate::backend::places::network_drive;
use crate::backend::zipfs;
use crate::model::{Action, AppState, IconKey, Location};
use crate::theme::{self, g};

const ROW_H: f32 = 32.0;
const TOP_PAD: f32 = 6.0;
const INDENT: f32 = 8.0;
const WIDTH: std::ops::RangeInclusive<f32> = 100.0..=600.0;

/// 同一個資料夾可能同時出現在快速存取與樹狀中，用區段區分。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Root,
    Quick,
    Tree,
}

enum Row {
    Rule,
    Loading { depth: usize },
    Node(Node),
}

struct Node {
    section: Section,
    depth: usize,
    name: String,
    loc: Location,
    /// None = 不能展開
    expanded: Option<bool>,
    pinned: bool,
}

#[derive(Clone)]
struct State {
    open: HashSet<Location>,
    /// 最後點擊的列，用來決定重複的位置要標示哪一個
    last: Option<(Section, Location)>,
}

impl Default for State {
    fn default() -> Self {
        State { open: HashSet::from([Location::ThisPc]), last: None }
    }
}

/// 回傳與內容區的交界，之後交給 `draw_edge`。
pub fn show(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) -> Rect {
    let avail = ui.available_rect_before_wrap();
    // 視窗很窄時只暫時縮小，不改使用者的設定
    let width = st.settings.sidebar_width.min(avail.width() - 200.0).max(*WIDTH.start());
    egui::Panel::left("sidebar")
        .exact_size(width)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::NONE.fill(theme::c().sidebar))
        .show(ui, |ui| tree(ui, st, out));

    let edge = avail.left() + width;
    let grip = Rect::from_x_y_ranges((edge - 4.0)..=(edge + 4.0), avail.y_range());
    let resp = ui.interact(grip, ui.scope_id().with("sidebar_resize"), Sense::click_and_drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
    {
        st.settings.sidebar_width = (p.x - avail.left()).round().clamp(*WIDTH.start(), *WIDTH.end());
    }
    if resp.double_clicked() {
        st.settings.sidebar_width = crate::settings::Settings::default().sidebar_width;
    }

    grip
}

/// 分隔線跨在兩個面板的交界上；右半邊會被內容區的底色蓋掉，所以要等內容區畫完再畫。
pub fn draw_edge(ui: &Ui, grip: Rect) {
    for (dx, c) in [-1.5, -0.5, 0.5, 1.5].into_iter().zip(theme::c().sidebar_edge) {
        ui.painter().vline(grip.center().x + dx, grip.y_range(), Stroke::new(1.0, c));
    }
}

fn node(section: Section, loc: Location) -> Node {
    Node { section, depth: 0, name: loc.title(), loc, expanded: None, pinned: false }
}

/// 把樹攤平成等高的列，捲動時才能只畫可見的部分。
fn flatten(st: &mut AppState, open: &HashSet<Location>) -> Vec<Row> {
    let mut rows = vec![
        Row::Node(node(Section::Root, Location::Home)),
        Row::Node(node(Section::Root, Location::Gallery)),
    ];
    if let Some(p) = st.places.onedrive.clone() {
        let mut n = node(Section::Root, Location::Path(p));
        n.name = "OneDrive".into();
        push_tree(st, open, n, &mut rows);
    }
    rows.push(Row::Rule);
    for q in &st.places.quick {
        let mut n = node(Section::Quick, Location::Path(q.path.clone()));
        n.name = q.name.clone();
        n.pinned = q.pinned;
        rows.push(Row::Node(n));
    }
    rows.push(Row::Rule);
    for loc in [Location::ThisPc, Location::Network] {
        push_tree(st, open, node(Section::Tree, loc), &mut rows);
    }
    rows
}

fn push_tree(st: &mut AppState, open: &HashSet<Location>, mut n: Node, rows: &mut Vec<Row>) {
    // 正常不會這麼深；避免循環的連結點無限展開
    if n.depth > 40 {
        return;
    }
    let expanded = open.contains(&n.loc);
    n.expanded = Some(expanded);
    let (section, depth, loc) = (n.section, n.depth + 1, n.loc.clone());
    rows.push(Row::Node(n));
    if !expanded {
        return;
    }
    // 磁碟清單本來就在手邊，不必等背景載入
    let children: Option<Vec<(String, Location, bool)>> = if loc == Location::ThisPc {
        Some(st.places.drives.iter().map(|d| (d.name.clone(), Location::Path(d.path.clone()), true)).collect())
    } else {
        st.places.children(&loc).map(|v| v.into_iter().map(|c| (c.name, c.location, c.has_children)).collect())
    };
    let Some(children) = children else {
        rows.push(Row::Loading { depth });
        return;
    };
    for (name, loc, has_children) in children {
        let child = Node { section, depth, name, loc, expanded: None, pinned: false };
        if has_children { push_tree(st, open, child, rows) } else { rows.push(Row::Node(child)) }
    }
}

/// 目前位置要標示哪一列：優先最後點擊的那個區段，否則第一個相符的。
fn selected_row(rows: &[Row], cur: &Location, last: Option<&(Section, Location)>) -> Option<usize> {
    let hit = |want: Option<Section>| {
        rows.iter().position(|r| matches!(r, Row::Node(n) if n.loc == *cur && want.is_none_or(|s| s == n.section)))
    };
    last.filter(|(_, l)| l == cur).and_then(|(s, _)| hit(Some(*s))).or_else(|| hit(None))
}

fn tree(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let sid = Id::unique("sidebar_state");
    let mut s: State = ui.data(|d| d.get_temp(sid)).unwrap_or_default();
    let row_h = ROW_H + st.settings.density.extra();
    let rows = flatten(st, &s.open);
    let selected = selected_row(&rows, &st.tab().location, s.last.as_ref());
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    egui::ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, view| {
        let height = TOP_PAD * 2.0 + rows.len() as f32 * row_h;
        ui.set_height(height);
        let area = ui.max_rect();
        let from = ((view.top() - TOP_PAD) / row_h).floor().max(0.0) as usize;
        let to = (((view.bottom() - TOP_PAD) / row_h).ceil().max(0.0) as usize).min(rows.len());
        for i in from..to {
            let top = area.top() + TOP_PAD + i as f32 * row_h;
            let r = Rect::from_min_size(pos2(area.left(), top), vec2(area.width(), row_h));
            match &rows[i] {
                Row::Rule => {
                    ui.painter().hline((r.left() + 10.0)..=(r.right() - 10.0), r.center().y + 0.5, Stroke::new(1.0, theme::c().sidebar_rule));
                }
                Row::Loading { depth } => {
                    let r = r.with_min_x(r.left() + 55.0 + *depth as f32 * INDENT);
                    text_clipped(ui, r, Align2::LEFT_CENTER, tr!("載入中…"), theme::body(), theme::c().text_disabled);
                }
                Row::Node(n) => node_row(ui, r, n, selected == Some(i), st, &mut s, out),
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(sid, s));
}

fn node_row(
    ui: &mut Ui,
    r: Rect,
    n: &Node,
    selected: bool,
    st: &mut AppState,
    s: &mut State,
    out: &mut Vec<Action>,
) {
    let id = ui.scope_id().with((n.section, n.depth, &n.loc));
    let resp = ui.interact(r, id, Sense::click());
    let bg = Rect::from_min_max(pos2(r.left() + 2.0, r.top()), pos2(r.right() - 2.0, r.bottom()));
    if selected {
        ui.painter().rect_filled(bg, 1.0, theme::c().nav_selected);
        ui.painter().rect_stroke(bg, 1.0, Stroke::new(1.0, theme::c().nav_selected_edge), StrokeKind::Inside);
    } else if resp.hovered() || menu_open(ui, id) {
        ui.painter().rect_filled(bg, 1.0, theme::c().hover);
    }

    let x = r.left() + n.depth as f32 * INDENT;
    let cy = r.center().y;
    let mut toggle = false;
    if let Some(open) = n.expanded {
        let hit = Rect::from_center_size(pos2(x + 16.5, cy), vec2(22.0, r.height()));
        let c = ui.interact(hit, id.with("chevron"), Sense::click());
        let color = if c.hovered() { theme::c().text } else { theme::gray(0xd9) };
        let at = pos2(x + 16.5, cy);
        let glyph = if open { g::CHEVRON_DOWN } else { g::CHEVRON_RIGHT };
        ui.painter().text(at, Align2::CENTER_CENTER, glyph, theme::glyph(11.0), color);
        toggle = c.clicked() || resp.double_clicked();
    }

    let icon = Rect::from_min_size(pos2(x + 34.0, cy - 8.0), vec2(16.0, 16.0));
    let key = n.loc.icon();
    let px = (16.0 * ui.pixels_per_point()).round() as u32;
    let fallback = match (&key, &n.loc) {
        (_, Location::Home) => g::HOME,
        (_, Location::Gallery) => g::PICTURE,
        (_, Location::ThisPc) => g::THIS_PC,
        (_, Location::Network) => g::NETWORK,
        (_, Location::Zip { .. }) => g::ZIP,
        (IconKey::Path(p), _) if p.parent().is_none() => g::DRIVE,
        _ => g::FOLDER,
    };
    paint_icon(ui, icon, st.icons.get(&key, px), fallback, 1.0);

    let mut right = r.right() - 6.0;
    if n.pinned {
        // 實心圖釘的字型少了針，疊上外框版補齊
        for glyph in [g::PIN_FILL, g::PIN] {
            ui.painter().text(pos2(r.right() - 11.0, cy), Align2::CENTER_CENTER, glyph, theme::glyph(12.0), theme::c().sidebar_pin);
        }
        right = r.right() - 20.0;
    }
    let text = Rect::from_min_max(pos2(x + 55.0, r.top() - 1.0), pos2(right.max(x + 55.0), r.bottom() - 1.0));
    text_clipped(ui, text, Align2::LEFT_CENTER, &n.name, theme::body(), theme::c().text);
    // 名稱放不下時，停留才看得到全名
    let resp = if resp.hovered() && text_width(ui, &n.name) > text.width() { resp.on_hover_text(&n.name) } else { resp };

    if let Some(p) = n.loc.path() {
        drop_target(ui, &resp, p, out);
    }
    if resp.clicked() {
        s.last = Some((n.section, n.loc.clone()));
        // 雙擊的第二下只展開，不重新載入
        if !resp.double_clicked() {
            out.push(Action::Navigate(n.loc.clone()));
        }
    } else if resp.middle_clicked() {
        out.push(Action::NewTab(Some(n.loc.clone())));
    }
    toggle |= row_menu(&resp, n, st, s, out);
    if toggle && !s.open.remove(&n.loc) {
        s.open.insert(n.loc.clone());
    }
}

fn menu_open(ui: &Ui, id: Id) -> bool {
    egui::Popup::is_id_open(ui.ctx(), id.with("popup"))
}

/// 回傳 true = 選了展開／摺疊。
fn row_menu(resp: &Response, n: &Node, st: &AppState, s: &mut State, out: &mut Vec<Action>) -> bool {
    let mut toggle = false;
    menu::context(resp, 220.0, |ui| {
        let row = |ui: &mut Ui, glyph: Pic, name: &str| {
            let hit = menu::item(ui, Item::new(glyph, name)).clicked();
            if hit {
                ui.close();
            }
            hit
        };
        if row(ui, Pic::Glyph(g::FOLDER_OPEN), tr!("開啟")) {
            s.last = Some((n.section, n.loc.clone()));
            out.push(Action::Navigate(n.loc.clone()));
        }
        if row(ui, Pic::Glyph(g::NEW_WINDOW), tr!("在新分頁中開啟")) {
            out.push(Action::NewTab(Some(n.loc.clone())));
        }
        if let Some(open) = n.expanded {
            toggle = row(ui, Pic::None, if open { tr!("摺疊") } else { tr!("展開") });
        }
        if matches!(n.loc, Location::ThisPc | Location::Network) {
            menu::separator(ui);
            if row(ui, Pic::Glyph(g::MAP_DRIVE), tr!("連線網路磁碟機…")) {
                out.push(Action::ConnectDrive(None));
            }
            if row(ui, Pic::Glyph(g::UNMAP_DRIVE), tr!("中斷網路磁碟機連線…")) {
                out.push(Action::DisconnectDrive(None));
            }
        }
        if let Some(p) = n.loc.path() {
            if let Some(c) = network_drive(p).filter(|_| p.parent().is_none()) {
                menu::separator(ui);
                if row(ui, Pic::Glyph(g::UNMAP_DRIVE), tr!("中斷連線")) {
                    out.push(Action::DisconnectDrive(Some(c)));
                }
            }
            menu::separator(ui);
            if st.places.is_pinned(p) {
                if row(ui, Pic::Glyph(g::UNPIN), tr!("從快速存取取消釘選")) {
                    out.push(Action::Unpin(p.to_path_buf()));
                }
            } else if row(ui, Pic::Glyph(g::PIN), tr!("釘選到快速存取")) {
                out.push(Action::Pin(p.to_path_buf()));
            }
            menu::separator(ui);
            if row(ui, Pic::Glyph(g::PROPERTIES), tr!("內容")) {
                out.push(Action::Properties(vec![p.to_path_buf()]));
            }
        }
    });
    toggle
}

// ───────────── 拖放 ─────────────

/// 拖放到資料夾時是否為複製。與 Windows 相同：Ctrl 複製、Shift 移動，否則同磁碟移動、不同磁碟複製。
pub fn drop_is_copy(paths: &[PathBuf], dest: &Path, ctrl: bool, shift: bool) -> bool {
    // 從 ZIP 裡拖出來是解壓縮，原本的壓縮檔不會變
    if paths.first().is_some_and(|p| zipfs::inside(p).is_some()) {
        return true;
    }
    let root = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    ctrl || (!shift && paths.iter().any(|p| root(p) != root(dest)))
}

/// 不能把資料夾放進自己或自己的子資料夾，也不能放進唯讀的 ZIP。
pub fn can_drop(paths: &[PathBuf], dest: &Path) -> bool {
    !paths.is_empty() && !paths.iter().any(|p| dest.starts_with(p)) && zipfs::inside(dest).is_none()
}

/// 讓 `resp` 可以接收拖曳中的檔案（payload 是 files.rs 設定的 `Vec<PathBuf>`）。
pub fn drop_target(ui: &Ui, resp: &Response, dest: &Path, out: &mut Vec<Action>) {
    let Some(paths) = resp.dnd_hover_payload::<Vec<PathBuf>>() else { return };
    if !can_drop(&paths, dest) {
        ui.ctx().set_cursor_icon(CursorIcon::NotAllowed);
        return;
    }
    ui.painter().rect_stroke(resp.rect.shrink(1.0), 3.0, Stroke::new(1.0, theme::c().accent), StrokeKind::Inside);
    let (ctrl, shift) = ui.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
    let copy = drop_is_copy(&paths, dest, ctrl, shift);
    crate::backend::drop::offer(copy);
    if let Some(paths) = resp.dnd_release_payload::<Vec<PathBuf>>() {
        out.push(Action::DropFiles { paths: paths.to_vec(), dest: dest.to_path_buf(), copy });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(p: &[&str]) -> Vec<PathBuf> {
        p.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn copy_or_move() {
        let d = Path::new(r"C:\dst");
        assert!(!drop_is_copy(&v(&[r"c:\a"]), d, false, false));
        assert!(drop_is_copy(&v(&[r"D:\a"]), d, false, false));
        assert!(drop_is_copy(&v(&[r"C:\a"]), d, true, false));
        assert!(!drop_is_copy(&v(&[r"D:\a"]), d, false, true));
    }

    #[test]
    fn no_drop_into_self() {
        assert!(!can_drop(&v(&[r"C:\a"]), Path::new(r"C:\a")));
        assert!(!can_drop(&v(&[r"C:\a"]), Path::new(r"C:\a\b")));
        assert!(can_drop(&v(&[r"C:\a"]), Path::new(r"C:\ab")));
        assert!(!can_drop(&[], Path::new(r"C:\a")));
    }

    #[test]
    fn highlights_only_one_row() {
        let loc = Location::Path(r"C:\x".into());
        let rows = vec![Row::Rule, Row::Node(node(Section::Quick, loc.clone())), Row::Node(node(Section::Tree, loc.clone()))];
        assert_eq!(selected_row(&rows, &loc, None), Some(1));
        assert_eq!(selected_row(&rows, &loc, Some(&(Section::Tree, loc.clone()))), Some(2));
        assert_eq!(selected_row(&rows, &loc, Some(&(Section::Tree, Location::Home))), Some(1));
        assert_eq!(selected_row(&rows, &Location::Home, None), None);
    }
}
