//! 右側詳細資料窗格（settings.details_pane 為 true 時由 app.rs 呼叫）。
//!
//! 檔案屬性、圖片尺寸、文字預覽都由背景執行緒讀取，結果放進全域快取；UI 執行緒只查表。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, Align2, Context, FontId, Frame, Id, Margin, Panel, Rect, ScrollArea, Sense, Ui, Vec2, pos2, vec2,
};
use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW};
use windows::core::PCWSTR;

use super::home::{capacity_bar, capacity_text, style_scrollbar};
use super::{paint_icon, text_clipped};
use crate::backend::icons::IconCache;
use crate::backend::listing::{format_date, format_size};
use crate::backend::places::{self, Places};
use crate::backend::zipfs;
use crate::model::*;
use crate::theme::{self, g};

const PAD: f32 = 16.0;
const PREVIEW_H: f32 = 200.0;
const MAX_TEXT_FILE: u64 = 1 << 20;
const PREVIEW_BYTES: u64 = 64 << 10;
const PREVIEW_LINES: usize = 40;

pub fn show(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let avail = ui.available_width();
    // 視窗很窄時仍要留空間給檔案清單
    let max = (avail - 220.0).clamp(180.0, 700.0);
    let width = st.settings.details_width.clamp(180.0, max);

    // 分隔線顏色取自 visuals；畫完要還原，以免影響後面的面板
    let old = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.visuals_mut().widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, theme::c().line_soft);
    let r = Panel::right("details")
        .default_size(width)
        .size_range(180.0..=max)
        .resizable(true)
        .frame(Frame::NONE.fill(theme::c().bg))
        .show(ui, |ui| {
            ui.visuals_mut().widgets.noninteractive.bg_stroke = old;
            style_scrollbar(ui);
            let w = ui.available_width();
            ScrollArea::vertical().id_salt("details_scroll").auto_shrink(false).show(ui, |ui| {
                ui.set_width(w);
                Frame::NONE
                    .inner_margin(Margin { left: PAD as i8, right: PAD as i8, top: 10, bottom: 16 })
                    .show(ui, |ui| content(ui, st, out));
            });
        });
    ui.visuals_mut().widgets.noninteractive.bg_stroke = old;

    // 只有使用者拖曳邊界時才寫回，視窗暫時變窄不該改掉偏好的寬度
    let actual = r.response.rect.width().round();
    if ui.input(|i| i.pointer.any_down()) && avail - 220.0 > actual && (actual - st.settings.details_width).abs() >= 1.0 {
        st.settings.details_width = actual;
    }
}

fn content(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let sum = summary(ui.ctx(), st);
    match (sum.count, sum.items.first()) {
        (0, _) => no_selection(ui, st, out),
        (1, Some(e)) => single(ui, st, e, out),
        (1, None) => missing(ui, st, &sum, out),
        _ => multiple(ui, st, &sum, out),
    }
}

// ───────────── 選取摘要 ─────────────

/// 選取內容的摘要。數萬筆時逐一比對很貴，因此快取到選取改變為止。
struct Summary {
    /// 選取的項目數（含尚未讀到屬性的）
    count: usize,
    /// 前幾個項目，單選時就是它本身
    items: Vec<Entry>,
    files: usize,
    folders: usize,
    bytes: u64,
    /// 還有項目的屬性正在背景讀取
    pending: bool,
    /// 單選時的路徑
    path: Option<PathBuf>,
}

#[derive(Clone, PartialEq)]
struct SummaryKey {
    tab: u64,
    count: usize,
    visible: usize,
    focus: Option<PathBuf>,
    anchor: Option<PathBuf>,
}

const SUMMARY_TTL: Duration = Duration::from_millis(250);

fn summary(ctx: &Context, st: &AppState) -> Arc<Summary> {
    let tab = st.tab();
    let key = SummaryKey {
        tab: tab.id,
        count: tab.selection.set.len(),
        visible: tab.visible.len(),
        focus: tab.selection.focus.clone(),
        anchor: tab.selection.anchor.clone(),
    };
    let id = Id::unique("details_summary");
    type Slot = Arc<(SummaryKey, Instant, Arc<Summary>)>;
    if let Some(c) = ctx.data(|d| d.get_temp::<Slot>(id))
        && c.0 == key
        && c.1.elapsed() < SUMMARY_TTL
        && key.count > 1
    {
        // 框選時數量相同但內容可能不同：稍後再算一次
        ctx.request_repaint_after(SUMMARY_TTL);
        return c.2.clone();
    }
    let s = Arc::new(summarize(ctx, tab, &st.places));
    ctx.data_mut(|d| d.insert_temp::<Slot>(id, Arc::new((key, Instant::now(), s.clone()))));
    s
}

