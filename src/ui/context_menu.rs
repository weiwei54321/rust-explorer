//! Windows 11 風格右鍵選單。st.context_menu 為 Some 時由 app.rs 每個 frame 呼叫。
//!
//! 開啟的那一刻把目標資訊（是不是資料夾…）查好存起來，之後每個 frame 只用快取，不做 IO。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eframe::egui::epaint::Shadow;
use eframe::egui::{
    self, Align2, Color32, Context, Event, Frame, Id, Key, Order, Pos2, Rect, ScrollArea, Sense, Stroke, Ui, Vec2,
    pos2, vec2,
};

use super::text_clipped;
use crate::addons::Spot;
use crate::model::*;
use crate::plugins::{Plugin, Plugins, Tool};
use crate::tags;
use crate::theme::{self, g};

const WIDTH: f32 = 280.0;
const SUB_WIDTH: f32 = 216.0;
const ITEM_H: f32 = 32.0;
const SEP_H: f32 = 9.0;
const ROW_H: f32 = 44.0;
const PAD: f32 = 5.0;
/// 選單與視窗邊緣的距離
const MARGIN: f32 = 6.0;
/// 滑鼠停在子選單項目上多久才展開（秒）
const HOVER_OPEN: f64 = 0.2;

// ───────────── 內容（純資料，可測試）─────────────

#[derive(Clone, Debug)]
enum Kind {
    Sep,
    Cmd(Vec<Action>),
    Sub(Vec<Item>),
}

#[derive(Clone, Debug)]
struct Item {
    icon: &'static str,
    label: String,
    hint: &'static str,
    enabled: bool,
    /// 圖示的顏色；None = 跟文字一樣
    tint: Option<Color32>,
    kind: Kind,
}

