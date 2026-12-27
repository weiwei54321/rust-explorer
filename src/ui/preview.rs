//! 快速預覽：選取檔案後按空白鍵，在視窗中間浮出內容。
//!
//! 面板不是強制回應的，後面的清單照常可用；選取改變時預覽跟著換。
//! 讀檔一律在背景執行緒；影音和文件交給 `backend::viewer` 的子視窗顯示。

use std::collections::HashSet;
use std::io::Read;
use std::ops::Range;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::epaint::Shadow;
use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align2, Color32, ColorImage, Context, CursorIcon, DragAndDrop, FontId, Id, Key, Modifiers, Order, Popup, Pos2,
    Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, TextureFilter, TextureHandle, TextureOptions, Ui, UiBuilder,
    Vec2, pos2, vec2,
};

use super::home::style_scrollbar;
use super::{details_pane, paint_icon, text_clipped};
use crate::backend::listing::{format_date, format_size};
use crate::backend::picture::{self, Picture};
use crate::backend::scan::{self, SizeState, Total};
use crate::backend::viewer::{self, Kind, Phase, Viewer};
use crate::backend::{places, zipfs};
use crate::model::*;
use crate::theme::{self, g};

const TITLE_H: f32 = 40.0;
const CONTROLS_H: f32 = 48.0;
/// 選取停下來多久才換檔案，按住方向鍵時不會每個都讀
const SETTLE: Duration = Duration::from_millis(80);
/// 載入超過這個時間才顯示「載入中」，免得一閃而過
const PATIENCE: Duration = Duration::from_millis(200);
const TEXT_BYTES: u64 = 2 << 20;
/// Markdown 每個 frame 都要排版全文，太長的改用純文字顯示
const MARKDOWN_BYTES: usize = 200 << 10;
const ZIP_LIMIT: u64 = 200 << 20;
const TABLE_ROWS: usize = 20_000;
const TABLE_COLS: usize = 100;
const LINE_CHARS: usize = 2000;
const FONT: f32 = 13.0;

// ───────────── 狀態 ─────────────

pub struct Preview {
    /// 目前顯示（或正在載入）的項目；可能是 ZIP 裡的假路徑
    path: PathBuf,
    /// 選取剛換到這裡，還在等它停下來
    next: Option<(PathBuf, Instant)>,
    loading: Option<Loading>,
    started: bool,
    meta: Option<Meta>,
    body: Body,
    /// 每換一個檔案加一，捲動位置才會重新開始
    serial: u64,
    size: Vec2,
    full: bool,
    font: f32,
    scroll: Scroll,
    /// 正在看的資料夾大小；換檔或關閉時丟掉，只有預覽要的計算就會停下來
    sizes: Option<scan::Watch>,
}

#[derive(Default)]
struct Scroll {
    jump: Option<Jump>,
    at: f32,
    page: f32,
    max: f32,
}

#[derive(Clone, Copy)]
enum Jump {
    Up,
    Down,
    Top,
    Bottom,
}

struct Meta {
    /// 磁碟上真正的檔案；ZIP 裡的項目會先解到暫存資料夾
    file: PathBuf,
    is_dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    type_name: String,
}

/// 背景執行緒讀回來的內容。
enum Data {
    Picture(Picture),
    Text(TextDoc),
    Markdown(Vec<Block>),
    Table(Table),
    Archive(Vec<Row>),
    /// ZIP 裡的資料夾已經知道大小；其他的由 `Sizes` 計算
    Folder(Option<Total>),
    Media,
    Document,
    /// 來自網際網路的文件，要使用者同意才預覽
    Internet,
    /// 沒有專用的預覽：大圖示加基本資料，可附上說明
    Card(Option<String>),
    Message(String),
}

struct Loaded {
    meta: Option<Meta>,
    data: Data,
}

/// 背景執行緒正在讀的那一個
struct Loading {
    rx: Receiver<Loaded>,
    since: Instant,
    /// 換檔或關閉時舉起，讀到一半的盡快停下
    stop: Arc<AtomicBool>,
}

/// 同時最多幾個在讀檔、解碼。換檔時舊的要讀到下一個檢查點才停得下來（單張圖片解到一半停不了），
/// 連按方向鍵時不限制的話，會有一堆大圖同時佔著記憶體和硬碟。
const LOADS: usize = 2;
static LOADS_BUSY: Mutex<usize> = Mutex::new(0);
static LOAD_DONE: Condvar = Condvar::new();

/// 輪到讀檔的許可；丟掉時讓給下一個
struct LoadTurn;

impl LoadTurn {
    /// 等到有空位；等的時候被換掉就不讀了。
    fn wait(stopped: &dyn Fn() -> bool) -> Option<LoadTurn> {
        let mut busy = LOADS_BUSY.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stopped() {
                return None;
            }
            if *busy < LOADS {
                *busy += 1;
                return Some(LoadTurn);
            }
            busy = LOAD_DONE.wait_timeout(busy, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

impl Drop for LoadTurn {
    fn drop(&mut self) {
        *LOADS_BUSY.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        LOAD_DONE.notify_all();
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        if let Some(l) = &self.loading {
            l.stop.store(true, Ordering::Relaxed);
        }
    }
}

enum Body {
    Empty,
    Picture(Image),
    Text(TextDoc),
    Markdown(Vec<Block>),
    Table(Table),
    Archive(Vec<Row>),
    Folder(Option<Total>),
    Native { viewer: Viewer, kind: Kind, seeking: Option<f64> },
    Internet,
    Card(Option<String>),
    Message(String),
}

struct Image {
    tex: TextureHandle,
    /// 原始像素
    size: Vec2,
    /// 動畫的每一格；靜態圖是空的
    frames: Vec<(Arc<ColorImage>, f64)>,
    now: usize,
    next: f64,
    /// 一個影像像素等於幾點；None = 符合視窗大小
    zoom: Option<f32>,
    pan: Vec2,
}

impl Preview {
    pub fn new(path: PathBuf) -> Self {
        Preview {
            path,
            next: None,
            loading: None,
            started: false,
            meta: None,
            body: Body::Empty,
            serial: 0,
            size: vec2(560.0, 340.0),
            full: false,
            font: FONT,
            scroll: Scroll::default(),
            sizes: None,
        }
    }

    fn start(&mut self, ctx: &Context, path: PathBuf) {
        // 影音要立刻停下來，其他的先留在畫面上等新內容
        if matches!(self.body, Body::Native { .. }) || self.path != path {
            self.meta = None;
        }
        if matches!(self.body, Body::Native { .. }) {
            self.body = Body::Empty;
        }
        if self.path != path {
            self.sizes = None;
        }
        // 還沒讀完的那個不要了：大圖、GIF、ZIP 裡的大檔案都可能要好幾秒
        if let Some(l) = self.loading.take() {
            l.stop.store(true, Ordering::Relaxed);
        }
        self.path = path.clone();
        self.next = None;
        self.started = true;
        let max = ctx.input(|i| i.max_texture_side).min(4096) as u32;
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (ctx, mine) = (ctx.clone(), stop.clone());
        std::thread::spawn(move || {
            let stopped = || mine.load(Ordering::Relaxed);
            let Some(_turn) = LoadTurn::wait(&stopped) else { return };
            let loaded = load(&path, max, &stopped);
            if !stopped() {
                let _ = tx.send(loaded);
                ctx.request_repaint();
            }
        });
        self.loading = Some(Loading { rx, since: Instant::now(), stop });
    }

    fn poll(&mut self, ctx: &Context, st: &AppState) {
        if let Some(want) = target(st)
            && want != self.path
        {
            match &self.next {
                Some((p, at)) if *p == want => {
                    let left = SETTLE.saturating_sub(at.elapsed());
                    if left.is_zero() { self.start(ctx, want) } else { ctx.request_repaint_after(left) }
                }
                _ => {
                    self.next = Some((want, Instant::now()));
                    ctx.request_repaint_after(SETTLE);
                }
            }
        } else {
            self.next = None;
        }
        if !self.started {
            self.start(ctx, self.path.clone());
        }
        let Some(Loading { rx, since, .. }) = &self.loading else { return };
        let loaded = match rx.try_recv() {
            Ok(l) => l,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(PATIENCE.saturating_sub(since.elapsed()).max(Duration::from_millis(50)));
                if since.elapsed() > PATIENCE {
                    self.body = Body::Empty;
                }
                return;
            }
            // 載入的執行緒當掉了
            Err(_) => Loaded { meta: None, data: Data::Message(tr!("無法預覽這個檔案。").into()) },
        };
        self.loading = None;
        self.serial += 1;
        self.scroll = Scroll::default();
        self.meta = loaded.meta;
        self.body = self.build(ctx, st, loaded.data);
    }

    fn build(&self, ctx: &Context, st: &AppState, data: Data) -> Body {
        let native = |kind| match &self.meta {
            Some(m) => Body::Native {
                viewer: Viewer::open(st.hwnd, ctx, &m.file, kind, st.settings.volume),
                kind,
                seeking: None,
            },
            None => Body::Message(tr!("無法預覽這個檔案。").into()),
        };
        match data {
            Data::Picture(p) => {
                let size = vec2(p.size.0 as f32, p.size.1 as f32);
                let mut frames: Vec<_> = p.frames.into_iter().map(|(i, s)| (Arc::new(i), s)).collect();
                let Some(first) = frames.first() else { return Body::Message(tr!("這張圖片沒有內容。").into()) };
                let tex = ctx.load_texture("preview", first.0.clone(), texture_options());
                let next = ctx.input(|i| i.time) + first.1;
                if frames.len() == 1 {
                    frames.clear();
                }
                Body::Picture(Image { tex, size, frames, now: 0, next, zoom: None, pan: Vec2::ZERO })
            }
            Data::Text(t) => Body::Text(t),
            Data::Markdown(b) => Body::Markdown(b),
            Data::Table(t) => Body::Table(t),
            Data::Archive(v) => Body::Archive(v),
            Data::Folder(t) => Body::Folder(t),
            Data::Media => native(Kind::Media),
            Data::Document => native(Kind::Document),
            Data::Internet => Body::Internet,
            Data::Card(n) => Body::Card(n),
            Data::Message(m) => Body::Message(m),
        }
    }

    /// 標題旁邊的灰字
    fn info(&self) -> String {
        let mut v = vec![];
        match &self.body {
            Body::Picture(i) => v.push(format!("{} x {}", i.size.x, i.size.y)),
            Body::Text(t) if t.cut => v.push(tr!("只顯示開頭 2 MB").into()),
            Body::Text(t) => v.push(trf!("{} 行", t.lines.len())),
            Body::Table(t) => v.push(trf!("{} 列、{} 欄{}", t.rows.len(), t.widths.len(), if t.cut { tr!("（未完整顯示）") } else { "" })),
            Body::Archive(r) => v.push(trf!("{} 個項目", r.len())),
            _ => {}
        }
        if let Some(m) = self.meta.as_ref().filter(|m| !m.is_dir) {
            v.push(format_size(m.size));
        }
        v.join("  ·  ")
    }

    /// 面板大小；`room` 是最多能用的空間。
    fn wanted(&self, room: Vec2, ppp: f32) -> Vec2 {
        let most = room * vec2(0.86, 0.9);
        let large = vec2(1100.0, 900.0).min(most);
        match &self.body {
            Body::Empty => self.size,
            Body::Picture(i) => {
                let body = most - vec2(0.0, TITLE_H);
                let s = i.size / ppp;
                s * fit(s, body) + vec2(0.0, TITLE_H)
            }
            Body::Text(_) | Body::Markdown(_) | Body::Table(_) | Body::Archive(_) => large,
            Body::Native { viewer, kind: Kind::Media, .. } if !viewer.status().video => vec2(480.0, 320.0),
            Body::Native { .. } => vec2(1280.0, 1000.0).min(most),
            Body::Folder(_) | Body::Card(_) => vec2(560.0, 300.0),
            Body::Internet | Body::Message(_) => vec2(480.0, 240.0),
        }
        .max(vec2(360.0, 240.0))
        .min(room)
        .round()
    }
}

fn texture_options() -> TextureOptions {
    // 大圖縮小顯示時，沒有 mipmap 會有鋸齒
    TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR }
}

/// 要預覽哪一個：鍵盤焦點所在，否則是第一個選取的。沒有選取時維持原狀。
fn target(st: &AppState) -> Option<PathBuf> {
    let t = st.tab();
    let s = &t.selection;
    s.focus.as_ref().filter(|f| s.contains(f)).cloned().or_else(|| t.selected_paths().into_iter().next())
}

// ───────────── 載入（背景執行緒）─────────────

/// `stop` 回傳 true 表示已經換成別的檔案，可以放棄。
fn load(path: &Path, max: u32, stop: &dyn Fn() -> bool) -> Loaded {
    let fail = |m: &str| Loaded { meta: None, data: Data::Message(m.into()) };
    if places::wsl_missing(path) {
        return fail(tr!("無法讀取這個 WSL 位置。"));
    }
    let mut file = path.to_path_buf();
    if let Some(zip) = zipfs::inside(path) {
        let all = match zipfs::outline(&zip) {
            Ok(v) => v,
            Err(m) => return fail(&m),
        };
        let inner = path.strip_prefix(&zip).unwrap_or(path).to_string_lossy().to_lowercase();
        let below = format!("{inner}\\");
        let mut t = Total::default();
        let mut own = None;
        let mut folder = false;
        for (name, size, dir) in &all {
            let name = name.to_lowercase();
            if name == inner {
                if *dir { folder = true } else { own = Some(*size) }
            } else if name.starts_with(&below) {
                folder = true;
                if *dir { t.dirs += 1 } else { (t.files, t.bytes) = (t.files + 1, t.bytes + size) }
            }
        }
        if folder {
            let meta =
                Meta { file, is_dir: true, size: 0, modified: None, created: None, type_name: tr!("檔案資料夾").into() };
            return Loaded { meta: Some(meta), data: Data::Folder(Some(t)) };
        }
        if own.unwrap_or(0) > ZIP_LIMIT {
            return fail(tr!("這個檔案太大，請先解壓縮再開啟。"));
        }
        match zipfs::preview_copy(&zip, path, stop) {
            Ok(f) => file = f,
            Err(m) => return fail(&m),
        }
    }
    let m = match std::fs::metadata(&file) {
        Ok(m) => m,
        Err(e) => return fail(&crate::backend::ops::io_message(&e)),
    };
    let is_dir = m.is_dir();
    let meta = Meta {
        is_dir,
        size: m.len(),
        modified: m.modified().ok(),
        created: m.created().ok(),
        type_name: if is_dir { tr!("檔案資料夾").into() } else { details_pane::type_name(&file) },
        file,
    };
    let data = if is_dir {
        Data::Folder(None)
    } else if details_pane::is_cloud_only(m.file_attributes()) {
        Data::Card(Some(tr!("這個檔案只存在雲端，下載後才能預覽內容。").into()))
    } else if meta.size == 0 {
        Data::Card(Some(tr!("這是空白檔案。").into()))
    } else {
        content(&meta, max, stop)
    };
    Loaded { meta: Some(meta), data }
}

const PICTURES: &[&str] = &[
    "png", "jpg", "jpeg", "jfif", "gif", "bmp", "dib", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "jxr", "dds",
];
const MEDIA: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "avi", "wmv", "webm", "mpg", "mpeg", "m2ts", "mts", "3gp", "flv", "mp3", "m4a", "aac",
    "wav", "flac", "wma", "ogg", "opus", "aif", "aiff", "amr", "ac3",
];