fn summarize(ctx: &Context, tab: &Tab, places: &Places) -> Summary {
    let sel = &tab.selection.set;
    let mut s =
        Summary { count: sel.len(), items: vec![], files: 0, folders: 0, bytes: 0, pending: false, path: None };
    let add = |s: &mut Summary, e: &Entry| {
        if e.is_dir() {
            s.folders += 1;
        } else {
            s.files += 1;
            s.bytes += e.size.unwrap_or(0);
        }
        if s.items.len() < 3 {
            s.items.push(e.clone());
        }
    };
    let mut rest: Vec<&PathBuf> = Vec::new();
    if sel.len() == 1 {
        let p = sel.iter().next().unwrap();
        s.path = Some(p.clone());
        // 直接比對字串，比逐一拆解路徑快得多
        match tab.entries.iter().find(|e| e.path.as_os_str() == p.as_os_str()) {
            Some(e) => add(&mut s, e),
            None => rest.push(p),
        }
    } else if !sel.is_empty() {
        let mut found: HashSet<&Path> = HashSet::new();
        for e in tab.visible.iter().filter_map(|&i| tab.entries.get(i)) {
            if sel.contains(&e.path) {
                found.insert(&e.path);
                add(&mut s, e);
            }
        }
        if found.len() < sel.len() {
            rest = sel.iter().filter(|p| !found.contains(p.as_path())).collect();
            rest.sort();
        }
    }
    // 常用／本機頁的項目不在 entries 裡
    for p in rest {
        if let Some(d) = places.drives.iter().find(|d| d.path == *p) {
            add(&mut s, d);
            continue;
        }
        match stat(ctx, p) {
            Probe::Pending => s.pending = true,
            Probe::Missing => {}
            Probe::Found(m) => add(&mut s, &to_entry(p, &m, places)),
        }
    }
    s
}

fn to_entry(p: &Path, m: &FileStat, places: &Places) -> Entry {
    let recent = || places.recent.iter().chain(&places.favorites).find(|r| r.path == p).map(|r| r.name.clone());
    let quick = || places.quick.iter().find(|q| q.path == p).map(|q| q.name.clone());
    Entry {
        name: quick().or_else(recent).unwrap_or_else(|| places::display_name(p)),
        path: p.to_path_buf(),
        kind: if m.is_dir { EntryKind::Folder } else { EntryKind::File },
        size: (!m.is_dir).then_some(m.size),
        modified: m.modified,
        created: m.created,
        type_name: m.type_name.clone(),
        hidden: false,
        drive: None,
    }
}

// ───────────── 各種狀態的畫面 ─────────────

fn header(ui: &mut Ui, title: &str, out: &mut Vec<Action>) {
    let w = ui.available_width();
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(w - 32.0, 28.0), Sense::hover());
        text_clipped(ui, r, Align2::LEFT_CENTER, title, theme::bold(12.0), theme::c().text);
        let (r, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 4.0, theme::c().hover);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, g::CLOSE, theme::glyph(10.0), theme::c().text);
        if resp.on_hover_text(tr!("關閉詳細資料窗格 (Alt+P)")).clicked() {
            out.push(Action::ToggleDetailsPane);
        }
    });
    ui.add_space(8.0);
}

fn no_selection(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    header(ui, tr!("詳細資料"), out);
    let ppp = ui.ctx().pixels_per_point();
    let tab = st.tab();
    let (loc, title) = (tab.location.clone(), tab.title());
    let searching = tab.search_active.is_some();
    let count = match &loc {
        Location::Home if !searching => st.places.quick.len() + st.places.recent.len(),
        Location::ThisPc if !searching => st.places.drives.len(),
        _ => tab.visible.len(),
    };
    let loading = tab.loading;
    let glyph = match &loc {
        Location::Home => g::HOME,
        Location::Gallery => g::PICTURE,
        Location::ThisPc => g::THIS_PC,
        Location::Network => g::NETWORK,
        Location::Path(_) => g::FOLDER,
        Location::Zip { .. } => g::ZIP,
    };
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 136.0), Sense::hover());
    let tex = st.icons.get(&loc.icon(), (96.0 * ppp).round() as u32);
    paint_icon(ui, Rect::from_center_size(r.center(), Vec2::splat(96.0)), tex, glyph, 1.0);
    ui.add_space(8.0);
    title_text(ui, &title);
    dim_text(ui, &if loading && count == 0 { tr!("正在載入…").to_owned() } else { trf!("{} 個項目", count) });
    ui.add_space(16.0);
    dim_text(ui, tr!("選取單一檔案以取得更多資訊。"));
}

