//! 共用資料模型：所有模組都只透過這裡的型別溝通。
//! UI 只「讀」狀態並送出 `Action`；真正的狀態變更都在 `app.rs`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::addon_host::{Host, Start};
use crate::addons::{Consent, Opt};
use crate::plugins::{Plugin, Tool};
use crate::script::{Place, Plan, Value};
use crate::backend::{dialog::Pick, icons::IconCache, listing::Loader, ops::Ops, places::Places};
use crate::settings::Settings;

// ───────────── 位置 ─────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// 常用
    Home,
    /// 圖庫（圖片資料夾中所有圖片，依日期）
    Gallery,
    /// 本機
    ThisPc,
    /// 網路
    Network,
    Path(PathBuf),
    /// ZIP 檔裡的資料夾；`inner` 空白表示最上層。唯讀。
    Zip { file: PathBuf, inner: PathBuf },
}

impl Location {
    pub fn title(&self) -> String {
        match self {
            Location::Home => tr!("常用").into(),
            Location::Gallery => tr!("圖庫").into(),
            Location::ThisPc => tr!("本機").into(),
            Location::Network => tr!("網路").into(),
            Location::Path(p) => crate::backend::places::display_name(p),
            Location::Zip { file, inner } => {
                inner.file_name().or(file.file_name()).unwrap_or_default().to_string_lossy().into_owned()
            }
        }
    }

    /// 真正存在於磁碟上的資料夾；ZIP 裡面不算，才不會有人想往裡面寫東西。
    pub fn path(&self) -> Option<&Path> {
        match self {
            Location::Path(p) => Some(p),
            _ => None,
        }
    }

    /// 顯示用的完整路徑，包含 ZIP 裡的位置
    pub fn full_path(&self) -> Option<PathBuf> {
        match self {
            Location::Path(p) => Some(p.clone()),
            Location::Zip { file, inner } if inner.as_os_str().is_empty() => Some(file.clone()),
            Location::Zip { file, inner } => Some(file.join(inner)),
            _ => None,
        }
    }

    /// 上一層；磁碟根目錄的上一層是「本機」。
    pub fn parent(&self) -> Option<Location> {
        match self {
            Location::Path(p) => Some(match p.parent() {
                Some(pp) if !pp.as_os_str().is_empty() => Location::Path(pp.to_path_buf()),
                _ if p.to_string_lossy().starts_with(r"\\") => Location::Network,
                _ => Location::ThisPc,
            }),
            Location::Zip { file, inner } => Some(match inner.parent() {
                Some(up) => Location::Zip { file: file.clone(), inner: up.to_path_buf() },
                None => Location::Path(file.parent()?.to_path_buf()),
            }),
            _ => None,
        }
    }

    /// 網址列的麵包屑，由外到內。
    pub fn breadcrumbs(&self) -> Vec<(String, Location)> {
        let mut out = vec![(self.title(), self.clone())];
        let mut cur = self.clone();
        while let Some(p) = cur.parent() {
            out.push((p.title(), p.clone()));
            cur = p;
        }
        out.reverse();
        out
    }

