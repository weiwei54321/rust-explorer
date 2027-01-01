//! 主程式：持有狀態、排版、鍵盤快速鍵、執行所有 `Action`。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, CentralPanel, Context, CursorIcon, Event, Frame, Id, Key, Modifiers, Order,
    ResizeDirection, Ui, ViewportCommand, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::backend::icons::IconCache;
use crate::backend::listing::{self, Arrange, LoadMsg, Watcher};
use crate::backend::ops::{self, NativeMenuResult, OpEvent, OpKind, Ops};
use crate::backend::places::{self, Places};
use crate::addon_host::{self, Outcome};
use crate::addons::{self, Addons};
use crate::backend::dialog::{self, Pick};
use crate::backend::takeover::{self, Takeover};
use crate::backend::update::{self, Updater};
use crate::backend::{drop, netdrive, power, window, zipfs};
use crate::i18n;
use crate::look::{Back, Look};
use crate::model::*;
use crate::plugins::{Plugin, Tool};
use crate::script::{Plan, Step};
use crate::settings::Settings;
use crate::views::{FolderView, Views};
use crate::theme::{FontError, FontLoad};
use crate::{theme, ui};

fn not_saved() -> &'static str {
    tr!("存不進設定資料夾，剛才的更動在關閉程式後會消失。")
}

/// 電源的通知可能漏掉（例如剛從睡眠醒來），所以每隔一陣子也自己讀一次
const POWER_RECHECK: Duration = Duration::from_secs(5);
/// 省電時兩個 frame 至少隔這麼久，也就是每秒最多 30 次
const SAVER_FRAME: Duration = Duration::from_micros(33_333);

/// 設定存不進去時，隔多久再試
/// 設定存不進去時，隔多久再試；最後一個會一直用下去
const SAVE_RETRY: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(30), Duration::from_secs(300)];

/// 背景工作的結果
enum Job {
    /// 捷徑解析完：指向資料夾的在 `dirs`，其餘照一般檔案開啟
    Links { tab: u64, from: Location, dirs: Vec<PathBuf>, files: Vec<PathBuf> },
    /// ZIP 裡的檔案已解到暫存資料夾
    OpenFiles(Vec<PathBuf>),
    /// 第二個值是開始時的剪貼簿編號
    CopyFiles(Vec<PathBuf>, u32),
    /// 連上了這個網路磁碟機
    DriveConnected(char),
    /// 網路磁碟機有變動，或使用者取消了
    DrivesChanged,
    /// 使用者在對話框選了檔案
    Picked(Pick, PathBuf),
    /// 插件的檔案動作做完了；第二個值是有沒有全部成功
    PlanDone(AfterPlan, bool),
    /// 程式已經啟動，不用再做什麼
    Started,
    Failed(String),
}

/// 插件的檔案動作成功之後才做的事
struct AfterPlan {
    name: String,
    idle: bool,
    steps: Vec<Step>,
    text: String,
    folder: Option<PathBuf>,
}

impl AfterPlan {
    /// 檔案動作失敗時，後面的動作和完成訊息都不要，只留下說明。第二個值是失敗的說明。
    fn settle(mut self, ok: bool) -> (Self, Option<String>) {
        if ok {
            return (self, None);
        }
        let skipped = !std::mem::take(&mut self.steps).is_empty();
        self.text.clear();
        let why = skipped.then(|| trf!("{}: 檔案沒有全部處理完成，所以接下來的動作都沒有執行。", self.name));
        (self, why)
    }
}

/// 啟動時要開什麼
pub enum Start {
    Usual,
    /// 登入時自動啟動：最小化在工作列
    Quiet,
    /// 使用者打的，可以是名稱或環境變數
    Text(String),
    /// Windows 要求開啟的資料夾，照字面處理
    Folder(std::ffi::OsString),
}

pub struct App {
    st: AppState,
    watcher: Watcher,
    next_tab_id: u64,
    saved_settings: Settings,
    /// 上次沒有存成的時間
    save_retry: Option<(Instant, usize)>,
    /// 畫面上用的自訂字型
    font: Option<theme::Font>,
    font_load: Option<FontLoad>,
    /// 畫面上已經套用的設定；和 `st.settings` 不同時要更新
    applied: Settings,
    /// 畫面上的外觀；插件可以暫時改掉使用者設定的
    look: Look,
    views: Views,
    jobs: (Sender<Job>, Receiver<Job>),
    /// 正從其他程式拖進來的檔案
    external: Option<drop::Drag>,
    was_external: bool,
    was_focused: bool,
    /// 操作完成、重新整理後要選取的項目
    select_after_load: Vec<PathBuf>,
    rename_after_load: bool,
    /// 搜尋結果中正在被刪除／搬移／改名的項目；完成後就地更新，不重跑整個搜尋
    touched: Vec<PathBuf>,
    /// 正從暫存籃搬走的項目
    shelf_leaving: HashSet<PathBuf>,
    /// 檔案操作開始時的分頁、位置與選取；使用者之後改了選取就不可再搶走
    op_from: Option<(u64, Location, HashSet<PathBuf>)>,
    extracted: Option<PathBuf>,
    /// 需要在 frame 結尾、放開所有借用後才執行的阻塞式系統呼叫
    native_menu: Option<MenuTarget>,
    drag_out: Option<Vec<PathBuf>>,
    /// 上一個 frame 有開著設定之類的視窗
    tool_shown: bool,
    /// 上次讀電源狀態的時間
    power_at: Option<Instant>,
    /// 畫面上已經套用的省電項目：介面動畫、資料夾大小
    calm: bool,
    hold_sizes: bool,
    /// 上一個 frame 開始的時間；省電時用來限制更新率
    last_frame: Option<Instant>,
    #[cfg(debug_assertions)]
    dev: Option<crate::dev::DevScript>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        start: Start,
        cascade: bool,
        // 更新後重新啟動
        restarted: bool,
        #[cfg(debug_assertions)] dev: Option<crate::dev::DevScript>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        let settings = Settings::load();
        // 語言要最先決定，後面載入的名稱才會是對的
        i18n::set(settings.lang);
        listing::set_iso_date(settings.iso_date);
        let load = FontLoad::new(ctx, &settings.font, None);
        // 很快就讀好的直接用，否則先用系統的字型開視窗
        let loaded = load.wait();
        let font_load = loaded.is_none().then_some(load);
        let font_error = loaded.as_ref().and_then(|r| r.as_ref().err().copied());
        let font = loaded.and_then(|r| r.ok().flatten());
        theme::install_fonts(ctx, font.clone());
        ctx.set_zoom_factor(f32::from(settings.zoom) / 100.0);
        window::install(hwnd, ctx);
        restyle(ctx, hwnd, &settings.look, window::system_is_light());
        drop::register(hwnd, ctx);
        std::thread::spawn(zipfs::clean_temp);
        if let Some(mut p) = settings.window {
            if cascade {
                (p.x, p.y) = (p.x + 30, p.y + 30);
            }
            // 自動化測試的視窗故意放在螢幕外
            #[cfg(debug_assertions)]
            let off_screen = dev.is_some();
            #[cfg(not(debug_assertions))]
            let off_screen = false;
            let ok = off_screen || p.visible();
            if ok {
                window::place(hwnd, if off_screen { p } else { p.fitted() });
            }
            if p.maximized && ok && !cascade && !matches!(start, Start::Quiet) {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
        }
        if let Start::Quiet = start {
            window::start_minimized(hwnd, settings.window.is_some_and(|p| p.maximized));
        }
        let mut ops = Ops::new(ctx);
        ops.set_hwnd(hwnd);
        let mut app = App {
            st: AppState {
                tabs: vec![],
                active: 0,
                icons: IconCache::new(ctx),
                places: Places::new(ctx),
                ops,
                cut: HashSet::new(),
                can_paste: ops::clipboard_has_files(),
                context_menu: None,
                toasts: vec![],
                focus_address: false,
                focus_search: false,
                hwnd,
                tool: None,
                disk: None,
                preview: None,
                tags: crate::tags::Tags::load(),
                shelf: crate::shelf::Shelf::load(),
                sizes: crate::backend::scan::Sizes::stored(ctx, settings.size_keep),
                settings: settings.clone(),
                addons: Addons::load(),
                host: Default::default(),
                backdrop: Default::default(),
                takeover: Takeover::new(ctx),
                #[cfg(debug_assertions)]
                update: Updater::new(ctx, dev.is_some()),
                #[cfg(not(debug_assertions))]
                update: Updater::new(ctx, false),
                power: power::Status::default(),
                saving: false,
            },
            watcher: Watcher::new(ctx),
            next_tab_id: 1,
            views: Views::load(settings.folder_view),
            applied: settings.clone(),
            look: settings.look.clone(),
            saved_settings: settings,
            save_retry: None,
            font,
            font_load,
            jobs: channel(),
            external: None,
            was_external: false,
            was_focused: true,
            select_after_load: vec![],
            rename_after_load: false,
            touched: vec![],
            shelf_leaving: HashSet::new(),
            op_from: None,
            extracted: None,
            native_menu: None,
            drag_out: None,
            tool_shown: false,
            power_at: None,
            calm: false,
            hold_sizes: false,
            last_frame: None,
            #[cfg(debug_assertions)]
            dev,
        };
        if let Some(e) = font_error {
            app.font_failed(ctx, e, None);
        }
        let found = match &start {
            Start::Usual | Start::Quiet => None,
            Start::Text(t) => places::resolve_text(t),
            Start::Folder(p) => {
                let l = places::resolve_folder(p);
                if l.is_none() {
                    let text = p.to_string_lossy();
                    app.toast(ctx, trf!("Windows 找不到「{}」。請檢查拼字，然後再試一次。", text), true);
                }
                l.or(Some(Location::Home))
            }
        };
        match found {
            Some(loc) => app.open_tab(ctx, loc),
            None => {
                if !cascade && (restarted || app.st.settings.plugins.on(Plugin::RestoreTabs)) {
                    let (tabs, active) = (app.st.settings.tabs.clone(), app.st.settings.active_tab);
                    for l in tabs.iter().take(50).filter_map(|t| tab_from_text(t)) {
                        app.open_tab(ctx, l);
                    }
                    if !app.st.tabs.is_empty() {
                        app.activate(ctx, active.min(app.st.tabs.len() - 1));
                    }
                }
                if app.st.tabs.is_empty() {
                    let l = app.start_location();
                    app.open_tab(ctx, l);
                }
            }
        }
        app
    }

    // ───────── 設定 ─────────

    /// 啟動與新分頁顯示的位置
    fn start_location(&self) -> Location {
        tab_from_text(&self.st.settings.start).unwrap_or(Location::Home)
    }