fn content(meta: &Meta, max: u32, stop: &dyn Fn() -> bool) -> Data {
    let p = &meta.file;
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    let e = ext.as_str();
    if PICTURES.contains(&e) {
        return match picture::load_until(p, max, stop) {
            // PNG 只剩開頭時不會報錯，解出來是一片透明
            Some(i) if i.frames.iter().all(|(f, _)| f.pixels().iter().all(|c| c.a() == 0)) => {
                Data::Card(Some(tr!("這張圖片沒有可以顯示的內容，可能是全透明的，或檔案已損毀。").into()))
            }
            Some(i) => Data::Picture(i),
            None => Data::Card(Some(tr!("無法解開這張圖片。檔案可能已損毀，或系統沒有安裝對應的解碼器。").into())),
        };
    }
    if MEDIA.contains(&e) {
        return Data::Media;
    }
    if e == "zip" {
        return match zipfs::outline(p) {
            Ok(v) => Data::Archive(rows(v)),
            Err(m) => Data::Card(Some(m)),
        };
    }
    let known = details_pane::is_text_ext(e, &name) || matches!(e, "markdown" | "mdown" | "tab");
    if !known && viewer::document_handler(e).is_some() {
        return if viewer::from_internet(p) { Data::Internet } else { Data::Document };
    }
    let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(0x0010_0000).open(p) else {
        return Data::Card(Some(tr!("無法讀取這個檔案。它可能正由另一個程式使用中，或您沒有存取權限。").into()));
    };
    let mut bytes = Vec::new();
    // 不認得的類型先看開頭，不必為了二進位檔讀完 2 MB
    let mut f = f.take(TEXT_BYTES);
    if !known {
        let _ = (&mut f).take(8 << 10).read_to_end(&mut bytes);
        let cut = meta.size > bytes.len() as u64;
        if !looks_like_text(&bytes, cut) {
            return Data::Card(None);
        }
    }
    if f.read_to_end(&mut bytes).is_err() {
        return Data::Card(Some(tr!("讀取這個檔案時發生錯誤。").into()));
    }
    let cut = meta.size > bytes.len() as u64;
    let Some(text) = details_pane::decode_text(&bytes, cut) else { return Data::Card(None) };
    match e {
        "md" | "markdown" | "mdown" if text.len() <= MARKDOWN_BYTES => Data::Markdown(markdown(&text)),
        "csv" | "tsv" | "tab" => Data::Table(Table::new(&text, if e == "csv" { None } else { Some('\t') }, cut)),
        _ => Data::Text(TextDoc::new(&text, language(e, &name), cut)),
    }
}

/// 副檔名不認得時，由內容判斷是不是文字。
fn looks_like_text(b: &[u8], cut: bool) -> bool {
    if b.starts_with(b"%PDF") || b.starts_with(b"PK\x03\x04") || b.starts_with(b"MZ") {
        return false;
    }
    let Some(t) = details_pane::decode_text(b, cut) else { return false };
    let (mut all, mut odd) = (0usize, 0usize);
    for c in t.chars() {
        all += 1;
        odd += usize::from(c == '\u{fffd}' || (c.is_control() && !matches!(c, '\r' | '\n' | '\t' | '\x0c' | '\x1b')));
    }
    all > 0 && odd * 100 <= all
}

// ───────────── 壓縮檔清單 ─────────────

struct Row {
    depth: usize,
    name: String,
    /// None = 資料夾
    size: Option<u64>,
}

/// 整理成樹狀順序；壓縮檔沒記錄的上層資料夾要補上。
fn rows(items: Vec<(String, u64, bool)>) -> Vec<Row> {
    let mut v: Vec<(Vec<String>, String, u64, bool)> = items
        .into_iter()
        .map(|(n, s, d)| (n.to_lowercase().split('\\').map(str::to_owned).collect(), n, s, d))
        .collect();
    v.sort();
    let mut seen: HashSet<Vec<String>> = HashSet::new();
    let mut out = vec![];
    for (key, name, size, dir) in v {
        let parts: Vec<&str> = name.split('\\').collect();
        let last = parts.len() - 1;
        for d in 0..parts.len() {
            let folder = d < last || dir;
            if !folder || seen.insert(key[..=d.min(key.len() - 1)].to_vec()) {
                out.push(Row { depth: d, name: parts[d].to_owned(), size: (!folder).then_some(size) });
            }
        }
    }
    out
}

// ───────────── 文字與語法上色 ─────────────

struct TextDoc {
    lines: Vec<String>,
    lang: Lang,
    /// 每一行開頭是不是還在多行註解裡
    inside: Vec<bool>,
    /// 最寬的一行，以半形字計
    widest: usize,
    cut: bool,
}

impl TextDoc {
    fn new(text: &str, lang: Lang, cut: bool) -> Self {
        let lines: Vec<String> = text.lines().map(clean).collect();
        let mut state = false;
        let inside = lines
            .iter()
            .map(|l| {
                let before = state;
                tokens(l, &lang, &mut state);
                before
            })
            .collect();
        let widest = lines.iter().map(|l| units(l)).max().unwrap_or(0);
        TextDoc { lines, lang, inside, widest, cut }
    }
}

