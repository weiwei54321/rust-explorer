//! 檔案清單：八種檢視、選取、框選、重新命名、鍵盤導覽、拖放。填滿傳入的 `ui`。
//!
//! 整個內容區只註冊一個 egui 元件，項目的命中測試由 `Layout` 用算術完成，
//! 因此每個 frame 的成本只跟「看得到的項目數」有關，與總數無關。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::{
    self, Align, Align2, Color32, Context, CursorIcon, DragAndDrop, Event, EventFilter, FontId, Id, IMEPurpose,
    ImeEvent, Key, LayerId, Modifiers, Order, Painter, PointerButton, Pos2, Rect, Response, ScrollArea, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, pos2, vec2,
};

use super::{paint_icon, text_clipped};
use crate::backend::scan::Sizes;
use crate::plugins::Plugin;
use crate::tags::{self, Tags};
use crate::backend::icons::IconCache;
use crate::backend::listing::{format_date, format_size, format_size_kb};
use crate::model::*;
use crate::settings::Settings;
use crate::theme::{self, g};

const PAD: f32 = 8.0;
const HEADER_H: f32 = 30.0;
const GROUP_H: f32 = 36.0;
const ROW_H: f32 = 28.0;
/// 圖示檢視的檔名最多幾行
const NAME_LINES: usize = 3;
const LINE_H: f32 = 16.0;
const DOUBLE_CLICK: f64 = 0.5;
const DRAG_THRESHOLD: f32 = 5.0;

// ───────────── 版面（純邏輯，內容座標，(0,0) = 捲動內容左上角）─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// 由左而右再往下
    Rows,
    /// 由上而下再往右（清單）
    Columns,
}

struct Section {
    /// 群組標題；沒有分組時是 None
    header: Option<Rect>,
    start: usize,
    end: usize,
    origin: Pos2,
    collapsed: bool,
}

struct Layout {
    flow: Flow,
    cell: Vec2,
    /// 相鄰儲存格左上角的距離
    step: Vec2,
    /// Rows：每列幾個；Columns：每欄幾個
    lanes: usize,
    sections: Vec<Section>,
    size: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Nav {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
}

impl Layout {
    /// `groups`：(start, end, 是否收合)。空的代表不分組。
    fn new(
        flow: Flow,
        cell: Vec2,
        gap: Vec2,
        view: Vec2,
        count: usize,
        groups: &[(usize, usize, bool)],
        stretch: bool,
    ) -> Self {
        let grouped = !groups.is_empty();
        let head = if grouped { GROUP_H } else { 0.0 };
        let mut step = cell + gap;
        let lanes = match flow {
            Flow::Rows => ((view.x - 2.0 * PAD + gap.x) / step.x).floor().max(1.0) as usize,
            Flow::Columns => ((view.y - 2.0 * PAD - head + gap.y) / step.y).floor().max(1.0) as usize,
        };
        if stretch && lanes > 1 && count > lanes {
            // 把右側剩餘空間平均分給各欄（像檔案總管的圖示檢視）
            step.x = step.x.max((view.x - 2.0 * PAD) / lanes as f32).floor();
        }
        let single = [(0, count, false)];
        let mut sections = Vec::with_capacity(groups.len().max(1));
        let mut at = pos2(PAD, if grouped { 0.0 } else { PAD * 0.5 });
        let mut size = Vec2::ZERO;
        for &(start, end, collapsed) in if grouped { groups } else { &single[..] } {
            let n = if collapsed { 0 } else { end - start };
            let lines = n.div_ceil(lanes) as f32;
            let origin = at + vec2(0.0, head);
            let (w, h) = match flow {
                Flow::Rows => (lanes.min(n) as f32 * step.x, lines * step.y),
                Flow::Columns => (lines * step.x, lanes.min(n) as f32 * step.y),
            };
            let header = grouped.then(|| {
                let w = match flow {
                    Flow::Rows => (view.x - 2.0 * PAD).max(80.0),
                    Flow::Columns => w.max(cell.x),
                };
                Rect::from_min_size(at, vec2(w, GROUP_H))
            });
            sections.push(Section { header, start, end, origin, collapsed });
            size = size.max(vec2(origin.x + w, origin.y + h));
            match flow {
                Flow::Rows => at.y = origin.y + h,
                Flow::Columns => at.x += w.max(header.map_or(0.0, |r| r.width() + gap.x)),
            }
        }
        match flow {
            Flow::Rows => size.y += PAD,
            Flow::Columns => size = vec2(size.x + PAD, 0.0),
        }
        Layout { flow, cell, step, lanes, sections, size }
    }

    fn section_of(&self, i: usize) -> Option<&Section> {
        let k = self.sections.partition_point(|s| s.end <= i);
        self.sections.get(k).filter(|s| i >= s.start)
    }

    fn rect_in(&self, s: &Section, local: usize) -> Rect {
        let (line, lane) = (local / self.lanes, local % self.lanes);
        let (c, r) = if self.flow == Flow::Rows { (lane, line) } else { (line, lane) };
        Rect::from_min_size(s.origin + vec2(c as f32 * self.step.x, r as f32 * self.step.y), self.cell)
    }

    /// 收合中的項目沒有位置。
    fn item_rect(&self, i: usize) -> Option<Rect> {
        let s = self.section_of(i).filter(|s| !s.collapsed)?;
        Some(self.rect_in(s, i - s.start))
    }

    fn is_shown(&self, i: usize) -> bool {
        self.section_of(i).is_some_and(|s| !s.collapsed)
    }

    fn header_at(&self, p: Pos2) -> Option<usize> {
        self.sections.iter().position(|s| s.header.is_some_and(|h| h.contains(p)))
    }

    fn hit(&self, p: Pos2) -> Option<usize> {
        self.ranges_in(Rect::from_min_size(p, Vec2::ZERO)).first().map(|r| r.start)
    }

    /// 與 `area` 相交的項目，依序、已合併成連續範圍。
    fn ranges_in(&self, area: Rect) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = Vec::new();
        for s in self.sections.iter().filter(|s| !s.collapsed && s.end > s.start) {
            let n = s.end - s.start;
            // 第一個「尾端碰到 lo」與最後一個「開頭不超過 hi」的格子
            let span = |lo: f32, hi: f32, step: f32, cell: f32, max: usize| -> Option<Range<usize>> {
                if hi < 0.0 {
                    return None;
                }
                let first = ((lo - cell) / step).ceil().max(0.0) as usize;
                let last = ((hi / step).floor() as usize).min(max.saturating_sub(1));
                (first <= last).then(|| first..last + 1)
            };
            let lines = n.div_ceil(self.lanes);
            let (nx, ny) = if self.flow == Flow::Rows { (self.lanes, lines) } else { (lines, self.lanes) };
            let o = s.origin;
            let Some(xs) = span(area.min.x - o.x, area.max.x - o.x, self.step.x, self.cell.x, nx) else { continue };
            let Some(ys) = span(area.min.y - o.y, area.max.y - o.y, self.step.y, self.cell.y, ny) else { continue };
            let (line_r, lane_r) = if self.flow == Flow::Rows { (ys, xs) } else { (xs, ys) };
            let mut push = |a: usize, b: usize| {
                let (a, b) = (s.start + a, s.start + b.min(n));
                if a < b {
                    match out.last_mut() {
                        Some(l) if l.end == a => l.end = b,
                        _ => out.push(a..b),
                    }
                }
            };
            if lane_r == (0..self.lanes) {
                push(line_r.start * self.lanes, line_r.end * self.lanes);
            } else {
                for line in line_r {
                    push(line * self.lanes + lane_r.start, line * self.lanes + lane_r.end);
                }
            }
        }
        out
    }

    fn first_shown(&self) -> Option<usize> {
        self.sections.iter().find(|s| !s.collapsed && s.end > s.start).map(|s| s.start)
    }
    fn last_shown(&self) -> Option<usize> {
        self.sections.iter().rev().find(|s| !s.collapsed && s.end > s.start).map(|s| s.end - 1)
    }

    /// 離 `p` 最近的項目（翻頁用）。
    fn nearest(&self, p: Pos2) -> Option<usize> {
        let mut best: Option<(f32, usize)> = None;
        for s in self.sections.iter().filter(|s| !s.collapsed && s.end > s.start) {
            let n = s.end - s.start;
            let d = p - s.origin;
            let idx = |v: f32, step: f32, max: usize| ((v / step).floor().max(0.0) as usize).min(max.saturating_sub(1));
            let lines = n.div_ceil(self.lanes);
            let local = match self.flow {
                Flow::Rows => idx(d.y, self.step.y, lines) * self.lanes + idx(d.x, self.step.x, self.lanes),
                Flow::Columns => idx(d.x, self.step.x, lines) * self.lanes + idx(d.y, self.step.y, self.lanes),
            }
            .min(n - 1);
            let dist = self.rect_in(s, local).distance_sq_to_pos(p);
            if best.is_none_or(|(b, _)| dist < b) {
                best = Some((dist, s.start + local));
            }
        }
        best.map(|b| b.1)
    }

    /// 鍵盤移動；`view` 是可視範圍大小。
    fn navigate(&self, i: usize, nav: Nav, view: Vec2) -> usize {
        let Some(k) = self.sections.iter().position(|s| i >= s.start && i < s.end) else { return i };
        let s = &self.sections[k];
        let shown = |s: &&Section| !s.collapsed && s.end > s.start;
        let prev_sec = || self.sections[..k].iter().rev().find(shown);
        let next_sec = || self.sections[k + 1..].iter().find(shown);
        let prev = || if i > s.start && !s.collapsed { i - 1 } else { prev_sec().map_or(i, |p| p.end - 1) };
        let next = || if i + 1 < s.end && !s.collapsed { i + 1 } else { next_sec().map_or(i, |p| p.start) };
        let lane = (i - s.start) % self.lanes;
        let line_back = || {
            if i >= s.start + self.lanes {
                return i - self.lanes;
            }
            prev_sec().map_or(i, |p| {
                let last_line = (p.end - p.start - 1) / self.lanes;
                (p.start + last_line * self.lanes + lane).min(p.end - 1)
            })
        };
        let line_fwd = || {
            if i + self.lanes < s.end {
                return i + self.lanes;
            }
            let last_line = (s.end - s.start - 1) / self.lanes;
            if (i - s.start) / self.lanes < last_line {
                return s.end - 1;
            }
            next_sec().map_or(i, |p| (p.start + lane).min(p.end - 1))
        };
        let page = |dir: f32| {
            let Some(r) = self.item_rect(i) else { return i };
            let d = match self.flow {
                Flow::Rows => vec2(0.0, (view.y - self.step.y).max(self.step.y)),
                Flow::Columns => vec2((view.x - self.step.x).max(self.step.x), 0.0),
            };
            self.nearest(r.center() + d * dir).unwrap_or(i)
        };
        match (nav, self.flow) {
            (Nav::Home, _) => self.first_shown().unwrap_or(i),
            (Nav::End, _) => self.last_shown().unwrap_or(i),
            (Nav::Left, Flow::Rows) | (Nav::Up, Flow::Columns) => prev(),
            (Nav::Right, Flow::Rows) | (Nav::Down, Flow::Columns) => next(),
            (Nav::Up, Flow::Rows) | (Nav::Left, Flow::Columns) => line_back(),
            (Nav::Down, Flow::Rows) | (Nav::Right, Flow::Columns) => line_fwd(),
            (Nav::PageUp, _) => page(-1.0),
            (Nav::PageDown, _) => page(1.0),
        }
    }
}