    /// 字型不能用。`before` 是使用者換字型之前的設定，None 表示程式剛啟動。
    fn font_failed(&mut self, ctx: &Context, e: FontError, before: Option<String>) {
        let back = match before {
            Some(f) => f,
            // 暫時讀不到的留著，下次再試；畫不出字的不必再試
            None if e == FontError::Missing => return,
            None => String::new(),
        };
        (self.st.settings.font, self.applied.font) = (back.clone(), back);
        self.toast(ctx, e.text(), true);
    }

    /// 背景讀的字型好了就換上。回傳要不要重新安裝字型。
    fn font_arrived(&mut self, ctx: &Context) -> bool {
        let Some(r) = self.font_load.as_ref().and_then(|l| l.poll()) else { return false };
        let Some(load) = self.font_load.take() else { return false };
        // 這段時間又改選了別的，由 apply_settings 處理
        if load.file() != self.st.settings.font {
            return false;
        }
        match r {
            Ok(f) => {
                self.font = f;
                true
            }
            Err(e) => {
                self.font_failed(ctx, e, load.before());
                false
            }
        }
    }

    /// 讀電源狀態，照設定決定要不要省電，並套用不必每個 frame 都做的部分。
    fn power(&mut self, ctx: &Context) {
        if power::take_changed() || self.power_at.is_none_or(|t| t.elapsed() > POWER_RECHECK) {
            self.st.power = power::read();
            self.power_at = Some(Instant::now());
        }
        self.st.saving = self.st.settings.saver.active(self.st.power);
        let calm = self.st.saves(|s| s.calm);
        if calm != self.calm {
            self.calm = calm;
            theme::set_calm(ctx, calm);
        }
        let hold = self.st.saves(|s| s.sizes);
        if hold != self.hold_sizes {
            self.hold_sizes = hold;
            self.st.sizes.hold(hold);
        }
        self.st.sizes.set_keep(self.st.settings.size_keep);
    }

    /// 省電時每秒最多畫 30 次：捲動、拖曳和動畫這類連續重畫時才會等，
    /// 隔了一陣子的第一個 frame（按一下、打一個字）不受影響。
    fn pace(&mut self) {
        if self.st.saves(|s| s.cap)
            && let Some(t) = self.last_frame
        {
            let gap = t.elapsed();
            if gap < SAVER_FRAME {
                std::thread::sleep(SAVER_FRAME - gap);
            }
        }
        self.last_frame = Some(Instant::now());
    }

    /// 設定視窗只改 `st.settings`，實際生效都在這裡。
    fn apply_settings(&mut self, ctx: &Context) {
        let mut fonts = self.font_arrived(ctx);
        if self.st.settings == self.applied {
            if fonts {
                theme::install_fonts(ctx, self.font.clone());
            }
            return;
        }
        let old = std::mem::replace(&mut self.applied, self.st.settings.clone());
        let new = self.st.settings.clone();
        let lang = old.lang != new.lang && i18n::set(new.lang);
        if old.font != new.font {
            // 前一個還沒讀好就又換了的話，失敗時要退回更早的那個
            let before = self.font_load.take().and_then(FontLoad::before).unwrap_or(old.font);
            if new.font.is_empty() {
                self.font = None;
                fonts = true;
            } else {
                self.font_load = Some(FontLoad::new(ctx, &new.font, Some(before)));
            }
        }
        if lang || fonts {
            theme::install_fonts(ctx, self.font.clone());
        }
        if old.zoom != new.zoom {
            ctx.set_zoom_factor(f32::from(new.zoom) / 100.0);
        }
        listing::set_iso_date(new.iso_date);
        if old.folder_view != new.folder_view {
            self.views.usual = Some(new.folder_view);
            for t in self.st.tabs.iter_mut().filter(|t| t.search_active.is_none()) {
                use_view(t, self.views.get(&t.location));
            }
        }
        if lang {
            self.st.places.renamed();
            self.st.addons.reload();
        }
        if lang || old.show_hidden != new.show_hidden || old.folder_view != new.folder_view {
            for i in 0..self.st.tabs.len() {
                self.arrange(i);
            }
        }
        if lang && self.st.tab().search_active.is_none() {
            self.start_load(ctx, true);
        }
        ctx.request_repaint();
    }

    fn picked(&mut self, ctx: &Context, what: Pick, p: PathBuf) {
        let text = p.to_string_lossy().into_owned();
        match what {
            Pick::Background => (self.st.settings.look.image, self.st.settings.look.back) = (text, Back::Image),
            Pick::Video => (self.st.settings.look.video, self.st.settings.look.back) = (text, Back::Video),
            Pick::Font => self.st.settings.font = text,
            Pick::StartFolder => self.st.settings.start = text,
            Pick::Theme => {
                // 只讀開頭：主題檔很小，選錯檔案時不會把整個檔案載入
                let read = || {
                    use std::io::Read;
                    let mut b = vec![];
                    std::fs::File::open(&p)?.take(64 << 10).read_to_end(&mut b)?;
                    std::io::Result::Ok(b)
                };
                match read().ok().and_then(|b| Look::import(&String::from_utf8_lossy(&b))) {
                    Some(l) => {
                        self.st.settings.look = l;
                        self.toast(ctx, tr!("已套用主題"), false);
                    }
                    None => self.toast(ctx, tr!("這不是主題檔。"), true),
                }
            }
            Pick::SaveTheme => match std::fs::write(&p, self.st.settings.look.export()) {
                Ok(()) => self.toast(ctx, tr!("已匯出主題"), false),
                Err(e) => self.toast(ctx, ops::io_message(&e), true),
            },
            Pick::Plugin => match addons::read(&p) {
                Ok(src) => {
                    let r = ui::addons::Review::install(src, addons::id_from(&p), &self.st);
                    self.show_tool(ui::tools::OpenTool::addon(r));
                }
                Err(m) => self.toast(ctx, m, true),
            },
            Pick::AddonFolder => self.st.host.picked(p),
        }
    }

    fn update(&mut self, ctx: &Context, a: update::Ask) {
        use update::Ask;
        match a {
            Ask::Check => self.st.update.check(false),
            Ask::Show => self.show_tool(ui::tools::OpenTool::update()),
            Ask::Install => self.st.update.install(false),
            Ask::Skip => self.st.update.skip(),
            Ask::Page => ops::open_url(self.st.hwnd, update::PAGE),
            Ask::Restart if self.st.ops.is_busy() => self.toast(ctx, tr!("檔案處理完才能重新啟動。"), true),
            Ask::Restart => {
                self.save_window();
                match self.st.update.relaunch() {
                    Ok(()) => ctx.send_viewport_cmd(ViewportCommand::Close),
                    Err(m) => self.toast(ctx, m, true),
                }
            }
        }
    }

    fn show_tool(&mut self, t: ui::tools::OpenTool) {
        self.st.preview = None;
        self.st.tool = Some(t);
    }

    // ───────── 自訂插件 ─────────

    fn review_addon(&mut self, ctx: &Context, id: &str, enabling: bool) {
        match ui::addons::Review::open(id, &self.st, enabling) {
            Ok(r) => self.show_tool(ui::tools::OpenTool::addon(r)),
            Err(m) => self.toast(ctx, m, true),
        }
    }

    fn outcome(&mut self, ctx: &Context, v: Vec<Outcome>) {
        use ui::{addons as view, tools::OpenTool};
        for o in v {
            match o {
                Outcome::Plan(p) => self.do_plan(ctx, p),
                Outcome::Confirm(p) => self.show_tool(OpenTool::confirm(view::Confirm::new(p, &self.st))),
                Outcome::Ask(q) => self.show_tool(OpenTool::ask(view::Ask::new(q, &self.st))),
                Outcome::Gate(s) => self.show_tool(OpenTool::gate(view::Gate::new(s, &self.st))),
                Outcome::Toast(text, error) => self.toast(ctx, text, error),
            }
        }
    }

    fn do_plan(&mut self, ctx: &Context, plan: Plan) {
        let leaving: Vec<PathBuf> = plan.steps.iter().filter_map(|s| s.source().cloned()).collect();
        if self.refuse_protected(ctx, &leaving) {
            return;
        }
        self.st.host.did(&plan);
        let name = self.st.addons.get(&plan.id).map(|a| a.manifest.name.clone()).unwrap_or_default();
        let (files, rest): (Vec<Step>, Vec<Step>) = plan.steps.into_iter().partition(Step::on_files);
        let guard = plan.guard;
        let idle = files.is_empty() && rest.is_empty() && plan.messages.is_empty();
        let text = if idle { trf!("「{}」沒有需要做的事。", name) } else { plan.messages.join("\n") };
        let next = AfterPlan { name, idle, steps: rest, text, folder: self.current_dir() };
        if files.is_empty() {
            return self.after_plan(ctx, next, true);
        }
        let t = self.st.tab();
        self.op_from = Some((t.id, t.location.clone(), t.selection.set.clone()));
        self.touch(&leaving);
        let (tx, wake) = (self.jobs.0.clone(), ctx.clone());
        self.st.ops.run_plan(files, guard, move |ok| {
            let _ = tx.send(Job::PlanDone(next, ok));
            wake.request_repaint();
        });
    }

    /// 檔案都處理好了才開啟檔案或執行程式：它們可能要用到剛產生的檔案。
    fn after_plan(&mut self, ctx: &Context, p: AfterPlan, ok: bool) {
        let (p, failed) = p.settle(ok);
        if let Some(m) = failed {
            self.toast(ctx, m, true);
        }
        for s in p.steps {
            match s {
                Step::CopyText(t) => ctx.copy_text(t),
                Step::OpenUrl(u) => ops::open_url(self.st.hwnd, &u),
                Step::Open(f) => ops::open(self.st.hwnd, &f),
                Step::Run(program, args) => {
                    if let Err(m) = ops::launch(&program, &args, p.folder.as_deref()) {
                        self.toast(ctx, m, true);
                    }
                }
                _ => {}
            }
        }
        let long = p.text.contains('\n') || p.text.chars().count() > 80;
        // 這段時間使用者可能開了別的視窗，不要蓋掉它
        if long && self.st.tool.is_none() {
            self.show_tool(ui::tools::OpenTool::message(ui::addons::Message::new(p.name, p.text)));
        } else if p.idle {
            self.toast(ctx, p.text, false);
        } else if !p.text.is_empty() {
            self.toast(ctx, format!("{}: {}", p.name, p.text), false);
        }
    }

    // ───────── 分頁與導覽 ─────────

    fn open_tab(&mut self, ctx: &Context, loc: Location) {
        let (loc, reveal) = split_file(settle(loc));
        let v = self.views.get(&loc);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = Tab {
            id,
            view: v.view,
            sort: v.sort,
            ascending: v.ascending,
            location: loc,
            back: vec![],
            forward: vec![],
            entries: vec![],
            visible: vec![],
            groups: vec![],
            loader: None,
            pending: None,
            loading: false,
            error: None,
            selection: Selection::default(),
            rename: None,
            scroll_to: None,
            group_by: v.group,
            filter: HashSet::new(),
            search_text: String::new(),
            search_active: None,
        };
        let at = if self.st.tabs.is_empty() { 0 } else { self.st.active + 1 };
        self.st.tabs.insert(at, tab);
        self.st.active = at;
        self.select_after_load = reveal.into_iter().collect();
        self.rename_after_load = false;
        self.start_load(ctx, false);
    }