/// 展開定位字元、去掉控制字元；過長的行（壓縮過的程式碼）截斷。
fn clean(l: &str) -> String {
    let mut out = String::with_capacity(l.len());
    for c in l.chars().take(LINE_CHARS) {
        match c {
            '\t' => {
                let n = 4 - units(&out) % 4;
                out.extend(std::iter::repeat_n(' ', n));
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    if l.chars().nth(LINE_CHARS).is_some() {
        out.push('…');
    }
    out
}

/// 顯示寬度，半形 1、全形 2
fn units(s: &str) -> usize {
    s.chars().map(|c| if c < '\u{1100}' { 1 } else { 2 }).sum()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Comment,
    Text,
    Number,
    Keyword,
}

#[derive(Clone, Copy, Default)]
struct Lang {
    /// 單行註解的開頭
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
    /// 有沒有關鍵字
    words: bool,
    /// 關鍵字不分大小寫（SQL、批次檔）
    any_case: bool,
}

fn language(ext: &str, name: &str) -> Lang {
    const C: Option<(&str, &str)> = Some(("/*", "*/"));
    const TAG: Option<(&str, &str)> = Some(("<!--", "-->"));
    let make = |line, block, quotes, words, any_case| Lang { line, block, quotes, words, any_case };
    match ext {
        "rs" | "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" | "cs" | "java" | "kt" | "swift" | "dart" | "gradle" => {
            make(&["//"], C, &['"', '\''], true, false)
        }
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" | "go" | "php" | "vue" | "svelte" => {
            make(&["//"], C, &['"', '\'', '`'], true, false)
        }
        "json" | "jsonc" | "jsonl" => make(&["//"], C, &['"'], true, false),
        "css" => make(&[], C, &['"', '\''], false, false),
        "scss" | "less" => make(&["//"], C, &['"', '\''], false, false),
        "xml" | "html" | "htm" | "svg" | "xaml" | "csproj" => make(&[], TAG, &['"'], false, false),
        "ps1" | "psm1" => make(&["#"], Some(("<#", "#>")), &['"', '\''], true, true),
        "py" | "pyw" | "rb" | "sh" | "bash" | "yaml" | "yml" | "toml" | "pl" | "r" | "cmake" => {
            make(&["#"], None, &['"', '\''], true, false)
        }
        "conf" | "cfg" | "env" | "gitignore" | "editorconfig" => make(&["#", ";"], None, &['"'], false, false),
        "ini" | "inf" | "reg" => make(&[";", "#"], None, &['"'], false, false),
        "sql" => make(&["--"], C, &['"', '\''], true, true),
        "lua" => make(&["--"], Some(("--[[", "]]")), &['"', '\''], true, false),
        "bat" | "cmd" => make(&["rem ", "REM ", "::"], None, &['"'], true, true),
        _ if matches!(name, "Makefile" | "Dockerfile" | ".gitignore" | ".env" | ".editorconfig") => {
            make(&["#"], None, &['"'], false, false)
        }
        _ => Lang::default(),
    }
}

fn is_keyword(w: &str, any_case: bool) -> bool {
    const WORDS: &[&str] = &[
        "abstract", "and", "as", "async", "auto", "await", "base", "begin", "bool", "boolean", "break", "by", "byte",
        "call", "case", "catch", "char", "class", "const", "constructor", "continue", "create", "crate", "declare", "def",
        "default", "defer", "del", "delete", "do", "double", "drop", "dyn", "echo", "elif", "else", "elseif", "end", "enum",
        "except", "export", "extends", "extern", "false", "final", "finally", "float", "fn", "for", "foreach", "from",
        "func", "function", "global", "go", "goto", "group", "if", "impl", "implements", "import", "in", "inner", "insert",
        "instanceof", "int", "interface", "internal", "into", "is", "join", "lambda", "left", "let", "local", "long",
        "loop", "match", "mod", "move", "mut", "namespace", "new", "nil", "none", "None", "not", "null", "on", "or",
        "order", "override", "package", "param", "pass", "private", "protected", "pub", "public", "raise", "readonly",
        "ref", "require", "return", "select", "self", "Self", "set", "short", "signed", "sizeof", "static", "str",
        "string", "struct", "super", "switch", "table", "then", "this", "throw", "throws", "trait", "true", "True",
        "False", "try", "type", "typedef", "typeof", "undefined", "union", "unsafe", "unsigned", "update", "use", "using",
        "values", "var", "virtual", "void", "volatile", "when", "where", "while", "with", "yield",
    ];
    if any_case { WORDS.contains(&w.to_ascii_lowercase().as_str()) } else { WORDS.contains(&w) }
}

/// 找出一行裡要上色的範圍；`inside` 記錄多行註解，讀完一行後更新。
fn tokens(l: &str, lang: &Lang, inside: &mut bool) -> Vec<(Range<usize>, Token)> {
    let mut out = vec![];
    let mut i = 0;
    let word = |c: char| c.is_alphanumeric() || c == '_';
    while i < l.len() {
        let rest = &l[i..];
        if *inside {
            let Some((_, close)) = lang.block else { break };
            let end = rest.find(close).map(|k| i + k + close.len());
            *inside = end.is_none();
            let end = end.unwrap_or(l.len());
            out.push((i..end, Token::Comment));
            i = end;
            continue;
        }
        if let Some((open, close)) = lang.block
            && rest.starts_with(open)
        {
            let end = rest[open.len()..].find(close).map(|k| i + open.len() + k + close.len());
            *inside = end.is_none();
            let end = end.unwrap_or(l.len());
            out.push((i..end, Token::Comment));
            i = end;
            continue;
        }
        // 「#」要在字的開頭才是註解，網址和色碼裡的不算
        let fresh = l[..i].chars().next_back().is_none_or(|c| c.is_whitespace() || !(word(c) || c == ':'));
        if fresh && lang.line.iter().any(|p| rest.starts_with(p)) {
            out.push((i..l.len(), Token::Comment));
            break;
        }
        let c = rest.chars().next().unwrap_or(' ');
        let n = c.len_utf8();
        if lang.quotes.contains(&c) {
            let mut skip = false;
            let end = rest[n..].char_indices().find_map(|(k, d)| {
                if skip {
                    skip = false;
                    return None;
                }
                skip = d == '\\';
                (d == c).then_some(i + n + k + n)
            });
            // 同一行沒有結尾的多半不是字串，例如 Rust 的生命週期或英文的縮寫
            if let Some(end) = end {
                out.push((i..end, Token::Text));
                i = end;
            } else {
                i += n;
            }
            continue;
        }
        if word(c) {
            let end = i + rest.find(|c: char| !word(c)).unwrap_or(rest.len());
            if (lang.words || !lang.quotes.is_empty()) && c.is_ascii_digit() {
                out.push((i..end, Token::Number));
            } else if lang.words && is_keyword(&l[i..end], lang.any_case) {
                out.push((i..end, Token::Keyword));
            }
            i = end;
            continue;
        }
        i += n;
    }
    out
}

fn token_color(t: Token) -> Color32 {
    let (dark, light) = match t {
        Token::Comment => (0x6a9955, 0x00_8000),
        Token::Text => (0xce9178, 0xa31515),
        Token::Number => (0xb5cea8, 0x09_8658),
        Token::Keyword => (0x569cd6, 0x00_00ff),
    };
    let v: u32 = if theme::is_light() { light } else { dark };
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

// ───────────── CSV ─────────────

struct Table {
    /// 第一列當作標題
    rows: Vec<Vec<String>>,
    /// 各欄寬度，以半形字計
    widths: Vec<usize>,
    cut: bool,
}

impl Table {
    fn new(text: &str, sep: Option<char>, mut cut: bool) -> Self {
        let sep = sep.unwrap_or_else(|| {
            let first = text.lines().next().unwrap_or_default();
            [',', ';', '\t'].into_iter().rev().max_by_key(|c| first.matches(*c).count()).unwrap_or(',')
        });
        let mut rows = csv(text, sep, TABLE_ROWS + 1);
        if rows.len() > TABLE_ROWS {
            rows.truncate(TABLE_ROWS);
            cut = true;
        }
        let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        cut |= cols > TABLE_COLS;
        let widths = (0..cols.min(TABLE_COLS))
            .map(|c| rows.iter().take(200).filter_map(|r| r.get(c)).map(|s| units(s)).max().unwrap_or(0).clamp(4, 48))
            .collect();
        Table { rows, widths, cut }
    }
}

/// 解析 CSV：引號裡可以有分隔符號和換行，兩個引號代表一個。
fn csv(text: &str, sep: char, most: usize) -> Vec<Vec<String>> {
    let mut rows = vec![];
    let (mut row, mut cell) = (vec![], String::new());
    let mut quoted = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                it.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                if rows.len() >= most {
                    return rows;
                }
            }
            c if c == sep && !quoted => row.push(std::mem::take(&mut cell)),
            c if c.is_control() => cell.push(' '),
            c => cell.push(c),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

// ───────────── Markdown ─────────────

#[derive(Clone, Debug, Default, PartialEq)]
struct Span {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    link: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Block {
    Heading(usize, Vec<Span>),
    Paragraph(Vec<Span>),
    /// (縮排層數, 項目符號, 內容)
    Item(usize, String, Vec<Span>),
    Quote(Vec<Span>),
    Code(String),
    Table(Vec<Vec<Vec<Span>>>),
    Rule,
}

/// 只處理常見的語法；看不懂的當作一般文字，不會漏掉內容。
fn markdown(text: &str) -> Vec<Block> {
    fn flush(para: &mut String, out: &mut Vec<Block>) {
        if !para.trim().is_empty() {
            out.push(Block::Paragraph(inline(para.trim())));
        }
        para.clear();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out = vec![];
    let mut para = String::new();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        let l = raw.trim();
        i += 1;
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| l.starts_with(m)) {
            flush(&mut para, &mut out);
            let mut code = vec![];
            while i < lines.len() && !lines[i].trim_start().starts_with(mark) {
                code.push(clean(lines[i]));
                i += 1;
            }
            i += 1;
            out.push(Block::Code(code.join("\n")));
            continue;
        }
        if l.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        // 底線式標題
        if !para.trim().is_empty() && (l.chars().all(|c| c == '=') || (l.len() > 1 && l.chars().all(|c| c == '-'))) {
            let spans = inline(para.trim());
            para.clear();
            out.push(Block::Heading(if l.starts_with('=') { 1 } else { 2 }, spans));
            continue;
        }
        let hashes = l.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && l[hashes..].starts_with(' ') {
            flush(&mut para, &mut out);
            out.push(Block::Heading(hashes, inline(l[hashes..].trim().trim_end_matches('#').trim_end())));
            continue;
        }
        let tight: String = l.chars().filter(|c| !c.is_whitespace()).collect();
        if tight.len() >= 3 && ['-', '*', '_'].into_iter().any(|m| tight.chars().all(|c| c == m)) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            continue;
        }
        if l.starts_with('>') {
            flush(&mut para, &mut out);
            let mut q = String::new();
            join(&mut q, l.trim_start_matches(['>', ' ']));
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                join(&mut q, lines[i].trim_start().trim_start_matches(['>', ' ']));
                i += 1;
            }
            out.push(Block::Quote(inline(&q)));
            continue;
        }
        if l.contains('|') && lines.get(i).is_some_and(|n| is_table_rule(n)) {
            flush(&mut para, &mut out);
            let mut t = vec![cells(l)];
            i += 1;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                t.push(cells(lines[i].trim()));
                i += 1;
            }
            out.push(Block::Table(t));
            continue;
        }
        if let Some((mark, rest)) = bullet(l) {
            flush(&mut para, &mut out);
            let indent = raw.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>();
            let mut item = rest.to_owned();
            // 接續的縮排行屬於同一個項目
            while let Some(n) = lines.get(i) {
                let t = n.trim();
                if t.is_empty() || !n.starts_with([' ', '\t']) || bullet(t).is_some() || t.starts_with("```") {
                    break;
                }
                join(&mut item, t);
                i += 1;
            }
            out.push(Block::Item(indent / 2, mark, inline(&item)));
            continue;
        }
        join(&mut para, l);
    }
    flush(&mut para, &mut out);
    out
}