// ───────────── 其他純邏輯 ─────────────

/// 讓 `rect` 完整進入可視範圍所需的最小捲動。
fn ensure_visible(rect: Rect, mut off: Vec2, view: Vec2) -> Vec2 {
    for d in 0..2 {
        if rect.max[d] > off[d] + view[d] {
            off[d] = rect.max[d] - view[d];
        }
        if rect.min[d] < off[d] {
            off[d] = rect.min[d];
        }
    }
    off.max(Vec2::ZERO)
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFF60 | 0x20000..=0x3FFFF)
}

/// 檔名折行：優先在空白、`-`、`_`、中日韓字元旁斷開，最後一行放不下以「…」結尾。
fn wrap_name(text: &str, width: f32, max_lines: usize, mut glyph: impl FnMut(char) -> f32) -> Vec<String> {
    let chars: Vec<(char, f32)> = text.chars().map(|c| (c, glyph(c))).collect();
    let mut lines = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let last = lines.len() + 1 == max_lines;
        let (mut w, mut end, mut brk) = (0.0, start, None);
        while end < chars.len() && w + chars[end].1 <= width {
            w += chars[end].1;
            end += 1;
            let c = chars[end - 1].0;
            if matches!(c, ' ' | '-' | '_') || is_cjk(c) || chars.get(end).is_some_and(|n| n.0 == ' ' || is_cjk(n.0)) {
                brk = Some(end);
            }
        }
        if end == chars.len() {
            lines.push(chars[start..].iter().map(|c| c.0).collect::<String>());
            break;
        }
        if last {
            let dots = glyph('…');
            while end > start && w + dots > width {
                end -= 1;
                w -= chars[end].1;
            }
            let mut s: String = chars[start..end].iter().map(|c| c.0).collect();
            s.push('…');
            lines.push(s);
            break;
        }
        // 至少前進一個字，避免寬度過小時卡住
        let cut = brk.unwrap_or(end).max(start + 1);
        lines.push(chars[start..cut].iter().map(|c| c.0).collect::<String>().trim_end().to_owned());
        start = cut;
        while chars.get(start).is_some_and(|c| c.0 == ' ') {
            start += 1;
        }
    }
    lines
}

/// 拖放效果。None = 不可放；Some(true) = 複製；Some(false) = 移動。
fn drop_effect(paths: &[PathBuf], dest: &Path, ctrl: bool, shift: bool) -> Option<bool> {
    if !super::sidebar::can_drop(paths, dest) {
        return None;
    }
    let copy = super::sidebar::drop_is_copy(paths, dest, ctrl, shift);
    // 移動到原本所在的資料夾等於沒動
    if !copy && paths.iter().all(|p| p.parent() == Some(dest)) {
        return None;
    }
    Some(copy)
}

/// 輸入文字跳到開頭相符的項目。重複按同一個字會在相符的項目間循環。
fn type_ahead<'a>(count: usize, name: impl Fn(usize) -> &'a str, focus: Option<usize>, typed: &str) -> Option<usize> {
    let typed = typed.to_lowercase();
    let first = typed.chars().next()?;
    let cycling = typed.chars().all(|c| c == first);
    let prefix: String = if cycling { first.to_string() } else { typed.clone() };
    let starts = |i: usize, p: &str| {
        let mut n = name(i).chars().flat_map(char::to_lowercase);
        p.chars().all(|c| n.next() == Some(c))
    };
    let from = match focus {
        Some(f) if cycling => f + 1,
        Some(f) => f,
        None => 0,
    };
    // 「aaa.txt」這種名稱：先找完整相符，再退回循環
    if cycling && typed.chars().count() > 1 {
        let cur = focus.unwrap_or(0);
        if let Some(i) = (0..count).map(|k| (cur + k) % count).find(|&i| starts(i, &typed)) {
            return Some(i);
        }
    }
    (0..count).map(|k| (from + k) % count).find(|&i| starts(i, &prefix))
}

/// 重新命名時預設選取的字元數（不含副檔名；資料夾全選）。
fn stem_chars(text: &str, is_dir: bool) -> usize {
    let n = text.chars().count();
    match text.rfind('.') {
        Some(i) if !is_dir && i > 0 => text[..i].chars().count(),
        _ => n,
    }
}

/// `a` 到 `b`（含，順序不限）之間沒有被收合的項目。
fn span_paths(tab: &Tab, layout: &Layout, a: usize, b: usize) -> HashSet<PathBuf> {
    let (a, b) = (a.min(b), a.max(b));
    (a..=b.min(tab.visible.len().saturating_sub(1)))
        .filter(|&i| layout.is_shown(i))
        .map(|i| tab.visible_entry(i).path.clone())
        .collect()
}

/// 選到 `to`，套用 Shift／Ctrl 規則。
fn select_to(tab: &Tab, layout: &Layout, sel: &Selection, to: usize, shift: bool, ctrl: bool) -> Selection {
    let path = tab.visible_entry(to).path.clone();
    if shift {
        let anchor = sel.anchor.as_ref().and_then(|a| index_of(tab, a)).unwrap_or(to);
        let mut set = span_paths(tab, layout, anchor, to);
        if ctrl {
            set.extend(sel.set.iter().cloned());
        }
        return Selection { set, anchor: Some(tab.visible_entry(anchor).path.clone()), focus: Some(path) };
    }
    if ctrl {
        let mut set = sel.set.clone();
        if !set.remove(&path) {
            set.insert(path.clone());
        }
        return Selection { set, anchor: Some(path.clone()), focus: Some(path) };
    }
    Selection::single(path)
}

fn index_of(tab: &Tab, p: &Path) -> Option<usize> {
    tab.visible.iter().position(|&i| tab.entries[i].path == p)
}

// ───────────── 詳細資料欄位 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Col {
    Name,
    Folder,
    Modified,
    Type,
    Size,
}

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Name => tr!("名稱"),
            Col::Folder => tr!("資料夾路徑"),
            Col::Modified => tr!("修改日期"),
            Col::Type => tr!("類型"),
            Col::Size => tr!("大小"),
        }
    }
    fn sort(self) -> Option<SortKey> {
        match self {
            Col::Name => Some(SortKey::Name),
            Col::Folder => None,
            Col::Modified => Some(SortKey::Modified),
            Col::Type => Some(SortKey::Type),
            Col::Size => Some(SortKey::Size),
        }
    }
}

fn columns(searching: bool) -> &'static [Col] {
    if searching {
        &[Col::Name, Col::Folder, Col::Modified, Col::Type, Col::Size]
    } else {
        &[Col::Name, Col::Modified, Col::Type, Col::Size]
    }
}

fn cell_text(e: &Entry, c: Col, show_ext: bool) -> String {
    match c {
        Col::Name => e.display_name(show_ext).to_owned(),
        Col::Folder => e.path.parent().map(|p| p.display().to_string()).unwrap_or_default(),
        Col::Modified => e.modified.map(format_date).unwrap_or_default(),
        Col::Type => e.type_name.clone(),
        Col::Size => e.size.filter(|_| !e.is_dir()).map(format_size_kb).unwrap_or_default(),
    }
}

// ───────────── 跨 frame 狀態 ─────────────

type ScrollKey = (u64, Location, Option<String>);

struct Press {
    /// 按下的項目；None = 空白處
    item: Option<PathBuf>,
    /// 內容座標
    pos: Pos2,
    screen: Pos2,
    was_selected: bool,
    /// 按在圖示或文字上：拖曳時搬移項目；否則框選
    hot: bool,
    on_name: bool,
    double: bool,
    mods: Modifiers,
    /// 按下前的選取，Ctrl 框選時以它為基礎（沒按修飾鍵就不複製，可能有數萬筆）
    before: HashSet<PathBuf>,
    before_count: usize,
    /// 已經變成拖曳／框選，或按下時就處理完了
    done: bool,
}

struct Band {
    start: Pos2,
    base: HashSet<PathBuf>,
    last: Option<Vec<Range<usize>>>,
}

struct Click {
    path: PathBuf,
    time: f64,
    ctrl: bool,
    /// 這次點擊把多選收成單選；若隨即變成雙擊，要開啟原本的全部
    multi: Option<Vec<PathBuf>>,
}

struct FilesState {
    key: Option<ScrollKey>,
    offsets: HashMap<ScrollKey, Vec2>,
    /// 回到先前的位置時，等資料載入完才能套用捲動
    restore: Option<Vec2>,
    offset: Vec2,
    /// 下一個 frame 要套用的自動捲動
    push_scroll: Option<Vec2>,
    /// 拖曳欄位分隔線時，按下點與線的距離
    grip: f32,
    view: Option<(u64, ViewMode)>,
    first_visible: usize,
    loading_since: Option<f64>,

    widths: [f32; 5],
    collapsed: HashSet<(u64, String)>,
    /// 清單檢視的欄寬快取：(識別, 寬度)
    list_width: Option<((u64, usize, usize, usize, bool), f32)>,

    press: Option<Press>,
    band: Option<Band>,
    click: Option<Click>,
    header_click: Option<(String, f64)>,
    rename_at: Option<(PathBuf, f64)>,
    /// 目前的拖曳是從這裡開始的
    own_drag: bool,
    /// 拖放判定的快取：(拖曳資料, 目的地, Ctrl, Shift) → 效果
    drop_cache: Option<((usize, PathBuf, bool, bool), Option<bool>)>,
    unfocused_at: f64,

    typed: String,
    typed_at: f64,
    preedit: String,
    /// 最近一次操作來自鍵盤時才畫焦點框
    kbd: bool,

    hover: Option<(PathBuf, f64)>,
    rename_composing: bool,
}

impl Default for FilesState {
    fn default() -> Self {
        FilesState {
            key: None,
            offsets: HashMap::new(),
            restore: None,
            offset: Vec2::ZERO,
            push_scroll: None,
            grip: 0.0,
            view: None,
            first_visible: 0,
            loading_since: None,
            widths: [360.0, 300.0, 170.0, 150.0, 100.0],
            collapsed: HashSet::new(),
            list_width: None,
            press: None,
            band: None,
            click: None,
            header_click: None,
            rename_at: None,
            own_drag: false,
            drop_cache: None,
            unfocused_at: -10.0,
            typed: String::new(),
            typed_at: 0.0,
            preedit: String::new(),
            kbd: false,
            hover: None,
            rename_composing: false,
        }
    }
}

// ───────────── 每個 frame 的環境 ─────────────

/// 插件要畫在項目上的資料
#[derive(Clone, Copy)]
struct Extra<'a> {
    tags: &'a Tags,
    sizes: &'a Sizes,
    /// 快速預覽開著，提示會擋在它上面
    previewing: bool,
}

struct Env<'a> {
    extra: Extra<'a>,
    tab: &'a Tab,
    settings: &'a Settings,
    cut: &'a HashSet<PathBuf>,
    layout: Layout,
    view: ViewMode,
    cols: &'static [Col],
    /// 目前可以放入檔案的資料夾
    dir: Option<PathBuf>,
}

/// 一個項目內各部分的位置
struct Parts {
    icon: Rect,
    name: Rect,
    check: Rect,
}