fn missing(ui: &mut Ui, st: &AppState, sum: &Summary, out: &mut Vec<Action>) {
    let p = sum.path.clone().unwrap_or_default();
    header(ui, "", out);
    let known = st.places.recent.iter().chain(&st.places.favorites).find(|r| r.path == p).map(|r| r.name.clone());
    title_text(ui, &known.unwrap_or_else(|| places::display_name(&p)));
    ui.add_space(8.0);
    if !sum.pending {
        dim_text(ui, tr!("找不到這個項目。它可能已被移動、重新命名或刪除。"));
        ui.add_space(12.0);
        property(ui, tr!("檔案位置"), &p.parent().map(|d| d.display().to_string()).unwrap_or_default());
    }
}

fn single(ui: &mut Ui, st: &mut AppState, e: &Entry, out: &mut Vec<Action>) {
    header(ui, "", out);
    let name = e.display_name(st.settings.show_extensions).to_owned();
    big_preview(ui, &mut st.icons, e);
    ui.add_space(12.0);
    title_text(ui, &name);
    dim_text(ui, &e.type_name);
    ui.add_space(12.0);
    buttons(ui, 1, zipfs::inside(&e.path).is_some(), || vec![e.path.clone()], out);

    ui.add_space(16.0);
    section(ui, tr!("詳細資料"));
    let content = probe_content(ui.ctx(), e);
    if !e.type_name.is_empty() {
        property(ui, tr!("類型"), &e.type_name);
    }
    if let Some(d) = &e.drive {
        if !d.filesystem.is_empty() {
            property(ui, tr!("檔案系統"), &d.filesystem);
        }
        if d.total > 0 {
            property(ui, tr!("已使用"), &format_size(d.total.saturating_sub(d.free)));
            property(ui, tr!("可用空間"), &format_size(d.free));
            property(ui, tr!("容量"), &format_size(d.total));
            ui.add_space(6.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
            capacity_bar(ui, r, d);
            ui.add_space(2.0);
            dim_text(ui, &capacity_text(d));
        }
        return;
    }
    if let Some(s) = e.size {
        property(ui, tr!("大小"), &format_size(s));
    }
    if let Some(Content { dims: Some((w, h)), .. }) = content.as_deref() {
        property(ui, tr!("尺寸"), &format!("{w} x {h}"));
    }
    if let Some(d) = e.path.parent() {
        property(ui, tr!("檔案位置"), &d.display().to_string());
    }
    if let Some(t) = e.modified {
        property(ui, tr!("修改日期"), &format_date(t));
    }
    if let Some(t) = e.created {
        property(ui, tr!("建立日期"), &format_date(t));
    }
    let Some(c) = content else { return };
    if c.cloud {
        ui.add_space(12.0);
        dim_text(ui, tr!("這個檔案只存在雲端，下載後才能預覽內容。"));
    } else if let Some(t) = &c.text {
        ui.add_space(16.0);
        section(ui, tr!("預覽"));
        text_preview(ui, t);
    }
}

fn multiple(ui: &mut Ui, st: &mut AppState, sum: &Summary, out: &mut Vec<Action>) {
    header(ui, "", out);
    let ppp = ui.ctx().pixels_per_point();
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::hover());
    let n = sum.items.len();
    // 由後往前畫，第一個項目在最上層
    for (k, e) in sum.items.iter().enumerate().rev() {
        let off = (k as f32 - (n as f32 - 1.0) / 2.0) * 20.0;
        let r = Rect::from_center_size(area.center() + vec2(off, -off * 0.7), Vec2::splat(96.0));
        let tex = st.icons.for_entry(e, (96.0 * ppp).round() as u32, true);
        paint_icon(ui, r, tex, fallback_glyph(e), 1.0 - 0.3 * k as f32);
    }
    ui.add_space(12.0);
    title_text(ui, &trf!("已選取 {} 個項目", sum.count));
    ui.add_space(12.0);
    let st = &*st;
    let in_zip = matches!(st.tab().location, Location::Zip { .. });
    buttons(ui, sum.count, in_zip, || st.tab().selected_paths(), out);

    ui.add_space(16.0);
    section(ui, tr!("詳細資料"));
    let mut parts = Vec::new();
    if sum.files > 0 {
        parts.push(trf!("{} 個檔案", sum.files));
    }
    if sum.folders > 0 {
        parts.push(trf!("{} 個資料夾", sum.folders));
    }
    if !parts.is_empty() {
        property(ui, tr!("內容##資料夾裡有什麼"), &parts.join(tr!("，")));
    }
    if sum.pending {
        property(ui, tr!("總大小"), tr!("正在計算…"));
    } else if sum.files > 0 {
        let note = if sum.folders > 0 { tr!("（不含資料夾）") } else { "" };
        property(ui, tr!("總大小"), &format!("{}{note}", format_size(sum.bytes)));
    }
}