/// 接上換行後的下一段；中文字之間不補空白。
fn join(s: &mut String, next: &str) {
    let wide = |c: Option<char>| c.is_some_and(|c| c >= '\u{2e80}');
    if !s.is_empty() && !(wide(s.chars().next_back()) && wide(next.chars().next())) {
        s.push(' ');
    }
    s.push_str(next);
}

fn bullet(l: &str) -> Option<(String, &str)> {
    if let Some(r) = ["- ", "* ", "+ "].into_iter().find_map(|m| l.strip_prefix(m)) {
        return Some(("•".into(), r.trim_start()));
    }
    let n = l.bytes().take_while(u8::is_ascii_digit).count();
    let r = l.get(n..)?;
    let r = r.strip_prefix(". ").or_else(|| r.strip_prefix(") "))?;
    (1..=9).contains(&n).then(|| (format!("{}.", &l[..n]), r.trim_start()))
}

fn is_table_rule(l: &str) -> bool {
    let l = l.trim();
    l.contains('-') && l.contains('|') && l.chars().all(|c| matches!(c, '-' | '|' | ':' | ' '))
}

fn cells(l: &str) -> Vec<Vec<Span>> {
    let l = l.strip_prefix('|').unwrap_or(l);
    let l = l.strip_suffix('|').unwrap_or(l);
    l.split('|').map(|c| inline(c.trim())).collect()
}

/// 行內語法：粗體、斜體、程式碼、連結與圖片（只留文字）、HTML 標籤（略過）。
fn inline(s: &str) -> Vec<Span> {
    fn push(out: &mut Vec<Span>, buf: &mut String, bold: bool, italic: bool) {
        if !buf.is_empty() {
            out.push(Span { text: std::mem::take(buf), bold, italic, ..Span::default() });
        }
    }
    let mut out = vec![];
    let mut buf = String::new();
    let (mut bold, mut italic) = (false, false);
    let mut i = 0;
    while i < s.len() {
        let r = &s[i..];
        let c = r.chars().next().unwrap_or(' ');
        let before = s[..i].chars().next_back();
        match c {
            '\\' if r[1..].starts_with(|c: char| c.is_ascii_punctuation()) => {
                buf.push_str(&r[1..2]);
                i += 2;
                continue;
            }
            '`' => {
                let n = r.bytes().take_while(|&b| b == b'`').count();
                if let Some(e) = r[n..].find(&r[..n]) {
                    push(&mut out, &mut buf, bold, italic);
                    out.push(Span { text: r[n..n + e].trim().to_owned(), code: true, ..Span::default() });
                    i += n * 2 + e;
                    continue;
                }
            }
            '*' | '_' => {
                let n = r.chars().take_while(|&x| x == c).count().min(3);
                let after = r[n..].chars().next();
                let on = if n == 1 { italic } else { bold };
                // 開頭的標記後面、結尾的標記前面不能是空白；底線在英數字中間不算
                let edge = if on { before.is_some_and(|b| !b.is_whitespace()) } else { after.is_some_and(|a| !a.is_whitespace()) };
                let within = c == '_' && before.is_some_and(char::is_alphanumeric) && after.is_some_and(char::is_alphanumeric);
                if edge && !within {
                    push(&mut out, &mut buf, bold, italic);
                    bold ^= n >= 2;
                    italic ^= n != 2;
                    i += n;
                    continue;
                }
            }
            '[' | '!' if c == '[' || r[1..].starts_with('[') => {
                let start = if c == '!' { 2 } else { 1 };
                if let Some((label, used)) = link(&r[start..]) {
                    push(&mut out, &mut buf, bold, italic);
                    // 文字裡可能還有圖片或粗體
                    out.extend(inline(label).into_iter().map(|x| Span { link: c == '[', bold: x.bold || bold, ..x }));
                    i += start + used;
                    continue;
                }
            }
            '<' => {
                if let Some(e) = r.find('>') {
                    let t = &r[1..e];
                    if t.starts_with("http") {
                        push(&mut out, &mut buf, bold, italic);
                        out.push(Span { text: t.to_owned(), link: true, ..Span::default() });
                        i += e + 1;
                        continue;
                    }
                    if t.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!')) {
                        i += e + 1;
                        continue;
                    }
                }
            }
            _ => {}
        }
        buf.push(c);
        i += c.len_utf8();
    }
    push(&mut out, &mut buf, bold, italic);
    out
}

/// `文字](網址)` → (文字, 用掉的長度)
fn link(s: &str) -> Option<(&str, usize)> {
    let mut depth = 0;
    let end = s.char_indices().find_map(|(i, c)| match c {
        '[' => {
            depth += 1;
            None
        }
        ']' if depth == 0 => Some(i),
        ']' => {
            depth -= 1;
            None
        }
        _ => None,
    })?;
    let rest = s[end + 1..].strip_prefix('(')?;
    let mut depth = 0;
    let close = rest.char_indices().find_map(|(i, c)| match c {
        '(' => {
            depth += 1;
            None
        }
        ')' if depth == 0 => Some(i),
        ')' => {
            depth -= 1;
            None
        }
        _ => None,
    })?;
    Some((&s[..end], end + 2 + close + 1))
}

// ───────────── 圖片縮放（純計算）─────────────

/// 放進 `room` 的比例；小圖不放大。
fn fit(size: Vec2, room: Vec2) -> f32 {
    if size.x <= 0.0 || size.y <= 0.0 { 1.0 } else { (room.x / size.x).min(room.y / size.y).min(1.0) }
}

/// 以 `at`（相對於中心）為準縮放後的新位移，游標下的那一點不會動。
fn zoomed_pan(pan: Vec2, at: Vec2, old: f32, new: f32) -> Vec2 {
    at - (at - pan) * (new / old)
}

/// 圖比視窗大才能移動，而且不會移到邊緣露出來。
fn clamp_pan(pan: Vec2, shown: Vec2, room: Vec2) -> Vec2 {
    let m = ((shown - room) / 2.0).max(Vec2::ZERO);
    pan.clamp(-m, m)
}

// ───────────── 鍵盤 ─────────────

pub fn keys(ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
    let Some(p) = &mut st.preview else { return };
    let hit = |m: Modifiers, k: Key| {
        ctx.input_mut(|i| {
            let now = i.modifiers;
            let same = now.command == m.command && now.shift == m.shift && now.alt == m.alt;
            same && i.consume_key(m, k)
        })
    };
    let none = Modifiers::NONE;
    if hit(none, Key::Space) | hit(none, Key::Escape) {
        out.push(Action::ClosePreview);
    }
    if hit(none, Key::Enter) {
        out.push(Action::Open(vec![p.path.clone()]));
        out.push(Action::ClosePreview);
    }
    if hit(none, Key::F11) {
        p.full = !p.full;
    }
    if hit(Modifiers::COMMAND, Key::Num0) {
        p.font = FONT;
        if let Body::Picture(i) = &mut p.body {
            (i.zoom, i.pan) = (None, Vec2::ZERO);
        }
    }
    for (k, j) in [(Key::PageUp, Jump::Up), (Key::PageDown, Jump::Down), (Key::Home, Jump::Top), (Key::End, Jump::Bottom)] {
        if hit(none, k) {
            p.scroll.jump = Some(j);
        }
    }
}

// ───────────── 畫面 ─────────────

pub fn show(ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
    // 先拿出來，畫的時候才能同時使用 st 的其他部分
    let Some(mut p) = st.preview.take() else { return };
    p.poll(ctx, st);
    if ctx.input(|i| i.pointer.any_pressed()) {
        viewer::take_focus_back(st.hwnd);
    }

    let whole = ctx.content_rect();
    // 避開標題列與狀態列
    let room = Rect::from_min_max(
        whole.min + vec2(10.0, theme::TABBAR_H + 14.0),
        whole.max - vec2(10.0, theme::STATUS_H + 10.0),
    );
    let size = if p.full { room.size() } else { p.wanted(room.size(), ctx.pixels_per_point()) };
    if !p.full {
        p.size = size;
    }
    let rect = Rect::from_min_size((room.center() - size / 2.0).round(), size);

    egui::Area::new(Id::unique("quick_preview"))
        .order(Order::Middle)
        .fixed_pos(rect.min)
        .constrain(false)
        .fade_in(false)
        .sense(Sense::CLICK | Sense::DRAG)
        .show(ctx, |ui| {
            ui.set_clip_rect(whole);
            ui.allocate_rect(rect, Sense::hover());
            let color = Color32::from_black_alpha(if theme::is_light() { 60 } else { 140 });
            ui.painter().add(Shadow { offset: [0, 10], blur: 30, spread: 0, color }.as_shape(rect, 8.0));
            ui.painter().rect_filled(rect, 8.0, theme::c().menu);
            ui.painter().rect_stroke(rect, 8.0, Stroke::new(1.0, theme::c().menu_line), StrokeKind::Inside);
            let title = rect.with_max_y(rect.top() + TITLE_H);
            title_bar(ui, title, &mut p, st, out);
            let body = Rect::from_min_max(pos2(rect.left() + 1.0, title.bottom()), rect.max - vec2(1.0, 1.0));
            let mut inner = ui.new_child(UiBuilder::new().max_rect(body).id_salt(("body", p.serial)));
            inner.shrink_clip_rect(body);
            content_ui(&mut inner, body, &mut p, st);
        });
    st.preview = Some(p);
}