impl Env<'_> {
    fn is_icons(&self) -> bool {
        matches!(self.view, ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium)
    }

    fn parts(&self, r: Rect, widths: &[f32; 5]) -> Parts {
        let size = self.view.icon_size();
        if self.is_icons() {
            let icon = Rect::from_min_size(pos2(r.center().x - size * 0.5, r.min.y + 6.0), Vec2::splat(size));
            return Parts {
                icon,
                name: Rect::from_min_max(pos2(r.min.x + 4.0, icon.max.y + 5.0), pos2(r.max.x - 4.0, r.max.y - 3.0)),
                check: Rect::from_min_size(r.min + vec2(5.0, 5.0), Vec2::splat(16.0)),
            };
        }
        let check = Rect::from_center_size(pos2(r.min.x + 14.0, r.center().y), Vec2::splat(16.0));
        let x = r.min.x + if self.settings.checkboxes { 28.0 } else { 8.0 };
        let icon = Rect::from_min_size(pos2(x, r.center().y - size * 0.5), Vec2::splat(size));
        let left = icon.max.x + if size > 20.0 { 10.0 } else { 7.0 };
        let name = match self.view {
            ViewMode::Details => Rect::from_min_max(pos2(left, r.min.y), pos2(r.min.x + widths[0] - 8.0, r.max.y)),
            ViewMode::Tiles => Rect::from_min_size(
                pos2(left, r.center().y - 1.5 * LINE_H),
                vec2(r.max.x - left - 6.0, LINE_H),
            ),
            ViewMode::Content => Rect::from_min_size(
                pos2(left, r.center().y - LINE_H - 1.0),
                vec2(((r.max.x - left) * 0.6).max(60.0), LINE_H),
            ),
            _ => Rect::from_min_max(pos2(left, r.min.y), pos2(r.max.x - 6.0, r.max.y)),
        };
        Parts { icon, name, check }
    }

    /// 文字實際佔用的範圍（點在文字上才算「拖曳項目」或「慢速二次點擊」）。
    fn text_rect(&self, ui: &Ui, e: &Entry, parts: &Parts) -> Rect {
        let name = e.display_name(self.settings.show_extensions);
        if self.is_icons() {
            let n = wrapped(ui, name, parts.name.width()).len() as f32;
            return Rect::from_min_size(parts.name.min, vec2(parts.name.width(), n * LINE_H));
        }
        let w = measure(ui, name, &theme::body()).min(parts.name.width());
        Rect::from_min_size(parts.name.min, vec2(w, parts.name.height()))
    }
}

fn measure(ui: &Ui, s: &str, font: &FontId) -> f32 {
    ui.fonts_mut(|f| s.chars().map(|c| f.glyph_width(font, c)).sum())
}

fn wrapped(ui: &Ui, name: &str, width: f32) -> Vec<String> {
    let font = theme::body();
    ui.fonts_mut(|f| wrap_name(name, width, NAME_LINES, |c| f.glyph_width(&font, c)))
}

/// 檢視的儲存格大小與間距
fn cell_of(view: ViewMode, avail: f32, details_w: f32, list_w: f32, checkboxes: bool, extra: f32) -> (Vec2, Vec2) {
    let icons = |s: f32| {
        let w = (s + 24.0).max(100.0);
        (vec2(w, 6.0 + s + 5.0 + NAME_LINES as f32 * LINE_H + 5.0), vec2(6.0, 4.0))
    };
    match view {
        ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium => icons(view.icon_size()),
        ViewMode::Small => (vec2(if checkboxes { 240.0 } else { 220.0 }, 24.0 + extra), vec2(4.0, 2.0)),
        ViewMode::List => (vec2(list_w, 24.0 + extra), vec2(8.0, 2.0)),
        ViewMode::Details => (vec2(details_w, ROW_H + extra), Vec2::ZERO),
        ViewMode::Tiles => (vec2(260.0, 62.0), vec2(6.0, 4.0)),
        ViewMode::Content => (vec2((avail - 2.0 * PAD).max(240.0), 56.0), Vec2::ZERO),
    }
}

// ───────────── 入口 ─────────────

pub fn show(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let shared = ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Arc<Mutex<FilesState>>>(Id::unique("files_view_state")).clone()
    });
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    let fs = &mut *guard;

    let menu_open = st.context_menu.is_some() || st.tool.is_some();
    let extra = Extra { tags: &st.tags, sizes: &st.sizes, previewing: st.preview.is_some() };
    let AppState { tabs, active, settings, icons, cut, .. } = st;
    let tab = &mut tabs[*active];
    let mut rename = tab.rename.take();
    let scroll_to = tab.scroll_to.take();

    let leftover = frame(ui, &ctx, fs, tab, settings, icons, cut, extra, menu_open, rename.as_mut(), scroll_to, out);

    tab.scroll_to = leftover;
    tab.rename = rename;
}

/// 畫一個 frame。回傳還沒辦法處理的 scroll_to。
#[allow(clippy::too_many_arguments)]
fn frame(
    ui: &mut Ui,
    ctx: &Context,
    fs: &mut FilesState,
    tab: &Tab,
    settings: &Settings,
    icons: &mut IconCache,
    cut: &HashSet<PathBuf>,
    extra: Extra,
    menu_open: bool,
    rename: Option<&mut RenameState>,
    scroll_to: Option<PathBuf>,
    out: &mut Vec<Action>,
) -> Option<PathBuf> {
    let now = ctx.input(|i| i.time);
    if !ctx.input(|i| i.focused) {
        fs.unfocused_at = now;
    }
    let area = ui.available_rect_before_wrap();
    ui.allocate_rect(area, Sense::hover());
    let details = tab.view == ViewMode::Details;
    let body = if details { area.with_min_y(area.min.y + HEADER_H) } else { area };
    let searching = tab.search_active.is_some();

    let key: ScrollKey = (tab.id, tab.location.clone(), tab.search_active.clone());
    if fs.key.as_ref() != Some(&key) {
        fs.restore = Some(fs.offsets.get(&key).copied().unwrap_or_default());
        fs.offset = Vec2::ZERO;
        fs.push_scroll = None;
        fs.press = None;
        fs.band = None;
        fs.click = None;
        fs.rename_at = None;
        fs.hover = None;
        fs.typed.clear();
        fs.loading_since = None;
        fs.key = Some(key.clone());
    }
    fs.loading_since = if tab.loading { fs.loading_since.or(Some(now)) } else { None };

    // ── 版面 ──
    let cols = columns(searching);
    let details_w: f32 = cols.iter().map(|&c| fs.widths[c as usize]).sum();
    let list_w = if tab.view == ViewMode::List { list_width(ui, fs, tab, settings) } else { 0.0 };
    let (cell, gap) = cell_of(tab.view, body.width(), details_w, list_w, settings.checkboxes, settings.density.extra());
    // scroll_to 指向收合群組中的項目時先展開
    let target = scroll_to.as_ref().and_then(|p| index_of(tab, p));
    if let Some(g) = target.and_then(|i| tab.groups.iter().find(|g| i >= g.start && i < g.end)) {
        fs.collapsed.remove(&(tab.id, g.label.clone()));
    }
    let groups: Vec<(usize, usize, bool)> = tab
        .groups
        .iter()
        .map(|g| (g.start, g.end, fs.collapsed.contains(&(tab.id, g.label.clone()))))
        .collect();
    let flow = if tab.view == ViewMode::List { Flow::Columns } else { Flow::Rows };
    let icons_view = matches!(tab.view, ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium);
    // 詳細資料與內容一列只有一筆，寬度可能超過可視範圍
    let lane_view = if matches!(tab.view, ViewMode::Details | ViewMode::Content) {
        vec2(cell.x + 2.0 * PAD, body.height())
    } else {
        body.size()
    };
    let mut layout = Layout::new(flow, cell, gap, lane_view, tab.visible.len(), &groups, icons_view);
    if details {
        layout.size.x = details_w + 2.0 * PAD;
    }
    let env = Env {
        tab,
        settings,
        cut,
        extra,
        layout,
        view: tab.view,
        cols,
        dir: if searching { None } else { tab.location.path().map(Path::to_path_buf) },
    };

    // ── 決定捲動位置 ──
    let mut force: Option<Vec2> = fs.push_scroll.take();
    if fs.view != Some((tab.id, tab.view)) {
        // 切換檢視時讓原本看到的項目留在畫面上
        if fs.view.is_some_and(|v| v.0 == tab.id) && fs.restore.is_none() && !tab.visible.is_empty() {
            let keep = tab.selection.focus.as_ref().and_then(|p| index_of(tab, p));
            let i = keep.unwrap_or(fs.first_visible).min(tab.visible.len() - 1);
            if let Some(r) = env.layout.item_rect(i) {
                let off = if flow == Flow::Rows { vec2(0.0, r.min.y - PAD) } else { vec2(r.min.x - PAD, 0.0) };
                force = Some(off.max(Vec2::ZERO));
            }
        }
        fs.view = Some((tab.id, tab.view));
    }
    if let Some(o) = fs.restore {
        // 載入期間維持還原位置；但起點就是頂端、或使用者已經自己捲動時，不可把清單拉回去
        let touched = ctx.input(|i| i.smooth_scroll_delta() != Vec2::ZERO || i.pointer.any_down());
        if !touched || !tab.loading {
            force = Some(o);
        }
        if !tab.loading || touched || o == Vec2::ZERO {
            fs.restore = None;
        }
    }
    let mut leftover = scroll_to;
    if let Some(r) = target.and_then(|i| env.layout.item_rect(i)) {
        let base = force.unwrap_or(fs.offset);
        let mut o = ensure_visible(r.expand2(vec2(0.0, 4.0)), base, body.size());
        if details {
            o.x = base.x;
        }
        force = Some(o);
        fs.restore = None;
        leftover = None;
    }

    // ── 鍵盤 ──
    let kbd_ok = !menu_open && !egui::Popup::is_any_open(ctx) && rename.is_none() && !ctx.egui_wants_keyboard_input();
    if kbd_ok {
        if let Some(i) = keyboard(ctx, fs, &env, body.size(), now, out)
            && let Some(r) = env.layout.item_rect(i)
        {
            let base = force.unwrap_or(fs.offset);
            let mut o = ensure_visible(r.expand2(vec2(0.0, 4.0)), base, body.size());
            if details {
                o.x = base.x;
            }
            force = Some(o);
            fs.restore = None;
        }
    } else {
        fs.preedit.clear();
    }

    // ── 內容 ──
    let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("files_body"));
    child.style_mut().always_scroll_the_only_direction = true;
    {
        // Windows 的捲軸：平常就看得到細條，邊緣不淡出、不回彈
        let style = child.style_mut();
        style.spacing.scroll.kinetic.rubber_band = false;
        style.spacing.scroll.fade.strength = 0.0;
        style.spacing.scroll.dormant_handle_opacity = 1.0;
        style.spacing.scroll.active_handle_opacity = 1.0;
        style.visuals.widgets.inactive.fg_stroke.color = theme::c().scrollbar;
    }
    let mut scroll = ScrollArea::new([details || flow == Flow::Columns, flow == Flow::Rows])
        .id_salt(("files", tab.id))
        .content_margin(0.0)
        .auto_shrink(false);
    if let Some(o) = force {
        scroll = scroll.scroll_offset(o);
    }
    let body_id = ui.scope_id().with("files_content");
    let shown = scroll.show_viewport(&mut child, |ui, _| {
        let origin = ui.min_rect().min;
        ui.set_min_size(env.layout.size);
        // CLICK|DRAG 不含 FOCUSABLE，否則 Tab 會把鍵盤焦點放到整個清單上，擋住快速鍵
        let resp = ui.interact(body, body_id, Sense::CLICK | Sense::DRAG);
        pointer(ui, fs, &env, &resp, origin, now, menu_open, out);
        paint(ui, fs, &env, icons, &resp, origin, body, now, rename, out);
        resp
    });
    let resp = shown.inner;
    let offset = shown.state.clamped_offset();

    // 框選或拖放到邊緣時自動捲動
    let dragging = fs.band.is_some() || DragAndDrop::has_payload_of_type::<Vec<PathBuf>>(ctx);
    if dragging && let Some(p) = ctx.input(|i| i.pointer.latest_pos()) {
        let dt = ctx.input(|i| i.stable_dt).min(0.05);
        let max = (env.layout.size - body.size()).max(Vec2::ZERO);
        let pull = |v: f32, lo: f32, hi: f32| {
            const EDGE: f32 = 24.0;
            if v < lo + EDGE { v - lo - EDGE } else if v > hi - EDGE { v - hi + EDGE } else { 0.0 }
        };
        let inside = fs.band.is_some() || resp.contains_pointer();
        let axis = if flow == Flow::Rows { 1 } else { 0 };
        let d = pull(p[axis], body.min[axis], body.max[axis]);
        if inside && d != 0.0 {
            let mut to = offset;
            to[axis] = (offset[axis] + d.clamp(-120.0, 120.0) * 12.0 * dt).clamp(0.0, max[axis]);
            if to != offset {
                fs.push_scroll = Some(to);
                ctx.request_repaint();
            }
        }
    }
    fs.offset = offset;
    fs.first_visible = env
        .layout
        .ranges_in(Rect::from_min_size(offset.to_pos2() + vec2(0.0, PAD), body.size()))
        .first()
        .map_or(0, |r| r.start);
    // 載入中內容還不完整，捲動位置會被夾住，不能存
    if fs.restore.is_none() && !(tab.loading && tab.pending.is_none()) {
        if fs.offsets.len() > 400 {
            fs.offsets.clear();
        }
        fs.offsets.insert(key, offset);
    }

    if details {
        header(ui, fs, &env, area.with_max_y(body.min.y), offset.x, out);
    }
    messages(ui, fs, tab, body, now);
    drag_and_drop(ui, fs, &env, icons, &resp, body, offset, out);
    if !extra.previewing {
        tooltip(ui, fs, &env, &resp, body, offset, now);
    }
    if kbd_ok {
        accept_ime(ctx, fs, body);
    }

    // 慢速二次點擊：等過了雙擊時間才開始改名
    if let Some((p, at)) = fs.rename_at.clone() {
        if now >= at {
            fs.rename_at = None;
            if tab.selection.set.len() == 1 && tab.selection.contains(&p) && !menu_open {
                out.push(Action::StartRename);
            }
        } else {
            ctx.request_repaint_after_secs((at - now) as f32);
        }
    }
    leftover
}