    fn navigate(&mut self, ctx: &Context, loc: Location) {
        let (loc, reveal) = split_file(settle(loc));
        self.navigate_select(ctx, loc, reveal.into_iter().collect());
    }

    /// 導覽，載入後選取 `select`。
    fn navigate_select(&mut self, ctx: &Context, loc: Location, select: Vec<PathBuf>) {
        let loc = settle(loc);
        let v = self.views.get(&loc);
        let t = self.st.tab_mut();
        if t.location == loc && t.search_active.is_none() {
            self.select_after_load = select;
            self.start_load(ctx, true);
            return;
        }
        if t.location != loc {
            t.back.push(t.location.clone());
            t.forward.clear();
        }
        Self::arrive(t, loc, v);
        self.select_after_load = select;
        self.rename_after_load = false;
        self.start_load(ctx, false);
    }

    fn arrive(t: &mut Tab, loc: Location, v: FolderView) {
        use_view(t, v);
        t.location = loc;
        t.search_text.clear();
        t.search_active = None;
        t.filter.clear();
        t.selection = Selection::default();
        t.rename = None;
        t.scroll_to = None;
    }

    fn history(&mut self, ctx: &Context, back: bool) {
        let t = self.st.tab_mut();
        // 搜尋結果中按「上一頁」先回到原資料夾
        if back && t.search_active.is_some() {
            let loc = t.location.clone();
            Self::arrive(t, loc.clone(), self.views.get(&loc));
            self.start_load(ctx, false);
            return;
        }
        let Some(loc) = (if back { t.back.pop() } else { t.forward.pop() }) else { return };
        let from = t.location.clone();
        if back { t.forward.push(from.clone()) } else { t.back.push(from.clone()) }
        let v = self.views.get(&loc);
        Self::arrive(t, loc, v);
        // 返回上層時，選取剛才離開的資料夾
        self.select_after_load = from.full_path().into_iter().collect();
        self.rename_after_load = false;
        self.start_load(ctx, false);
    }

    /// `keep` = 重新整理：保留舊內容直到新資料到齊。
    fn start_load(&mut self, ctx: &Context, keep: bool) {
        if !keep {
            self.st.sizes.leave();
        }
        let content = self.st.settings.plugins.on(Plugin::ContentSearch);
        let t = self.st.tab_mut();
        t.error = None;
        if !keep {
            t.entries.clear();
            t.visible.clear();
            t.groups.clear();
        }
        t.pending = keep.then(Vec::new);
        let needs_list = !matches!(t.location, Location::Home | Location::ThisPc);
        t.loader = match (&t.search_active, needs_list) {
            (Some(q), _) => Some(listing::search(&t.location, q, content, ctx)),
            (None, true) => Some(listing::list(&t.location, ctx)),
            (None, false) => None,
        };
        t.loading = t.loader.is_some();
        if t.loader.is_none() {
            t.pending = None;
            t.entries.clear();
            t.visible.clear();
            t.groups.clear();
            if keep {
                self.st.places.refresh();
            }
            if let Some(p) = std::mem::take(&mut self.select_after_load).into_iter().next() {
                self.st.tab_mut().scroll_to = Some(p.clone());
                self.st.tab_mut().selection = Selection::single(p);
            }
        }
        self.watch_active();
    }

    fn watch_active(&mut self) {
        let t = &self.st.tabs[self.st.active];
        let dir = if t.search_active.is_some() { None } else { t.location.path().map(Path::to_path_buf) };
        self.watcher.watch(dir.as_deref());
    }

    fn activate(&mut self, ctx: &Context, i: usize) {
        if i < self.st.tabs.len() && i != self.st.active {
            self.st.active = i;
            self.shown(ctx);
        }
    }

    /// 分頁剛變成作用中：背景分頁沒有監看，所以重新整理一次。
    fn shown(&mut self, ctx: &Context) {
        self.select_after_load.clear();
        self.rename_after_load = false;
        if self.st.tab().search_active.is_none() && !self.st.tab().loading {
            self.start_load(ctx, true);
        } else {
            self.watch_active();
        }
    }