fn title_bar(ui: &mut Ui, r: Rect, p: &mut Preview, st: &mut AppState, out: &mut Vec<Action>) {
    ui.painter().hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, theme::c().menu_line));
    let mut x = r.right() - 6.0;
    let mut button = |glyph: &str, size: f32, tip: &str| {
        let b = Rect::from_min_size(pos2(x - 32.0, r.top() + 4.0), Vec2::splat(32.0));
        x -= 34.0;
        glyph_button(ui, b, glyph, size, tip).clicked()
    };
    if button(g::CLOSE, 10.0, tr!("關閉 (空白鍵)")) {
        out.push(Action::ClosePreview);
    }
    let (glyph, tip) = if p.full { (g::UNFULL, tr!("還原大小 (F11)")) } else { (g::FULL, tr!("放大 (F11)")) };
    if button(glyph, 13.0, tip) {
        p.full = !p.full;
    }
    if button(g::OPEN, 14.0, tr!("開啟 (Enter)")) {
        out.push(Action::Open(vec![p.path.clone()]));
        out.push(Action::ClosePreview);
    }

    let px = (16.0 * ui.ctx().pixels_per_point()).round() as u32;
    let is_dir = p.meta.as_ref().is_some_and(|m| m.is_dir);
    let modified = p.meta.as_ref().and_then(|m| m.modified);
    let icon = Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), Vec2::splat(16.0));
    let tex = st.icons.for_path(&p.path, is_dir, modified, px, false);
    paint_icon(ui, icon, tex, if is_dir { g::FOLDER } else { g::FILE }, 1.0);
    let left = r.left() + 36.0;
    let end = x - 6.0;
    let info = p.info();
    let info_w = if info.is_empty() { 0.0 } else { width(ui, &info, theme::body()) + 14.0 };
    // 空間不夠時檔名優先
    let info_w = if end - left - info_w < 120.0 { 0.0 } else { info_w };
    let name = Rect::from_min_max(pos2(left, r.top()), pos2(end - info_w, r.bottom()));
    let w = text_clipped(ui, name, Align2::LEFT_CENTER, &places::display_name(&p.path), theme::bold(13.0), theme::c().text);
    if info_w > 0.0 {
        let at = pos2(left + w + 14.0, r.center().y);
        ui.painter().text(at, Align2::LEFT_CENTER, info, theme::body(), theme::c().text_dim);
    }
}

fn width(ui: &Ui, s: &str, f: FontId) -> f32 {
    ui.painter().layout_no_wrap(s.to_owned(), f, theme::c().text).size().x
}

fn glyph_button(ui: &Ui, r: Rect, glyph: &str, size: f32, tip: &str) -> Response {
    let resp = ui.interact(r, ui.scope_id().with(("button", tip)), Sense::click());
    if resp.hovered() {
        let a = if resp.is_pointer_button_down_on() { 10 } else { 16 };
        ui.painter().rect_filled(r, 4.0, theme::overlay(a));
    }
    ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, theme::glyph(size), theme::c().text);
    if Popup::is_any_open(ui.ctx()) { resp } else { resp.on_hover_text(tip) }
}

fn content_ui(ui: &mut Ui, r: Rect, p: &mut Preview, st: &mut AppState) {
    let mut turn_into = None;
    match &mut p.body {
        Body::Empty => {
            if p.loading.as_ref().is_some_and(|l| l.since.elapsed() > PATIENCE) {
                message(ui, r, tr!("正在載入…"));
            }
        }
        Body::Picture(i) => image_ui(ui, r, i),
        Body::Text(t) => text_ui(ui, r, t, &mut p.font, &mut p.scroll),
        Body::Markdown(b) => markdown_ui(ui, r, b, &mut p.font, &mut p.scroll),
        Body::Table(t) => table_ui(ui, r, t, &mut p.font, &mut p.scroll),
        Body::Archive(v) => archive_ui(ui, r, v, st, &mut p.scroll),
        Body::Folder(t) => {
            let state = match t {
                Some(t) => SizeState::Ready(*t),
                None => {
                    if p.sizes.as_ref().is_none_or(|w| w.path() != p.path) {
                        p.sizes = Some(st.sizes.watch(&p.path));
                    }
                    p.sizes.as_ref().map_or(SizeState::Waiting, scan::Watch::state)
                }
            };
            let size = |s: String| (tr!("大小").to_owned(), s);
            let lines = match state {
                SizeState::Ready(t) => {
                    vec![size(format_size(t.bytes)), (tr!("包含").to_owned(), trf!("{} 個檔案，{} 個資料夾", t.files, t.dirs))]
                }
                // 大資料夾在機械硬碟上可能要算好幾分鐘，邊算邊顯示數到哪裡
                SizeState::Counting(t) if t.files + t.dirs > 0 => vec![
                    size(trf!("{}（還在計算）", format_size(t.bytes))),
                    (tr!("包含").to_owned(), trf!("目前找到 {} 個檔案，{} 個資料夾", t.files, t.dirs)),
                ],
                SizeState::Counting(_) | SizeState::Waiting => vec![size(tr!("正在計算…").to_owned())],
                SizeState::Held => vec![size(tr!("省電中，不計算資料夾大小").to_owned())],
                SizeState::Link => vec![size(tr!("這是捷徑連結，不計算大小").to_owned())],
                SizeState::Skipped => vec![],
            };
            if matches!(state, SizeState::Counting(_) | SizeState::Waiting) {
                ui.ctx().request_repaint_after(Duration::from_millis(250));
            }
            card(ui, r, &p.path, p.meta.as_ref(), lines, None, st);
        }
        Body::Card(note) => {
            let lines = p.meta.as_ref().map(|m| (tr!("大小").to_owned(), format_size(m.size))).into_iter().collect();
            card(ui, r, &p.path, p.meta.as_ref(), lines, note.as_deref(), st);
        }
        Body::Internet => {
            message(ui, r.translate(vec2(0.0, -24.0)), tr!("這份文件來自網際網路，為了安全不會自動預覽。\n如果您信任來源，可以按下面的按鈕繼續。"));
            let b = Rect::from_center_size(pos2(r.center().x, r.center().y + 44.0), vec2(112.0, 32.0));
            let resp = ui.interact(b, ui.scope_id().with("allow"), Sense::click());
            let fill = if resp.hovered() { theme::c().pill_hover } else { theme::c().pill };
            ui.painter().rect_filled(b, 4.0, fill);
            ui.painter().rect_stroke(b, 4.0, Stroke::new(1.0, theme::c().line), StrokeKind::Inside);
            ui.painter().text(b.center(), Align2::CENTER_CENTER, tr!("仍要預覽"), theme::body(), theme::c().text);
            if resp.clicked() {
                turn_into = Some(Data::Document);
            }
        }
        Body::Message(m) => message(ui, r, m),
        Body::Native { viewer, kind, seeking } => {
            if viewer.status().phase == Phase::Failed {
                turn_into = Some(Data::Card(Some(match kind {
                    Kind::Media => tr!("無法播放這個檔案。系統可能沒有安裝對應的解碼器。").into(),
                    Kind::Document => tr!("無法預覽這份文件，請直接開啟。").into(),
                })));
            } else {
                native_ui(ui, r, viewer, *kind, seeking, &p.path, st);
            }
        }
    }
    if let Some(d) = turn_into {
        p.body = p.build(ui.ctx(), st, d);
        ui.ctx().request_repaint();
    }
}

fn message(ui: &Ui, r: Rect, text: &str) {
    let mut job = LayoutJob::simple(text.to_owned(), theme::body(), theme::c().text_dim, (r.width() - 48.0).max(80.0));
    job.halign = egui::Align::Center;
    let galley = ui.painter().layout_job(job);
    let y = r.center().y - galley.size().y / 2.0;
    ui.painter().galley(pos2(r.center().x, y), galley, theme::c().text_dim);
}

/// 左邊大圖示、右邊基本資料。
fn card(
    ui: &Ui,
    r: Rect,
    path: &Path,
    meta: Option<&Meta>,
    lines: Vec<(String, String)>,
    note: Option<&str>,
    st: &mut AppState,
) {
    let is_dir = meta.is_some_and(|m| m.is_dir);
    let side = (r.width() * 0.32).min(r.height() - 48.0).clamp(48.0, 256.0);
    let icon = Rect::from_center_size(pos2(r.left() + 24.0 + side / 2.0, r.center().y), Vec2::splat(side));
    let file = meta.map_or(path, |m| m.file.as_path());
    let px = (256.0 * ui.ctx().pixels_per_point()).round() as u32;
    let tex = st.icons.for_path(file, is_dir, meta.and_then(|m| m.modified), px, true);
    paint_icon(ui, icon, tex, if is_dir { g::FOLDER } else { g::FILE }, 1.0);

    let mut all: Vec<(String, String)> = vec![];
    if let Some(m) = meta {
        all.push((tr!("類型").into(), m.type_name.clone()));
        all.extend(lines);
        all.extend(m.modified.map(|t| (tr!("修改日期").into(), format_date(t))));
        all.extend(m.created.map(|t| (tr!("建立日期").into(), format_date(t))));
    }
    let x = icon.right() + 24.0;
    let w = (r.right() - 20.0 - x).max(60.0);
    let wrap = |s: &str, f: FontId, c: Color32| ui.painter().layout(s.to_owned(), f, c, w);
    let name = {
        let mut j = LayoutJob::simple(places::display_name(path), theme::bold(15.0), theme::c().text, w);
        j.wrap = TextWrapping { max_width: w, max_rows: 3, break_anywhere: true, ..Default::default() };
        ui.painter().layout_job(j)
    };
    let note = note.map(|n| wrap(n, theme::body(), theme::c().text_dim));
    const ROW: f32 = 22.0;
    let h = name.size().y + 12.0 + all.len() as f32 * ROW + note.as_ref().map_or(0.0, |n| n.size().y + 10.0);
    let mut y = (r.center().y - h / 2.0).max(r.top() + 12.0);
    let name_h = name.size().y;
    ui.painter().galley(pos2(x, y), name, theme::c().text);
    y += name_h + 12.0;
    for (k, v) in &all {
        let line = Rect::from_min_size(pos2(x, y), vec2(w, ROW));
        text_clipped(ui, line.with_max_x(x + 64.0), Align2::LEFT_CENTER, k, theme::body(), theme::c().text_dim);
        text_clipped(ui, line.with_min_x(x + 68.0), Align2::LEFT_CENTER, v, theme::body(), theme::c().text);
        y += ROW;
    }
    if let Some(n) = note {
        ui.painter().galley(pos2(x, y + 10.0), n, theme::c().text_dim);
    }
}