/// 清單檢視的欄寬：最長的檔名（有上限），內容不變就不重算。
fn list_width(ui: &Ui, fs: &mut FilesState, tab: &Tab, settings: &Settings) -> f32 {
    let sig = (tab.id, tab.entries.as_ptr() as usize, tab.entries.len(), tab.visible.len(), settings.show_extensions);
    let extra = 16.0 + 7.0 + 8.0 + 12.0 + if settings.checkboxes { 20.0 } else { 0.0 };
    if let Some((s, w)) = fs.list_width
        && s == sig
    {
        return w + extra;
    }
    let font = theme::body();
    let w = ui.fonts_mut(|f| {
        // 查字寬不便宜，數萬筆時先把 ASCII 建成表
        let ascii: [f32; 128] = std::array::from_fn(|c| f.glyph_width(&font, c as u8 as char));
        tab.visible
            .iter()
            .map(|&i| {
                let n = tab.entries[i].display_name(settings.show_extensions);
                let width = |c: char| ascii.get(c as usize).copied().unwrap_or_else(|| f.glyph_width(&font, c));
                n.chars().take(80).map(width).sum::<f32>()
            })
            .fold(80.0, f32::max)
            .min(340.0)
            .ceil()
    });
    fs.list_width = Some((sig, w));
    w + extra
}

// ───────────── 鍵盤 ─────────────

/// 處理導覽鍵與快速輸入；回傳要捲動到的項目。
fn keyboard(
    ctx: &Context,
    fs: &mut FilesState,
    env: &Env,
    view: Vec2,
    now: f64,
    out: &mut Vec<Action>,
) -> Option<usize> {
    let tab = env.tab;
    let typing = !fs.typed.is_empty() && now - fs.typed_at < 1.0;
    if !typing {
        fs.typed.clear();
    }
    let preview = env.settings.plugins.on(Plugin::QuickLook) && !tab.selection.set.is_empty();
    let mut look = false;
    let mut navs: Vec<(Option<Nav>, Modifiers)> = Vec::new();
    let mut text = String::new();
    ctx.input_mut(|i| {
        i.events.retain(|e| match e {
            Event::Key { key, pressed: true, modifiers, .. } if !modifiers.alt => {
                let nav = match key {
                    Key::ArrowUp => Nav::Up,
                    Key::ArrowDown => Nav::Down,
                    Key::ArrowLeft => Nav::Left,
                    Key::ArrowRight => Nav::Right,
                    Key::PageUp => Nav::PageUp,
                    Key::PageDown => Nav::PageDown,
                    Key::Home => Nav::Home,
                    Key::End => Nav::End,
                    Key::Space if !typing && modifiers.is_none() && preview => {
                        look = true;
                        return false;
                    }
                    Key::Space if !typing || modifiers.ctrl => {
                        navs.push((None, *modifiers));
                        return false;
                    }
                    _ => return true,
                };
                navs.push((Some(nav), *modifiers));
                false
            }
            Event::Text(t) => {
                text.push_str(t);
                true
            }
            // 中文輸入法有時會把空白鍵吃掉，改成送出一個空白
            Event::Ime(ImeEvent::Commit(t)) if !typing && preview && matches!(t.as_str(), " " | "\u{3000}") => {
                look = true;
                false
            }
            Event::Ime(ImeEvent::Commit(t)) => {
                fs.preedit.clear();
                text.push_str(t);
                true
            }
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                fs.preedit = text.clone();
                true
            }
            _ => true,
        });
    });
    if look {
        out.push(Action::TogglePreview);
    }
    if !typing && text.trim().is_empty() {
        text.clear();
    }
    text.retain(|c| !c.is_control());
    let count = tab.visible.len();
    if count == 0 || (navs.is_empty() && text.is_empty()) {
        return None;
    }

    let mut sel = tab.selection.clone();
    let mut goto = None;
    fs.rename_at = None;
    fs.hover = None;
    fs.kbd = true;
    for (nav, m) in navs {
        let ctrl = m.ctrl || m.command;
        let focus = sel.focus.as_ref().and_then(|p| index_of(tab, p));
        // 詳細資料沒有左右之分
        if matches!(nav, Some(Nav::Left | Nav::Right)) && matches!(env.view, ViewMode::Details | ViewMode::Content) {
            continue;
        }
        let Some(nav) = nav else {
            let Some(i) = focus.or_else(|| env.layout.first_shown()) else { continue };
            sel = select_to(tab, &env.layout, &sel, i, m.shift, !m.shift);
            goto = Some(i);
            continue;
        };
        let to = match focus {
            Some(i) => env.layout.navigate(i, nav, view),
            None if nav == Nav::End => env.layout.last_shown()?,
            None => env.layout.first_shown()?,
        };
        goto = Some(to);
        if ctrl && !m.shift {
            sel.focus = Some(tab.visible_entry(to).path.clone());
        } else {
            if m.shift && sel.anchor.is_none() {
                sel.anchor = sel.focus.clone();
            }
            sel = select_to(tab, &env.layout, &sel, to, m.shift, ctrl);
        }
    }
    if !text.is_empty() {
        fs.typed.push_str(&text);
        fs.typed_at = now;
        let show_ext = env.settings.show_extensions;
        let focus = sel.focus.as_ref().and_then(|p| index_of(tab, p));
        if let Some(i) = type_ahead(count, |i| tab.visible_entry(i).display_name(show_ext), focus, &fs.typed) {
            sel = Selection::single(tab.visible_entry(i).path.clone());
            goto = Some(i);
        }
    }
    out.push(Action::Select(sel));
    goto
}

/// 沒有文字框時也開啟輸入法，才能用中文快速尋找。
fn accept_ime(ctx: &Context, fs: &FilesState, body: Rect) {
    let cursor = Rect::from_min_size(pos2(body.min.x + 16.0, body.max.y - 34.0), vec2(1.0, 20.0));
    ctx.output_mut(|o| {
        if o.ime.is_none() {
            o.ime = Some(egui::output::IMEOutput {
                purpose: IMEPurpose::Normal,
                rect: cursor,
                cursor_rect: cursor,
                should_interrupt_composition: false,
            });
        }
    });
    if !fs.preedit.is_empty() {
        let p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("files_preedit")));
        bubble(&p, cursor.min, &fs.preedit, theme::c().text);
    }
}

/// 小提示框；回傳佔用範圍
fn bubble(p: &Painter, at: Pos2, text: &str, color: Color32) -> Rect {
    let galley = p.layout_no_wrap(text.to_owned(), theme::body(), color);
    let r = Rect::from_min_size(at, galley.size() + vec2(16.0, 10.0));
    p.rect_filled(r, 4.0, theme::c().menu);
    p.rect_stroke(r, 4.0, Stroke::new(1.0, theme::c().menu_line), StrokeKind::Inside);
    p.galley(r.min + vec2(8.0, 5.0), galley, color);
    r
}

// ───────────── 滑鼠 ─────────────