impl Item {
    fn cmd(icon: &'static str, label: &str, hint: &'static str, action: Action) -> Self {
        Item { icon, label: label.into(), hint, enabled: true, tint: None, kind: Kind::Cmd(vec![action]) }
    }
    fn sub(icon: &'static str, label: &str, items: Vec<Item>) -> Self {
        Item { icon, label: label.into(), hint: "", enabled: true, tint: None, kind: Kind::Sub(items) }
    }
    fn sep() -> Self {
        Item { icon: "", label: String::new(), hint: "", enabled: false, tint: None, kind: Kind::Sep }
    }
    fn on(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    fn height(&self) -> f32 {
        if matches!(self.kind, Kind::Sep) { SEP_H } else { ITEM_H }
    }
    fn selectable(&self) -> bool {
        self.enabled && !matches!(self.kind, Kind::Sep)
    }
}

/// 開啟選單那一刻的狀況。
#[derive(Clone, Debug, Default)]
struct Info {
    /// 空的 = 背景選單
    paths: Vec<PathBuf>,
    dirs: usize,
    has_drive: bool,
    /// 目標是網路磁碟機的根目錄
    net_drive: Option<char>,
    /// 目標是網路上的共用資料夾
    share: Option<PathBuf>,
    /// 在「本機」或「網路」頁面
    drives_page: bool,
    /// 目標在目前的清單裡（才能就地重新命名）
    listed: bool,
    pinned: bool,
    favorite: bool,
    recent: bool,
    /// 顯示的是散落各處的檔案，提供「開啟檔案位置」
    scattered: bool,
    /// 目前可寫入的資料夾
    dir: Option<PathBuf>,
    is_list: bool,
    can_paste: bool,
    can_undo: bool,
    can_redo: bool,
    view: Option<ViewMode>,
    sort: Option<SortKey>,
    ascending: bool,
    group: Option<SortKey>,
    hidden: bool,
    extensions: bool,
    checkboxes: bool,
    details_pane: bool,
    /// 目標在這個 ZIP 裡面
    zip: Option<PathBuf>,
    plugins: Plugins,
    /// 開啟中的自訂插件：(代號, 名稱)，已經挑過適用的
    /// 插件：(名稱, 動作)
    addons: Vec<(String, Action)>,
    tag: Option<usize>,
    has_tag: bool,
    vscode: bool,
}

struct Menu {
    icons: Vec<Item>,
    items: Vec<Item>,
}

fn is_archive(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso")
}

fn build(i: &Info) -> Menu {
    match &i.zip {
        _ if i.paths.is_empty() => background(i),
        Some(zip) => in_zip(i, zip),
        None => for_items(i),
    }
}

/// ZIP 裡的項目是唯讀的，只能開啟、複製或解出來。
fn in_zip(i: &Info, zip: &Path) -> Menu {
    let mut v = vec![Item::cmd(g::OPEN, tr!("開啟"), "Enter", Action::Open(i.paths.clone()))];
    if let ([d], 1) = (i.paths.as_slice(), i.dirs) {
        v.push(Item::cmd(g::NEW_WINDOW, tr!("在新分頁中開啟"), "", Action::NewTab(Some(Location::Path(d.clone())))));
    }
    v.push(Item::sep());
    v.push(Item::cmd(g::COPY, tr!("複製"), "Ctrl+C", Action::Copy));
    if let Some(dest) = zip.parent() {
        let a = Action::DropFiles { paths: i.paths.clone(), dest: dest.to_path_buf(), copy: true };
        v.push(Item::cmd(g::FOLDER_OPEN, tr!("解壓縮到 ZIP 所在的資料夾"), "", a));
    }
    v.push(Item::cmd(g::LINK, tr!("複製路徑"), "Ctrl+Shift+C", Action::CopyPathText));
    Menu { icons: vec![], items: v }
}

fn for_items(i: &Info) -> Menu {
    let one = (i.paths.len() == 1).then(|| i.paths[0].clone());
    let dir = one.clone().filter(|_| i.dirs == 1);
    let file = one.clone().filter(|_| i.dirs == 0);
    // 磁碟不能剪下、刪除或改名
    let movable = !i.has_drive;
    let icons = vec![
        Item::cmd(g::CUT, tr!("剪下"), "Ctrl+X", Action::Cut).on(movable),
        Item::cmd(g::COPY, tr!("複製"), "Ctrl+C", Action::Copy),
        Item::cmd(g::RENAME, tr!("重新命名"), "F2", Action::StartRename).on(movable && i.listed),
        Item::cmd(g::SHARE, tr!("分享"), "", Action::Share).on(i.dirs == 0),
        Item::cmd(g::DELETE, tr!("刪除"), "Delete", Action::Delete { permanent: false }).on(movable),
    ];
    let mut v = vec![Item::cmd(g::OPEN, tr!("開啟"), "Enter", Action::Open(i.paths.clone()))];
    if i.plugins.on(Plugin::QuickLook) {
        v.push(Item::cmd(g::EYE, tr!("快速預覽"), tr!("空白鍵"), Action::TogglePreview));
    }
    if let Some(d) = &dir {
        v.push(Item::cmd(g::NEW_WINDOW, tr!("在新分頁中開啟"), "", Action::NewTab(Some(Location::Path(d.clone())))));
    }
    if let Some(f) = &file {
        v.push(Item::cmd(g::OPEN_WITH, tr!("選擇其他應用程式開啟…"), "", Action::OpenWith(f.clone())));
        if i.scattered {
            v.push(Item::cmd(g::FOLDER_OPEN, tr!("開啟檔案位置"), "", Action::RevealInFolder(f.clone())));
        }
    }
    if let Some(d) = &dir {
        v.push(if i.pinned {
            Item::cmd(g::UNPIN, tr!("從快速存取取消釘選"), "", Action::Unpin(d.clone()))
        } else {
            Item::cmd(g::PIN, tr!("釘選到快速存取"), "", Action::Pin(d.clone()))
        });
    }
    if let Some(p) = &i.share {
        v.push(Item::cmd(g::MAP_DRIVE, tr!("連線網路磁碟機…"), "", Action::ConnectDrive(Some(p.clone()))));
    }
    if let Some(c) = i.net_drive {
        v.push(Item::cmd(g::UNMAP_DRIVE, tr!("中斷連線"), "", Action::DisconnectDrive(Some(c))));
    }
    if let Some(f) = &file {
        v.push(if i.favorite {
            Item::cmd(g::STAR_FILL, tr!("從我的最愛移除"), "", Action::RemoveFavorite(f.clone()))
        } else {
            Item::cmd(g::STAR, tr!("新增至我的最愛"), "", Action::AddFavorite(f.clone()))
        });
        if i.recent {
            v.push(Item::cmd(g::CLOCK, tr!("從最近使用移除"), "", Action::RemoveRecent(f.clone())));
        }
    }
    v.push(Item::sep());
    if movable {
        v.push(Item::cmd(g::ZIP, tr!("壓縮成 ZIP 檔案"), "", Action::Compress));
    }
    if let Some(f) = file.as_ref().filter(|f| is_archive(f)) {
        v.push(Item::cmd(g::FOLDER_OPEN, tr!("全部解壓縮…"), "", Action::Extract(f.clone())));
    }
    v.push(Item::cmd(g::LINK, tr!("複製路徑"), "Ctrl+Shift+C", Action::CopyPathText));
    if i.plugins.on(Plugin::Tags) {
        let mut colors: Vec<Item> = tags::COLORS
            .iter()
            .enumerate()
            .map(|(k, (name, c))| {
                let icon = if i.tag == Some(k) { g::CHECK } else { g::TAG };
                Item { tint: Some(*c), ..Item::cmd(icon, crate::i18n::tr(name), "", Action::SetTag(i.paths.clone(), Some(k))) }
            })
            .collect();
        colors.push(Item::sep());
        colors.push(Item::cmd("", tr!("移除標籤"), "", Action::SetTag(i.paths.clone(), None)).on(i.has_tag));
        v.push(Item::sub(g::TAG, tr!("顏色標籤"), colors));
    }
    let more = tools(i, dir.is_some());
    if !more.is_empty() {
        v.push(Item::sub(g::PUZZLE, tr!("工具"), more));
    }
    if let Some(d) = dir {
        v.push(Item::cmd(g::TERMINAL, tr!("在終端機中開啟"), "", Action::OpenTerminal(d.clone())));
        if i.vscode {
            v.push(Item { tint: Some(Color32::from_rgb(0x22, 0x9A, 0xE8)), ..Item::cmd(g::FILE, tr!("以 Code 開啟"), "", Action::OpenWithCode(d)) });
        }
    } else if let Some(f) = &file {
        if i.vscode {
            v.push(Item { tint: Some(Color32::from_rgb(0x22, 0x9A, 0xE8)), ..Item::cmd(g::FILE, tr!("以 Code 開啟"), "", Action::OpenWithCode(f.clone())) });
        }
    }
    v.push(Item::cmd(g::PROPERTIES, tr!("內容"), "Alt+Enter", Action::Properties(i.paths.clone())));
    v.push(Item::sep());
    v.push(Item::cmd(g::MORE, tr!("顯示更多選項"), "", Action::ShowNativeMenu(MenuTarget::Items(i.paths.clone()))));
    Menu { icons, items: v }
}

/// 其他插件集中在「工具」子選單，主選單才不會太長。
fn tools(i: &Info, one_dir: bool) -> Vec<Item> {
    let mut v = vec![];
    let mut add = |p: Plugin, ok: bool, label: &str, a: Action| {
        if i.plugins.on(p) && ok {
            v.push(Item::cmd(p.glyph(), label, "", a));
        }
    };
    let files = i.paths.len() - i.dirs.min(i.paths.len());
    add(Plugin::Shelf, !i.paths.is_empty() && !i.has_drive, tr!("加入暫存籃"), Action::ShelfAdd(i.paths.clone()));
    add(Plugin::BatchRename, i.paths.len() > 1 && i.listed && !i.has_drive, tr!("批次重新命名…"), Action::OpenTool(Tool::BatchRename));
    add(Plugin::Checksum, i.paths.len() == 1 && files == 1, tr!("檔案雜湊值…"), Action::OpenTool(Tool::Checksum));
    let folder = one_dir || i.paths.is_empty() && i.dir.is_some();
    add(Plugin::DiskMap, folder, tr!("空間分析…"), Action::OpenTool(Tool::DiskMap));
    add(Plugin::Duplicates, i.paths.is_empty() && i.dir.is_some(), tr!("尋找重複檔案…"), Action::OpenTool(Tool::Duplicates));
    add(Plugin::BatchRename, i.paths.is_empty() && i.dir.is_some(), tr!("批次重新命名…"), Action::OpenTool(Tool::BatchRename));
    if !v.is_empty() && !i.addons.is_empty() {
        v.push(Item::sep());
    }
    v.extend(i.addons.iter().map(|(name, a)| Item::cmd(g::PUZZLE, name, "", a.clone())));
    v
}

fn background(i: &Info) -> Menu {
    let radio = |on: bool, label: &str, a: Action| Item::cmd(if on { g::RADIO_DOT } else { "" }, label, "", a);
    let check = |on: bool, label: &str, a: Action| Item::cmd(if on { g::CHECK } else { "" }, label, "", a);
    let mut v = vec![];
    if i.is_list {
        const HINTS: [&str; 8] = [
            "Ctrl+Shift+1",
            "Ctrl+Shift+2",
            "Ctrl+Shift+3",
            "Ctrl+Shift+4",
            "Ctrl+Shift+5",
            "Ctrl+Shift+6",
            "Ctrl+Shift+7",
            "Ctrl+Shift+8",
        ];
        let mut view: Vec<Item> = ViewMode::ALL
            .into_iter()
            .zip(HINTS)
            .map(|(m, h)| Item { hint: h, ..radio(i.view == Some(m), m.label(), Action::SetView(m)) })
            .collect();
        view.push(Item::sep());
        view.push(check(i.details_pane, tr!("詳細資料窗格"), Action::ToggleDetailsPane));
        view.push(check(i.checkboxes, tr!("項目核取方塊"), Action::ToggleCheckboxes));
        view.push(check(i.extensions, tr!("副檔名"), Action::ToggleExtensions));
        view.push(check(i.hidden, tr!("隱藏的項目"), Action::ToggleHidden));

        let mut sort: Vec<Item> =
            SortKey::ALL.into_iter().map(|k| radio(i.sort == Some(k), k.label(), Action::SetSort(k))).collect();
        sort.push(Item::sep());
        sort.push(radio(i.ascending, tr!("遞增"), Action::SetAscending(true)));
        sort.push(radio(!i.ascending, tr!("遞減"), Action::SetAscending(false)));

        let mut group: Vec<Item> = vec![radio(i.group.is_none(), tr!("(無)"), Action::SetGroup(None))];
        group.extend(
            SortKey::ALL.into_iter().map(|k| radio(i.group == Some(k), k.label(), Action::SetGroup(Some(k)))),
        );
        v.push(Item::sub(g::GRID, tr!("檢視"), view));
        v.push(Item::sub(g::SORT, tr!("排序方式"), sort));
        v.push(Item::sub(g::VIEW, tr!("分組方式"), group));
        v.push(Item::sep());
    }
    v.push(Item::cmd(g::REFRESH, tr!("重新整理"), "F5", Action::Refresh));
    v.push(Item::cmd(g::PASTE, tr!("貼上"), "Ctrl+V", Action::Paste).on(i.can_paste && i.dir.is_some()));
    v.push(Item::cmd(g::UNDO, tr!("復原"), "Ctrl+Z", Action::Undo).on(i.can_undo));
    v.push(Item::cmd(g::REDO, tr!("重做"), "Ctrl+Y", Action::Redo).on(i.can_redo));
    if i.drives_page {
        v.push(Item::sep());
        v.push(Item::cmd(g::MAP_DRIVE, tr!("連線網路磁碟機…"), "", Action::ConnectDrive(None)));
        v.push(Item::cmd(g::UNMAP_DRIVE, tr!("中斷網路磁碟機連線…"), "", Action::DisconnectDrive(None)));
    }
    if let Some(d) = &i.dir {
        v.push(Item::sep());
        v.push(Item::sub(
            g::ADD_CIRCLE,
            tr!("新增"),
            vec![
                Item::cmd(g::NEW_FOLDER, tr!("資料夾"), "Ctrl+Shift+N", Action::NewFolder),
                Item::cmd(g::FILE, tr!("文字文件"), "", Action::NewTextFile),
            ],
        ));
        v.push(Item::cmd(g::TERMINAL, tr!("在終端機中開啟"), "", Action::OpenTerminal(d.clone())));
        if i.vscode {
            v.push(Item { tint: Some(Color32::from_rgb(0x22, 0x9A, 0xE8)), ..Item::cmd(g::FILE, tr!("以 Code 開啟"), "", Action::OpenWithCode(d.clone())) });
        }
        let more = tools(i, false);
        if !more.is_empty() {
            v.push(Item::sub(g::PUZZLE, tr!("工具"), more));
        }
        v.push(Item::cmd(g::PROPERTIES, tr!("內容"), "", Action::Properties(vec![d.clone()])));
        v.push(Item::sep());
        v.push(Item::cmd(g::MORE, tr!("顯示更多選項"), "", Action::ShowNativeMenu(MenuTarget::Background)));
    }
    // 跟 Windows 11 一樣，背景選單只有可貼上時才有圖示列
    let icons = if i.can_paste && i.dir.is_some() {
        vec![Item::cmd(g::PASTE, tr!("貼上"), "Ctrl+V", Action::Paste)]
    } else {
        vec![]
    };
    Menu { icons, items: v }
}

/// 這些動作作用在「目前選取」，執行前要確保選取就是選單的目標。
fn uses_selection(a: &Action) -> bool {
    matches!(
        a,
        Action::Cut
            | Action::Copy
            | Action::CopyPathText
            | Action::Delete { .. }
            | Action::StartRename
            | Action::Compress
            | Action::Share
            | Action::TogglePreview
            | Action::OpenTool(_)
            | Action::AddonRun(_)
            | Action::AddonButton(..)
    )
}

// ───────────── 位置（純邏輯）─────────────

/// 從游標往右下展開；放不下就往左／往上翻，最後夾在 `screen` 內。
fn place(at: Pos2, size: Vec2, screen: Rect) -> Rect {
    let mut p = at;
    if p.x + size.x > screen.max.x {
        p.x = at.x - size.x;
    }
    if p.y + size.y > screen.max.y {
        p.y = at.y - size.y;
    }
    clamp_into(p, size, screen)
}

/// 子選單：優先放右邊，否則左邊。
fn place_sub(parent: Rect, item: Rect, size: Vec2, screen: Rect) -> Rect {
    let mut p = pos2(parent.max.x - 2.0, item.min.y - PAD);
    if p.x + size.x > screen.max.x {
        p.x = parent.min.x + 2.0 - size.x;
    }
    clamp_into(p, size, screen)
}

fn clamp_into(p: Pos2, size: Vec2, screen: Rect) -> Rect {
    let size = size.min(screen.size());
    let max = screen.max - size;
    Rect::from_min_size(pos2(p.x.min(max.x).max(screen.min.x), p.y.min(max.y).max(screen.min.y)), size)
}

/// 下一個可選的項目（循環）。
fn step(items: &[Item], cur: Option<usize>, forward: bool) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let start = match (cur, forward) {
        (Some(c), true) => c + 1,
        (Some(c), false) => c + n - 1,
        (None, true) => 0,
        (None, false) => n - 1,
    };
    (0..n).map(|k| if forward { (start + k) % n } else { (start + n - k) % n }).find(|&i| items[i].selectable())
}