    fn close_tab(&mut self, ctx: &Context, i: usize) {
        if i >= self.st.tabs.len() {
            return;
        }
        if self.st.tabs.len() == 1 {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        let was_active = i == self.st.active;
        self.st.tabs.remove(i);
        if i < self.st.active || self.st.active == self.st.tabs.len() {
            self.st.active -= 1;
        }
        if was_active {
            self.shown(ctx);
        }
    }

    fn arrange(&mut self, i: usize) {
        let show_hidden = self.st.settings.show_hidden;
        let t = &mut self.st.tabs[i];
        let (visible, groups) = listing::arrange(
            &t.entries,
            &Arrange {
                sort: t.sort,
                ascending: t.ascending,
                group_by: t.group_by,
                show_hidden,
                filter: &t.filter,
            },
        );
        t.visible = visible;
        t.groups = groups;
        // 被篩選或隱藏的項目不可繼續算「已選取」
        if !t.selection.set.is_empty()
            && (t.search_active.is_some() || !matches!(t.location, Location::Home | Location::ThisPc))
        {
            let shown: HashSet<&PathBuf> = t.visible.iter().map(|&i| &t.entries[i].path).collect();
            t.selection.set.retain(|p| shown.contains(p));
        }
    }

    fn poll(&mut self, ctx: &Context) {
        if window::take_theme_changed() {
            restyle(ctx, self.st.hwnd, &self.look, window::system_is_light());
        }
        if window::take_drives_changed() {
            self.st.places.drives_plugged();
            // 正在看的隨身碟被拔掉：重新載入一次，畫面才不會停在已經不存在的內容
            if self.st.tab().location.full_path().is_some_and(|p| !self.st.places.drive_present(&p)) {
                self.start_load(ctx, true);
            }
        }
        while let Ok(j) = self.jobs.1.try_recv() {
            self.finish_job(ctx, j);
        }
        self.st.places.poll();
        for i in 0..self.st.tabs.len() {
            let t = &mut self.st.tabs[i];
            let Some(loader) = &t.loader else { continue };
            let msgs = loader.poll();
            if msgs.is_empty() {
                continue;
            }
            let mut done = false;
            for m in msgs {
                match m {
                    LoadMsg::Batch(b) => t.pending.as_mut().unwrap_or(&mut t.entries).extend(b),
                    LoadMsg::Error(e) => t.error = Some(e),
                    LoadMsg::Done => done = true,
                }
            }
            if done {
                t.loader = None;
                t.loading = false;
                if let Some(p) = t.pending.take() {
                    t.entries = p;
                }
            }
            let refreshing = t.pending.is_some();
            if !refreshing {
                self.arrange(i);
            }
            if done {
                self.after_load(i);
            }
        }

        let events = self.st.ops.poll();
        let moved = self.st.ops.take_moved();
        if !self.st.tags.moved(&moved) {
            self.toast(ctx, not_saved(), true);
        }
        if !self.st.shelf.moved(&moved, &mut self.shelf_leaving) {
            self.toast(ctx, not_saved(), true);
        }
        if events.iter().any(|e| matches!(e, OpEvent::Done { kind: OpKind::Rename | OpKind::Plan | OpKind::Undo | OpKind::Redo, .. })) {
            self.follow_renames(&moved);
        }
        for ev in events {
            match ev {
                OpEvent::Done { kind, created } => {
                    match kind {
                        OpKind::Move => self.finish_cut(),
                        OpKind::Plan => self.st.host.made(&created),
                        OpKind::Undo | OpKind::Redo => self.st.host.hush(),
                        _ => {}
                    }
                    self.update_search_results();
                    self.extracted = created.first().filter(|_| kind == OpKind::Extract).cloned();
                    if kind == OpKind::ExtractItems
                        && let Some(d) = created.first().and_then(|p| p.parent())
                        && self.current_dir().as_deref() != Some(d)
                    {
                        self.toast(ctx, trf!("已解壓縮到「{}」", places::display_name(d)), false);
                    }
                    // 操作期間使用者可能已切到別處，只有還在同一個資料夾時才選取結果
                    let here = self.current_dir();
                    let t = self.st.tab();
                    let untouched = t.rename.is_none()
                        && self.op_from.as_ref().is_some_and(|(id, loc, sel)| {
                            *id == t.id && *loc == t.location && t.selection.set.is_subset(sel)
                        });
                    if untouched && here.is_some() && created.first().and_then(|p| p.parent()) == here.as_deref() {
                        self.select_after_load = created;
                        self.rename_after_load = matches!(kind, OpKind::NewFolder | OpKind::NewFile);
                    }
                    // 在 ZIP 裡按「全部解壓縮」：完成後直接帶到解出來的資料夾
                    let in_zip = matches!(self.st.tab().location, Location::Zip { .. });
                    let same = self.op_from.as_ref().is_some_and(|(id, loc, _)| *id == self.st.tab().id && *loc == self.st.tab().location);
                    if let (OpKind::Extract, true, Some(made)) = (kind, in_zip && same, self.extracted.take()) {
                        self.navigate(ctx, Location::Path(made));
                    } else {
                        self.reload_after_op(ctx, matches!(kind, OpKind::Undo | OpKind::Redo));
                    }
                    self.st.places.refresh();
                }
                OpEvent::Failed { message, .. } => {
                    self.toast(ctx, message, true);
                    self.update_search_results();
                    self.reload_after_op(ctx, false);
                }
                OpEvent::Cancelled => {
                    self.update_search_results();
                    self.reload_after_op(ctx, false);
                }
            }
        }

        // 先看是否載入中：changed() 會清掉通知，載入期間的變動要留到載入完再處理
        if !self.st.tab().loading && self.watcher.changed() {
            if let Some(p) = self.st.tab().location.path().map(Path::to_path_buf) {
                self.st.places.invalidate_children(&p);
            }
            self.start_load(ctx, true);
        }

        let focused = ctx.input(|i| i.focused);
        if focused && !self.was_focused {
            self.sync_clipboard();
            self.st.addons.reload();
        }
        self.was_focused = focused;
        let folder = self.current_dir();
        let todo = addon_host::tick(ctx, &mut self.st, folder);
        self.outcome(ctx, todo);

        let now = ctx.input(|i| i.time);
        self.st.toasts.retain(|t| t.until > now);
        if !self.st.toasts.is_empty() {
            ctx.request_repaint_after_secs(0.5);
        }
    }

    fn after_load(&mut self, i: usize) {
        if i == self.st.active {
            self.st.host.loaded();
        }
        let t = &mut self.st.tabs[i];
        // 移除已不存在的選取
        let alive: HashSet<&PathBuf> = t.entries.iter().map(|e| &e.path).collect();
        if !matches!(t.location, Location::Home | Location::ThisPc) || t.search_active.is_some() {
            t.selection.set.retain(|p| alive.contains(p));
            if t.rename.as_ref().is_some_and(|r| !alive.contains(&r.path)) {
                t.rename = None;
            }
        }
        if i != self.st.active || self.select_after_load.is_empty() {
            return;
        }
        let want: Vec<PathBuf> =
            std::mem::take(&mut self.select_after_load).into_iter().filter(|p| alive.contains(p)).collect();
        if let Some(first) = want.first().cloned() {
            t.selection =
                Selection { set: want.into_iter().collect(), anchor: Some(first.clone()), focus: Some(first.clone()) };
            t.scroll_to = Some(first.clone());
            if std::mem::take(&mut self.rename_after_load) {
                self.begin_rename(first);
            }
        }
    }

    /// 重跑搜尋可能要好幾分鐘，所以搜尋結果只在必要時才重新載入。
    fn reload_after_op(&mut self, ctx: &Context, force: bool) {
        if force || self.st.tab().search_active.is_none() {
            self.start_load(ctx, true);
        }
    }

    /// 搜尋結果中改了名的項目換成新的路徑；`moved` 依發生順序，可能前後接續。
    fn follow_renames(&mut self, moved: &[(PathBuf, PathBuf)]) {
        if moved.is_empty() {
            return;
        }
        for i in 0..self.st.tabs.len() {
            let t = &mut self.st.tabs[i];
            if t.search_active.is_none() {
                continue;
            }
            let mut at: HashMap<PathBuf, usize> = t.entries.iter().enumerate().map(|(i, e)| (e.path.clone(), i)).collect();
            let mut changed = false;
            for (from, to) in moved {
                if let Some(k) = at.remove(from) {
                    let e = &mut t.entries[k];
                    e.path = to.clone();
                    e.name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    at.insert(to.clone(), k);
                    changed = true;
                }
            }
            if changed {
                self.arrange(i);
            }
        }
    }

    fn update_search_results(&mut self) {
        // 只檢查剛才動到的項目；網路路徑不在 UI 執行緒上查，留給使用者按 F5
        let gone: HashSet<PathBuf> = std::mem::take(&mut self.touched)
            .into_iter()
            .filter(|p| !places::is_remote(p) && std::fs::symlink_metadata(p).is_err())
            .collect();
        if gone.is_empty() {
            return;
        }
        for i in 0..self.st.tabs.len() {
            let t = &mut self.st.tabs[i];
            if t.search_active.is_none() {
                continue;
            }
            t.entries.retain(|e| !gone.contains(&e.path));
            self.arrange(i);
        }
    }

    /// 剪下的檔案真的搬走之後才清剪貼簿，取消或失敗時還能再貼一次。
    fn finish_cut(&mut self) {
        if self.st.cut.is_empty() {
            return;
        }
        if let Some((files, true)) = ops::clipboard_get_files()
            && files.iter().all(|p| self.st.cut.contains(p))
            && files.iter().any(|p| !places::is_remote(p) && std::fs::symlink_metadata(p).is_err())
        {
            ops::clipboard_clear(self.st.hwnd);
            self.st.can_paste = false;
            self.st.cut.clear();
        }
    }

    /// 記下搜尋結果中即將被更動的項目。
    fn touch(&mut self, paths: &[PathBuf]) {
        if self.st.tabs.iter().any(|t| t.search_active.is_some()) {
            self.touched.extend_from_slice(paths);
        }
    }

    fn sync_clipboard(&mut self) {
        self.st.can_paste = ops::clipboard_has_files();
        if !self.st.cut.is_empty() {
            let still = matches!(ops::clipboard_get_files(), Some((f, true)) if f.iter().any(|p| self.st.cut.contains(p)));
            if !still {
                self.st.cut.clear();
            }
        }
    }

    fn toast(&mut self, ctx: &Context, text: impl Into<String>, is_error: bool) {
        let mut text: String = text.into();
        // 提示只有一小塊；太長的文字排版會讓畫面卡住
        if let Some((i, _)) = text.char_indices().nth(500) {
            text.truncate(i);
            text.push('…');
        }
        let until = ctx.input(|i| i.time) + if is_error { 6.0 } else { 2.5 };
        self.st.toasts.push(Toast { text, is_error, until });
    }

    fn is_guarded(&self, p: &Path) -> bool {
        let page = matches!(self.st.tab().location, Location::Home | Location::ThisPc);
        places::is_protected(p) || (page && self.st.places.is_pinned(p))
    }

    /// 常用頁和本機頁的選取可能是「下載」這類系統資料夾或整顆磁碟，不可讓 Delete 誤刪。
    fn refuse_protected(&mut self, ctx: &Context, paths: &[PathBuf]) -> bool {
        let bad = paths.iter().find(|p| self.is_guarded(p)).cloned();
        if let Some(p) = &bad {
            self.toast(ctx, trf!("「{}」是系統或釘選的資料夾，無法在這裡刪除或搬移。", places::display_name(p)), true);
        }
        bad.is_some()
    }

    fn begin_rename(&mut self, path: PathBuf) {
        let show_ext = self.st.settings.show_extensions;
        let t = self.st.tab_mut();
        let Some(e) = t.entries.iter().find(|e| e.path == path) else { return };
        if e.kind == EntryKind::Drive || places::is_protected(&path) {
            return;
        }
        let text = e.display_name(show_ext).to_owned();
        t.selection = Selection::single(path.clone());
        t.scroll_to = Some(path.clone());
        t.rename = Some(RenameState { path, text, needs_focus: true });
    }

    /// 目前可寫入的資料夾（搜尋結果與虛擬位置沒有）
    fn current_dir(&self) -> Option<PathBuf> {
        let t = self.st.tab();
        if t.search_active.is_some() { None } else { t.location.path().map(Path::to_path_buf) }
    }

    // ───────── Action ─────────

    fn apply(&mut self, ctx: &Context, action: Action) {
        let hwnd = self.st.hwnd;
        if self.zip_refuses(&action) {
            self.toast(ctx, tr!("ZIP 裡的項目是唯讀的，請先解壓縮再操作。"), true);
            return;
        }
        if matches!(
            action,
            Action::Paste
                | Action::NewFolder
                | Action::NewTextFile
                | Action::Compress
                | Action::Extract(_)
                | Action::CommitRename { .. }
                | Action::DropFiles { .. }
                | Action::RenameMany(_)
                | Action::ShelfPut { .. }
                | Action::Undo
                | Action::Redo
        ) {
            let t = self.st.tab();
            self.op_from = Some((t.id, t.location.clone(), t.selection.set.clone()));
        }
        match action {
            Action::Navigate(l) => self.navigate(ctx, l),
            Action::NavigateBreadcrumb(l) => {
                let select = self.st.tab().location.full_path().and_then(|current| {
                    let target = l.full_path()?;
                    let relative = current.strip_prefix(&target).ok()?;
                    let first = relative.components().next()?;
                    Some(target.join(first.as_os_str()))
                }).into_iter().collect();
                self.navigate_select(ctx, l, select);
            }
            Action::NavigateText(s) => match places::resolve_text(&s) {
                Some(l) => self.navigate(ctx, l),
                // 不是位置就當成程式名稱，跟 Windows 一樣在目前的資料夾執行
                None => {
                    let dir = match &self.st.tab().location {
                        Location::Path(p) => Some(p.clone()),
                        Location::Zip { file, .. } => file.parent().map(Path::to_path_buf),
                        _ => std::env::var_os("USERPROFILE").map(PathBuf::from),
                    };
                    self.background(ctx, move || {
                        if ops::run_command(hwnd, &s, dir.as_deref()) {
                            Job::Started
                        } else {
                            Job::Failed(trf!("Windows 找不到「{}」。請檢查拼字，然後再試一次。", s.trim()))
                        }
                    });
                }
            },
            Action::Back => self.history(ctx, true),
            Action::Forward => self.history(ctx, false),
            Action::Up => {
                if let Some(p) = self.st.tab().location.parent() {
                    let from = self.st.tab().location.full_path();
                    self.navigate_select(ctx, p, from.into_iter().collect());
                }
            }
            Action::Refresh => {
                self.st.sizes.refresh();
                self.st.places.refresh();
                self.start_load(ctx, true);
            }
            Action::NewTab(l) => {
                let l = l.unwrap_or_else(|| self.start_location());
                self.open_tab(ctx, l);
            },
            Action::CloseTab(i) => self.close_tab(ctx, i),
            Action::ActivateTab(i) => self.activate(ctx, i),
            Action::MoveTab(a, b) => {
                let n = self.st.tabs.len();
                if a < n && b < n && a != b {
                    let id = self.st.tab().id;
                    let t = self.st.tabs.remove(a);
                    self.st.tabs.insert(b, t);
                    self.st.active = self.st.tabs.iter().position(|t| t.id == id).unwrap_or(0);
                }
            }

            Action::SetView(v) => {
                self.st.tab_mut().view = v;
                self.remember_view();
            }
            Action::SetSort(k) => {
                let t = self.st.tab_mut();
                if t.sort != k {
                    t.sort = k;
                    t.ascending = matches!(k, SortKey::Name | SortKey::Type);
                }
                self.remember_view();
                self.arrange(self.st.active);
            }
            Action::SetAscending(a) => {
                self.st.tab_mut().ascending = a;
                self.remember_view();
                self.arrange(self.st.active);
            }
            Action::SetGroup(g) => {
                self.st.tab_mut().group_by = g;
                self.remember_view();
                self.arrange(self.st.active);
            }
            Action::ToggleFilter(c) => {
                let f = &mut self.st.tab_mut().filter;
                if !f.remove(&c) {
                    f.insert(c);
                }
                self.arrange(self.st.active);
            }
            Action::ClearFilter => {
                self.st.tab_mut().filter.clear();
                self.arrange(self.st.active);
            }
            Action::ToggleHidden => {
                self.st.settings.show_hidden ^= true;
            }
            Action::ToggleExtensions => self.st.settings.show_extensions ^= true,
            Action::ToggleDetailsPane => self.st.settings.details_pane ^= true,
            Action::ToggleCheckboxes => self.st.settings.checkboxes ^= true,

            Action::Search(q) => {
                let q = q.trim().to_owned();
                let t = self.st.tab_mut();
                if q.is_empty() && t.search_active.is_none() {
                    return;
                }
                t.search_active = (!q.is_empty()).then_some(q);
                if t.search_active.is_none() {
                    // 在搜尋結果裡換過檢視，回來時恢復資料夾自己的
                    use_view(t, self.views.get(&t.location));
                }
                t.selection = Selection::default();
                t.rename = None;
                self.start_load(ctx, false);
            }

            Action::Select(s) => self.st.tab_mut().selection = s,
            Action::SelectAll => {
                let t = self.st.tab_mut();
                t.selection.set = t.visible.iter().map(|&i| t.entries[i].path.clone()).collect();
            }
            Action::SelectNone => self.st.tab_mut().selection = Selection::default(),
            Action::InvertSelection => {
                let t = self.st.tab_mut();
                t.selection.set = t
                    .visible
                    .iter()
                    .map(|&i| &t.entries[i].path)
                    .filter(|p| !t.selection.set.contains(*p))
                    .cloned()
                    .collect();
            }

            Action::Open(paths) => self.open(ctx, paths),
            Action::OpenWith(p) => ops::open_with(hwnd, &p),
            Action::OpenTerminal(p) => ops::open_terminal(&p),
            Action::OpenWithCode(p) => ops::open_with_code(&p),
            Action::ConnectDrive(share) => self.background(ctx, move || match netdrive::connect(hwnd, share.as_deref()) {
                Ok(Some(c)) => Job::DriveConnected(c),
                Ok(None) => Job::DrivesChanged,
                Err(m) => Job::Failed(m),
            }),
            Action::DisconnectDrive(drive) => {
                // 正在看的資料夾有監看，會被 Windows 當成還在使用，所以先離開
                let here = self.st.tab().location.full_path().and_then(|p| places::network_drive(&p));
                let leave = here.is_some() && here == drive;
                if leave {
                    self.st.preview = None;
                    self.navigate(ctx, Location::ThisPc);
                }
                self.background(ctx, move || {
                    if leave {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    netdrive::disconnect(hwnd, drive).map_or_else(Job::Failed, |_| Job::DrivesChanged)
                });
            }
            Action::RevealInFolder(p) => {
                if let Some(d) = p.parent().map(Path::to_path_buf) {
                    self.navigate_select(ctx, Location::Path(d), vec![p]);
                }
            }
            Action::Cut | Action::Copy => {
                let cut = matches!(action, Action::Cut);
                let paths = self.st.tab().selected_paths();
                if cut && self.refuse_protected(ctx, &paths) {
                    return;
                }
                if let Some(zip) = paths.first().and_then(|p| zipfs::inside(p)) {
                    self.unzip(ctx, zip, paths, false);
                } else if !paths.is_empty() {
                    if ops::clipboard_set_files(hwnd, &paths, cut) {
                        self.st.cut = if cut { paths.into_iter().collect() } else { HashSet::new() };
                        self.st.can_paste = true;
                    } else {
                        self.toast(ctx, tr!("無法存取剪貼簿"), true);
                    }
                }
            }
            Action::Paste => {
                if let (Some(dir), Some((files, cut))) = (self.current_dir(), ops::clipboard_get_files()) {
                    if cut {
                        self.touch(&files);
                        self.st.ops.move_to(files, dir);
                    } else {
                        self.st.ops.copy(files, dir);
                    }
                }
            }
            Action::CopyPathText => {
                let v: Vec<String> =
                    self.st.tab().selected_paths().iter().map(|p| format!("\"{}\"", p.display())).collect();
                if !v.is_empty() {
                    ctx.copy_text(v.join("\r\n"));
                    self.toast(ctx, tr!("已複製路徑"), false);
                }
            }
            Action::Delete { permanent } => {
                let p = self.st.tab().selected_paths();
                if !p.is_empty() && !self.refuse_protected(ctx, &p) {
                    self.touch(&p);
                    self.st.ops.delete(p, permanent);
                }
            }
            Action::TogglePlugin(p) => {
                let on = !self.st.settings.plugins.on(p);
                self.st.settings.plugins.set(p, on);
                match p {
                    Plugin::QuickLook => self.st.preview = None,
                    Plugin::FolderSize => self.st.sizes.leave(),
                    Plugin::DiskMap => self.st.disk = None,
                    // 正在搜尋的話照新的設定重搜
                    Plugin::ContentSearch if self.st.tab().search_active.is_some() => self.start_load(ctx, false),
                    _ => {}
                }
            }
            Action::OpenTool(t) if !self.st.settings.plugins.on(t.plugin()) => {}
            // 浮動視窗，不擋住檔案清單
            Action::OpenTool(Tool::DiskMap) => ui::tools::open_disk(ctx, &mut self.st),
            Action::OpenTool(t) => {
                self.st.preview = None;
                self.st.tool = Some(ui::tools::OpenTool::new(t, ctx, &self.st));
            }
            Action::CloseTool => self.st.tool = None,
            Action::TogglePreview => {
                let t = self.st.tab();
                let first = t.selection.focus.clone().filter(|p| t.selection.contains(p));
                let first = first.or_else(|| t.selected_paths().into_iter().next());
                let open = self.st.preview.is_none() && self.st.settings.plugins.on(Plugin::QuickLook);
                self.st.preview = first.filter(|_| open).map(ui::preview::Preview::new);
            }
            Action::ClosePreview => self.st.preview = None,
            Action::SetTag(paths, color) => {
                if !self.st.tags.set(&paths, color) {
                    self.toast(ctx, not_saved(), true);
                }
            }
            Action::ShelfAdd(paths) => {
                // 已載入的項目不必再碰磁碟；網路路徑可能卡住
                let known: std::collections::HashMap<&Path, bool> =
                    self.st.tab().entries.iter().map(|e| (e.path.as_path(), e.is_dir())).collect();
                let items: Vec<(PathBuf, bool)> = paths
                    .into_iter()
                    .filter(|p| p.parent().is_some())
                    .map(|p| {
                        let dir = known.get(p.as_path()).copied().unwrap_or_else(|| !places::is_remote(&p) && p.is_dir());
                        (p, dir)
                    })
                    .collect();
                let (n, saved) = self.st.shelf.add(items);
                let text = if n > 0 { trf!("已把 {} 個項目加入暫存籃", n) } else { tr!("已經在暫存籃裡了").into() };
                self.toast(ctx, text, false);
                if !saved {
                    self.toast(ctx, not_saved(), true);
                }
            }
            Action::ShelfRemove(p) => {
                if !self.st.shelf.remove(&p) {
                    self.toast(ctx, not_saved(), true);
                }
            }
            Action::ShelfClear => {
                if !self.st.shelf.clear() {
                    self.toast(ctx, not_saved(), true);
                }
            }
            Action::ShelfPut { copy } => {
                let paths = self.st.shelf.paths();
                if let Some(dest) = self.current_dir()
                    && !paths.is_empty()
                    && (copy || !self.refuse_protected(ctx, &paths))
                {
                    if copy {
                        self.st.ops.copy(paths, dest);
                    } else {
                        // 真的搬走了才從暫存籃拿掉，取消或失敗的還留著
                        self.touch(&paths);
                        self.shelf_leaving = paths.iter().cloned().collect();
                        self.st.ops.move_to(paths, dest);
                    }
                }
            }
            Action::RenameMany(v) => {
                let paths: Vec<PathBuf> = v.iter().map(|x| x.0.clone()).collect();
                if !v.is_empty() && !self.refuse_protected(ctx, &paths) {
                    self.touch(&paths);
                    self.st.ops.rename_many(v);
                }
            }
            Action::Recycle(v) => {
                if !v.is_empty() && !self.refuse_protected(ctx, &v) {
                    self.touch(&v);
                    self.st.ops.delete(v, false);
                }
            }
            Action::CopyText(t) => {
                ctx.copy_text(t);
                self.toast(ctx, tr!("已複製"), false);
            }
            Action::Update(a) => self.update(ctx, a),
            Action::Takeover(a) => match a {
                takeover::Ask::Show => self.show_tool(ui::tools::OpenTool::takeover(None)),
                takeover::Ask::Run(job) => self.st.takeover.run(job),
            },
            Action::OpenAdvanced => self.show_tool(ui::tools::OpenTool::advanced()),
            Action::OpenPower => self.show_tool(ui::tools::OpenTool::power()),
            Action::OpenSettings => self.show_tool(ui::tools::OpenTool::settings()),
            Action::Pick(what) => {
                let (tx, ctx) = (self.jobs.0.clone(), ctx.clone());
                // 取消時沒有結果
                std::thread::spawn(move || {
                    if let Some(p) = dialog::ask(hwnd, what) {
                        let _ = tx.send(Job::Picked(what, p));
                        ctx.request_repaint();
                    }
                });
            }
            Action::Picked(what, p) => self.picked(ctx, what, p),
            Action::OpenDataFolder => {
                if let Some(d) = addons::folder() {
                    let _ = std::fs::create_dir_all(&d);
                    self.st.tool = None;
                    self.open_tab(ctx, Location::Path(d));
                }
            }
            Action::AddonInfo(id) => self.review_addon(ctx, &id, false),
            Action::AddonToggle(id) => {
                if self.st.addons.get(&id).is_some_and(|a| a.on) {
                    if let Err(m) = self.st.addons.turn_off(&id) {
                        self.toast(ctx, m, true);
                    }
                    self.st.host.forget(&id);
                } else {
                    self.review_addon(ctx, &id, true);
                }
            }
            Action::AddonAccept(c) => {
                self.st.tool = None;
                self.st.host.forget(&c.id);
                match self.st.addons.accept(&c) {
                    Ok(()) if c.enable => self.toast(ctx, tr!("插件已啟用"), false),
                    Ok(()) => self.toast(ctx, tr!("已新增插件。要使用時，請到拼圖選單把它啟用。"), false),
                    Err(m) => {
                        self.toast(ctx, m, true);
                        // 內容剛改過的話，直接換成新的內容給使用者看
                        if c.enable {
                            self.review_addon(ctx, &c.id, true);
                        }
                    }
                }
            }
            Action::AddonRemove(id) => {
                self.st.tool = None;
                self.st.host.forget(&id);
                match self.st.addons.remove(&id) {
                    Ok(()) => self.toast(ctx, tr!("已移除插件"), false),
                    Err(m) => self.toast(ctx, m, true),
                }
            }
            Action::AddonRun(id) => {
                let here = self.current_dir();
                let v = addon_host::manual(&mut self.st, ctx, here, &id, None);
                self.outcome(ctx, v);
            }
            Action::AddonButton(id, f) => {
                let here = self.current_dir();
                let v = addon_host::manual(&mut self.st, ctx, here, &id, Some(f));
                self.outcome(ctx, v);
            }
            Action::AddonWidget(id, place, f, value) => {
                let here = self.current_dir();
                let v = addon_host::widget(&mut self.st, ctx, here, &id, place, f, value);
                self.outcome(ctx, v);
            }
            Action::AddonStart(s) => {
                self.st.tool = None;
                let v = addon_host::approved(&mut self.st, ctx, *s);
                self.outcome(ctx, v);
            }
            Action::AddonPending(n, open) => {
                let v = addon_host::pending(&mut self.st, n, open);
                self.outcome(ctx, v);
            }
            Action::AddonSet(id, o, on) => {
                if let Err(m) = self.st.addons.set(&id, o, on) {
                    self.toast(ctx, m, true);
                }
            }
            Action::AddonHotkey(id, key) => {
                if let Err(m) = self.st.addons.set_hotkey(&id, &key) {
                    self.toast(ctx, m, true);
                }
            }
            Action::AddonClosePanel(id, place) => self.st.host.close(&id, place),
            Action::AddonResetLook(id) => self.st.host.reset_look(&id),
            Action::AddonClearData(id) => addons::clear_data(&id),
            Action::AddonDo(plan) => {
                self.st.tool = None;
                self.do_plan(ctx, *plan);
            }
            Action::StartRename => {
                let t = self.st.tab();
                let first = t.selection.focus.clone().filter(|f| t.selection.contains(f));
                if let Some(p) = first.or_else(|| t.selected_paths().into_iter().next()) {
                    self.begin_rename(p);
                }
            }
            Action::CommitRename { path, new_name } => self.commit_rename(ctx, path, new_name),
            Action::CancelRename => self.st.tab_mut().rename = None,
            Action::NewFolder => {
                if let Some(d) = self.current_dir() {
                    self.st.ops.new_folder(d);
                }
            }
            Action::NewTextFile => {
                if let Some(d) = self.current_dir() {
                    self.st.ops.new_text_file(d);
                }
            }
            Action::Compress => {
                let p = self.st.tab().selected_paths();
                if !p.is_empty() {
                    self.st.ops.compress(p);
                }
            }
            Action::Extract(p) => self.st.ops.extract(p),
            Action::Share => {
                let p = self.st.tab().selected_paths();
                if !p.is_empty() {
                    ops::share(hwnd, &p);
                }
            }
            Action::Properties(p) => {
                if !p.is_empty() {
                    ops::properties(hwnd, &p);
                }
            }
            Action::Undo | Action::Redo if !self.st.ops.history_ready() => {
                self.toast(ctx, tr!("檔案操作進行中，完成後才能復原或重做。"), false);
            }
            Action::Undo => self.st.ops.undo(),
            Action::Redo => self.st.ops.redo(),
            Action::DropFiles { paths, dest, .. } if paths.first().is_some_and(|p| zipfs::inside(p).is_some()) => {
                if let Some(zip) = zipfs::inside(&paths[0]) {
                    self.st.ops.extract_items(zip, paths, dest);
                }
            }
            Action::DropFiles { paths, dest, copy } => {
                if !copy && self.refuse_protected(ctx, &paths) {
                    return;
                }
                // 拖到自己所在的資料夾或自己身上沒有意義
                let paths: Vec<PathBuf> = paths
                    .into_iter()
                    .filter(|p| *p != dest && (copy || p.parent() != Some(dest.as_path())))
                    .collect();
                if !paths.is_empty() {
                    if copy {
                        self.st.ops.copy(paths, dest)
                    } else {
                        self.touch(&paths);
                        self.st.ops.move_to(paths, dest)
                    }
                }
            }
            Action::DragOut(p) => self.drag_out = Some(p),

            Action::Pin(p) => self.st.places.pin(&p),
            Action::Unpin(p) => self.st.places.unpin(&p),
            Action::AddFavorite(p) => self.st.places.add_favorite(&p),
            Action::RemoveFavorite(p) => self.st.places.remove_favorite(&p),
            Action::RemoveRecent(p) => self.st.places.remove_recent(&p),

            Action::ShowMenu(m) => self.st.context_menu = Some(m),
            Action::CloseMenu => self.st.context_menu = None,
            Action::ShowNativeMenu(t) => {
                self.st.context_menu = None;
                self.native_menu = Some(t);
            }
        }
    }

    fn open(&mut self, ctx: &Context, paths: Vec<PathBuf>) {
        const MAX_OPEN: usize = 15;
        if paths.len() > MAX_OPEN {
            self.toast(ctx, trf!("一次最多開啟 {} 個項目。", MAX_OPEN), true);
            return;
        }
        // 已載入的項目不必再碰磁碟；網路路徑可能卡住
        let t = self.st.tab();
        let known: std::collections::HashMap<&Path, bool> =
            t.entries.iter().map(|e| (e.path.as_path(), e.is_dir())).collect();
        let is_place = |p: &PathBuf| {
            self.st.places.quick.iter().any(|q| q.path == *p) || self.st.places.drives.iter().any(|d| d.path == *p)
        };
        let (dirs, mut files): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| {
            known.get(p.as_path()).copied().unwrap_or_else(|| is_place(p) || (!places::is_remote(p) && p.is_dir()))
        });
        let mut dirs: Vec<Location> = dirs.into_iter().map(Location::Path).collect();
        if let Some(zip) = files.first().and_then(|p| zipfs::inside(p)) {
            // 要先解出來，其他程式才打得開
            self.unzip(ctx, zip, files, true);
            self.open_places(ctx, dirs, false);
            return;
        }
        files.retain(|f| {
            let zip = zipfs::is_zip(f);
            if zip {
                dirs.push(Location::Zip { file: f.clone(), inner: PathBuf::new() });
            }
            !zip
        });
        let is_link = |f: &PathBuf| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        let (links, files): (Vec<PathBuf>, Vec<PathBuf>) = files.into_iter().partition(is_link);
        for f in &files {
            ops::open(self.st.hwnd, f);
        }
        if !links.is_empty() {
            // 讀捷徑和檢查目標都可能碰到網路，放到背景
            let (tab, from) = (self.st.tab().id, self.st.tab().location.clone());
            self.background(ctx, move || {
                let (mut dirs, mut files) = (vec![], vec![]);
                for l in links {
                    match places::link_folder(&l) {
                        Some(d) => dirs.push(d),
                        None => files.push(l),
                    }
                }
                Job::Links { tab, from, dirs, files }
            });
        }
        self.open_places(ctx, dirs, files.is_empty());
    }

    /// 開啟多個位置：`here` 時第一個在目前分頁，其餘開在新分頁，焦點不變。
    fn open_places(&mut self, ctx: &Context, locs: Vec<Location>, here: bool) {
        let mut locs = locs.into_iter();
        if here && let Some(first) = locs.next() {
            self.navigate(ctx, first);
        }
        let keep = self.st.active;
        let mut opened = false;
        for l in locs {
            self.open_tab(ctx, l);
            opened = true;
        }
        if opened {
            self.st.active = keep;
            self.watch_active();
        }
    }

    fn background(&self, ctx: &Context, work: impl FnOnce() -> Job + Send + 'static) {
        let (tx, ctx) = (self.jobs.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    fn finish_job(&mut self, ctx: &Context, job: Job) {
        match job {
            Job::Links { tab, from, dirs, files } => {
                for f in &files {
                    ops::open(self.st.hwnd, f);
                }
                // 等待期間已切到別處的話，開在新分頁，不搶走使用者正在看的內容
                let here = self.st.tab().id == tab && self.st.tab().location == from;
                self.open_places(ctx, dirs.into_iter().map(Location::Path).collect(), here && files.is_empty());
            }
            Job::OpenFiles(v) => v.iter().for_each(|f| ops::open(self.st.hwnd, f)),
            Job::CopyFiles(_, seq) if seq != ops::clipboard_sequence() => {
                self.toast(ctx, tr!("解壓縮期間剪貼簿已有新內容，沒有取代它。"), false);
            }
            Job::CopyFiles(v, _) => {
                if ops::clipboard_set_files(self.st.hwnd, &v, false) {
                    self.st.cut.clear();
                    self.st.can_paste = true;
                    self.toast(ctx, trf!("已複製 {} 個項目", v.len()), false);
                } else {
                    self.toast(ctx, tr!("無法存取剪貼簿"), true);
                }
            }
            Job::DriveConnected(c) => {
                self.st.places.drives_plugged();
                self.open_tab(ctx, Location::Path(PathBuf::from(format!("{c}:\\"))));
            }
            Job::DrivesChanged => self.st.places.drives_plugged(),
            Job::Picked(what, p) => self.picked(ctx, what, p),
            Job::PlanDone(p, ok) => self.after_plan(ctx, p, ok),
            Job::Started => {}
            Job::Failed(m) => self.toast(ctx, m, true),
        }
    }

    /// 把 ZIP 裡的項目解到暫存資料夾，再開啟或放進剪貼簿。
    fn unzip(&mut self, ctx: &Context, zip: PathBuf, items: Vec<PathBuf>, open: bool) {
        let seq = ops::clipboard_sequence();
        self.background(ctx, move || match zipfs::extract_to_temp(&zip, &items, open) {
            Ok(v) if open => Job::OpenFiles(v),
            Ok(v) => Job::CopyFiles(v, seq),
            Err(m) => Job::Failed(m),
        });
    }

    /// ZIP 裡的東西不是真正的檔案，會改動或需要真實路徑的動作都不能做。
    fn zip_refuses(&self, a: &Action) -> bool {
        let here = matches!(self.st.tab().location, Location::Zip { .. });
        let inside = |p: &PathBuf| zipfs::inside(p).is_some();
        match a {
            Action::Cut
            | Action::Delete { .. }
            | Action::StartRename
            | Action::Compress
            | Action::Share
            | Action::Paste
            | Action::NewFolder
            | Action::NewTextFile
            | Action::ShelfPut { .. } => here,
            Action::SetTag(v, _) | Action::ShelfAdd(v) => v.iter().any(inside),
            Action::Properties(v) | Action::DragOut(v) | Action::ShowNativeMenu(MenuTarget::Items(v)) => {
                v.iter().any(inside)
            }
            Action::OpenWith(p)
            | Action::OpenTerminal(p)
            | Action::OpenWithCode(p)
            | Action::Pin(p)
            | Action::AddFavorite(p)
            | Action::Extract(p) => inside(p),
            Action::DropFiles { dest, .. } => inside(dest),
            _ => false,
        }
    }

    /// 記住目前資料夾的檢視；搜尋結果不算任何資料夾的。
    fn remember_view(&mut self) {
        let t = self.st.tab();
        if t.search_active.is_none() {
            let v = FolderView { view: t.view, sort: t.sort, ascending: t.ascending, group: t.group_by };
            self.views.set(&t.location.clone(), v);
        }
    }

    fn save_window(&mut self) {
        // 自動化測試沒有指定設定檔時，不可動到使用者的設定
        #[cfg(debug_assertions)]
        if self.dev.is_some() && std::env::var_os("EXPLORER_CONFIG").is_none() {
            return;
        }
        self.st.settings.window = window::placement(self.st.hwnd).or(self.st.settings.window);
        // 位置和分頁以最後關閉的視窗為準，沒變也要寫
        (self.saved_settings.window, self.saved_settings.active_tab) = (None, usize::MAX);
        self.saved_settings.tabs.clear();
        self.st.settings.tabs = self.st.tabs.iter().filter_map(|t| tab_to_text(&t.location)).collect();
        self.st.settings.active_tab = self.st.active;
        if self.st.settings.save_changes(&self.saved_settings) {
            self.saved_settings = self.st.settings.clone();
        }
    }

    fn commit_rename(&mut self, ctx: &Context, path: PathBuf, new_name: String) {
        let show_ext = self.st.settings.show_extensions;
        let t = self.st.tab_mut();
        t.rename = None;
        let Some(e) = t.entries.iter().find(|e| e.path == path) else { return };
        let shown = e.display_name(show_ext);
        let hidden_ext = e.name.get(shown.len()..).unwrap_or("").to_owned();
        // Windows 會忽略結尾的空白與句點
        let name = format!("{}{hidden_ext}", new_name.trim_start().trim_end_matches([' ', '.']));
        if name == e.name || new_name.trim().is_empty() {
            return;
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            self.toast(ctx, tr!("檔案名稱不可以包含下列任意字元：\\ / : * ? \" < > |"), true);
            return;
        }
        self.touch(std::slice::from_ref(&path));
        self.st.ops.rename(path, name);
    }

    // ───────── 鍵盤 ─────────

    fn shortcuts(&mut self, ctx: &Context, out: &mut Vec<Action>) {
        // 有文字框取得焦點時，只保留視窗層級的快速鍵
        let typing = ctx.egui_wants_keyboard_input();
        let busy = typing || self.st.context_menu.is_some() || self.st.tool.is_some() || egui::Popup::is_any_open(ctx);
        if self.st.preview.is_some() && !busy {
            ui::preview::keys(ctx, &mut self.st, out);
        }
        let (ctrl, shift, alt, none) = (Modifiers::COMMAND, Modifiers::SHIFT, Modifiers::ALT, Modifiers::NONE);
        // consume_key 會忽略多按的 Shift／Alt（Ctrl+Shift+N 會被當成 Ctrl+N），所以要求修飾鍵完全相同
        let hit = |m: Modifiers, k: Key| {
            ctx.input_mut(|i| {
                let now = i.modifiers;
                let same = now.command == m.command && now.shift == m.shift && now.alt == m.alt;
                same && i.consume_key(m, k)
            })
        };

        if self.st.settings.plugins.on(Plugin::Palette) && hit(ctrl | shift, Key::P) {
            out.push(if self.st.tool.is_some() { Action::CloseTool } else { Action::OpenTool(Tool::Palette) });
        }
        // 插件視窗開著時，後面的檔案清單不該有反應；Esc 由視窗自己處理
        if self.st.tool.is_some() {
            return;
        }
        // 修飾鍵較多的要先檢查
        if hit(ctrl | shift, Key::Tab) {
            let n = self.st.tabs.len();
            out.push(Action::ActivateTab((self.st.active + n - 1) % n));
        }
        if hit(ctrl, Key::Tab) {
            out.push(Action::ActivateTab((self.st.active + 1) % self.st.tabs.len()));
        }
        if hit(ctrl, Key::Comma) {
            out.push(Action::OpenSettings);
        }
        if hit(ctrl, Key::T) {
            out.push(Action::NewTab(None));
        }
        if hit(ctrl, Key::W) {
            out.push(Action::CloseTab(self.st.active));
        }
        if hit(ctrl, Key::N) {
            self.new_window();
        }
        if hit(ctrl, Key::L) || hit(alt, Key::D) || hit(none, Key::F4) {
            self.st.focus_address = true;
        }
        if hit(ctrl, Key::F) || hit(ctrl, Key::E) || hit(none, Key::F3) {
            self.st.focus_search = true;
        }
        if hit(none, Key::F5) || hit(ctrl, Key::R) {
            out.push(Action::Refresh);
        }
        if hit(none, Key::F11) {
            let full = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!full));
        }
        if hit(alt, Key::P) {
            out.push(Action::ToggleDetailsPane);
        }
        if hit(alt, Key::ArrowLeft) {
            out.push(Action::Back);
        }
        if hit(alt, Key::ArrowRight) {
            out.push(Action::Forward);
        }
        if hit(alt, Key::ArrowUp) {
            out.push(Action::Up);
        }
        let digits = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8];
        for (k, v) in digits.into_iter().zip(ViewMode::ALL) {
            if hit(ctrl | shift, k) {
                out.push(Action::SetView(v));
            }
        }
        ctx.input(|i| {
            if i.pointer.button_pressed(egui::PointerButton::Extra1) {
                out.push(Action::Back);
            }
            if i.pointer.button_pressed(egui::PointerButton::Extra2) {
                out.push(Action::Forward);
            }
        });

        if typing
            || self.st.context_menu.is_some()
            || self.st.tab().rename.is_some()
            || egui::Popup::is_any_open(ctx)
        {
            return;
        }
        out.extend(addon_host::hotkey(ctx, &self.st));
        if hit(ctrl | shift, Key::N) {
            out.push(Action::NewFolder);
        }
        if hit(ctrl | shift, Key::C) {
            out.push(Action::CopyPathText);
        }
        for (k, a) in [
            (Key::C, Action::Copy),
            (Key::X, Action::Cut),
            (Key::V, Action::Paste),
            (Key::A, Action::SelectAll),
            (Key::Z, Action::Undo),
            (Key::Y, Action::Redo),
            (Key::D, Action::Delete { permanent: false }),
        ] {
            if hit(ctrl, k) {
                out.push(a);
            }
        }
        if hit(shift, Key::Delete) {
            out.push(Action::Delete { permanent: true });
        }
        if hit(none, Key::Delete) {
            out.push(Action::Delete { permanent: false });
        }
        if hit(none, Key::F2) {
            out.push(Action::StartRename);
        }
        if hit(none, Key::Backspace) {
            out.push(Action::Back);
        }
        if hit(alt, Key::Enter) {
            out.push(Action::Properties(self.st.tab().selected_paths()));
        }
        if hit(none, Key::Enter) {
            let p = self.st.tab().selected_paths();
            if !p.is_empty() {
                out.push(Action::Open(p));
            }
        }
        if hit(none, Key::Escape) {
            if self.st.tab().search_active.is_some() {
                self.st.tab_mut().search_text.clear();
                out.push(Action::Search(String::new()));
            } else {
                out.push(Action::SelectNone);
            }
        }
    }