#[allow(clippy::too_many_arguments)]
fn pointer(
    ui: &Ui,
    fs: &mut FilesState,
    env: &Env,
    resp: &Response,
    origin: Pos2,
    now: f64,
    menu_open: bool,
    out: &mut Vec<Action>,
) {
    let ctx = ui.ctx();
    let tab = env.tab;
    let (pos, pressed, released, down, mods) = ctx.input(|i| {
        let p = &i.pointer;
        (p.interact_pos(), p.primary_pressed(), p.primary_released(), p.primary_down(), i.modifiers)
    });
    if ctx.input(|i| i.pointer.any_pressed()) {
        fs.rename_at = None;
        fs.hover = None;
    }
    let Some(screen) = pos else { return };
    let at = screen - origin.to_vec2();
    let ctrl = mods.ctrl || mods.command;

    // 按下
    if pressed && super::echo_click(ctx) {
        fs.press = None;
    } else if pressed && (resp.is_pointer_button_down_on() || resp.clicked_by(PointerButton::Primary)) {
        fs.kbd = false;
        fs.typed.clear();
        fs.band = None;
        // 工具列按鈕可能還握著鍵盤焦點；點清單就把焦點還給清單
        if let Some(f) = ctx.memory(|m| m.focused()) {
            ctx.memory_mut(|m| m.surrender_focus(f));
        }
        let hit = env.layout.hit(at);
        let mut press = Press {
            item: None,
            pos: at,
            screen,
            was_selected: false,
            hot: false,
            on_name: false,
            double: false,
            mods,
            before: if ctrl || mods.shift { tab.selection.set.clone() } else { HashSet::new() },
            before_count: tab.selection.set.len(),
            done: false,
        };
        if let Some(i) = hit
            && let Some(r) = env.layout.item_rect(i)
        {
            let e = tab.visible_entry(i);
            let parts = env.parts(r, &fs.widths);
            let text = env.text_rect(ui, e, &parts);
            press.on_name = text.contains(at);
            press.hot = press.on_name || parts.icon.contains(at);
            press.was_selected = tab.selection.contains(&e.path);
            press.double = fs
                .click
                .as_ref()
                .is_some_and(|c| c.path == e.path && c.ctrl == ctrl && now - c.time < DOUBLE_CLICK);
            press.item = Some(e.path.clone());
            if env.settings.checkboxes && parts.check.expand(3.0).contains(at) {
                out.push(Action::Select(select_to(tab, &env.layout, &tab.selection, i, false, true)));
                press.done = true;
            } else if mods.shift || !press.was_selected {
                out.push(Action::Select(select_to(tab, &env.layout, &tab.selection, i, mods.shift, ctrl)));
            } else {
                // 已選取：放開時才決定，才能拖曳多個項目；先只移動焦點
                let mut s = tab.selection.clone();
                s.focus = Some(e.path.clone());
                out.push(Action::Select(s));
            }
        } else if let Some(h) = env.layout.header_at(at) {
            press.done = true;
            fs.click = None;
            let s = &env.layout.sections[h];
            let label = tab.groups[h].label.clone();
            let twice = fs.header_click.as_ref().is_some_and(|(l, t)| *l == label && now - t < DOUBLE_CLICK);
            if at.x < s.origin.x + 26.0 || twice {
                let k = (tab.id, label);
                if !fs.collapsed.remove(&k) {
                    fs.collapsed.insert(k);
                }
                fs.header_click = None;
                ctx.request_repaint();
            } else {
                // 點群組名稱選取整組
                let mut set: HashSet<PathBuf> =
                    (s.start..s.end).map(|i| tab.visible_entry(i).path.clone()).collect();
                if ctrl {
                    set.extend(tab.selection.set.iter().cloned());
                }
                let first = tab.visible.get(s.start).map(|&i| tab.entries[i].path.clone());
                out.push(Action::Select(Selection { set, anchor: first.clone(), focus: first }));
                fs.header_click = Some((label, now));
            }
        } else if !ctrl && !mods.shift && !tab.selection.set.is_empty() {
            out.push(Action::SelectNone);
        }
        fs.press = Some(press);
    }

    // 拖曳
    if down
        && let Some(p) = &mut fs.press
        && !p.done
        && p.screen.distance(screen) > DRAG_THRESHOLD
    {
        p.done = true;
        fs.click = None;
        match &p.item {
            Some(path) if p.hot || p.was_selected => {
                let paths = if tab.selection.contains(path) { tab.selected_paths() } else { vec![path.clone()] };
                DragAndDrop::set_payload(ctx, paths);
                fs.own_drag = true;
            }
            _ => {
                let keep = p.mods.ctrl || p.mods.command || p.mods.shift;
                let base = if keep { std::mem::take(&mut p.before) } else { HashSet::new() };
                fs.band = Some(Band { start: p.pos, base, last: None });
            }
        }
    }
    if let Some(b) = &mut fs.band {
        let hits = env.layout.ranges_in(Rect::from_two_pos(b.start, at));
        if b.last.as_ref() != Some(&hits) {
            let mut set = b.base.clone();
            set.extend(hits.iter().cloned().flatten().map(|i| tab.visible_entry(i).path.clone()));
            let first = hits.first().map(|r| tab.visible_entry(r.start).path.clone());
            out.push(Action::Select(Selection { set, anchor: first.clone(), focus: first }));
            b.last = Some(hits);
        }
        ctx.request_repaint();
    }

    // 放開
    if released {
        fs.band = None;
        if let Some(p) = fs.press.take().filter(|p| !p.done) {
            release(ctx, fs, env, p, now, out);
        }
    } else if !down {
        // 放開事件可能被 OLE 拖放或系統選單吃掉
        fs.press = None;
        fs.band = None;
    }

    if resp.middle_clicked()
        && let Some(e) = env.layout.hit(at).map(|i| tab.visible_entry(i)).filter(|e| e.is_dir())
    {
        out.push(Action::NewTab(Some(Location::Path(e.path.clone()))));
    }

    if resp.secondary_clicked() && !(menu_open && !resp.contains_pointer()) {
        fs.kbd = false;
        let target = match env.layout.hit(at) {
            Some(i) => {
                let e = tab.visible_entry(i);
                let paths = if tab.selection.contains(&e.path) {
                    let mut s = tab.selection.clone();
                    s.focus = Some(e.path.clone());
                    out.push(Action::Select(s));
                    tab.selected_paths()
                } else {
                    out.push(Action::Select(Selection::single(e.path.clone())));
                    vec![e.path.clone()]
                };
                MenuTarget::Items(paths)
            }
            None => {
                out.push(Action::SelectNone);
                MenuTarget::Background
            }
        };
        out.push(if mods.shift {
            Action::ShowNativeMenu(target)
        } else {
            Action::ShowMenu(ContextMenu { pos: screen, target, opened_frame: ctx.cumulative_frame_nr() })
        });
    }
}

/// 在同一個項目上按下並放開（沒有拖曳）。
fn release(ctx: &Context, fs: &mut FilesState, env: &Env, p: Press, now: f64, out: &mut Vec<Action>) {
    let Some(path) = p.item else {
        fs.click = None;
        return;
    };
    let tab = env.tab;
    let ctrl = p.mods.ctrl || p.mods.command;
    let is_dir = index_of(tab, &path).is_some_and(|i| tab.visible_entry(i).is_dir());
    let one = env.settings.single_click && !ctrl && !p.mods.shift;
    if one {
        fs.click = None;
        super::opened_by_click(ctx);
        out.push(Action::Open(vec![path]));
        return;
    }
    if p.double && !p.mods.shift {
        let multi = fs.click.take().and_then(|c| c.multi);
        if ctrl && is_dir {
            out.push(Action::Select(Selection::single(path.clone())));
            out.push(Action::NewTab(Some(Location::Path(path))));
        } else {
            out.push(Action::Open(multi.unwrap_or_else(|| vec![path])));
        }
        return;
    }
    let mut multi = None;
    if p.was_selected && !p.mods.shift {
        if ctrl {
            let mut s = tab.selection.clone();
            s.set.remove(&path);
            s.anchor = Some(path.clone());
            s.focus = Some(path.clone());
            out.push(Action::Select(s));
        } else if p.before_count > 1 {
            multi = Some(tab.selected_paths());
            out.push(Action::Select(Selection::single(path.clone())));
        } else if p.on_name && !env.settings.single_click && now - fs.unfocused_at > DOUBLE_CLICK {
            fs.rename_at = Some((path.clone(), now + DOUBLE_CLICK));
        }
    }
    fs.click = Some(Click { path, time: now, ctrl, multi });
}

// ───────────── 繪製 ─────────────