fn title_text(ui: &mut Ui, s: &str) {
    ui.add(egui::Label::new(egui::RichText::new(s).font(theme::bold(14.0)).color(theme::c().text)).wrap());
}

fn dim_text(ui: &mut Ui, s: &str) {
    ui.add(egui::Label::new(egui::RichText::new(s).font(theme::body()).color(theme::c().text_dim)).wrap());
}

fn section(ui: &mut Ui, s: &str) {
    ui.label(egui::RichText::new(s).font(theme::bold(12.0)));
    ui.add_space(4.0);
}

/// 最常見的幾個標籤裡最寬的，讓各列的值對齊
fn label_column(ctx: &egui::Context) -> f32 {
    let labels = [tr!("檔案位置"), tr!("修改日期"), tr!("建立日期"), tr!("可用空間")];
    let width = |s: &str| ctx.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), theme::body(), egui::Color32::WHITE).size().x);
    labels.into_iter().map(width).fold(0.0, f32::max) + 12.0
}

fn property(ui: &mut Ui, label: &str, value: &str) {
    const LABEL_W: f32 = 72.0;
    let w = ui.available_width();
    let name = {
        let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), theme::body(), theme::c().text_dim);
        job.wrap = egui::text::TextWrapping::truncate_at_width(w * 0.45);
        ui.painter().layout_job(job)
    };
    let label_w = label_column(ui.ctx()).min(w * 0.45 + 8.0).max(LABEL_W).max(name.size().x + 8.0);
    let galley = {
        let mut job =
            egui::text::LayoutJob::simple(value.to_owned(), theme::body(), theme::c().text, (w - label_w).max(40.0));
        // 路徑沒有空白可斷行
        job.wrap.break_anywhere = true;
        ui.painter().layout_job(job)
    };
    let (r, _) = ui.allocate_exact_size(vec2(w, galley.size().y.max(16.0) + 6.0), Sense::hover());
    ui.painter().galley(pos2(r.left(), r.top() + 3.0), name, theme::c().text_dim);
    ui.painter().galley(pos2(r.left() + label_w, r.top() + 3.0), galley, theme::c().text);
}

fn fallback_glyph(e: &Entry) -> &'static str {
    match e.kind {
        EntryKind::Drive => g::DRIVE,
        EntryKind::Folder => g::FOLDER,
        EntryKind::File if e.is_image() => g::PICTURE,
        EntryKind::File => g::FILE,
    }
}

fn big_preview(ui: &mut Ui, icons: &mut IconCache, e: &Entry) {
    let ppp = ui.ctx().pixels_per_point();
    let visual = e.is_image() || e.is_video();
    let h = if visual { PREVIEW_H } else { 136.0 };
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let tex = icons.for_entry(e, (256.0 * ppp).round() as u32, true);
    let rect = match tex {
        // 小圖維持原始大小，不放大成模糊的一片
        Some(t) if t.is_thumb => Rect::from_center_size(area.center(), (t.size / ppp).min(area.size())),
        _ => Rect::from_center_size(area.center(), Vec2::splat(112.0)),
    };
    paint_icon(ui, rect, tex, fallback_glyph(e), 1.0);
}

/// 一次開啟太多檔案通常是誤按，與檔案總管一樣限制 15 個。
const MAX_OPEN: usize = 15;

/// `paths` 只在按下時才呼叫，選取數萬筆時不必每個 frame 都收集。
fn buttons(ui: &mut Ui, count: usize, in_zip: bool, paths: impl Fn() -> Vec<PathBuf>, out: &mut Vec<Action>) {
    let w = ui.available_width();
    let bw = ((w - 12.0) / 4.0).floor();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (k, (glyph, label, enabled)) in [
            (g::OPEN, tr!("開啟"), count <= MAX_OPEN),
            (g::SHARE, tr!("分享"), !in_zip),
            (g::LINK, tr!("複製路徑"), true),
            (g::PROPERTIES, tr!("內容"), !in_zip),
        ]
        .into_iter()
        .enumerate()
        {
            let sense = if enabled { Sense::click() } else { Sense::hover() };
            let (r, resp) = ui.allocate_exact_size(vec2(bw, 52.0), sense);
            let fill = match (enabled && resp.hovered(), resp.is_pointer_button_down_on()) {
                (true, true) => theme::c().pressed,
                (true, false) => theme::c().pill_hover,
                _ => theme::c().pill,
            };
            let color = if enabled { theme::c().text } else { theme::c().text_disabled };
            ui.painter().rect_filled(r, 4.0, fill);
            ui.painter().text(
                pos2(r.center().x, r.top() + 18.0),
                Align2::CENTER_CENTER,
                glyph,
                theme::glyph(16.0),
                color,
            );
            let t = Rect::from_center_size(pos2(r.center().x, r.top() + 38.0), vec2(bw - 4.0, 16.0));
            text_clipped(ui, t, Align2::CENTER_CENTER, label, theme::small(), color);
            if enabled && resp.clicked() {
                out.push(match k {
                    0 => Action::Open(paths()),
                    1 => Action::Share,
                    2 => Action::CopyPathText,
                    _ => Action::Properties(paths()),
                });
            }
        }
    });
}