    fn new_window(&mut self) {
        // 自動化測試不可在使用者的畫面上開視窗
        #[cfg(debug_assertions)]
        if self.dev.is_some() {
            println!("new_window");
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            self.save_window();
            let mut c = std::process::Command::new(exe);
            c.arg("--cascade");
            if let Some(p) = self.st.tab().location.full_path() {
                c.arg(p);
            }
            let _ = c.spawn();
        }
    }

    /// 無邊框視窗的邊緣縮放。
    fn resize_edges(&self, ctx: &Context) {
        let (max, full) =
            ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.viewport().fullscreen.unwrap_or(false)));
        if max || full {
            return;
        }
        let Some(p) = ctx.input(|i| i.pointer.latest_pos()) else { return };
        if ctx.input(|i| i.pointer.any_down() && !i.pointer.any_pressed()) {
            return;
        }
        let r = ctx.content_rect();
        const E: f32 = 5.0;
        let (l, t) = (p.x < r.left() + E, p.y < r.top() + E);
        let (rt, b) = (p.x > r.right() - E, p.y > r.bottom() - E);
        use ResizeDirection as D;
        let (dir, cur) = match (l, rt, t, b) {
            (true, _, true, _) => (D::NorthWest, CursorIcon::ResizeNwSe),
            (_, true, true, _) => (D::NorthEast, CursorIcon::ResizeNeSw),
            (true, _, _, true) => (D::SouthWest, CursorIcon::ResizeNeSw),
            (_, true, _, true) => (D::SouthEast, CursorIcon::ResizeNwSe),
            (true, ..) => (D::West, CursorIcon::ResizeHorizontal),
            (_, true, ..) => (D::East, CursorIcon::ResizeHorizontal),
            (_, _, true, _) => (D::North, CursorIcon::ResizeVertical),
            (_, _, _, true) => (D::South, CursorIcon::ResizeVertical),
            _ => return,
        };
        ctx.set_cursor_icon(cur);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }

    fn show_toasts(&self, ctx: &Context) {
        let mut y = -34.0;
        for (i, t) in self.st.toasts.iter().enumerate() {
            let r = egui::Area::new(Id::unique(("toast", i)))
                .order(Order::Tooltip)
                .interactable(false)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, y))
                .show(ctx, |ui| {
                    Frame::popup(ui.style()).inner_margin(12.0).show(ui, |ui| {
                        ui.set_max_width(560.0);
                        ui.colored_label(if t.is_error { theme::c().error } else { theme::c().text }, &t.text);
                    });
                });
            y -= r.response.rect.height() + 8.0;
        }
    }
}