// ───────────── 狀態 ─────────────

#[derive(Default)]
struct State {
    /// 目前快取屬於哪一次開啟
    opened: Option<(u64, u64, Location)>,
    info: Info,
    hot: Option<usize>,
    /// 展開中的子選單
    sub: Option<usize>,
    sub_hot: Option<usize>,
    /// 游標停在哪個項目、從何時開始
    hover: Option<(usize, f64)>,
    sub_rect: Option<Rect>,
    last_pointer: Option<Pos2>,
}

fn gather(st: &AppState, target: &MenuTarget) -> Info {
    let tab = st.tab();
    let searching = tab.search_active.is_some();
    let paths = match target {
        MenuTarget::Items(v) => v.clone(),
        MenuTarget::Background => vec![],
    };
    let mut info = Info {
        dir: if searching { None } else { tab.location.path().map(Path::to_path_buf) },
        drives_page: !searching && matches!(tab.location, Location::ThisPc | Location::Network),
        is_list: searching || !matches!(tab.location, Location::Home | Location::ThisPc),
        can_paste: st.can_paste,
        can_undo: st.ops.can_undo(),
        can_redo: st.ops.can_redo(),
        view: Some(tab.view),
        sort: Some(tab.sort),
        ascending: tab.ascending,
        group: tab.group_by,
        hidden: st.settings.show_hidden,
        extensions: st.settings.show_extensions,
        checkboxes: st.settings.checkboxes,
        details_pane: st.settings.details_pane,
        plugins: st.settings.plugins,
        vscode: crate::backend::ops::vscode_executable().is_some(),
        ..Info::default()
    };
    // 本機頁列的是磁碟，不是可以交給插件處理的檔案
    let picked = !paths.is_empty() && !matches!(tab.location, Location::ThisPc | Location::Network | Location::Zip { .. });
    let fits = |a: &&crate::addons::Addon| a.on && a.manifest.when.fits(info.dir.is_some(), picked);
    for a in st.addons.list.iter().filter(fits) {
        let name = &a.manifest.name;
        info.addons.push((name.clone(), Action::AddonRun(a.id.clone())));
        for b in a.manifest.buttons.iter().filter(|b| b.place == Spot::Menu) {
            info.addons.push((trf!("{}：{}", name, b.label), Action::AddonButton(a.id.clone(), b.function.clone())));
        }
    }
    if paths.is_empty() {
        return info;
    }
    let want: HashSet<&PathBuf> = paths.iter().collect();
    let mut found: HashSet<&PathBuf> = HashSet::new();
    for e in tab.entries.iter().filter(|e| want.contains(&e.path)) {
        if found.insert(&e.path) && e.is_dir() {
            info.dirs += 1;
        }
    }
    info.listed = found.len() == want.len();
    for p in want.iter().filter(|p| !found.contains(**p)) {
        let known = st.places.quick.iter().any(|q| q.path == ***p) || st.places.drives.iter().any(|d| d.path == ***p);
        // 只在開啟時查一次磁碟
        if known || (!crate::backend::places::is_remote(p) && p.is_dir()) {
            info.dirs += 1;
        }
    }
    info.has_drive = paths.iter().any(|p| p.parent().is_none());
    info.scattered = searching || matches!(tab.location, Location::Home | Location::Gallery);
    info.zip = paths.first().and_then(|p| crate::backend::zipfs::inside(p));
    info.tag = paths.first().and_then(|p| st.tags.get(p)).filter(|&c| paths.iter().all(|p| st.tags.get(p) == Some(c)));
    info.has_tag = !st.tags.is_empty() && paths.iter().any(|p| st.tags.get(p).is_some());
    if let [p] = paths.as_slice() {
        if p.parent().is_none() {
            info.net_drive = crate::backend::places::network_drive(p);
        }
        info.share = crate::backend::netdrive::is_share(p).then(|| p.clone());
        info.pinned = st.places.is_pinned(p);
        info.favorite = st.places.is_favorite(p);
        info.recent =
            !searching && tab.location == Location::Home && st.places.recent.iter().any(|r| r.path == *p);
    }
    info.paths = paths;
    info
}