fn text_preview(ui: &mut Ui, text: &str) {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), FontId::monospace(11.0), theme::c().text_dim);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 16.0), Sense::hover());
    ui.painter().rect_filled(r, 4.0, if theme::is_light() { theme::c().hover } else { theme::c().edit });
    // 長行直接裁掉，不換行以保留程式碼的縮排樣貌
    let inner = r.shrink(8.0);
    ui.painter().with_clip_rect(inner.intersect(ui.clip_rect())).galley(inner.min, galley, theme::c().text_dim);
}

// ───────────── 背景讀取 ─────────────

#[derive(Clone, Debug)]
pub(super) struct FileStat {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub type_name: String,
}

pub(super) enum Probe<T> {
    Pending,
    Missing,
    Found(T),
}

#[derive(Clone, Default, Debug, PartialEq)]
struct Content {
    dims: Option<(u32, u32)>,
    text: Option<String>,
    /// 內容只在雲端，讀取會觸發下載，所以沒讀
    cloud: bool,
}

type ContentKey = (PathBuf, Option<SystemTime>, Option<u64>);

enum Job {
    Stat(PathBuf, Context),
    Content(ContentKey, Want, Context),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Want {
    Dims,
    Text,
}

struct StatSlot {
    /// 外層 None = 還沒讀到；內層 None = 不存在
    value: Option<Option<FileStat>>,
    asked: Instant,
    busy: bool,
}

#[derive(Default)]
struct Cache {
    stats: HashMap<PathBuf, StatSlot>,
    contents: HashMap<ContentKey, Option<Arc<Content>>>,
}

struct Prober {
    tx: Mutex<Sender<Job>>,
    cache: Mutex<Cache>,
}

const STAT_TTL: Duration = Duration::from_secs(3);
const CACHE_MAX: usize = 1024;

static PROBER: LazyLock<Prober> = LazyLock::new(|| {
    let (tx, rx) = channel();
    let rx = Arc::new(Mutex::new(rx));
    // 三個執行緒：某個網路位置卡住時，其他檔案仍讀得到
    for _ in 0..3 {
        let rx = rx.clone();
        std::thread::spawn(move || worker(&rx));
    }
    Prober { tx: Mutex::new(tx), cache: Mutex::default() }
});

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn send(job: Job) {
    let _ = lock(&PROBER.tx).send(job);
}

fn worker(rx: &Mutex<Receiver<Job>>) {
    loop {
        let job = lock(rx).recv();
        match job {
            Ok(Job::Stat(p, ctx)) => {
                let v = read_stat(&p);
                if let Some(s) = lock(&PROBER.cache).stats.get_mut(&p) {
                    s.value = Some(v);
                    s.busy = false;
                }
                ctx.request_repaint();
            }
            Ok(Job::Content(k, want, ctx)) => {
                let v = read_content(&k.0, want);
                lock(&PROBER.cache).contents.insert(k, Some(Arc::new(v)));
                ctx.request_repaint();
            }
            Err(_) => return,
        }
    }
}

/// 檔案屬性（背景讀取、有快取）。過期時先回傳舊值並在背景更新。
pub(super) fn stat(ctx: &Context, p: &Path) -> Probe<FileStat> {
    let mut c = lock(&PROBER.cache);
    if c.stats.len() > CACHE_MAX && !c.stats.contains_key(p) {
        c.stats.retain(|_, s| s.busy);
    }
    let mut ask = false;
    let slot = c.stats.entry(p.to_path_buf()).or_insert_with(|| {
        ask = true;
        StatSlot { value: None, asked: Instant::now(), busy: true }
    });
    if !slot.busy && slot.asked.elapsed() > STAT_TTL {
        (slot.asked, slot.busy, ask) = (Instant::now(), true, true);
    }
    let r = match &slot.value {
        None => Probe::Pending,
        Some(None) => Probe::Missing,
        Some(Some(s)) => Probe::Found(s.clone()),
    };
    drop(c);
    if ask {
        send(Job::Stat(p.to_path_buf(), ctx.clone()));
    }
    r
}

fn probe_content(ctx: &Context, e: &Entry) -> Option<Arc<Content>> {
    if zipfs::inside(&e.path).is_some() {
        return None;
    }
    let want = wanted(e)?;
    let key: ContentKey = (e.path.clone(), e.modified, e.size);
    let mut c = lock(&PROBER.cache);
    if let Some(v) = c.contents.get(&key) {
        return v.clone();
    }
    if c.contents.len() > CACHE_MAX / 8 {
        c.contents.retain(|_, v| v.is_none());
    }
    c.contents.insert(key.clone(), None);
    drop(c);
    send(Job::Content(key, want, ctx.clone()));
    None
}

fn wanted(e: &Entry) -> Option<Want> {
    if e.is_dir() {
        return None;
    }
    let ext = e.ext();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "jfif" | "gif" | "bmp" | "webp" => Some(Want::Dims),
        _ if e.size.is_some_and(|s| s > 0 && s < MAX_TEXT_FILE) && is_text_ext(&ext, &e.name) => Some(Want::Text),
        _ => None,
    }
}