/// 換上配色，連同系統畫的視窗外框。
pub fn restyle(ctx: &Context, hwnd: isize, look: &Look, system_light: bool) {
    theme::apply(ctx, look, system_light);
    let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
    let (caption, border) = theme::window_frame();
    window::style(hwnd, theme::is_light(), rgb(caption), rgb(border));
}

/// 導覽到檔案時改為開啟所在資料夾並選取它。
fn split_file(loc: Location) -> (Location, Option<PathBuf>) {
    if let Location::Path(p) = &loc
        && !places::is_remote(p)
        && p.is_file()
        && let Some(d) = p.parent()
    {
        return (Location::Path(d.to_path_buf()), Some(p.clone()));
    }
    (loc, None)
}

fn use_view(t: &mut Tab, v: FolderView) {
    (t.view, t.sort, t.ascending, t.group_by) = (v.view, v.sort, v.ascending, v.group);
}

fn tab_to_text(l: &Location) -> Option<String> {
    Some(match l {
        Location::Home => "::home".into(),
        Location::ThisPc => "::pc".into(),
        Location::Gallery => "::gallery".into(),
        Location::Network => "::network".into(),
        _ => l.full_path()?.to_string_lossy().into_owned(),
    })
}

fn tab_from_text(t: &str) -> Option<Location> {
    match t {
        "::home" => Some(Location::Home),
        "::pc" => Some(Location::ThisPc),
        "::gallery" => Some(Location::Gallery),
        "::network" => Some(Location::Network),
        // 網路位置不在啟動時檢查，連不上時分頁會顯示原因
        _ if places::is_remote(Path::new(t)) => Some(Location::Path(t.into())),
        _ => places::resolve_text(t),
    }
}