    pub fn icon(&self) -> IconKey {
        match self {
            Location::Home => IconKey::Shell("shell:::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"),
            Location::Gallery => IconKey::Shell("shell:::{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}"),
            Location::ThisPc => IconKey::Shell("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            Location::Network => IconKey::Shell("shell:::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"),
            Location::Path(p) => IconKey::Path(p.clone()),
            Location::Zip { inner, .. } if !inner.as_os_str().is_empty() => IconKey::Folder,
            Location::Zip { .. } => IconKey::Ext("zip".into()),
        }
    }
}

// ───────────── 項目 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Folder,
    File,
    Drive,
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// 顯示名稱（含副檔名；是否隱藏副檔名由 UI 用 `display_name()` 決定）
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// 類型說明，例如「檔案資料夾」「PNG 檔案」
    pub type_name: String,
    pub hidden: bool,
    /// 磁碟才有
    pub drive: Option<DriveInfo>,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, EntryKind::Folder | EntryKind::Drive)
    }
    /// 小寫副檔名，不含點；資料夾回傳空字串
    pub fn ext(&self) -> String {
        if self.is_dir() {
            return String::new();
        }
        self.path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    }
    pub fn display_name(&self, show_ext: bool) -> &str {
        if self.is_dir() {
            return &self.name;
        }
        let is_lnk = self.name.len() > 4 && self.name.to_ascii_lowercase().ends_with(".lnk");
        if show_ext && !is_lnk {
            return &self.name;
        }
        match self.name.rfind('.') {
            Some(i) if i > 0 => &self.name[..i],
            _ => &self.name,
        }
    }
    pub fn is_image(&self) -> bool {
        matches!(
            self.ext().as_str(),
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "avif" | "jfif"
        )
    }
    pub fn is_video(&self) -> bool {
        matches!(self.ext().as_str(), "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "flv")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DriveInfo {
    pub total: u64,
    pub free: u64,
    pub filesystem: String,
}

// ───────────── 圖示 ─────────────

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconKey {
    /// 該路徑真正的圖示（已知資料夾、exe、捷徑、磁碟…）
    Path(PathBuf),
    /// 依副檔名（小寫、不含點）共用
    Ext(String),
    /// 一般黃色資料夾
    Folder,
    /// Shell 剖析名稱（虛擬資料夾）
    Shell(&'static str),
    /// 內容縮圖；第二個值是修改時間（秒），檔案變更後會重新產生
    Thumb(PathBuf, u64),
}

#[derive(Clone, Copy, Debug)]
pub struct IconTex {
    pub id: eframe::egui::TextureId,
    /// 圖片實際像素大小（縮圖可能不是正方形）
    pub size: eframe::egui::Vec2,
    /// true = 內容縮圖（畫的時候保持比例、可加邊框）
    pub is_thumb: bool,
}

// ───────────── 檢視設定 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    ExtraLarge,
    Large,
    Medium,
    Small,
    List,
    Details,
    Tiles,
    Content,
}

impl ViewMode {
    pub const ALL: [ViewMode; 8] = [
        ViewMode::ExtraLarge,
        ViewMode::Large,
        ViewMode::Medium,
        ViewMode::Small,
        ViewMode::List,
        ViewMode::Details,
        ViewMode::Tiles,
        ViewMode::Content,
    ];
    pub fn label(self) -> &'static str {
        match self {
            ViewMode::ExtraLarge => tr!("超大圖示"),
            ViewMode::Large => tr!("大圖示"),
            ViewMode::Medium => tr!("中圖示"),
            ViewMode::Small => tr!("小圖示"),
            ViewMode::List => tr!("清單"),
            ViewMode::Details => tr!("詳細資料"),
            ViewMode::Tiles => tr!("並排"),
            ViewMode::Content => tr!("內容##檢視"),
        }
    }
    /// 圖示邊長（點）
    pub fn icon_size(self) -> f32 {
        match self {
            ViewMode::ExtraLarge => 256.0,
            ViewMode::Large => 96.0,
            ViewMode::Medium | ViewMode::Tiles => 48.0,
            ViewMode::Content => 32.0,
            ViewMode::Small | ViewMode::List | ViewMode::Details => 16.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Modified,
    Type,
    Size,
    Created,
}

impl SortKey {
    pub const ALL: [SortKey; 5] =
        [SortKey::Name, SortKey::Modified, SortKey::Type, SortKey::Size, SortKey::Created];
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => tr!("名稱"),
            SortKey::Modified => tr!("修改日期"),
            SortKey::Type => tr!("類型"),
            SortKey::Size => tr!("大小"),
            SortKey::Created => tr!("建立日期"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileCategory {
    Folder,
    Document,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Program,
    Other,
}

impl FileCategory {
    pub const ALL: [FileCategory; 9] = [
        FileCategory::Folder,
        FileCategory::Document,
        FileCategory::Image,
        FileCategory::Video,
        FileCategory::Audio,
        FileCategory::Archive,
        FileCategory::Code,
        FileCategory::Program,
        FileCategory::Other,
    ];
    pub fn label(self) -> &'static str {
        match self {
            FileCategory::Folder => tr!("資料夾"),
            FileCategory::Document => tr!("文件"),
            FileCategory::Image => tr!("圖片"),
            FileCategory::Video => tr!("影片"),
            FileCategory::Audio => tr!("音樂"),
            FileCategory::Archive => tr!("壓縮檔"),
            FileCategory::Code => tr!("程式碼"),
            FileCategory::Program => tr!("應用程式"),
            FileCategory::Other => tr!("其他"),
        }
    }
}

// ───────────── 分頁 ─────────────

#[derive(Clone, Debug, Default)]
pub struct Selection {
    pub set: HashSet<PathBuf>,
    /// Shift 範圍選取的起點
    pub anchor: Option<PathBuf>,
    /// 鍵盤焦點所在
    pub focus: Option<PathBuf>,
}

impl Selection {
    pub fn single(p: PathBuf) -> Self {
        Selection { set: HashSet::from([p.clone()]), anchor: Some(p.clone()), focus: Some(p) }
    }
    pub fn contains(&self, p: &Path) -> bool {
        self.set.contains(p)
    }
}

#[derive(Clone, Debug)]
pub struct RenameState {
    pub path: PathBuf,
    pub text: String,
    /// 第一個 frame 要取得焦點並只選取主檔名；處理完由 files.rs 設為 false
    pub needs_focus: bool,
}

/// 分組後的一段。`start..end` 是 `Tab::visible` 的索引範圍。
#[derive(Clone, Debug)]
pub struct Group {
    pub label: String,
    pub start: usize,
    pub end: usize,
}

pub struct Tab {
    pub id: u64,
    pub location: Location,
    pub back: Vec<Location>,
    pub forward: Vec<Location>,

    /// 載入到的原始資料
    pub entries: Vec<Entry>,
    /// 經過隱藏檔／篩選／排序後，要顯示的 `entries` 索引
    pub visible: Vec<usize>,
    /// 沒有分組時是空的
    pub groups: Vec<Group>,
    pub loader: Option<Loader>,
    /// 重新整理時先收在這裡，完成後一次替換，避免畫面閃爍
    pub pending: Option<Vec<Entry>>,
    pub loading: bool,
    pub error: Option<String>,

    pub selection: Selection,
    pub rename: Option<RenameState>,
    /// 要捲動到可見範圍的項目；files.rs 處理後清掉
    pub scroll_to: Option<PathBuf>,

    pub view: ViewMode,
    pub sort: SortKey,
    pub ascending: bool,
    pub group_by: Option<SortKey>,
    pub filter: HashSet<FileCategory>,

    /// 搜尋框內容（輸入中）
    pub search_text: String,
    /// 正在顯示哪個關鍵字的搜尋結果；None = 一般瀏覽
    pub search_active: Option<String>,
}

impl Tab {
    pub fn title(&self) -> String {
        match &self.search_active {
            Some(q) => trf!("{} - 搜尋結果", q),
            None => self.location.title(),
        }
    }
    pub fn visible_entry(&self, i: usize) -> &Entry {
        &self.entries[self.visible[i]]
    }
    pub fn selected_entries(&self) -> Vec<&Entry> {
        self.visible.iter().map(|&i| &self.entries[i]).filter(|e| self.selection.contains(&e.path)).collect()
    }
    /// 已選取的路徑，依畫面順序。只含畫面上看得到的項目，否則刪除會波及使用者看不見的檔案。
    /// 常用／本機頁的項目不在 entries 裡，由 home.rs 負責剔除不在畫面上的選取。
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if self.search_active.is_none() && matches!(self.location, Location::Home | Location::ThisPc) {
            let mut v: Vec<_> = self.selection.set.iter().cloned().collect();
            v.sort();
            return v;
        }
        self.selected_entries().iter().map(|e| e.path.clone()).collect()
    }
}

// ───────────── Action ─────────────

#[derive(Clone, Debug)]
pub enum MenuTarget {
    /// 右鍵點在檔案／資料夾上
    Items(Vec<PathBuf>),
    /// 右鍵點在空白處
    Background,
}

#[derive(Clone, Debug)]
pub struct ContextMenu {
    pub pos: eframe::egui::Pos2,
    pub target: MenuTarget,
    /// 開啟當下的 frame 編號，避免同一次點擊立刻把它關掉
    pub opened_frame: u64,
}

#[derive(Clone, Debug)]
pub enum Action {
    // 導覽
    Navigate(Location),
    /// 從路徑麵包屑導覽，並選取目標目錄下原路徑的第一層子目錄。
    NavigateBreadcrumb(Location),
    NavigateText(String),
    Back,
    Forward,
    Up,
    Refresh,
    // 分頁
    NewTab(Option<Location>),
    CloseTab(usize),
    ActivateTab(usize),
    /// 把分頁從 .0 移到 .1
    MoveTab(usize, usize),
    // 檢視
    SetView(ViewMode),
    SetSort(SortKey),
    SetAscending(bool),
    SetGroup(Option<SortKey>),
    ToggleFilter(FileCategory),
    ClearFilter,
    ToggleHidden,
    ToggleExtensions,
    ToggleDetailsPane,
    ToggleCheckboxes,
    // 搜尋（空字串 = 結束搜尋）
    Search(String),
    // 選取
    Select(Selection),
    SelectAll,
    SelectNone,
    InvertSelection,
    // 檔案操作（沒帶路徑的都作用在目前選取）
    Open(Vec<PathBuf>),
    OpenWith(PathBuf),
    OpenTerminal(PathBuf),
    OpenWithCode(PathBuf),
    /// 在檔案所在資料夾中選取它
    RevealInFolder(PathBuf),
    Cut,
    Copy,
    Paste,
    CopyPathText,
    Delete { permanent: bool },
    StartRename,
    CommitRename { path: PathBuf, new_name: String },
    CancelRename,
    NewFolder,
    NewTextFile,
    Compress,
    Extract(PathBuf),
    Share,
    Properties(Vec<PathBuf>),
    /// 連線網路磁碟機；可帶要連線的共用資料夾
    ConnectDrive(Option<PathBuf>),
    /// 中斷網路磁碟機；None = 從清單挑
    DisconnectDrive(Option<char>),
    Undo,
    Redo,
    /// 拖放：copy=false 為移動
    DropFiles { paths: Vec<PathBuf>, dest: PathBuf, copy: bool },
    /// 拖曳離開視窗，交給 OLE 拖放
    DragOut(Vec<PathBuf>),
    // 快速存取
    Pin(PathBuf),
    Unpin(PathBuf),
    AddFavorite(PathBuf),
    RemoveFavorite(PathBuf),
    RemoveRecent(PathBuf),
    // 選單
    ShowMenu(ContextMenu),
    CloseMenu,
    /// 系統原生的完整右鍵選單
    ShowNativeMenu(MenuTarget),
    // 插件
    TogglePlugin(Plugin),
    OpenTool(Tool),
    CloseTool,
    /// 空白鍵：開關快速預覽
    TogglePreview,
    ClosePreview,
    /// 標上顏色（`tags::COLORS` 的索引）；None = 移除
    SetTag(Vec<PathBuf>, Option<usize>),
    ShelfAdd(Vec<PathBuf>),
    ShelfRemove(PathBuf),
    ShelfClear,
    /// 把暫存籃的東西放進目前資料夾
    ShelfPut { copy: bool },
    /// (目前路徑, 新名稱)，整批算一個復原步驟
    RenameMany(Vec<(PathBuf, String)>),
    /// 丟到資源回收筒，與目前選取無關
    Recycle(Vec<PathBuf>),
    /// 把文字放到剪貼簿
    CopyText(String),
    // 設定
    OpenSettings,
    Update(crate::backend::update::Ask),
    /// 取代或還原 Windows 檔案總管
    Takeover(crate::backend::takeover::Ask),
    /// 打開設定的「進階」頁
    OpenAdvanced,
    /// 打開設定的「省電」頁
    OpenPower,
    /// 開系統的檔案對話框，選好後變成 `Picked`
    Pick(Pick),
    Picked(Pick, PathBuf),
    /// 設定與插件所在的資料夾
    OpenDataFolder,
    // 自訂插件（字串是它的檔名，不含副檔名）
    AddonInfo(String),
    /// 開啟前先顯示警告；關閉則直接生效
    AddonToggle(String),
    /// 使用者看完檢查結果後同意了
    AddonAccept(Box<Consent>),
    AddonRemove(String),
    AddonRun(String),
    /// 執行插件排好的動作
    AddonDo(Box<Plan>),
    /// 插件自己加的按鈕（插件, 函式）
    AddonButton(String, String),
    /// 使用者按了插件面板裡的元件（插件, 位置, 函式, 傳給它的值）
    AddonWidget(String, Place, String, Value),
    /// 同意這次可以讀檔案並連網
    AddonStart(Box<Start>),
    /// 等待確認的事；false = 不做了
    AddonPending(u64, bool),
    AddonSet(String, Opt, bool),
    /// 空白 = 不用快速鍵
    AddonHotkey(String, String),
    AddonClosePanel(String, Place),
    /// 復原插件改過的外觀
    AddonResetLook(String),
    /// 清除插件記住的資料
    AddonClearData(String),
}

// ───────────── 全域狀態 ─────────────

pub struct Toast {
    pub text: String,
    pub is_error: bool,
    /// egui 時間（秒）
    pub until: f64,
}

pub struct AppState {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub settings: Settings,
    pub icons: IconCache,
    pub places: Places,
    pub ops: Ops,
    /// 已剪下、要畫成半透明的項目
    pub cut: HashSet<PathBuf>,
    /// 剪貼簿目前是否有檔案可貼上（每次視窗取得焦點時更新）
    pub can_paste: bool,
    pub context_menu: Option<ContextMenu>,
    pub toasts: Vec<Toast>,
    /// app.rs 設為 true 時，chrome.rs 讓網址列進入編輯並取得焦點，然後設回 false
    pub focus_address: bool,
    /// 同上，搜尋框
    pub focus_search: bool,
    /// 主視窗 HWND
    pub hwnd: isize,
    /// 開著的插件視窗
    pub tool: Option<crate::ui::tools::OpenTool>,
    /// 空間分析的浮動視窗；關掉後留著結果，下次打開直接顯示
    pub disk: Option<crate::ui::tools::Disk>,
    /// 開著的快速預覽
    pub preview: Option<crate::ui::preview::Preview>,
    pub tags: crate::tags::Tags,
    /// 暫存籃
    pub shelf: crate::shelf::Shelf,
    pub sizes: crate::backend::scan::Sizes,
    pub addons: crate::addons::Addons,
    pub host: Host,
    pub backdrop: crate::ui::backdrop::Backdrop,
    pub update: crate::backend::update::Updater,
    pub takeover: crate::backend::takeover::Takeover,
    /// 電源狀態，以及照設定現在要不要省電；app.rs 每個 frame 更新
    pub power: crate::backend::power::Status,
    pub saving: bool,
}

impl AppState {
    /// 省電中，而且使用者選了要少做這件事
    pub fn saves(&self, pick: impl Fn(&crate::settings::Saver) -> bool) -> bool {
        self.saving && pick(&self.settings.saver)
    }
}

impl AppState {
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        let i = self.active;
        &mut self.tabs[i]
    }
}