// ───────────── 圖片 ─────────────

fn image_ui(ui: &mut Ui, r: Rect, i: &mut Image) {
    let ctx = ui.ctx().clone();
    if !i.frames.is_empty() {
        let now = ctx.input(|i| i.time);
        if now >= i.next {
            i.now = (i.now + 1) % i.frames.len();
            let (img, secs) = &i.frames[i.now];
            i.tex.set(img.clone(), texture_options());
            i.next = now + secs;
        }
        ctx.request_repaint_after_secs((i.next - now).max(0.0) as f32);
    }

    let natural = i.size / ctx.pixels_per_point();
    let fitted = fit(natural, r.size());
    let old = i.zoom.unwrap_or(fitted);
    let resp = ui.interact(r, ui.scope_id().with("image"), Sense::click_and_drag());
    let mut scale = old;
    let at = resp.hover_pos().map(|p| p - r.center());
    if let Some(at) = at {
        let k = ctx.input(|i| i.zoom_delta() * (i.smooth_scroll_delta().y * 0.004).exp());
        if k != 1.0 {
            scale = (old * k).clamp(fitted.min(0.05), 32.0);
            i.pan = zoomed_pan(i.pan, at, old, scale);
        }
        if resp.double_clicked() {
            // 小圖本來就是 100%，這時改成放大到填滿
            let full = (r.width() / natural.x).min(r.height() / natural.y);
            let other = if fitted < 1.0 { 1.0 } else { full.max(1.0) };
            scale = if (old - fitted).abs() < 0.001 { other } else { fitted };
            i.pan = zoomed_pan(i.pan, at, old, scale);
        }
    }
    if resp.dragged() {
        i.pan += resp.drag_delta();
    }
    i.zoom = ((scale - fitted).abs() > 0.001).then_some(scale);
    let shown = natural * scale;
    i.pan = clamp_pan(i.pan, shown, r.size());
    if shown.x > r.width() + 1.0 || shown.y > r.height() + 1.0 {
        ctx_cursor(&resp);
    }
    let at = Rect::from_center_size(r.center() + i.pan, shown);
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    ui.painter().image(i.tex.id(), at, uv, Color32::WHITE);
    if i.zoom.is_some() {
        // 100% = 一個影像像素對一個螢幕像素
        let text = format!("{:.0}%", scale * 100.0);
        let g = ui.painter().layout_no_wrap(text, theme::body(), Color32::WHITE);
        let b = Rect::from_center_size(pos2(r.center().x, r.bottom() - 24.0), g.size() + vec2(16.0, 8.0));
        ui.painter().rect_filled(b, 4.0, Color32::from_black_alpha(170));
        ui.painter().galley(b.min + vec2(8.0, 4.0), g, Color32::WHITE);
    }
}

fn ctx_cursor(resp: &Response) {
    if resp.dragged() {
        resp.ctx.set_cursor_icon(CursorIcon::Grabbing);
    } else if resp.hovered() {
        resp.ctx.set_cursor_icon(CursorIcon::Grab);
    }
}

// ───────────── 捲動內容 ─────────────

/// 共用的捲動區；處理 PageUp／PageDown／Home／End。
fn scrolled(ui: &mut Ui, r: Rect, both: bool, s: &mut Scroll, add: impl FnOnce(&mut Ui, Rect)) {
    let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt("scroll"));
    style_scrollbar(&mut child);
    let mut area = ScrollArea::new([both, true]).auto_shrink(false).content_margin(0.0);
    if let Some(j) = s.jump.take() {
        // 換頁時留一點重疊，才接得上剛才讀到的地方
        let step = (s.page - 32.0).max(32.0);
        let to = match j {
            Jump::Up => s.at - step,
            Jump::Down => s.at + step,
            Jump::Top => 0.0,
            Jump::Bottom => s.max,
        };
        area = area.vertical_scroll_offset(to.clamp(0.0, s.max));
    }
    let o = area.show_viewport(&mut child, add);
    s.at = o.state.clamped_offset().y;
    s.page = o.inner_rect.height();
    s.max = (o.content_size.y - o.inner_rect.height()).max(0.0);
}

/// Ctrl+滾輪改變字級。
fn zoom_font(ui: &Ui, r: Rect, font: &mut f32) {
    if ui.rect_contains_pointer(r) {
        let k = ui.input(|i| i.zoom_delta());
        *font = (*font * k).clamp(7.0, 40.0);
    }
}

fn glyph_w(ui: &Ui, f: &FontId) -> f32 {
    ui.fonts_mut(|x| x.glyph_width(f, '0'))
}

/// 目前看得到的列
fn visible(view: Rect, row_h: f32, n: usize) -> Range<usize> {
    let a = (view.top() / row_h).floor().max(0.0) as usize;
    let b = (view.bottom() / row_h).ceil().max(0.0) as usize;
    a.min(n)..b.min(n)
}

fn text_ui(ui: &mut Ui, r: Rect, t: &TextDoc, size: &mut f32, s: &mut Scroll) {
    zoom_font(ui, r, size);
    let font = FontId::monospace(*size);
    let cw = glyph_w(ui, &font);
    let row_h = (*size * 1.45).round();
    let digits = t.lines.len().to_string().len().max(2);
    let gutter = cw * digits as f32 + 28.0;
    const PAD: f32 = 8.0;
    scrolled(ui, r, true, s, |ui, view| {
        let origin = ui.min_rect().min;
        ui.set_min_size(vec2(gutter + cw * (t.widest as f32 + 4.0), t.lines.len() as f32 * row_h + PAD * 2.0));
        let left = ui.clip_rect().left().max(r.left());
        let rows = visible(view.translate(vec2(0.0, -PAD)), row_h, t.lines.len());
        for k in rows.clone() {
            let mut inside = t.inside[k];
            let job = highlighted(&t.lines[k], &tokens(&t.lines[k], &t.lang, &mut inside), &font);
            let g = ui.painter().layout_job(job);
            let y = origin.y + PAD + (k as f32 + 0.5) * row_h - g.size().y / 2.0;
            ui.painter().galley(pos2(origin.x + gutter, y), g, theme::c().text);
        }
        // 行號固定在左邊，不跟著水平捲動
        let bar = Rect::from_min_max(pos2(left, r.top()), pos2(left + gutter - 10.0, r.bottom()));
        ui.painter().rect_filled(bar, 0.0, theme::c().menu);
        for k in rows {
            let y = origin.y + PAD + (k as f32 + 0.5) * row_h;
            let at = pos2(left + gutter - 18.0, y);
            ui.painter().text(at, Align2::RIGHT_CENTER, k + 1, font.clone(), theme::c().text_disabled);
        }
    });
}

fn highlighted(l: &str, marks: &[(Range<usize>, Token)], font: &FontId) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let plain = theme::c().text;
    let mut at = 0;
    for (r, t) in marks {
        if r.start > at {
            job.append(&l[at..r.start], 0.0, TextFormat::simple(font.clone(), plain));
        }
        job.append(&l[r.clone()], 0.0, TextFormat::simple(font.clone(), token_color(*t)));
        at = r.end;
    }
    if at < l.len() || l.is_empty() {
        job.append(&l[at..], 0.0, TextFormat::simple(font.clone(), plain));
    }
    job
}

fn table_ui(ui: &mut Ui, r: Rect, t: &Table, size: &mut f32, s: &mut Scroll) {
    zoom_font(ui, r, size);
    let font = FontId::proportional(*size);
    let cw = glyph_w(ui, &font);
    let row_h = (*size * 1.9).round();
    let widths: Vec<f32> = t.widths.iter().map(|&w| w as f32 * cw + 20.0).collect();
    let Some((head, rest)) = t.rows.split_first() else {
        message(ui, r, tr!("這個表格沒有內容。"));
        return;
    };
    scrolled(ui, r, true, s, |ui, view| {
        let origin = ui.min_rect().min;
        let w: f32 = widths.iter().sum();
        ui.set_min_size(vec2(w, t.rows.len() as f32 * row_h));
        let clip = ui.clip_rect();
        let line = |row: &[String], y: f32, font: &FontId| {
            let mut x = origin.x;
            for (c, w) in widths.iter().enumerate() {
                if x < clip.right() && x + w > clip.left() {
                    let cell = Rect::from_min_size(pos2(x + 10.0, y), vec2(w - 16.0, row_h));
                    if let Some(v) = row.get(c).filter(|v| !v.is_empty()) {
                        text_clipped(ui, cell, Align2::LEFT_CENTER, v, font.clone(), theme::c().text);
                    }
                    ui.painter().vline(x + w - 0.5, y..=y + row_h, Stroke::new(1.0, theme::c().menu_line));
                }
                x += w;
            }
            ui.painter().hline(origin.x..=x, y + row_h - 0.5, Stroke::new(1.0, theme::c().menu_line));
        };
        for k in visible(view.translate(vec2(0.0, -row_h)), row_h, rest.len()) {
            line(&rest[k], origin.y + (k + 1) as f32 * row_h, &font);
        }
        // 標題列固定在最上面
        let top = origin.y + view.top().max(0.0);
        ui.painter().rect_filled(Rect::from_x_y_ranges(clip.x_range(), top..=top + row_h), 0.0, theme::c().menu_active);
        line(head, top, &theme::bold(*size));
    });
}