// ───────────── 顯示 ─────────────

pub fn show(ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
    let Some(menu) = st.context_menu.clone() else { return };
    let shared =
        ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<State>>>(Id::unique("context_menu_state")).clone());
    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
    let s = &mut *guard;

    let tab = st.tab();
    let same_open = s.opened.as_ref().is_some_and(|o| o.0 == menu.opened_frame);
    if same_open {
        // 選單開著時切換了分頁或位置
        if s.opened.as_ref().is_some_and(|o| o.1 != tab.id || o.2 != tab.location) {
            out.push(Action::CloseMenu);
            return;
        }
    } else {
        *s = State {
            opened: Some((menu.opened_frame, tab.id, tab.location.clone())),
            info: gather(st, &menu.target),
            last_pointer: ctx.input(|i| i.pointer.latest_pos()),
            ..State::default()
        };
    }
    let content = build(&s.info);
    let now = ctx.input(|i| i.time);
    let screen = ctx.content_rect().shrink(MARGIN);

    let mut run: Option<Vec<Action>> = keys(ctx, s, &content.items, out);

    // 滑鼠真的移動過才跟著游標反白，否則會蓋掉鍵盤的選擇
    let pointer = ctx.input(|i| i.pointer.latest_pos());
    let moved = pointer != s.last_pointer;
    s.last_pointer = pointer;

    // ── 主選單 ──
    let size = vec2(WIDTH, panel_height(&content.items, !content.icons.is_empty()));
    let rect = place(menu.pos, size, screen);
    let mut item_rects = vec![Rect::NOTHING; content.items.len()];
    panel(ctx, "context_menu", rect, |ui| {
        if !content.icons.is_empty() {
            icon_row(ui, &content.icons, &mut run);
        }
        for (k, it) in content.items.iter().enumerate() {
            let hot = s.hot == Some(k) || s.sub == Some(k);
            let (r, hovered, clicked) = item(ui, it, hot);
            item_rects[k] = r;
            if hovered && moved {
                s.hot = it.selectable().then_some(k);
                if s.hover.is_none_or(|h| h.0 != k) {
                    s.hover = Some((k, now));
                }
            }
            if clicked {
                match &it.kind {
                    Kind::Cmd(a) => run = Some(a.clone()),
                    Kind::Sub(_) => {
                        s.sub = Some(k);
                        s.sub_hot = None;
                        s.hover = Some((k, now));
                    }
                    Kind::Sep => {}
                }
            }
        }
    });

    // 停留一下才切換子選單，斜向移往子選單時才不會誤關
    if let (Some((k, since)), Some(p)) = (s.hover, pointer) {
        let over_sub = s.sub_rect.is_some_and(|r| r.contains(p));
        if !over_sub && item_rects.get(k).is_some_and(|r| r.contains(p)) {
            let is_sub = matches!(content.items[k].kind, Kind::Sub(_));
            let want = is_sub.then_some(k);
            if s.sub != want {
                let left = HOVER_OPEN - (now - since);
                if left <= 0.0 {
                    s.sub = want;
                    s.sub_hot = None;
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after_secs(left as f32 + 0.01);
                }
            }
        }
    }

    // ── 子選單 ──
    s.sub_rect = None;
    if let Some(k) = s.sub
        && let Some(Kind::Sub(items)) = content.items.get(k).map(|i| &i.kind)
    {
        let size = vec2(SUB_WIDTH, panel_height(items, false));
        let r = place_sub(rect, item_rects[k], size, screen);
        s.sub_rect = Some(r);
        panel(ctx, "context_submenu", r, |ui| {
            for (j, it) in items.iter().enumerate() {
                let (_, hovered, clicked) = item(ui, it, s.sub_hot == Some(j));
                if hovered && moved {
                    s.sub_hot = it.selectable().then_some(j);
                    s.hot = Some(k);
                    s.hover = Some((k, now));
                }
                if clicked && let Kind::Cmd(a) = &it.kind {
                    run = Some(a.clone());
                }
            }
        });
    }

    if let Some(actions) = run {
        out.push(Action::CloseMenu);
        // 側邊欄等處開的選單，目標不一定是目前的選取
        let same = st.tab().selection.set.len() == s.info.paths.len()
            && s.info.paths.iter().all(|p| st.tab().selection.contains(p));
        if !s.info.paths.is_empty() && !same && actions.iter().any(uses_selection) {
            let first = s.info.paths.first().cloned();
            out.push(Action::Select(Selection {
                set: s.info.paths.iter().cloned().collect(),
                anchor: first.clone(),
                focus: first,
            }));
        }
        out.extend(actions);
        ctx.request_repaint();
        return;
    }

    // 點外面或切換到別的程式就關閉
    let outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p) && !s.sub_rect.is_some_and(|r| r.contains(p)))
    });
    if ctx.cumulative_frame_nr() > menu.opened_frame + 1 && (outside || !ctx.input(|i| i.focused)) {
        out.push(Action::CloseMenu);
    }
}