#[allow(clippy::too_many_arguments)]
fn paint(
    ui: &mut Ui,
    fs: &mut FilesState,
    env: &Env,
    icons: &mut IconCache,
    resp: &Response,
    origin: Pos2,
    body: Rect,
    now: f64,
    rename: Option<&mut RenameState>,
    out: &mut Vec<Action>,
) {
    let tab = env.tab;
    let off = origin.to_vec2();
    let view = body.translate(-off);
    let pointer = ui.ctx().input(|i| i.pointer.hover_pos());
    let idle = fs.band.is_none() && !DragAndDrop::has_any_payload(ui.ctx());
    let hover = pointer.filter(|_| idle && resp.hovered()).and_then(|p| env.layout.hit(p - off));

    match hover.map(|i| &tab.visible_entry(i).path) {
        Some(p) if fs.hover.as_ref().is_some_and(|h| h.0 == *p) => {}
        Some(p) => fs.hover = Some((p.clone(), now)),
        None => fs.hover = None,
    }

    for (k, s) in env.layout.sections.iter().enumerate() {
        if let Some(h) = s.header.map(|h| h.translate(off)).filter(|h| h.intersects(body)) {
            let hot = idle && resp.hovered() && pointer.is_some_and(|p| h.contains(p));
            if hot {
                ui.painter().rect_filled(h.shrink2(vec2(0.0, 3.0)), 4.0, theme::c().hover);
            }
            let glyph = if s.collapsed { g::CHEVRON_RIGHT } else { g::CHEVRON_DOWN };
            let y = h.center().y;
            ui.painter().text(pos2(h.min.x + 14.0, y), Align2::CENTER_CENTER, glyph, theme::glyph(10.0), theme::c().text);
            let label = ui.painter().text(
                pos2(h.min.x + 28.0, y),
                Align2::LEFT_CENTER,
                &tab.groups[k].label,
                theme::bold(12.0),
                theme::c().text,
            );
            let count = ui.painter().text(
                pos2(label.max.x + 6.0, y),
                Align2::LEFT_CENTER,
                format!("({})", s.end - s.start),
                theme::body(),
                theme::c().text_dim,
            );
            if count.max.x + 12.0 < h.max.x {
                ui.painter().hline(count.max.x + 10.0..=h.max.x - 6.0, y, Stroke::new(1.0, theme::c().line_soft));
            }
        }
    }

    let renaming = rename.as_ref().and_then(|r| index_of(tab, &r.path));
    for r in env.layout.ranges_in(view) {
        for i in r {
            if let Some(rect) = env.layout.item_rect(i) {
                paint_item(ui, fs, env, icons, i, rect.translate(off), hover == Some(i), renaming == Some(i), pointer);
            }
        }
    }

    if let Some(b) = &fs.band
        && let Some(p) = ui.ctx().input(|i| i.pointer.interact_pos())
    {
        let r = Rect::from_two_pos(b.start + off, p);
        ui.painter().rect_filled(r, 2.0, theme::c().accent.gamma_multiply(0.18));
        ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, theme::c().accent), StrokeKind::Inside);
    }

    // 即使捲出畫面也要持續畫編輯框，否則會失去焦點
    if let Some(r) = rename {
        match renaming.and_then(|i| Some((i, env.layout.item_rect(i)?))) {
            Some((i, rect)) => {
                let parts = env.parts(rect.translate(off), &fs.widths);
                rename_box(ui, fs, env, r, i, parts.name, out);
            }
            // 項目被篩選掉或群組收合了
            None if index_of(tab, &r.path).is_some() || tab.entries.iter().any(|e| e.path == r.path) => {
                out.push(Action::CancelRename)
            }
            None => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_item(
    ui: &Ui,
    fs: &FilesState,
    env: &Env,
    icons: &mut IconCache,
    i: usize,
    r: Rect,
    hovered: bool,
    renaming: bool,
    pointer: Option<Pos2>,
) {
    let e = env.tab.visible_entry(i);
    let selected = env.tab.selection.contains(&e.path);
    let parts = env.parts(r, &fs.widths);
    let name = e.display_name(env.settings.show_extensions);
    let lines = if env.is_icons() { wrapped(ui, name, parts.name.width()) } else { vec![] };

    // 底色只包住實際內容，圖示檢視的檔名行數不一
    let bg = if env.is_icons() {
        r.with_max_y(parts.name.min.y + lines.len().max(1) as f32 * LINE_H + 4.0)
    } else {
        r.shrink2(vec2(0.0, 0.5))
    };
    let fill = match (selected, hovered) {
        (true, true) => theme::c().selected_hover,
        (true, false) => theme::c().selected,
        (false, true) => theme::c().hover,
        _ => Color32::TRANSPARENT,
    };
    let p = ui.painter();
    if fill != Color32::TRANSPARENT {
        p.rect_filled(bg, 4.0, fill);
    }
    if fs.kbd && env.tab.selection.focus.as_ref() == Some(&e.path) {
        p.rect_stroke(bg, 4.0, Stroke::new(1.0, theme::c().text_dim), StrokeKind::Inside);
    }

    // 圖示。小圖示用類型圖示即可，縮圖在 16px 看不出內容
    let size = env.view.icon_size();
    let px = (size * ui.ctx().pixels_per_point()).round() as u32;
    let alpha = if e.hidden || env.cut.contains(&e.path) { 0.5 } else { 1.0 };
    let tex = icons.for_entry(e, px, size >= 32.0);
    let mut icon_rect = parts.icon;
    if let Some(t) = &tex
        && t.is_thumb
    {
        // 小圖片維持原尺寸，不放大變糊
        let natural = t.size / ui.ctx().pixels_per_point();
        if natural.x < icon_rect.width() && natural.y < icon_rect.height() {
            icon_rect = Rect::from_center_size(icon_rect.center(), natural);
        }
    }
    paint_icon(ui, icon_rect, tex, if e.is_dir() { g::FOLDER } else { g::FILE }, alpha);

    if env.settings.plugins.on(Plugin::Tags)
        && let Some(c) = env.extra.tags.get(&e.path)
    {
        // 小圖示旁邊放不下，疊在圖示右下角，外圈用背景色隔開
        let r = if size >= 32.0 { 5.0 } else { 3.5 };
        let at = icon_rect.right_bottom() - vec2(r * 0.6, r * 0.6);
        p.circle_filled(at, r + 1.0, theme::c().base);
        p.circle_filled(at, r, tags::COLORS[c].1);
    }

    let (c0, c1) = (theme::c().text, theme::c().text_dim);
    let left = Align2::LEFT_CENTER;
    if env.is_icons() {
        if !renaming {
            for (k, l) in lines.iter().enumerate() {
                let y = parts.name.min.y + (k as f32 + 0.5) * LINE_H;
                p.text(pos2(parts.name.center().x, y), Align2::CENTER_CENTER, l, theme::body(), c0);
            }
        }
    } else {
        if !renaming {
            text_clipped(ui, parts.name, left, name, theme::body(), c0);
        }
        match env.view {
            ViewMode::Details => {
                let mut x = r.min.x;
                for &c in env.cols {
                    let w = fs.widths[c as usize];
                    let cell = Rect::from_min_max(pos2(x + 8.0, r.min.y), pos2(x + w - 8.0, r.max.y));
                    if c != Col::Name {
                        let align = if c == Col::Size { Align2::RIGHT_CENTER } else { left };
                        let text = match (c, e.kind) {
                            (Col::Size, EntryKind::Folder) if env.settings.plugins.on(Plugin::FolderSize) => {
                                env.extra.sizes.get(&e.path).map(|t| format_size_kb(t.bytes)).unwrap_or_default()
                            }
                            _ => cell_text(e, c, true),
                        };
                        text_clipped(ui, cell, align, &text, theme::body(), c1);
                    }
                    x += w;
                }
            }
            ViewMode::Tiles => {
                let line = |k: f32| parts.name.translate(vec2(0.0, k * LINE_H));
                text_clipped(ui, line(1.0), left, &e.type_name, theme::body(), c1);
                if !e.is_dir()
                    && let Some(s) = e.size
                {
                    text_clipped(ui, line(2.0), left, &format_size(s), theme::body(), c1);
                }
            }
            ViewMode::Content => {
                let line = |rect: Rect| rect.translate(vec2(0.0, LINE_H + 2.0));
                let sub = match &env.tab.search_active {
                    Some(_) => cell_text(e, Col::Folder, true),
                    None => trf!("類型: {}", e.type_name),
                };
                text_clipped(ui, line(parts.name), left, &sub, theme::body(), c1);
                let right = Rect::from_min_max(pos2(parts.name.max.x + 16.0, parts.name.min.y), pos2(r.max.x - 12.0, parts.name.max.y));
                if let Some(t) = e.modified {
                    text_clipped(ui, right, left, &trf!("修改日期: {}", format_date(t)), theme::body(), c1);
                }
                if let Some(s) = e.size.filter(|_| !e.is_dir()) {
                    text_clipped(ui, line(right), left, &trf!("大小: {}", format_size(s)), theme::body(), c1);
                }
                p.hline(r.x_range(), r.max.y - 0.5, Stroke::new(1.0, theme::c().line_soft));
            }
            _ => {}
        }
    }

    if env.settings.checkboxes && (selected || hovered) {
        let hot = pointer.is_some_and(|q| parts.check.expand(3.0).contains(q));
        checkbox(p, parts.check, selected, hot);
    }
}

fn checkbox(p: &Painter, r: Rect, on: bool, hot: bool) {
    let r = r.shrink(1.0);
    if on {
        p.rect_filled(r, 3.0, theme::c().accent);
        p.text(r.center(), Align2::CENTER_CENTER, g::CHECK, theme::glyph(10.0), theme::c().on_accent);
    } else {
        p.rect_filled(r, 3.0, theme::c().base);
        let c = if hot { theme::c().text } else { theme::c().scrollbar };
        p.rect_stroke(r, 3.0, Stroke::new(1.0, c), StrokeKind::Inside);
    }
}

// ───────────── 重新命名 ─────────────

fn rename_box(
    ui: &mut Ui,
    fs: &mut FilesState,
    env: &Env,
    r: &mut RenameState,
    i: usize,
    name: Rect,
    out: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let id = Id::unique(("files_rename", env.tab.id, &r.path));
    let e = env.tab.visible_entry(i);
    let first = std::mem::take(&mut r.needs_focus);
    if first {
        let mut st = egui::text_edit::TextEditState::default();
        st.cursor.set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(stem_chars(&r.text, e.is_dir())),
        )));
        st.store(&ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
        fs.rename_composing = false;
    }

    // 組字中的 Enter／Tab 屬於輸入法
    let mut composing = fs.rename_composing;
    let mut ime_now = false;
    let (mut enter, mut tab, mut esc) = (false, None, false);
    ctx.input_mut(|inp| {
        inp.events.retain(|ev| match ev {
            Event::Ime(ImeEvent::Preedit { text, .. }) => {
                composing = !text.is_empty();
                ime_now = true;
                true
            }
            Event::Ime(ImeEvent::Commit(_)) => {
                composing = false;
                ime_now = true;
                true
            }
            Event::Key { key: Key::Enter, pressed: true, .. } => {
                enter = true;
                false
            }
            Event::Key { key: Key::Tab, pressed: true, modifiers, .. } if !modifiers.ctrl => {
                tab = Some(modifiers.shift);
                false
            }
            Event::Key { key: Key::Escape, pressed: true, .. } => {
                esc = true;
                true
            }
            _ => true,
        });
    });
    let ime_busy = composing || ime_now || fs.rename_composing;
    fs.rename_composing = composing;

    let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: false };
    let bg = theme::c().edit;
    let frame = egui::Frame::NONE.fill(bg).stroke(Stroke::new(1.0, theme::c().accent)).inner_margin(egui::Margin::symmetric(3, 2));
    let icons = env.is_icons();
    let text_w = measure(ui, &r.text, &theme::body());
    let edit = if icons { TextEdit::multiline(&mut r.text).desired_rows(1) } else { TextEdit::singleline(&mut r.text) };
    let rect = if icons {
        // 高度由內容撐開
        Rect::from_min_size(name.min - vec2(2.0, 3.0), vec2(name.width() + 4.0, LINE_H + 4.0))
    } else {
        // 輸入框隨文字變寬，但不超出名稱欄太多
        let h = 21.0;
        let w = (text_w + 24.0).clamp(60.0, name.width().max(80.0) + 4.0);
        Rect::from_min_size(pos2(name.min.x - 4.0, name.center().y - h * 0.5), vec2(w, h))
    };
    let edit = edit
        .id(id)
        .font(theme::body())
        .frame(frame)
        .return_key(None)
        .event_filter(filter)
        .desired_width(rect.width())
        .align(if icons { Align2::CENTER_TOP } else { Align2::LEFT_CENTER });
    ui.place(rect, edit);
    let focused = ctx.memory(|m| m.has_focus(id));
    // 換行字元不可能出現在檔名中（多行編輯框貼上時可能帶進來）
    if r.text.contains(['\n', '\r', '\t']) {
        r.text.retain(|c| !matches!(c, '\n' | '\r' | '\t'));
    }

    if esc && !ime_busy {
        out.push(Action::CancelRename);
    } else if (enter || tab.is_some()) && !ime_busy {
        ctx.memory_mut(|m| m.surrender_focus(id));
        out.push(Action::CommitRename { path: r.path.clone(), new_name: r.text.clone() });
        if let Some(back) = tab {
            let n = env.tab.visible.len();
            let next = if back { i.checked_sub(1) } else { Some(i + 1).filter(|&k| k < n) };
            if let Some(k) = next.filter(|&k| env.layout.is_shown(k)) {
                out.push(Action::Select(Selection::single(env.tab.visible_entry(k).path.clone())));
                out.push(Action::StartRename);
            }
        }
    } else if !focused && !first {
        out.push(Action::CommitRename { path: r.path.clone(), new_name: r.text.clone() });
    }
}

// ───────────── 欄位標題 ─────────────

