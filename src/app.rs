//! 主程式：持有狀態、排版、鍵盤快速鍵、執行所有 `Action`。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use eframe::egui::{
    self, Align2, CentralPanel, Context, CursorIcon, Event, Frame, Id, Key, Modifiers, Order,
    ResizeDirection, Ui, ViewportCommand, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::backend::icons::IconCache;
use crate::backend::listing::{self, Arrange, LoadMsg, Watcher};
use crate::backend::ops::{self, NativeMenuResult, OpEvent, OpKind, Ops};
use crate::backend::places::{self, Places};
use crate::backend::{drop, netdrive, window, zipfs};
use crate::model::*;
use crate::plugins::{Plugin, Tool};
use crate::settings::Settings;
use crate::views::{FolderView, Views};
use crate::{theme, ui};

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
    Failed(String),
}

pub struct App {
    st: AppState,
    watcher: Watcher,
    next_tab_id: u64,
    saved_settings: Settings,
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
    #[cfg(debug_assertions)]
    dev: Option<crate::dev::DevScript>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        start: Option<String>,
        cascade: bool,
        #[cfg(debug_assertions)] dev: Option<crate::dev::DevScript>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        let settings = Settings::load();
        let light = window::system_is_light();
        theme::install(ctx, light);
        window::install(hwnd, ctx, light);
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
            if p.maximized && ok && !cascade {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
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
                preview: None,
                tags: crate::tags::Tags::load(),
                shelf: vec![],
                sizes: crate::backend::scan::Sizes::new(ctx),
                settings: settings.clone(),
            },
            watcher: Watcher::new(ctx),
            next_tab_id: 1,
            saved_settings: settings,
            views: Views::load(),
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
            #[cfg(debug_assertions)]
            dev,
        };
        match start.as_deref().and_then(places::resolve_text) {
            Some(loc) => app.open_tab(ctx, loc),
            None => {
                if !cascade && app.st.settings.plugins.on(Plugin::RestoreTabs) {
                    let (tabs, active) = (app.st.settings.tabs.clone(), app.st.settings.active_tab);
                    for l in tabs.iter().take(50).filter_map(|t| tab_from_text(t)) {
                        app.open_tab(ctx, l);
                    }
                    if !app.st.tabs.is_empty() {
                        app.activate(ctx, active.min(app.st.tabs.len() - 1));
                    }
                }
                if app.st.tabs.is_empty() {
                    app.open_tab(ctx, Location::Home);
                }
            }
        }
        app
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
            (Some(q), _) => Some(listing::search(&t.location, q, ctx)),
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
            let light = window::system_is_light();
            if light != theme::is_light() {
                theme::apply(ctx, light);
                window::style(self.st.hwnd, light);
            }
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
        self.st.tags.moved(&moved);
        for (from, to) in &moved {
            if self.shelf_leaving.remove(from) {
                self.st.shelf.retain(|p| p != from);
            }
            for p in &mut self.st.shelf {
                if let Some(r) = crate::tags::under(p, from) {
                    *p = if r.as_os_str().is_empty() { to.clone() } else { to.join(r) };
                }
            }
        }
        if events.iter().any(|e| matches!(e, OpEvent::Done { kind: OpKind::Rename | OpKind::Undo | OpKind::Redo, .. })) {
            self.follow_renames(&moved);
        }
        for ev in events {
            match ev {
                OpEvent::Done { kind, created } => {
                    if kind == OpKind::Move {
                        self.finish_cut();
                    }
                    self.update_search_results();
                    self.extracted = created.first().filter(|_| kind == OpKind::Extract).cloned();
                    if kind == OpKind::ExtractItems
                        && let Some(d) = created.first().and_then(|p| p.parent())
                        && self.current_dir().as_deref() != Some(d)
                    {
                        self.toast(ctx, format!("已解壓縮到「{}」", places::display_name(d)), false);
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
        }
        self.was_focused = focused;

        let now = ctx.input(|i| i.time);
        self.st.toasts.retain(|t| t.until > now);
        if !self.st.toasts.is_empty() {
            ctx.request_repaint_after_secs(0.5);
        }
    }

    fn after_load(&mut self, i: usize) {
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
        let until = ctx.input(|i| i.time) + if is_error { 6.0 } else { 2.5 };
        self.st.toasts.push(Toast { text: text.into(), is_error, until });
    }

    fn is_guarded(&self, p: &Path) -> bool {
        let page = matches!(self.st.tab().location, Location::Home | Location::ThisPc);
        places::is_protected(p) || (page && self.st.places.is_pinned(p))
    }

    /// 常用頁和本機頁的選取可能是「下載」這類系統資料夾或整顆磁碟，不可讓 Delete 誤刪。
    fn refuse_protected(&mut self, ctx: &Context, paths: &[PathBuf]) -> bool {
        let bad = paths.iter().find(|p| self.is_guarded(p)).cloned();
        if let Some(p) = &bad {
            self.toast(ctx, format!("「{}」是系統或釘選的資料夾，無法在這裡刪除或搬移。", places::display_name(p)), true);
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
            self.toast(ctx, "ZIP 裡的項目是唯讀的，請先解壓縮再操作。", true);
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
            Action::NavigateText(s) => match places::resolve_text(&s) {
                Some(l) => self.navigate(ctx, l),
                None => self.toast(ctx, format!("Windows 找不到「{}」。請檢查拼字，然後再試一次。", s.trim()), true),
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
            Action::NewTab(l) => self.open_tab(ctx, l.unwrap_or(Location::Home)),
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
                for i in 0..self.st.tabs.len() {
                    self.arrange(i);
                }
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
                        self.toast(ctx, "無法存取剪貼簿", true);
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
                    self.toast(ctx, "已複製路徑", false);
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
                    _ => {}
                }
            }
            Action::OpenTool(t) => {
                if self.st.settings.plugins.on(t.plugin()) {
                    self.st.preview = None;
                    self.st.tool = Some(ui::tools::OpenTool::new(t, ctx, &self.st));
                }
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
            Action::SetTag(paths, color) => self.st.tags.set(&paths, color),
            Action::ShelfAdd(paths) => {
                let mut n = 0;
                for p in paths {
                    if p.parent().is_some() && !self.st.shelf.contains(&p) {
                        self.st.shelf.push(p);
                        n += 1;
                    }
                }
                let text = if n > 0 { format!("已把 {n} 個項目加入暫存籃") } else { "已經在暫存籃裡了".into() };
                self.toast(ctx, text, false);
            }
            Action::ShelfRemove(p) => self.st.shelf.retain(|x| *x != p),
            Action::ShelfClear => self.st.shelf.clear(),
            Action::ShelfPut { copy } => {
                let paths = self.st.shelf.clone();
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
                self.toast(ctx, "已複製", false);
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
                self.toast(ctx, "檔案操作進行中，完成後才能復原或重做。", false);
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
            self.toast(ctx, format!("一次最多開啟 {MAX_OPEN} 個項目。"), true);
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
                self.toast(ctx, "解壓縮期間剪貼簿已有新內容，沒有取代它。", false);
            }
            Job::CopyFiles(v, _) => {
                if ops::clipboard_set_files(self.st.hwnd, &v, false) {
                    self.st.cut.clear();
                    self.st.can_paste = true;
                    self.toast(ctx, format!("已複製 {} 個項目", v.len()), false);
                } else {
                    self.toast(ctx, "無法存取剪貼簿", true);
                }
            }
            Job::DriveConnected(c) => {
                self.st.places.drives_plugged();
                self.open_tab(ctx, Location::Path(PathBuf::from(format!("{c}:\\"))));
            }
            Job::DrivesChanged => self.st.places.drives_plugged(),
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
        self.st.settings.save_changes(&self.saved_settings);
        self.saved_settings = self.st.settings.clone();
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
            self.toast(ctx, "檔案名稱不可以包含下列任意字元：\\ / : * ? \" < > |", true);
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
        let mut out: Vec<Action> = Vec::new();
        #[cfg(debug_assertions)]
        if let Some(d) = &mut self.dev {
            d.step(&ctx, &self.st, &mut out);
        }

        self.poll(&ctx);
        self.st.icons.begin_frame(&ctx);
        self.shortcuts(&ctx, &mut out);

        ui::chrome::show_top(root, &mut self.st, &mut out);
        ui::chrome::show_status(root, &mut self.st, &mut out);
        let edge = ui::sidebar::show(root, &mut self.st, &mut out);
        if self.st.settings.details_pane {
            ui::details_pane::show(root, &mut self.st, &mut out);
        }
        CentralPanel::default().frame(Frame::NONE.fill(theme::c().bg)).show(root, |ui| {
            let searching = self.st.tab().search_active.is_some();
            match self.st.tab().location {
                Location::Home if !searching => ui::home::show_home(ui, &mut self.st, &mut out),
                Location::ThisPc if !searching => ui::home::show_this_pc(ui, &mut self.st, &mut out),
                _ => ui::files::show(ui, &mut self.st, &mut out),
            }
        });
        ui::sidebar::draw_edge(root, edge);
        if self.st.preview.is_some() {
            ui::preview::show(&ctx, &mut self.st, &mut out);
        }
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
            let verb = if *copy { "複製" } else { "移動" };
            let text = format!("{verb} {} 個項目到「{}」", paths.len(), places::display_name(dest));
            self.toast(&ctx, text, false);
        }

        if !out.is_empty() {
            ctx.request_repaint();
        }
        for a in out {
            self.apply(&ctx, a);
        }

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
        if let Some(p) = self.drag_out.take()
            && ops::drag_out(&p, !p.iter().any(|p| self.is_guarded(p)))
        {
            self.start_load(&ctx, true);
        }

        if self.st.settings != self.saved_settings && !ctx.input(|i| i.pointer.any_down()) {
            self.st.settings.save_changes(&self.saved_settings);
            self.saved_settings = self.st.settings.clone();
        }
        let title = self.st.tab().title();
        ctx.send_viewport_cmd_title(&title);
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        theme::c().bg.to_normalized_gamma_f32()
    }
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