/// 路徑指向 ZIP 或 ZIP 裡面時，換成可以瀏覽的位置。
fn settle(loc: Location) -> Location {
    let loc = match &loc {
        Location::Path(p) => zipfs::locate(p).unwrap_or(loc),
        _ => loc,
    };
    if let Location::Zip { file, .. } = &loc {
        zipfs::remember(file);
    }
    loc
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        // 最小化時關閉不會再畫 frame，只有這裡一定會執行
        if raw.viewport().close_requested() {
            self.save_window();
            self.st.sizes.save();
        }
        #[cfg(debug_assertions)]
        if let Some(d) = &mut self.dev {
            d.feed(raw);
        }
        // 把系統的拖放轉成滑鼠事件，之後就跟視窗內的拖放一樣處理
        self.external = drop::poll();
        if let Some(d) = &self.external {
            let ppp = ctx.pixels_per_point();
            let pos = egui::pos2(d.pos.0 as f32 / ppp, d.pos.1 as f32 / ppp);
            let modifiers = Modifiers { ctrl: d.ctrl, command: d.ctrl, shift: d.shift, ..Modifiers::NONE };
            raw.events.push(Event::ModifiersChanged(modifiers));
            raw.events.push(Event::PointerMoved(pos));
            if d.dropped {
                let button = egui::PointerButton::Primary;
                raw.events.push(Event::PointerButton { pos, button, pressed: false, modifiers });
            }
        } else if self.was_external {
            raw.events.push(Event::ModifiersChanged(Modifiers::NONE));
            raw.events.push(Event::PointerGone);
        }
        // 文字框有焦點時，把 Ctrl+C/X/V 轉回 egui 的文字剪貼簿事件
        if ctx.egui_wants_keyboard_input() {
            for e in &mut raw.events {
                if let Event::Key { key, pressed: true, modifiers, .. } = e
                    && modifiers.command
                    && !modifiers.alt
                    && !modifiers.shift
                {
                    match key {
                        Key::C => *e = Event::Copy,
                        Key::X => *e = Event::Cut,
                        Key::V => {
                            if let Some(t) = ops::clipboard_get_text() {
                                *e = Event::Paste(t.replace(['\r', '\n'], " "));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        match &self.external {
            Some(d) if !egui::DragAndDrop::has_any_payload(&ctx) => egui::DragAndDrop::set_payload(&ctx, d.paths.clone()),
            None if self.was_external => egui::DragAndDrop::clear_payload(&ctx),
            _ => {}
        }
        self.was_external = self.external.is_some();
        drop::reset_offer();
        self.power(&ctx);
        self.pace();
        let mut out: Vec<Action> = Vec::new();
        #[cfg(debug_assertions)]
        if let Some(d) = &mut self.dev {
            d.step(&ctx, &self.st, &mut out);
        }

        // Ctrl 加減號是 egui 自己處理的，把結果記回設定
        let zoom = (ctx.zoom_factor() * 100.0).round() as u16;
        if zoom != self.applied.zoom && self.st.settings.zoom == self.applied.zoom {
            (self.st.settings.zoom, self.applied.zoom) = (zoom, zoom);
        }

        self.poll(&ctx);
        self.st.update.poll(self.st.settings.update);
        match self.st.takeover.poll() {
            Some(takeover::Event::Broken(b)) if self.st.tool.is_none() => self.show_tool(ui::tools::OpenTool::takeover(Some(b))),
            Some(takeover::Event::Done(Ok(m))) if !m.is_empty() => self.toast(&ctx, m, false),
            Some(takeover::Event::Done(Err(m))) => self.toast(&ctx, m, true),
            _ => {}
        }
        let plain = self.st.tool.as_ref().is_some_and(|t| t.trusted());
        let look = self.st.host.look(&self.st.settings.look, plain);
        if look != self.look {
            restyle(&ctx, self.st.hwnd, &look, window::system_is_light());
            self.look = look.clone();
            ctx.request_repaint();
        }
        let hold = self.st.saves(|s| s.still);
        if look.whole {
            self.st.backdrop.paint(root, root.max_rect(), &look, hold);
        }
        self.st.icons.begin_frame(&ctx);
        self.shortcuts(&ctx, &mut out);

        ui::chrome::show_top(root, &mut self.st, &mut out);
        ui::chrome::show_status(root, &mut self.st, &mut out);
        let edge = self.st.settings.sidebar.then(|| ui::sidebar::show(root, &mut self.st, &mut out));
        if self.st.settings.details_pane {
            ui::details_pane::show(root, &mut self.st, &mut out);
        }
        ui::addons::side(root, &mut self.st, &mut out);
        let files = CentralPanel::default().frame(Frame::NONE).show(root, |ui| {
            if !look.whole {
                self.st.backdrop.paint(ui, ui.max_rect(), &look, hold);
            }
            ui.painter().rect_filled(ui.max_rect(), 0.0, theme::c().content);
            let searching = self.st.tab().search_active.is_some();
            match self.st.tab().location {
                Location::Home if !searching => ui::home::show_home(ui, &mut self.st, &mut out),
                Location::ThisPc if !searching => ui::home::show_this_pc(ui, &mut self.st, &mut out),
                _ => ui::files::show(ui, &mut self.st, &mut out),
            }
            ui.max_rect()
        });
        if let Some(e) = edge {
            ui::sidebar::draw_edge(root, e);
        }
        ui::addons::windows(&ctx, files.inner, &mut self.st, &mut out);
        ui::tools::show_disk(&ctx, files.inner, &mut self.st, &mut out);
        if self.st.preview.is_some() {
            ui::preview::show(&ctx, &mut self.st, &mut out);
        }
        make_room(&ctx, self.st.tool.is_some(), &mut self.tool_shown, &mut self.st.context_menu);
        if self.st.tool.is_some() {
            ui::tools::show(&ctx, &mut self.st, &mut out);
        }
        if self.st.context_menu.is_some() {
            ui::context_menu::show(&ctx, &mut self.st, &mut out);
        }
        self.show_toasts(&ctx);
        self.resize_edges(&ctx);

        // 從其他程式放進來的，說明放到了哪裡
        if self.external.as_ref().is_some_and(|d| d.dropped)
            && let Some(Action::DropFiles { paths, dest, copy }) = out.iter().find(|a| matches!(a, Action::DropFiles { .. }))
        {
            let (n, to) = (paths.len(), places::display_name(dest));
            let text = if *copy { trf!("複製 {} 個項目到「{}」", n, to) } else { trf!("移動 {} 個項目到「{}」", n, to) };
            self.toast(&ctx, text, false);
        }

        if !out.is_empty() {
            ctx.request_repaint();
        }
        for a in out {
            self.apply(&ctx, a);
        }
        self.apply_settings(&ctx);

        if let Some(t) = self.native_menu.take() {
            let dir = self.current_dir();
            let items = match t {
                MenuTarget::Items(v) => v,
                MenuTarget::Background => vec![],
            };
            match ops::native_context_menu(self.st.hwnd, dir.as_deref(), &items) {
                NativeMenuResult::None => {}
                NativeMenuResult::Rename => {
                    if let Some(p) = items.into_iter().next() {
                        self.begin_rename(p);
                    }
                }
                NativeMenuResult::Invoked => self.start_load(&ctx, true),
            }
            self.sync_clipboard();
        }
        if let Some(p) = self.drag_out.take() {
            match ops::drag_out(self.st.hwnd, &p, !p.iter().any(|p| self.is_guarded(p))) {
                Ok(true) => self.start_load(&ctx, true),
                Ok(false) => {}
                Err(m) => self.toast(&ctx, m, true),
            }
        }

        if self.st.settings != self.saved_settings
            && !ctx.input(|i| i.pointer.any_down())
            && self.save_retry.is_none_or(|(t, n)| t.elapsed() > SAVE_RETRY[n])
        {
            // 存不進去的話過一會再試；每個 frame 都試會卡住畫面
            if self.st.settings.save_changes(&self.saved_settings) {
                (self.saved_settings, self.save_retry) = (self.st.settings.clone(), None);
            } else {
                let n = self.save_retry.map_or(0, |(_, n)| (n + 1).min(SAVE_RETRY.len() - 1));
                if self.save_retry.is_none() {
                    self.toast(&ctx, not_saved(), true);
                }
                self.save_retry = Some((Instant::now(), n));
                ctx.request_repaint_after(SAVE_RETRY[n]);
            }
        }
        let title = self.st.tab().title();
        ctx.send_viewport_cmd_title(&title);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.st.sizes.save();
        self.st.host.shutdown();
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        theme::c().base.to_normalized_gamma_f32()
    }
}

/// 設定之類的視窗打開時收起所有選單，否則會疊在一起。
fn make_room(ctx: &Context, open: bool, shown: &mut bool, menu: &mut Option<ContextMenu>) {
    if open && !*shown {
        *menu = None;
        egui::Popup::close_all(ctx);
    }
    *shown = open;
}

trait TitleExt {
    fn send_viewport_cmd_title(&self, title: &str);
}
impl TitleExt for Context {
    /// 標題沒變就不送，避免每個 frame 都觸發重繪。
    fn send_viewport_cmd_title(&self, title: &str) {
        let id = Id::unique("last_title");
        if self.data(|d| d.get_temp::<String>(id)).as_deref() != Some(title) {
            self.data_mut(|d| d.insert_temp(id, title.to_owned()));
            self.send_viewport_cmd(ViewportCommand::Title(title.to_owned()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_closes_menus() {
        let ctx = Context::default();
        let menu = || Some(ContextMenu { pos: egui::Pos2::ZERO, target: MenuTarget::Background, opened_frame: 0 });
        let (mut shown, mut m) = (false, menu());
        make_room(&ctx, false, &mut shown, &mut m);
        assert!(m.is_some());
        egui::Popup::open_id(&ctx, Id::unique("p"));
        make_room(&ctx, true, &mut shown, &mut m);
        assert!(m.is_none() && !egui::Popup::is_any_open(&ctx));
        // 視窗自己的下拉選單不受影響
        egui::Popup::open_id(&ctx, Id::unique("p"));
        make_room(&ctx, true, &mut shown, &mut m);
        assert!(egui::Popup::is_any_open(&ctx));
    }

    #[test]
    fn nothing_follows_a_failed_plan() {
        let steps = vec![
            Step::CopyText("t".into()),
            Step::OpenUrl("https://example.com".into()),
            Step::Open("a.txt".into()),
            Step::Run("x.exe".into(), vec![]),
        ];
        let next = |steps: &[Step]| AfterPlan { name: "n".into(), idle: false, steps: steps.to_vec(), text: "完成".into(), folder: None };
        let (p, why) = next(&steps).settle(false);
        assert!(p.steps.is_empty() && p.text.is_empty() && why.is_some());
        // 沒有略過任何事時，檔案操作自己的錯誤訊息就夠了
        let (p, why) = next(&[]).settle(false);
        assert!(p.text.is_empty() && why.is_none());
        let (p, why) = next(&steps).settle(true);
        assert_eq!((p.steps, p.text.as_str(), why), (steps, "完成", None));
    }
}