fn header(ui: &mut Ui, fs: &mut FilesState, env: &Env, rect: Rect, scroll_x: f32, out: &mut Vec<Action>) {
    let tab = env.tab;
    let painter = ui.painter_at(rect);
    // 有背景圖片時底色是半透明的，內容區已經塗過一次
    if theme::c().content.is_opaque() {
        painter.rect_filled(rect, 0.0, theme::c().content);
    }
    let mut x = rect.min.x + PAD - scroll_x;
    let check = env.settings.checkboxes;
    let mut grips = vec![];
    for &c in env.cols {
        let w = fs.widths[c as usize];
        let cell = Rect::from_min_max(pos2(x, rect.min.y), pos2(x + w, rect.max.y));
        x += w;
        let clip = cell.intersect(rect);
        if !clip.is_positive() {
            continue;
        }
        let resp = ui.interact(clip, ui.scope_id().with(("files_col", c as usize)), Sense::CLICK);
        if resp.hovered() {
            let fill = if resp.is_pointer_button_down_on() { theme::c().pressed } else { theme::c().hover };
            painter.rect_filled(cell.shrink2(vec2(1.0, 2.0)), 4.0, fill);
        }
        let indent = if c == Col::Name && check { 28.0 } else { 8.0 };
        let text = Rect::from_min_max(pos2(cell.min.x + indent, rect.min.y + 3.0), pos2(cell.max.x - 8.0, rect.max.y));
        let galley = {
            let mut job = egui::text::LayoutJob::simple_singleline(c.label().into(), theme::body(), theme::c().text);
            job.wrap = egui::text::TextWrapping::truncate_at_width(text.width().max(0.0));
            painter.layout_job(job)
        };
        painter.galley(Align2::LEFT_CENTER.align_size_within_rect(galley.size(), text).min, galley, theme::c().text);
        if c.sort() == Some(tab.sort) {
            let glyph = if tab.ascending { g::CHEVRON_UP } else { g::CHEVRON_DOWN };
            painter.text(pos2(cell.center().x, rect.min.y + 5.0), Align2::CENTER_CENTER, glyph, theme::glyph(7.0), theme::c().text_dim);
        }
        painter.vline(cell.max.x - 0.5, rect.min.y + 6.0..=rect.max.y - 6.0, Stroke::new(1.0, theme::c().line_soft));
        if resp.clicked()
            && let Some(k) = c.sort()
        {
            out.push(if tab.sort == k { Action::SetAscending(!tab.ascending) } else { Action::SetSort(k) });
        }
        grips.push((c, cell.max.x));
    }
    if check && !tab.visible.is_empty() {
        let r = Rect::from_center_size(pos2(rect.min.x + PAD - scroll_x + 14.0, rect.center().y + 1.5), Vec2::splat(16.0));
        let resp = ui.interact(r.expand(2.0), ui.scope_id().with("files_check_all"), Sense::CLICK);
        let all = tab.selection.set.len() >= tab.visible.len();
        checkbox(&painter, r, all, resp.hovered());
        if resp.clicked() {
            out.push(if all { Action::SelectNone } else { Action::SelectAll });
        }
    }
    // 分隔線握把要蓋在標題之上，最後才註冊
    for (c, edge) in grips {
        let r = Rect::from_x_y_ranges(edge - 4.0..=edge + 4.0, rect.y_range()).intersect(rect);
        if !r.is_positive() {
            continue;
        }
        let resp = ui.interact(r, ui.scope_id().with(("files_grip", c as usize)), Sense::CLICK | Sense::DRAG);
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            painter.vline(edge - 0.5, rect.min.y + 4.0..=rect.max.y - 4.0, Stroke::new(1.0, theme::c().scrollbar));
        }
        // 剛點過別處時 egui 會把第二下算成三連擊
        if resp.double_clicked() || resp.triple_clicked() {
            fs.widths[c as usize] = fit_column(ui, env, c);
        } else if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let left = edge - fs.widths[c as usize];
            if resp.drag_started() {
                fs.grip = ui.ctx().input(|i| i.pointer.press_origin()).map_or(0.0, |o| o.x - edge);
            }
            fs.widths[c as usize] = (p.x - fs.grip - left).clamp(60.0, 1200.0);
        }
    }
}

/// 雙擊分隔線：剛好容納最長的內容。
fn fit_column(ui: &Ui, env: &Env, c: Col) -> f32 {
    let font = theme::body();
    let extra = 24.0 + if c == Col::Name { 27.0 + if env.settings.checkboxes { 20.0 } else { 0.0 } } else { 0.0 };
    let show_ext = env.settings.show_extensions;
    // 日期、類型的格式化較貴，取樣就夠準
    let step = if c == Col::Name { 1 } else { (env.tab.visible.len() / 2000).max(1) };
    let widest = (0..env.tab.visible.len())
        .step_by(step)
        .map(|i| measure(ui, &cell_text(env.tab.visible_entry(i), c, show_ext), &font))
        .fold(measure(ui, c.label(), &font), f32::max);
    (widest + extra).clamp(60.0, 1200.0).ceil()
}

// ───────────── 空狀態與進度 ─────────────

fn messages(ui: &Ui, fs: &FilesState, tab: &Tab, body: Rect, now: f64) {
    let waited = fs.loading_since.map_or(0.0, |t| now - t);
    if tab.visible.is_empty() {
        let searching = tab.search_active.is_some();
        let text = if let Some(e) = &tab.error {
            e.as_str()
        } else if tab.loading {
            if waited < 0.3 {
                ui.ctx().request_repaint_after_secs((0.3 - waited) as f32 + 0.01);
                return;
            }
            if searching { tr!("正在搜尋…") } else { tr!("正在處理…") }
        } else if !tab.entries.is_empty() && !tab.filter.is_empty() {
            tr!("沒有符合篩選條件的項目。")
        } else if searching {
            tr!("沒有符合搜尋條件的項目。")
        } else {
            tr!("此資料夾是空的。")
        };
        let mut job = egui::text::LayoutJob::simple(
            text.to_owned(),
            theme::body(),
            if tab.error.is_some() { theme::c().error } else { theme::c().text_dim },
            (body.width() - 40.0).max(80.0),
        );
        job.halign = Align::Center;
        let galley = ui.painter().layout_job(job);
        ui.painter_at(body).galley(pos2(body.center().x, body.min.y + 24.0), galley, theme::c().text_dim);
    } else if tab.loading && waited > 0.3 {
        // 不定長度的進度條
        let t = (now * 0.7).fract() as f32;
        let w = body.width();
        let (a, b) = ((t * 1.4 - 0.4).max(0.0), (t * 1.4).min(1.0));
        let bar = Rect::from_min_max(pos2(body.min.x + a * w, body.min.y), pos2(body.min.x + b * w, body.min.y + 2.0));
        ui.painter().rect_filled(bar, 1.0, theme::c().accent);
        ui.ctx().request_repaint_after_secs(0.03);
    }
}

// ───────────── 拖放 ─────────────

#[allow(clippy::too_many_arguments)]
fn drag_and_drop(
    ui: &mut Ui,
    fs: &mut FilesState,
    env: &Env,
    icons: &mut IconCache,
    resp: &Response,
    body: Rect,
    offset: Vec2,
    out: &mut Vec<Action>,
) {
    let ctx = &ui.ctx().clone();
    let Some(paths) = DragAndDrop::payload::<Vec<PathBuf>>(ctx) else {
        fs.own_drag = false;
        fs.drop_cache = None;
        return;
    };
    let (pos, released, mods) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_released(), i.modifiers));
    let window = ctx.content_rect();
    let gone = fs.own_drag && !released && crate::backend::drop::leaving(ctx);
    let Some(p) = pos.filter(|p| !gone && window.contains(*p)) else {
        if fs.own_drag && !released {
            // 離開視窗，或上面疊著別的視窗：交給系統的 OLE 拖放
            out.push(Action::DragOut(paths.to_vec()));
            DragAndDrop::clear_payload(ctx);
            fs.own_drag = false;
            fs.press = None;
        }
        return;
    };
    // 游標提示由哪一區顯示，取決於游標在哪；不在這裡時只畫拖曳中的項目
    let mut drop = None;
    if resp.contains_pointer() {
        let origin = body.min.to_vec2() - offset;
        let over = env
            .layout
            .hit(p - origin)
            .and_then(|i| Some((env.tab.visible_entry(i), env.layout.item_rect(i)?)))
            .filter(|(e, _)| e.is_dir());
        let (dest, name) = match &over {
            Some((e, _)) => (Some(e.path.clone()), e.display_name(true).to_owned()),
            None => (env.dir.clone(), env.tab.location.title()),
        };
        // 拖著數萬個檔案時判定不便宜，目標或按鍵沒變就沿用
        let key = dest.map(|d| (Arc::as_ptr(&paths) as usize, d, mods.ctrl || mods.command, mods.shift));
        if fs.drop_cache.as_ref().map(|c| &c.0) != key.as_ref() {
            fs.drop_cache = key.map(|k| {
                let effect = drop_effect(&paths, &k.1, k.2, k.3);
                (k, effect)
            });
        }
        if let Some(((_, d, ..), Some(copy))) = fs.drop_cache.clone() {
            if let Some((_, r)) = over {
                let r = r.translate(origin);
                let p = ui.painter_at(body);
                p.rect_filled(r, 4.0, theme::c().accent.gamma_multiply(0.15));
                p.rect_stroke(r, 4.0, Stroke::new(1.0, theme::c().accent), StrokeKind::Inside);
            }
            crate::backend::drop::offer(copy);
            drop = Some((d, name, copy));
        }
    }
    if released {
        fs.own_drag = false;
        if resp.contains_pointer() {
            DragAndDrop::clear_payload(ctx);
            if let Some((dest, _, copy)) = drop {
                out.push(Action::DropFiles { paths: paths.to_vec(), dest, copy });
            }
        }
        return;
    }
    if !fs.own_drag {
        return;
    }
    // 跟著游標的半透明圖示、數量與效果
    let layer = LayerId::new(Order::Tooltip, Id::unique("files_drag"));
    let lp = ctx.layer_painter(layer);
    let first = paths.first().and_then(|f| index_of(env.tab, f)).map(|i| env.tab.visible_entry(i));
    let r = Rect::from_center_size(p + vec2(0.0, -20.0), Vec2::splat(48.0));
    lp.rect_filled(r.expand(4.0), 4.0, theme::c().selected.gamma_multiply(0.7));
    if let Some(e) = first {
        let px = (48.0 * ctx.pixels_per_point()).round() as u32;
        let tex = icons.for_entry(e, px, true);
        let mut top = ui.new_child(UiBuilder::new().max_rect(r).layer_id(layer));
        top.set_clip_rect(window);
        paint_icon(&top, r, tex, if e.is_dir() { g::FOLDER } else { g::FILE }, 0.8);
    }
    if paths.len() > 1 {
        let text = paths.len().to_string();
        let galley = lp.layout_no_wrap(text, theme::bold(12.0), theme::c().on_accent);
        let b = Rect::from_center_size(r.center(), galley.size() + vec2(10.0, 4.0));
        lp.rect_filled(b, 2.0, theme::c().accent);
        lp.galley(b.min + vec2(5.0, 2.0), galley, theme::c().on_accent);
    }
    if let Some((_, name, copy)) = &drop {
        let text = if *copy { trf!("+ 複製到 {}", name) } else { trf!("→ 移動到 {}", name) };
        let w = lp.layout_no_wrap(text.clone(), theme::body(), theme::c().text).size().x + 16.0;
        let at = pos2((p.x + 14.0).min(window.max.x - w - 4.0), (p.y + 18.0).min(window.max.y - 34.0));
        bubble(&lp, at, &text, theme::c().text);
    }
}

// ───────────── 工具提示 ─────────────