pub(super) fn is_text_ext(ext: &str, name: &str) -> bool {
    const EXTS: &[&str] = &[
        "txt", "md", "markdown", "rst", "log", "rs", "py", "pyw", "js", "mjs", "cjs", "jsx", "ts", "tsx", "json",
        "jsonc", "jsonl", "toml", "yaml", "yml", "ini", "cfg", "conf", "env", "xml", "html", "htm", "css", "scss",
        "less", "svg", "c", "h", "cpp", "cc", "cxx", "hpp", "cs", "java", "kt", "go", "rb", "php", "lua", "pl", "r",
        "swift", "dart", "sql", "sh", "bash", "ps1", "psm1", "bat", "cmd", "vbs", "reg", "csv", "tsv", "srt", "vtt",
        "ass", "tex", "vue", "svelte", "gradle", "cmake", "lock", "diff", "patch", "inf", "gitignore", "editorconfig",
    ];
    EXTS.contains(&ext) || matches!(name, ".gitignore" | ".env" | ".editorconfig" | "Makefile" | "Dockerfile" | "LICENSE")
}

fn read_stat(p: &Path) -> Option<FileStat> {
    if crate::backend::places::wsl_missing(p) {
        return None;
    }
    let m = std::fs::metadata(p).ok()?;
    Some(FileStat {
        is_dir: m.is_dir(),
        size: m.len(),
        modified: m.modified().ok(),
        created: m.created().ok(),
        type_name: if m.is_dir() { tr!("檔案資料夾").into() } else { type_name(p) },
    })
}

/// 登錄的類型說明（「PNG 檔案」）。只依副檔名查詢，不會碰到檔案本身。
pub(super) fn type_name(p: &Path) -> String {
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let probe: Vec<u16> = Path::new(&format!("x.{ext}")).as_os_str().encode_wide().chain([0]).collect();
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(probe.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(FILE_ATTRIBUTE_NORMAL.0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        )
    };
    let name = info.szTypeName;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    match String::from_utf16_lossy(&name[..len]) {
        s if ok != 0 && !s.is_empty() => s,
        _ if ext.is_empty() => tr!("檔案").into(),
        _ => trf!("{} 檔案", ext.to_uppercase()),
    }
}

/// 讀取內容會讓雲端檔案開始下載的屬性：OFFLINE、RECALL_ON_OPEN、RECALL_ON_DATA_ACCESS
pub(super) fn is_cloud_only(attributes: u32) -> bool {
    attributes & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}

fn read_content(p: &Path, want: Want) -> Content {
    if crate::backend::places::wsl_missing(p) {
        return Content::default();
    }
    let Ok(m) = std::fs::metadata(p) else { return Content::default() };
    if is_cloud_only(m.file_attributes()) {
        return Content { cloud: true, ..Default::default() };
    }
    // FILE_FLAG_OPEN_NO_RECALL：檢查之後才被釋出空間時，也不要觸發下載
    let Ok(mut f) = std::fs::OpenOptions::new().read(true).custom_flags(0x0010_0000).open(p) else {
        return Content::default();
    };
    match want {
        Want::Dims => Content { dims: image_dims(&mut f), ..Default::default() },
        Want::Text => {
            let mut buf = Vec::new();
            let _ = (&mut f).take(PREVIEW_BYTES).read_to_end(&mut buf);
            let cut = m.len() > buf.len() as u64;
            Content { text: decode_text(&buf, cut).map(|t| first_lines(&t, cut)), ..Default::default() }
        }
    }
}