fn panel_height(items: &[Item], icons: bool) -> f32 {
    items.iter().map(Item::height).sum::<f32>() + 2.0 * PAD + if icons { ROW_H } else { 0.0 }
}

/// 處理鍵盤；回傳要執行的動作。
fn keys(
    ctx: &Context,
    s: &mut State,
    items: &[Item],
    out: &mut Vec<Action>,
) -> Option<Vec<Action>> {
    let mut pressed = vec![];
    ctx.input_mut(|i| {
        i.events.retain(|e| match e {
            Event::Key { key, pressed: true, .. }
                if matches!(
                    key,
                    Key::ArrowUp
                        | Key::ArrowDown
                        | Key::ArrowLeft
                        | Key::ArrowRight
                        | Key::Enter
                        | Key::Space
                        | Key::Escape
                        | Key::Home
                        | Key::End
                ) =>
            {
                pressed.push(*key);
                false
            }
            _ => true,
        });
    });
    for key in pressed {
        let sub: Option<&[Item]> = s.sub.and_then(|k| match &items.get(k)?.kind {
            Kind::Sub(v) => Some(v.as_slice()),
            _ => None,
        });
        // 鍵盤焦點在子選單內（用滑鼠展開但還沒移進去時仍算在主選單）
        let in_sub = sub.filter(|_| s.sub_hot.is_some());
        // 免得停留計時把剛用鍵盤展開的子選單收掉
        s.hover = None;
        match key {
            Key::Escape | Key::ArrowLeft if in_sub.is_some() || (key == Key::ArrowLeft && sub.is_some()) => {
                s.sub = None;
                s.sub_hot = None;
            }
            Key::Escape => out.push(Action::CloseMenu),
            Key::ArrowUp | Key::ArrowDown => {
                let fwd = key == Key::ArrowDown;
                match in_sub {
                    Some(v) => s.sub_hot = step(v, s.sub_hot, fwd),
                    None => {
                        s.hot = step(items, s.hot, fwd);
                        s.sub = None;
                    }
                }
            }
            Key::Home | Key::End => {
                let fwd = key == Key::Home;
                match in_sub {
                    Some(v) => s.sub_hot = step(v, None, fwd),
                    None => {
                        s.hot = step(items, None, fwd);
                        s.sub = None;
                    }
                }
            }
            Key::ArrowRight | Key::Enter | Key::Space => {
                if let Some(v) = in_sub {
                    if key != Key::ArrowRight
                        && let Some(Kind::Cmd(a)) = s.sub_hot.and_then(|j| v.get(j)).map(|i| &i.kind)
                    {
                        return Some(a.clone());
                    }
                    continue;
                }
                match s.hot.and_then(|k| Some((k, &items.get(k)?.kind))) {
                    Some((k, Kind::Sub(v))) => {
                        s.sub = Some(k);
                        s.sub_hot = step(v, None, true);
                    }
                    Some((_, Kind::Cmd(a))) if key != Key::ArrowRight => return Some(a.clone()),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    None
}

fn panel(ctx: &Context, name: &'static str, rect: Rect, add: impl FnOnce(&mut Ui)) {
    egui::Area::new(Id::unique(name))
        .order(Order::Foreground)
        .fixed_pos(rect.min)
        .constrain(false)
        .fade_in(false)
        .sense(Sense::CLICK | Sense::DRAG)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(theme::c().menu)
                .stroke(Stroke::new(1.0, theme::c().menu_line))
                .corner_radius(8.0)
                .shadow(Shadow { offset: [0, 8], blur: 20, spread: 0, color: Color32::from_black_alpha(if theme::is_light() { 45 } else { 110 }) })
                .show(ui, |ui| {
                    // 邊框佔 1 點，內容要縮回來才會剛好等於 rect
                    let inner = rect.size() - Vec2::splat(2.0);
                    ui.set_min_size(inner);
                    ui.set_max_size(inner);
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    ScrollArea::vertical().content_margin(0.0).auto_shrink(false).max_height(inner.y).show(ui, |ui| {
                        ui.add_space(PAD - 1.0);
                        add(ui);
                    });
                });
        });
}

fn icon_row(ui: &mut Ui, icons: &[Item], run: &mut Option<Vec<Action>>) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let mut x = rect.min.x + PAD;
    for (k, it) in icons.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.min.y), vec2(40.0, 36.0));
        x += 44.0;
        let resp = ui.interact(r, ui.scope_id().with(("icon", k)), Sense::CLICK);
        if it.enabled && resp.hovered() {
            let c = if resp.is_pointer_button_down_on() { 10 } else { 18 };
            ui.painter().rect_filled(r, 4.0, theme::overlay(c));
        }
        let color = if it.enabled { theme::c().text } else { theme::c().text_disabled };
        ui.painter().text(r.center(), Align2::CENTER_CENTER, it.icon, theme::glyph(16.0), color);
        if it.enabled
            && resp.clicked()
            && let Kind::Cmd(a) = &it.kind
        {
            *run = Some(a.clone());
        }
        let tip = if it.hint.is_empty() { it.label.clone() } else { format!("{} ({})", it.label, it.hint) };
        resp.on_hover_text(tip);
    }
    ui.painter().hline(rect.x_range(), rect.max.y - 4.5, Stroke::new(1.0, theme::c().menu_line));
}