fn tooltip(ui: &Ui, fs: &FilesState, env: &Env, resp: &Response, body: Rect, offset: Vec2, now: f64) {
    const DELAY: f64 = 0.7;
    let ctx = ui.ctx();
    let Some((path, since)) = &fs.hover else { return };
    if !resp.hovered() || ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let still = ctx.input(|i| i.pointer.time_since_last_movement()) as f64;
    let wait = DELAY - (now - since).min(still.max(if resp.is_tooltip_open() { DELAY } else { 0.0 }));
    if wait > 0.0 {
        ctx.request_repaint_after_secs(wait as f32 + 0.01);
        return;
    }
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let Some(i) = env.layout.hit(p - (body.min.to_vec2() - offset)) else { return };
    let e = env.tab.visible_entry(i);
    if e.path != *path {
        return;
    }
    let mut lines = vec![];
    let name = e.display_name(env.settings.show_extensions);
    if let Some(r) = env.layout.item_rect(i) {
        let w = env.parts(r, &fs.widths).name.width();
        let cut = if env.is_icons() {
            wrapped(ui, name, w).last().is_some_and(|l| l.ends_with('…'))
        } else {
            measure(ui, name, &theme::body()) > w
        };
        if cut {
            lines.push(name.to_owned());
        }
    }
    if !e.is_dir() {
        lines.push(trf!("類型: {}", e.type_name));
        if let Some(s) = e.size {
            lines.push(trf!("大小: {}", format_size(s)));
        }
    }
    if let Some(t) = e.modified {
        lines.push(trf!("修改日期: {}", format_date(t)));
    }
    egui::Tooltip::always_open(ctx.clone(), resp.layer_id, resp.id, p + vec2(12.0, 18.0)).show(|ui| {
        ui.set_max_width(360.0);
        ui.label(lines.join("\n"));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(count: usize, groups: &[(usize, usize, bool)]) -> Layout {
        // 可視寬 336 = 2*8 + 3 欄 (100+6)…
        Layout::new(Flow::Rows, vec2(100.0, 50.0), vec2(6.0, 4.0), vec2(336.0, 300.0), count, groups, false)
    }

    fn tab(names: &[&str]) -> Tab {
        let entries: Vec<Entry> = names
            .iter()
            .map(|n| Entry {
                name: n.to_string(),
                path: PathBuf::from(r"C:\t").join(n),
                kind: EntryKind::File,
                size: None,
                modified: None,
                created: None,
                type_name: String::new(),
                hidden: false,
                drive: None,
            })
            .collect();
        Tab {
            id: 1,
            location: Location::Path(r"C:\t".into()),
            back: vec![],
            forward: vec![],
            visible: (0..entries.len()).collect(),
            entries,
            groups: vec![],
            loader: None,
            pending: None,
            loading: false,
            error: None,
            selection: Selection::default(),
            rename: None,
            scroll_to: None,
            view: ViewMode::Details,
            sort: SortKey::Name,
            ascending: true,
            group_by: None,
            filter: HashSet::new(),
            search_text: String::new(),
            search_active: None,
        }
    }

    fn names(s: &Selection) -> Vec<String> {
        let mut v: Vec<_> = s.set.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn hit_and_rect_agree() {
        for l in [
            grid(10, &[]),
            grid(10, &[(0, 4, false), (4, 10, false)]),
            Layout::new(Flow::Columns, vec2(100.0, 24.0), vec2(8.0, 2.0), vec2(500.0, 120.0), 10, &[], false),
            Layout::new(Flow::Columns, vec2(100.0, 24.0), vec2(8.0, 2.0), vec2(500.0, 120.0), 10, &[(0, 7, false), (7, 10, false)], false),
        ] {
            for i in 0..10 {
                assert_eq!(l.hit(l.item_rect(i).unwrap().center()), Some(i));
            }
        }
        let l = grid(10, &[]);
        assert_eq!(l.lanes, 3);
        // 欄間空隙、最後一列的空位都是空白處
        assert_eq!(l.hit(pos2(PAD + 103.0, 10.0)), None);
        assert_eq!(l.hit(l.item_rect(9).unwrap().center() + vec2(106.0, 0.0)), None);
        assert_eq!(l.hit(pos2(2.0, 2.0)), None);
    }

    #[test]
    fn collapsed_groups_take_no_space() {
        let l = grid(10, &[(0, 4, true), (4, 10, false)]);
        assert!(l.item_rect(2).is_none());
        assert_eq!(l.item_rect(4).unwrap().min.y, 2.0 * GROUP_H);
        assert_eq!(l.header_at(pos2(20.0, 10.0)), Some(0));
        assert_eq!(l.first_shown(), Some(4));
        assert_eq!(l.navigate(4, Nav::Up, vec2(336.0, 300.0)), 4);
    }

    #[test]
    fn band_covers_offscreen_items_in_large_lists() {
        let l = Layout::new(Flow::Rows, vec2(700.0, ROW_H), Vec2::ZERO, vec2(716.0, 600.0), 50_000, &[], false);
        assert_eq!(l.lanes, 1);
        let r = l.ranges_in(Rect::from_min_max(pos2(20.0, 5.0), pos2(30.0, 1_000_000.0)));
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].start, 0);
        assert!(r[0].end > 35_000);
        // 可視範圍只有幾十筆
        let v = l.ranges_in(Rect::from_min_size(pos2(0.0, 500_000.0), vec2(700.0, 600.0)));
        assert!(v[0].len() < 25);
    }

    #[test]
    fn band_in_grid_selects_only_touched_columns() {
        let l = grid(9, &[]);
        let r = Rect::from_two_pos(l.item_rect(1).unwrap().center(), l.item_rect(4).unwrap().center());
        assert_eq!(l.ranges_in(r), vec![1..2, 4..5]);
    }

    #[test]
    fn arrows_in_grid_and_across_groups() {
        let v = vec2(336.0, 300.0);
        let l = grid(8, &[]);
        assert_eq!(l.navigate(1, Nav::Down, v), 4);
        assert_eq!(l.navigate(5, Nav::Down, v), 7); // 最後一列不滿：跳到最後一個
        assert_eq!(l.navigate(7, Nav::Down, v), 7);
        assert_eq!(l.navigate(4, Nav::Up, v), 1);
        assert_eq!(l.navigate(3, Nav::Left, v), 2);
        assert_eq!(l.navigate(3, Nav::End, v), 7);
        let l = grid(8, &[(0, 4, false), (4, 8, false)]);
        assert_eq!(l.navigate(3, Nav::Down, v), 4);
        assert_eq!(l.navigate(5, Nav::Up, v), 3);
        let c = Layout::new(Flow::Columns, vec2(100.0, 24.0), vec2(8.0, 2.0), vec2(500.0, 120.0), 10, &[], false);
        assert_eq!(c.lanes, 4);
        assert_eq!(c.navigate(1, Nav::Right, v), 5);
        assert_eq!(c.navigate(1, Nav::Down, v), 2);
    }

    #[test]
    fn page_moves_by_view_height() {
        let l = Layout::new(Flow::Rows, vec2(300.0, 28.0), Vec2::ZERO, vec2(316.0, 280.0), 100, &[], false);
        assert_eq!(l.navigate(0, Nav::PageDown, vec2(316.0, 280.0)), 9);
        assert_eq!(l.navigate(99, Nav::PageDown, vec2(316.0, 280.0)), 99);
        assert_eq!(l.navigate(20, Nav::PageUp, vec2(316.0, 280.0)), 11);
    }

    #[test]
    fn selection_rules() {
        let t = tab(&["a", "b", "c", "d", "e"]);
        let l = Layout::new(Flow::Rows, vec2(300.0, 28.0), Vec2::ZERO, vec2(316.0, 280.0), 5, &[], false);
        let s = select_to(&t, &l, &Selection::default(), 1, false, false);
        assert_eq!(names(&s), ["b"]);
        let s = select_to(&t, &l, &s, 3, true, false);
        assert_eq!(names(&s), ["b", "c", "d"]);
        // 再次 Shift：起點不變
        let s = select_to(&t, &l, &s, 0, true, false);
        assert_eq!(names(&s), ["a", "b"]);
        let s = select_to(&t, &l, &s, 4, false, true);
        assert_eq!(names(&s), ["a", "b", "e"]);
        let s = select_to(&t, &l, &s, 3, true, true);
        assert_eq!(names(&s), ["a", "b", "d", "e"]);
        let s = select_to(&t, &l, &s, 0, false, true);
        assert_eq!(names(&s), ["b", "d", "e"]);
    }

    #[test]
    fn shift_range_skips_collapsed_group() {
        let t = tab(&["a", "b", "c", "d"]);
        let l = grid(4, &[(0, 1, false), (1, 3, true), (3, 4, false)]);
        let s = select_to(&t, &l, &Selection::single(t.visible_entry(0).path.clone()), 3, true, false);
        assert_eq!(names(&s), ["a", "d"]);
    }

    #[test]
    fn wrapping() {
        let w = |t: &str, width: f32, n: usize| wrap_name(t, width, n, |c| if is_cjk(c) { 2.0 } else { 1.0 });
        assert_eq!(w("abc", 10.0, 3), ["abc"]);
        assert_eq!(w("hello world foo", 11.0, 3), ["hello world", "foo"]);
        assert_eq!(w("my-long_name.txt", 8.0, 3), ["my-long_", "name.txt"]);
        assert_eq!(w("龍泡泡搜尋結果", 6.0, 3), ["龍泡泡", "搜尋結", "果"]);
        assert_eq!(w("abcdefghijkl", 4.0, 2), ["abcd", "efg…"]);
        // 寬度比一個字還小也不可卡住
        assert_eq!(w("abc", 0.5, 2).len(), 2);
        assert!(w("", 5.0, 3).is_empty());
    }

    #[test]
    fn drop_rules() {
        let p = |s: &str| PathBuf::from(s);
        let src = [p(r"C:\a\x"), p(r"C:\a\y.txt")];
        assert_eq!(drop_effect(&src, Path::new(r"C:\b"), false, false), Some(false));
        assert_eq!(drop_effect(&src, Path::new(r"c:\b"), false, false), Some(false));
        assert_eq!(drop_effect(&src, Path::new(r"D:\b"), false, false), Some(true));
        assert_eq!(drop_effect(&src, Path::new(r"C:\b"), true, false), Some(true));
        assert_eq!(drop_effect(&src, Path::new(r"D:\b"), false, true), Some(false));
        // 自己、自己的子資料夾、原本所在的資料夾
        assert_eq!(drop_effect(&src, Path::new(r"C:\a\x"), false, false), None);
        assert_eq!(drop_effect(&src, Path::new(r"C:\a\x\sub"), true, false), None);
        assert_eq!(drop_effect(&src, Path::new(r"C:\a"), false, false), None);
        assert_eq!(drop_effect(&src, Path::new(r"C:\a"), true, false), Some(true));
        assert_eq!(drop_effect(&[], Path::new(r"C:\a"), true, false), None);
    }

    #[test]
    fn typing_jumps() {
        let n = ["Apple", "axe", "banana", "下載", "下雨", "bbq"];
        let f = |focus, t: &str| type_ahead(n.len(), |i| n[i], focus, t);
        assert_eq!(f(None, "b"), Some(2));
        assert_eq!(f(Some(2), "b"), Some(5));
        assert_eq!(f(Some(5), "b"), Some(2));
        assert_eq!(f(Some(2), "ba"), Some(2));
        assert_eq!(f(Some(2), "bb"), Some(5));
        assert_eq!(f(Some(0), "AX"), Some(1));
        assert_eq!(f(None, "下"), Some(3));
        assert_eq!(f(Some(3), "下雨"), Some(4));
        assert_eq!(f(None, "zz"), None);
        assert_eq!(type_ahead(0, |_| "", None, "a"), None);
    }

    #[test]
    fn rename_selects_stem() {
        assert_eq!(stem_chars("照片.png", false), 2);
        assert_eq!(stem_chars("a.tar.gz", false), 5);
        assert_eq!(stem_chars("v1.0", true), 4);
        assert_eq!(stem_chars(".gitignore", false), 10);
    }

    #[test]
    fn scrolls_minimally() {
        let v = vec2(100.0, 100.0);
        let r = |y: f32| Rect::from_min_size(pos2(0.0, y), vec2(50.0, 20.0));
        assert_eq!(ensure_visible(r(30.0), Vec2::ZERO, v), Vec2::ZERO);
        assert_eq!(ensure_visible(r(150.0), Vec2::ZERO, v), vec2(0.0, 70.0));
        assert_eq!(ensure_visible(r(150.0), vec2(0.0, 300.0), v), vec2(0.0, 150.0));
    }
}