// ───────────── 圖片標頭 ─────────────

fn image_dims(f: &mut File) -> Option<(u32, u32)> {
    let mut head = Vec::new();
    f.take(64).read_to_end(&mut head).ok()?;
    if head.starts_with(&[0xff, 0xd8]) {
        f.seek(SeekFrom::Start(2)).ok()?;
        return jpeg_dims(&mut std::io::BufReader::new(f));
    }
    header_dims(&head).filter(|&(w, h)| w > 0 && h > 0)
}

/// 尺寸在固定位置的格式：PNG、GIF、BMP、WebP。
fn header_dims(b: &[u8]) -> Option<(u32, u32)> {
    let le16 = |i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as u32);
    let le24 = |i: usize| b.get(i..i + 3).map(|s| u32::from_le_bytes([s[0], s[1], s[2], 0]));
    let le32 = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    let be32 = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(16)?, be32(20)?));
    }
    if b.starts_with(b"GIF8") {
        return Some((le16(6)?, le16(8)?));
    }
    if b.starts_with(b"BM") {
        return match le32(14)? {
            // OS/2 舊格式
            12 => Some((le16(18)?, le16(20)?)),
            // 高度為負值代表由上而下儲存
            _ => Some((le32(18)?, (le32(22)? as i32).unsigned_abs())),
        };
    }
    if b.starts_with(b"RIFF") && b.get(8..12)? == b"WEBP" {
        return match b.get(12..16)? {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8L" => {
                let v = le32(21)?;
                Some(((v & 0x3fff) + 1, ((v >> 14) & 0x3fff) + 1))
            }
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            _ => None,
        };
    }
    None
}

/// 從第一個標記開始找 SOF 區段。
fn jpeg_dims(r: &mut (impl Read + Seek)) -> Option<(u32, u32)> {
    let byte = |r: &mut dyn Read| {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).ok().map(|_| b[0])
    };
    // 正常檔案的區段很少；上限避免損壞的檔案跑太久
    for _ in 0..1000 {
        if byte(r)? != 0xff {
            return None;
        }
        let mut m = byte(r)?;
        while m == 0xff {
            m = byte(r)?;
        }
        match m {
            0x01 | 0xd0..=0xd8 => continue,
            0xd9 | 0xda => return None,
            _ => {}
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let len = u16::from_be_bytes(len);
        if matches!(m, 0xc0..=0xcf) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
            let mut b = [0u8; 5];
            r.read_exact(&mut b).ok()?;
            let (h, w) = (u16::from_be_bytes([b[1], b[2]]) as u32, u16::from_be_bytes([b[3], b[4]]) as u32);
            return (w > 0 && h > 0).then_some((w, h));
        }
        r.seek(SeekFrom::Current(len.checked_sub(2)? as i64)).ok()?;
    }
    None
}

// ───────────── 文字解碼 ─────────────

/// 依序嘗試 BOM、UTF-8、無 BOM 的 UTF-16、Big5、系統字碼頁。`cut` = 檔案只讀了前段，結尾可能斷在字元中間。
pub(super) fn decode_text(b: &[u8], cut: bool) -> Option<String> {
    if let Some(r) = b.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        return Some(String::from_utf8_lossy(r).into_owned());
    }
    let utf16 = |b: &[u8], conv: fn([u8; 2]) -> u16| {
        let v: Vec<u16> = b.chunks_exact(2).map(|c| conv([c[0], c[1]])).collect();
        String::from_utf16_lossy(&v)
    };
    if let Some(r) = b.strip_prefix(&[0xff, 0xfe]) {
        return Some(utf16(r, u16::from_le_bytes));
    }
    if let Some(r) = b.strip_prefix(&[0xfe, 0xff]) {
        return Some(utf16(r, u16::from_be_bytes));
    }
    if b.contains(&0) {
        // 西文 UTF-16 的零位元組幾乎都落在同一側；否則視為二進位檔
        let odd = b.iter().skip(1).step_by(2).filter(|&&c| c == 0).count();
        let even = b.iter().step_by(2).filter(|&&c| c == 0).count();
        let half = b.len() / 2;
        return if odd * 10 > half * 4 && even * 20 < half {
            Some(utf16(b, u16::from_le_bytes))
        } else if even * 10 > half * 4 && odd * 20 < half {
            Some(utf16(b, u16::from_be_bytes))
        } else {
            None
        };
    }
    match std::str::from_utf8(b) {
        Ok(s) => return Some(s.to_owned()),
        // 只有最後一個字元不完整
        Err(e) if cut && e.error_len().is_none() => {
            return Some(String::from_utf8_lossy(&b[..e.valid_up_to()]).into_owned());
        }
        Err(_) => {}
    }
    let strict = |b: &[u8]| code_page(b, 950, MB_ERR_INVALID_CHARS);
    strict(b)
        .or_else(|| if cut { strict(&b[..b.len() - 1]) } else { None })
        .or_else(|| code_page(b, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0)))
}