fn archive_ui(ui: &mut Ui, r: Rect, v: &[Row], st: &mut AppState, s: &mut Scroll) {
    if v.is_empty() {
        message(ui, r, tr!("這個壓縮檔是空的。"));
        return;
    }
    const ROW_H: f32 = 26.0;
    const PAD: f32 = 6.0;
    let px = (16.0 * ui.ctx().pixels_per_point()).round() as u32;
    scrolled(ui, r, false, s, |ui, view| {
        let origin = ui.min_rect().min;
        ui.set_min_size(vec2(r.width(), v.len() as f32 * ROW_H + PAD * 2.0));
        for k in visible(view.translate(vec2(0.0, -PAD)), ROW_H, v.len()) {
            let row = &v[k];
            let y = origin.y + PAD + k as f32 * ROW_H;
            let x = r.left() + 16.0 + (row.depth as f32 * 20.0).min(r.width() / 2.0);
            let key = match row.size {
                None => IconKey::Folder,
                Some(_) => IconKey::Ext(Path::new(&row.name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()),
            };
            let icon = Rect::from_min_size(pos2(x, y + 5.0), Vec2::splat(16.0));
            let tex = st.icons.get(&key, px);
            paint_icon(ui, icon, tex, if row.size.is_none() { g::FOLDER } else { g::FILE }, 1.0);
            let name = Rect::from_min_max(pos2(x + 24.0, y), pos2(r.right() - 120.0, y + ROW_H));
            text_clipped(ui, name, Align2::LEFT_CENTER, &row.name, theme::body(), theme::c().text);
            if let Some(n) = row.size {
                let at = pos2(r.right() - 20.0, y + ROW_H / 2.0);
                ui.painter().text(at, Align2::RIGHT_CENTER, format_size(n), theme::body(), theme::c().text_dim);
            }
        }
    });
}

// ───────────── Markdown 畫面 ─────────────

fn spans_job(spans: &[Span], size: f32, strong: bool, color: Color32, w: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = w;
    for s in spans {
        let font = if s.code {
            FontId::monospace(size * 0.94)
        } else if s.bold || strong {
            theme::bold(size)
        } else {
            FontId::proportional(size)
        };
        let mut f = TextFormat::simple(font, if s.link { theme::c().accent } else { color });
        f.italics = s.italic;
        f.line_height = Some((size * 1.55).round());
        if s.code {
            f.background = theme::overlay(18);
        }
        job.append(&s.text, 0.0, f);
    }
    job
}

fn markdown_ui(ui: &mut Ui, r: Rect, blocks: &[Block], size: &mut f32, s: &mut Scroll) {
    zoom_font(ui, r, size);
    let base = *size + 1.0;
    // 內文太寬不好讀，限制行長並置中
    let w = (r.width() - 64.0).min(base * 58.0).max(120.0);
    let x = r.center().x - w / 2.0;
    scrolled(ui, r, false, s, |ui, _| {
        let top = ui.min_rect().top();
        let clip = ui.clip_rect();
        let mut y = top + 20.0;
        let (text, dim) = (theme::c().text, theme::c().text_dim);
        let put = |job: LayoutJob, at: Pos2| -> f32 {
            let g = ui.painter().layout_job(job);
            let h = g.size().y;
            if at.y < clip.bottom() && at.y + h > clip.top() {
                ui.painter().galley(at, g, text);
            }
            h
        };
        for (n, b) in blocks.iter().enumerate() {
            match b {
                Block::Heading(level, t) => {
                    let k = [1.9, 1.5, 1.25, 1.1, 1.0, 0.95][level.clamp(&1, &6) - 1];
                    y += if n == 0 { 0.0 } else { base * 0.8 };
                    y += put(spans_job(t, base * k, true, text, w), pos2(x, y));
                    if *level <= 2 {
                        y += 4.0;
                        ui.painter().hline(x..=x + w, y, Stroke::new(1.0, theme::c().menu_line));
                    }
                    y += base * 0.6;
                }
                Block::Paragraph(t) => y += put(spans_job(t, base, false, text, w), pos2(x, y)) + base * 0.7,
                Block::Item(depth, mark, t) => {
                    let left = (*depth as f32 * 20.0).min(w / 2.0);
                    let m = [Span { text: mark.clone(), ..Span::default() }];
                    put(spans_job(&m, base, false, dim, 60.0), pos2(x + left + 6.0, y));
                    y += put(spans_job(t, base, false, text, w - left - 28.0), pos2(x + left + 28.0, y)) + base * 0.25;
                    if !matches!(blocks.get(n + 1), Some(Block::Item(..))) {
                        y += base * 0.5;
                    }
                }
                Block::Quote(t) => {
                    let h = put(spans_job(t, base, false, dim, w - 18.0), pos2(x + 18.0, y));
                    ui.painter().rect_filled(Rect::from_min_size(pos2(x + 2.0, y), vec2(3.0, h)), 1.0, theme::c().scrollbar);
                    y += h + base * 0.7;
                }
                Block::Code(t) => {
                    let mono = FontId::monospace(base * 0.94);
                    // 程式碼不換行，太長的行直接裁掉
                    let g = ui.painter().layout_no_wrap(t.clone(), mono, text);
                    let area = Rect::from_min_size(pos2(x, y), vec2(w, g.size().y + 20.0));
                    ui.painter().rect_filled(area, 6.0, theme::overlay(12));
                    let inner = area.shrink(10.0);
                    ui.painter().with_clip_rect(inner.intersect(clip)).galley(inner.min, g, text);
                    y = area.bottom() + base * 0.7;
                }
                Block::Table(rows) => {
                    let cols = rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
                    let cw = w / cols as f32;
                    for (k, row) in rows.iter().enumerate() {
                        let mut h = base * 1.55;
                        for (c, cell) in row.iter().enumerate() {
                            let job = spans_job(cell, base * 0.95, k == 0, text, (cw - 16.0).max(20.0));
                            h = h.max(put(job, pos2(x + c as f32 * cw + 8.0, y + 5.0)));
                        }
                        y += h + 10.0;
                        ui.painter().hline(x..=x + w, y, Stroke::new(1.0, theme::c().menu_line));
                    }
                    y += base * 0.7;
                }
                Block::Rule => {
                    ui.painter().hline(x..=x + w, y + 4.0, Stroke::new(1.0, theme::c().menu_line));
                    y += base * 1.2;
                }
            }
        }
        ui.set_min_size(vec2(r.width(), y - top + 20.0));
    });
}

// ───────────── 影音與文件 ─────────────

fn native_ui(ui: &mut Ui, r: Rect, v: &mut Viewer, kind: Kind, seeking: &mut Option<f64>, path: &Path, st: &mut AppState) {
    let ctx = ui.ctx().clone();
    let s = v.status();
    let media = kind == Kind::Media;
    let area = if media { r.with_max_y(r.bottom() - CONTROLS_H) } else { r };

    // 子視窗永遠蓋在最上面，有其他東西要顯示時只好先藏起來
    let covered = st.context_menu.is_some()
        || st.tool.is_some()
        || Popup::is_any_open(&ctx)
        || DragAndDrop::has_any_payload(&ctx);
    // 文件要先有位置才會開始載入；影片則等確定有畫面再顯示
    let show = !covered && (!media || (s.phase == Phase::Ready && s.video));
    // 下緣的圓角留給面板自己畫
    let inner = if media { area } else { area.with_max_y(area.bottom() - 6.0) };
    let ppp = ctx.pixels_per_point();
    let px = |x: f32| (x * ppp).round() as i32;
    let place = [px(inner.left()), px(inner.top()), px(inner.width()), px(inner.height())];
    v.place((show && place[2] > 0 && place[3] > 0).then_some(place));

    if s.phase == Phase::Loading {
        message(ui, area, tr!("正在載入…"));
    } else if media && !s.video {
        let side = (area.height() - 40.0).clamp(48.0, 160.0);
        let at = Rect::from_center_size(area.center(), Vec2::splat(side));
        let tex = st.icons.for_path(path, false, None, (side * ppp).round() as u32, true);
        paint_icon(ui, at, tex, g::MUSIC, 1.0);
    }
    if media {
        controls(ui, r.with_min_y(r.bottom() - CONTROLS_H), v, s, seeking, st);
    }
}

fn controls(ui: &mut Ui, r: Rect, v: &Viewer, s: viewer::Status, seeking: &mut Option<f64>, st: &mut AppState) {
    let cy = r.center().y;
    let b = Rect::from_center_size(pos2(r.left() + 26.0, cy), Vec2::splat(34.0));
    let (glyph, tip) = if s.playing { (g::PAUSE, tr!("暫停")) } else { (g::PLAY, tr!("播放")) };
    if glyph_button(ui, b, glyph, 16.0, tip).clicked() {
        v.play(!s.playing);
    }
    let vol = Rect::from_min_max(pos2(r.right() - 88.0, r.top()), pos2(r.right() - 16.0, r.bottom()));
    let at = pos2(vol.left() - 16.0, cy);
    ui.painter().text(at, Align2::CENTER_CENTER, g::VOLUME, theme::glyph(14.0), theme::c().text_dim);
    let (resp, to) = slider(ui, vol, "volume", st.settings.volume);
    if let Some(x) = to {
        st.settings.volume = (x * 100.0).round() / 100.0;
        v.volume(st.settings.volume);
    }
    resp.on_hover_text(trf!("音量 {}%", format!("{:.0}", st.settings.volume * 100.0)));

    let now = seeking.unwrap_or(s.at);
    let time = format!("{} / {}", clock(now), clock(s.length));
    let tw = width(ui, &time, theme::body());
    let tx = at.x - 18.0;
    ui.painter().text(pos2(tx, cy), Align2::RIGHT_CENTER, time, theme::body(), theme::c().text_dim);
    let bar = Rect::from_min_max(pos2(b.right() + 10.0, r.top()), pos2(tx - tw - 14.0, r.bottom()));
    if bar.width() > 20.0 && s.length > 0.0 {
        let (resp, to) = slider(ui, bar, "seek", (now / s.length) as f32);
        if let Some(x) = to {
            *seeking = Some(x as f64 * s.length);
        }
        // 放開才跳過去；拖曳途中一直跳，影片會來不及解碼
        if !resp.is_pointer_button_down_on()
            && let Some(t) = seeking.take()
        {
            v.seek(t);
        }
    }
}

/// 細長的滑桿；回傳新的值（0–1）。
fn slider(ui: &Ui, r: Rect, name: &str, value: f32) -> (Response, Option<f32>) {
    let resp = ui.interact(r, ui.scope_id().with(name), Sense::click_and_drag());
    let line = r.shrink2(vec2(6.0, 0.0));
    let down = resp.is_pointer_button_down_on() || resp.clicked();
    let to = resp
        .interact_pointer_pos()
        .filter(|_| down)
        .map(|p| ((p.x - line.left()) / line.width().max(1.0)).clamp(0.0, 1.0));
    let x = line.left() + line.width() * to.unwrap_or(value).clamp(0.0, 1.0);
    let cy = r.center().y;
    let track = Rect::from_min_max(pos2(line.left(), cy - 2.0), pos2(line.right(), cy + 2.0));
    ui.painter().rect_filled(track, 2.0, theme::c().drive_track);
    ui.painter().rect_filled(track.with_max_x(x), 2.0, theme::c().accent);
    let big = resp.hovered() || down;
    ui.painter().circle_filled(pos2(x, cy), if big { 7.0 } else { 5.5 }, theme::c().accent);
    (resp, to)
}

fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(s: &[Span]) -> String {
        s.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn markdown_blocks() {
        let b = markdown(
            "標題\n===\n\n第一行\n第二行 end\nnext\n\n## 小節 ##\n- 甲\n  接續\n  - 乙\n3) 丙\n\n> 引\n> 用\n\n```rs\nfn a() {}\n\n  b\n```\n|a|b|\n|---|:-:|\n|1|**2**|\n\n---\n尾",
        );
        assert_eq!(b[0], Block::Heading(1, inline("標題")));
        assert_eq!(b[1], Block::Paragraph(inline("第一行第二行 end next")));
        assert_eq!(b[2], Block::Heading(2, inline("小節")));
        assert_eq!(b[3], Block::Item(0, "•".into(), inline("甲接續")));
        assert_eq!(b[4], Block::Item(1, "•".into(), inline("乙")));
        assert_eq!(b[5], Block::Item(0, "3.".into(), inline("丙")));
        assert_eq!(b[6], Block::Quote(inline("引用")));
        assert_eq!(b[7], Block::Code("fn a() {}\n\n  b".into()));
        let Block::Table(t) = &b[8] else { panic!("{:?}", b[8]) };
        assert_eq!((t.len(), t[0].len()), (2, 2));
        assert!(t[1][1][0].bold);
        assert_eq!(b[9], Block::Rule);
        assert_eq!(b[10], Block::Paragraph(inline("尾")));
        assert!(markdown("```\n沒有結尾").len() == 1);
    }

    #[test]
    fn markdown_inline() {
        let s = inline("a **粗** *斜* `x*y` [連結](http://a/(b)) ![圖](c.png) <br> snake_case_name 2 * 3 \\*");
        assert_eq!(plain(&s), "a 粗 斜 x*y 連結 圖  snake_case_name 2 * 3 *");
        assert!(s.iter().any(|s| s.bold && s.text == "粗"));
        assert!(s.iter().any(|s| s.italic && s.text == "斜"));
        assert!(s.iter().any(|s| s.code && s.text == "x*y"));
        assert!(s.iter().any(|s| s.link && s.text == "連結"));
        // 徽章：連結裡面包著圖片
        assert_eq!(plain(&inline("[![徽章](a.svg)](http://b)")), "徽章");
        // 不完整的語法照原樣顯示
        for t in ["[a", "`b", "a < b", "[x] y", "\\", "!"] {
            assert_eq!(plain(&inline(t)), t);
        }
    }

    #[test]
    fn csv_quotes() {
        let v = csv("a,\"b,\"\"c\"\"\nd\",\r\n1,2,3", ',', 100);
        assert_eq!(v, [vec!["a", "b,\"c\" d", ""], vec!["1", "2", "3"]]);
        assert_eq!(csv("a\nb\nc\n", ',', 2).len(), 2);
        let t = Table::new("x;y\n一二三四五;2", None, false);
        assert_eq!(t.widths, [10, 4]);
        assert_eq!(Table::new("", None, false).widths.len(), 0);
        assert_eq!(Table::new("單欄\n1", None, false).widths.len(), 1);
    }

    #[test]
    fn highlighting() {
        let rs = language("rs", "");
        let doc = TextDoc::new("let a = 12; // 註\n/* 開\n中 */ fn 'x\n\"//\" b", rs, false);
        assert_eq!(doc.inside, [false, false, true, false]);
        let t = |l: &str, inside: bool| {
            let mut i = inside;
            tokens(l, &rs, &mut i).into_iter().map(|(r, t)| (l[r].to_owned(), t)).collect::<Vec<_>>()
        };
        assert_eq!(
            t("let a = 12; // 註", false),
            [("let".into(), Token::Keyword), ("12".into(), Token::Number), ("// 註".into(), Token::Comment)]
        );
        assert_eq!(t("中 */ fn 'x", true), [("中 */".into(), Token::Comment), ("fn".into(), Token::Keyword)]);
        assert_eq!(t(r#""//\"" b"#, false), [(r#""//\"""#.into(), Token::Text)]);
        // 色碼與網址裡的符號不是註解
        let mut i = false;
        assert!(tokens("a#b http://c", &language("yaml", ""), &mut i).is_empty());
        assert!(tokens("don't 12", &Lang::default(), &mut i).is_empty());
        assert_eq!(clean("a\tb\u{7}"), "a   b");
    }

    #[test]
    fn zooming() {
        assert_eq!(fit(vec2(2000.0, 500.0), vec2(1000.0, 1000.0)), 0.5);
        assert_eq!(fit(vec2(10.0, 10.0), vec2(1000.0, 1000.0)), 1.0);
        // 游標下的影像點在縮放前後位置相同
        let (pan, at) = (vec2(5.0, -3.0), vec2(40.0, 20.0));
        let new = zoomed_pan(pan, at, 0.5, 2.0);
        assert!(((at - pan) / 0.5 - (at - new) / 2.0).length() < 1e-3);
        assert_eq!(clamp_pan(vec2(500.0, 500.0), vec2(300.0, 50.0), vec2(100.0, 100.0)), vec2(100.0, 0.0));
    }

    #[test]
    fn archive_rows() {
        let v = rows(vec![("b.txt".into(), 1, false), ("a\\c\\x".into(), 2, false), ("a".into(), 0, true), ("A\\y".into(), 3, false)]);
        let s: Vec<_> = v.iter().map(|r| (r.depth, r.name.as_str(), r.size)).collect();
        assert_eq!(s, [(0, "a", None), (1, "c", None), (2, "x", Some(2)), (1, "y", Some(3)), (0, "b.txt", Some(1))]);
    }

    #[test]
    fn sniffing() {
        assert!(looks_like_text("設定 = 1\r\n".as_bytes(), false));
        assert!(!looks_like_text(b"MZ\x90\0\x03\0", true));
        assert!(!looks_like_text(&[1, 2, 3, 0, 5, 9, 200, 7], false));
        assert_eq!(clock(3725.0), "1:02:05");
        assert_eq!(clock(65.9), "1:05");
    }

    #[test]
    fn replaced_loads_give_way() {
        let never = || false;
        let a = LoadTurn::wait(&never).unwrap();
        let b = LoadTurn::wait(&never).unwrap();
        // 兩個都在讀：第三個要等，等的時候被換掉就不讀了
        let gone = Arc::new(AtomicBool::new(false));
        let g = gone.clone();
        let third = std::thread::spawn(move || LoadTurn::wait(&|| g.load(Ordering::Relaxed)).is_some());
        std::thread::sleep(Duration::from_millis(150));
        assert!(!third.is_finished(), "沒有空位要等");
        gone.store(true, Ordering::Relaxed);
        assert!(!third.join().unwrap());
        drop(a);
        let c = LoadTurn::wait(&never);
        assert!(c.is_some(), "讀完一個就空出位子");
        drop((b, c));
    }

    /// 真的讀檔、再用沒有視窗的 egui 畫出來，確認每種內容都不會出錯。
    #[test]
    fn load_and_draw() {
        let dir = std::env::temp_dir().join(format!("explorer-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, b: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, b).unwrap();
            load(&p, 4096, &|| false).data
        };
        // 2x1，兩格的 GIF
        let mut gif = b"GIF89a\x02\0\x01\0\x80\0\0\xff\0\0\0\0\xff".to_vec();
        for code in [0x04u8, 0x0c] {
            gif.extend(b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x02\0\x01\0\0\x02\x02");
            gif.extend([code, 0x0a, 0]);
        }
        gif.push(b';');

        let Data::Picture(pic) = put("a.gif", &gif) else { panic!("gif") };
        assert_eq!((pic.size, pic.frames.len()), ((2, 1), 2));
        // 已經換成別的檔案：不必解完
        assert!(!matches!(load(&dir.join("a.gif"), 4096, &|| true).data, Data::Picture(_)));
        let Data::Text(text) = put("a.rs", "fn main() {\n\t// 註\n}\n".repeat(500).as_bytes()) else { panic!("rs") };
        assert_eq!(text.lines.len(), 1500);
        let Data::Markdown(md) = put("a.md", "# 標題\n- `x`\n> q\n\n|a|b|\n|-|-|\n|1|2|\n\n```\nx\n```\n---".as_bytes()) else {
            panic!("md")
        };
        let Data::Table(table) = put("a.csv", b"a,b\n1,2\n") else { panic!("csv") };
        assert!(matches!(put("a.zzz", "沒看過的副檔名".as_bytes()), Data::Text(_)));
        assert!(matches!(put("b.zzz", &[0, 1, 2, 3, 255, 0, 0, 9]), Data::Card(None)));
        assert!(matches!(put("bad.png", b"not a picture"), Data::Card(Some(_))));
        assert!(matches!(put("empty.txt", b""), Data::Card(Some(_))));
        assert!(matches!(load(&dir.join("gone.txt"), 4096, &|| false).data, Data::Message(_)));
        assert!(matches!(load(&dir, 4096, &|| false).data, Data::Folder(None)));
        std::fs::remove_dir_all(&dir).unwrap();

        let ctx = Context::default();
        theme::install_fonts(&ctx, None);
        theme::apply(&ctx, &Default::default(), false);
        let tex = ctx.load_texture("t", pic.frames[0].0.clone(), texture_options());
        let frames = pic.frames.into_iter().map(|(i, s)| (Arc::new(i), s)).collect();
        let mut image = Image { tex, size: vec2(2.0, 1.0), frames, now: 0, next: 0.0, zoom: None, pan: Vec2::ZERO };
        let r = Rect::from_min_size(pos2(20.0, 20.0), vec2(600.0, 400.0));
        let mut scrolls: [Scroll; 3] = Default::default();
        let mut font = FONT;
        for k in 0..4 {
            if k == 2 {
                scrolls[0].jump = Some(Jump::Bottom);
            }
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                time: Some(k as f64),
                ..Default::default()
            };
            let mut o = ctx.run_ui(input, |ui| {
                ui.push_id(1, |ui| text_ui(ui, r, &text, &mut font, &mut scrolls[0]));
                ui.push_id(2, |ui| markdown_ui(ui, r, &md, &mut font, &mut scrolls[1]));
                ui.push_id(3, |ui| table_ui(ui, r, &table, &mut font, &mut scrolls[2]));
                image_ui(ui, r, &mut image);
            });
            o.textures_delta.clear();
        }
        assert!(scrolls[0].max > 1000.0 && (scrolls[0].at - scrolls[0].max).abs() < 1.0);
        assert!(scrolls[1].page > 390.0);
        assert!(image.zoom.is_none());
    }
}