/// 回傳 (範圍, 游標在上面, 被點擊)
fn item(ui: &mut Ui, it: &Item, hot: bool) -> (Rect, bool, bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), it.height()), Sense::CLICK);
    if matches!(it.kind, Kind::Sep) {
        ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, theme::c().menu_line));
        return (rect, resp.hovered(), false);
    }
    let r = rect.shrink2(vec2(PAD, 1.0));
    if hot && it.enabled {
        let c = if resp.is_pointer_button_down_on() { 10 } else { 18 };
        ui.painter().rect_filled(r, 4.0, theme::overlay(c));
    }
    let (color, dim) =
        if it.enabled { (theme::c().text, theme::c().text_dim) } else { (theme::c().text_disabled, theme::c().text_disabled) };
    let y = r.center().y;
    ui.painter().text(pos2(r.min.x + 18.0, y), Align2::CENTER_CENTER, it.icon, theme::glyph(14.0), it.tint.unwrap_or(color));
    let mut right = r.max.x - 10.0;
    if matches!(it.kind, Kind::Sub(_)) {
        ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, g::CHEVRON_RIGHT, theme::glyph(10.0), dim);
        right -= 18.0;
    } else if !it.hint.is_empty() {
        let h = ui.painter().text(pos2(right, y), Align2::RIGHT_CENTER, it.hint, theme::small(), dim);
        right = h.min.x - 8.0;
    }
    let text = Rect::from_min_max(pos2(r.min.x + 38.0, r.min.y), pos2(right, r.max.y));
    text_clipped(ui, text, Align2::LEFT_CENTER, &it.label, theme::body(), color);
    (rect, resp.hovered(), it.enabled && resp.clicked())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(m: &Menu) -> Vec<&str> {
        m.items.iter().filter(|i| !matches!(i.kind, Kind::Sep)).map(|i| i.label.as_str()).collect()
    }
    fn items(paths: &[&str], dirs: usize) -> Info {
        Info { paths: paths.iter().map(PathBuf::from).collect(), dirs, listed: true, ..Info::default() }
    }

    #[test]
    fn folder_menu() {
        let m = build(&items(&[r"C:\a"], 1));
        let l = labels(&m);
        assert!(l.contains(&"在新分頁中開啟") && l.contains(&"釘選到快速存取") && l.contains(&"在終端機中開啟"));
        assert!(!l.contains(&"全部解壓縮…") && !l.contains(&"新增至我的最愛"));
        assert_eq!(m.icons.len(), 5);
        assert!(!m.icons[3].enabled, "資料夾不能分享");
        let m = build(&Info { pinned: true, ..items(&[r"C:\a"], 1) });
        assert!(labels(&m).contains(&"從快速存取取消釘選"));
    }

    #[test]
    fn file_menu() {
        let m = build(&items(&[r"C:\a.TAR"], 0));
        let l = labels(&m);
        assert!(l.contains(&"全部解壓縮…") && l.contains(&"選擇其他應用程式開啟…"));
        assert!(!l.contains(&"開啟檔案位置") && !l.contains(&"從最近使用移除"));
        let m = build(&Info { scattered: true, recent: true, favorite: true, ..items(&[r"C:\a.txt"], 0) });
        let l = labels(&m);
        assert!(l.contains(&"開啟檔案位置") && l.contains(&"從最近使用移除") && l.contains(&"從我的最愛移除"));
        assert!(!l.contains(&"全部解壓縮…"));
    }

    #[test]
    fn multi_and_drive() {
        let l = build(&items(&[r"C:\a", r"C:\b.zip"], 1));
        assert!(!labels(&l).contains(&"在新分頁中開啟") && !labels(&l).contains(&"全部解壓縮…"));
        let d = build(&Info { has_drive: true, ..items(&[r"C:\"], 1) });
        assert!(!d.icons[0].enabled && !d.icons[2].enabled && !d.icons[4].enabled);
        assert!(!labels(&d).contains(&"壓縮成 ZIP 檔案"));
        assert!(!labels(&d).contains(&"中斷連線") && !labels(&d).contains(&"連線網路磁碟機…"));
        let n = build(&Info { has_drive: true, net_drive: Some('Z'), ..items(&[r"Z:\"], 1) });
        assert!(labels(&n).contains(&"中斷連線"));
        let page = build(&Info { drives_page: true, ..Info::default() });
        assert!(labels(&page).contains(&"連線網路磁碟機…"));
    }

    #[test]
    fn background_menu() {
        let dir = Some(PathBuf::from(r"C:\a"));
        let m = build(&Info { dir: dir.clone(), is_list: true, view: Some(ViewMode::Tiles), ..Info::default() });
        assert!(m.icons.is_empty());
        assert!(labels(&m).contains(&"新增"));
        assert!(!m.items.iter().find(|i| i.label == "貼上").unwrap().enabled);
        let Kind::Sub(v) = &m.items[0].kind else { panic!() };
        assert_eq!(v.iter().filter(|i| i.icon == g::RADIO_DOT).map(|i| i.label.as_str()).collect::<Vec<_>>(), ["並排"]);
        let m = build(&Info { dir, can_paste: true, ..Info::default() });
        assert_eq!(m.icons.len(), 1);
        // 虛擬位置沒有新增、內容
        assert!(!labels(&build(&Info { can_paste: true, ..Info::default() })).contains(&"新增"));
    }

    #[test]
    fn stays_on_screen() {
        let screen = Rect::from_min_max(pos2(6.0, 6.0), pos2(1000.0, 700.0));
        let size = vec2(280.0, 400.0);
        for at in [pos2(0.0, 0.0), pos2(500.0, 300.0), pos2(999.0, 699.0), pos2(990.0, 10.0), pos2(20.0, 690.0)] {
            assert!(screen.contains_rect(place(at, size, screen)), "{at:?}");
        }
        assert_eq!(place(pos2(500.0, 600.0), size, screen).max.y, 600.0);
        // 比視窗還高：縮到視窗內（內容可捲動）
        assert!(screen.contains_rect(place(pos2(10.0, 10.0), vec2(280.0, 900.0), screen)));
        let parent = Rect::from_min_size(pos2(700.0, 100.0), size);
        let sub = place_sub(parent, Rect::from_min_size(pos2(700.0, 480.0), vec2(280.0, 32.0)), vec2(216.0, 400.0), screen);
        assert!(screen.contains_rect(sub) && sub.max.x <= parent.min.x + 2.0);
    }

    #[test]
    fn keyboard_steps_skip_disabled() {
        let v = vec![
            Item::cmd("", "a", "", Action::Refresh),
            Item::sep(),
            Item::cmd("", "b", "", Action::Refresh).on(false),
            Item::cmd("", "c", "", Action::Refresh),
        ];
        assert_eq!(step(&v, None, true), Some(0));
        assert_eq!(step(&v, Some(0), true), Some(3));
        assert_eq!(step(&v, Some(3), true), Some(0));
        assert_eq!(step(&v, Some(0), false), Some(3));
        assert_eq!(step(&v, None, false), Some(3));
        assert_eq!(step(&[], None, true), None);
    }
}