fn code_page(b: &[u8], cp: u32, flags: MULTI_BYTE_TO_WIDE_CHAR_FLAGS) -> Option<String> {
    if b.is_empty() {
        return Some(String::new());
    }
    unsafe {
        let n = MultiByteToWideChar(cp, flags, b, None);
        if n <= 0 {
            return None;
        }
        let mut w = vec![0u16; n as usize];
        let n = MultiByteToWideChar(cp, flags, b, Some(&mut w));
        (n > 0).then(|| String::from_utf16_lossy(&w[..n as usize]))
    }
}

fn first_lines(t: &str, cut: bool) -> String {
    let mut lines = t.lines();
    let mut out: Vec<String> = Vec::new();
    for l in lines.by_ref().take(PREVIEW_LINES) {
        // 壓縮過的單行檔案可能非常長，窗格最寬也只看得到一百多字
        out.push(l.replace('\t', "    ").chars().filter(|c| !c.is_control()).take(300).collect());
    }
    if cut || lines.next().is_some() {
        out.push("…".into());
    }
    out.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn fixed_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 7, 0x80, 0, 0, 4, 0x38]);
        assert_eq!(header_dims(&png), Some((1920, 1080)));
        assert_eq!(header_dims(b"GIF89a\x40\x01\xf0\x00"), Some((320, 240)));
        let mut bmp = b"BM".to_vec();
        bmp.extend([0; 12]);
        bmp.extend(40u32.to_le_bytes());
        bmp.extend(100i32.to_le_bytes());
        bmp.extend((-50i32).to_le_bytes());
        assert_eq!(header_dims(&bmp), Some((100, 50)));
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
        webp.extend([0; 8]);
        webp.extend([0xff, 0x03, 0, 0xff, 0x01, 0]);
        assert_eq!(header_dims(&webp), Some((1024, 512)));
        assert_eq!(header_dims(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(header_dims(b""), None);
    }

    #[test]
    fn jpeg_skips_segments() {
        let mut j = vec![0xff, 0xe0, 0, 6, 1, 2, 3, 4, 0xff, 0xff, 0xc4, 0, 3, 9];
        j.extend([0xff, 0xc2, 0, 17, 8, 0x02, 0x58, 0x03, 0x20, 3]);
        assert_eq!(jpeg_dims(&mut Cursor::new(&j)), Some((800, 600)));
        assert_eq!(jpeg_dims(&mut Cursor::new(&j[..12])), None);
        assert_eq!(jpeg_dims(&mut Cursor::new(&[0xff, 0xe0, 0, 0])), None);
    }

    #[test]
    fn text_encodings() {
        assert_eq!(decode_text("檔案".as_bytes(), false).as_deref(), Some("檔案"));
        assert_eq!(decode_text(&"檔案".as_bytes()[..5], true).as_deref(), Some("檔"));
        assert_eq!(decode_text(b"\xef\xbb\xbfhi", false).as_deref(), Some("hi"));
        let le: Vec<u8> = "\u{feff}中文".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_text(&le, false).as_deref(), Some("中文"));
        let bare: Vec<u8> = "hello world".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(decode_text(&bare, false).as_deref(), Some("hello world"));
        // Big5「中文」
        assert_eq!(decode_text(&[0xa4, 0xa4, 0xa4, 0xe5], false).as_deref(), Some("中文"));
        assert_eq!(decode_text(&[0xa4, 0xa4, 0xa4, 0xe5, 0xa4], true).as_deref(), Some("中文"));
        assert_eq!(decode_text(&[0, 1, 2, 0, 0, 9, 7, 0], false), None);
    }

    #[test]
    fn preview_is_limited() {
        let long = "a\tb\r\n".repeat(100);
        let p = first_lines(&long, false);
        assert_eq!(p.lines().count(), PREVIEW_LINES + 1);
        assert!(p.starts_with("a    b\n"));
        assert_eq!(first_lines("x\n", false), "x");
    }

    #[test]
    fn cloud_flags() {
        assert!(is_cloud_only(0x40_0000 | 0x20));
        assert!(!is_cloud_only(0x20));
    }
}
