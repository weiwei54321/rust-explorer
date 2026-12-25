//! 主程式：持有狀態、排版、鍵盤快速鍵、執行所有 `Action`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align2, CentralPanel, Context, CursorIcon, Event, Frame, Id, Key, Modifiers, Order,
    ResizeDirection, Ui, ViewportCommand, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::backend::icons::IconCache;
use crate::backend::listing::{self, Arrange, LoadMsg, Watcher};
use crate::backend::ops::{self, NativeMenuResult, OpEvent, OpKind, Ops};
use crate::backend::places::{self, Places};
use crate::model::*;
use crate::settings::Settings;
use crate::{theme, ui};

pub struct App {
    st: AppState,
    watcher: Watcher,
    next_tab_id: u64,
    saved_settings: Settings,
    styled: bool,
    was_focused: bool,
    /// 操作完成、重新整理後要選取的項目
    select_after_load: Vec<PathBuf>,
    rename_after_load: bool,
    /// 搜尋結果中正在被刪除／搬移／改名的項目；完成後就地更新，不重跑整個搜尋
    touched: Vec<PathBuf>,
    /// 檔案操作開始時的分頁、位置與選取；使用者之後改了選取就不可再搶走
    op_from: Option<(u64, Location, HashSet<PathBuf>)>,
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
        #[cfg(debug_assertions)] dev: Option<crate::dev::DevScript>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        };
        let settings = Settings::load();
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
                settings: settings.clone(),
            },
            watcher: Watcher::new(ctx),
            next_tab_id: 1,
            saved_settings: settings,
            styled: false,
            was_focused: true,
            select_after_load: vec![],
            rename_after_load: false,
            touched: vec![],
            op_from: None,
            native_menu: None,
            drag_out: None,
            #[cfg(debug_assertions)]
            dev,
        };
        let loc = start.as_deref().and_then(places::resolve_text).unwrap_or(Location::Home);
        app.open_tab(ctx, loc);
        app
    }

    // ───────── 分頁與導覽 ─────────

    fn open_tab(&mut self, ctx: &Context, loc: Location) {
        let (loc, reveal) = split_file(loc);
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = Tab {
            id,
            view: default_view(&loc, self.st.settings.default_view),
            sort: if loc == Location::Gallery { SortKey::Modified } else { SortKey::Name },
            ascending: loc != Location::Gallery,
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
            group_by: None,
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
        let (loc, reveal) = split_file(loc);
        self.navigate_select(ctx, loc, reveal.into_iter().collect());
    }

    /// 導覽，載入後選取 `select`。
    fn navigate_select(&mut self, ctx: &Context, loc: Location, select: Vec<PathBuf>) {
        let default = self.st.settings.default_view;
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
        Self::arrive(t, loc, default);
        self.select_after_load = select;
        self.rename_after_load = false;
        self.start_load(ctx, false);
    }

    fn arrive(t: &mut Tab, loc: Location, default: ViewMode) {
        if loc == Location::Gallery || t.location == Location::Gallery {
            t.view = default_view(&loc, default);
            t.sort = if loc == Location::Gallery { SortKey::Modified } else { SortKey::Name };
            t.ascending = loc != Location::Gallery;
        }
        t.location = loc;
        t.search_text.clear();
        t.search_active = None;
        t.filter.clear();
        t.selection = Selection::default();
        t.rename = None;
        t.scroll_to = None;
    }

    fn history(&mut self, ctx: &Context, back: bool) {
        let default = self.st.settings.default_view;
        let t = self.st.tab_mut();
        // 搜尋結果中按「上一頁」先回到原資料夾
        if back && t.search_active.is_some() {
            let loc = t.location.clone();
            Self::arrive(t, loc, default);
            self.start_load(ctx, false);
            return;
        }
        let Some(loc) = (if back { t.back.pop() } else { t.forward.pop() }) else { return };
        let from = t.location.clone();
        if back { t.forward.push(from.clone()) } else { t.back.push(from.clone()) }
        Self::arrive(t, loc, default);
        // 返回上層時，選取剛才離開的資料夾
        self.select_after_load = from.path().map(Path::to_path_buf).into_iter().collect();
        self.rename_after_load = false;
        self.start_load(ctx, false);
    }

    /// `keep` = 重新整理：保留舊內容直到新資料到齊。
    fn start_load(&mut self, ctx: &Context, keep: bool) {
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

        for ev in self.st.ops.poll() {
            match ev {
                OpEvent::Done { kind, created } => {
                    if kind == OpKind::Move {
                        self.finish_cut();
                    }
                    self.update_search_results(kind, &created);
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
                    self.reload_after_op(ctx, matches!(kind, OpKind::Undo | OpKind::Redo));
                    self.st.places.refresh();
                }
                OpEvent::Failed { kind, message } => {
                    self.toast(ctx, message, true);
                    self.update_search_results(kind, &[]);
                    self.reload_after_op(ctx, false);
                }
                OpEvent::Cancelled => {
                    self.update_search_results(OpKind::Delete, &[]);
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

    fn update_search_results(&mut self, kind: OpKind, created: &[PathBuf]) {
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
            if let (OpKind::Rename, [new]) = (kind, created) {
                for e in t.entries.iter_mut().filter(|e| gone.contains(&e.path)) {
                    e.path = new.clone();
                    e.name = new.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                }
            } else {
                t.entries.retain(|e| !gone.contains(&e.path));
            }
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
        if matches!(
            action,
            Action::Paste
                | Action::NewFolder
                | Action::NewTextFile
                | Action::Compress
                | Action::Extract(_)
                | Action::CommitRename { .. }
                | Action::DropFiles { .. }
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
                    let from = self.st.tab().location.path().map(Path::to_path_buf);
                    self.navigate_select(ctx, p, from.into_iter().collect());
                }
            }
            Action::Refresh => {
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
                if self.st.tab().location != Location::Gallery {
                    self.st.settings.default_view = v;
                }
            }
            Action::SetSort(k) => {
                let t = self.st.tab_mut();
                if t.sort != k {
                    t.sort = k;
                    t.ascending = matches!(k, SortKey::Name | SortKey::Type);
                }
                self.arrange(self.st.active);
            }
            Action::SetAscending(a) => {
                self.st.tab_mut().ascending = a;
                self.arrange(self.st.active);
            }
            Action::SetGroup(g) => {
                self.st.tab_mut().group_by = g;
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
                if !paths.is_empty() {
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
        let (dirs, files): (Vec<PathBuf>, Vec<PathBuf>) = paths.into_iter().partition(|p| {
            known.get(p.as_path()).copied().unwrap_or_else(|| is_place(p) || (!places::is_remote(p) && p.is_dir()))
        });
        for f in &files {
            ops::open(self.st.hwnd, f);
        }
        let mut dirs = dirs.into_iter();
        if files.is_empty()
            && let Some(first) = dirs.next()
        {
            self.navigate(ctx, Location::Path(first));
        }
        // 一次開多個資料夾：其餘開在新分頁，焦點留在第一個
        let keep = self.st.active;
        let mut opened = false;
        for d in dirs {
            self.open_tab(ctx, Location::Path(d));
            opened = true;
        }
        if opened {
            self.st.active = keep;
            self.watch_active();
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
        let (ctrl, shift, alt, none) = (Modifiers::COMMAND, Modifiers::SHIFT, Modifiers::ALT, Modifiers::NONE);
        // consume_key 會忽略多按的 Shift／Alt（Ctrl+Shift+N 會被當成 Ctrl+N），所以要求修飾鍵完全相同
        let hit = |m: Modifiers, k: Key| {
            ctx.input_mut(|i| {
                let now = i.modifiers;
                let same = now.command == m.command && now.shift == m.shift && now.alt == m.alt;
                same && i.consume_key(m, k)
            })
        };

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

    fn new_window(&self) {
        // 自動化測試不可在使用者的畫面上開視窗
        #[cfg(debug_assertions)]
        if self.dev.is_some() {
            println!("new_window");
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let mut c = std::process::Command::new(exe);
            if let Some(p) = self.st.tab().location.path() {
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
                        ui.colored_label(if t.is_error { theme::ERROR } else { theme::TEXT }, &t.text);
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

fn default_view(loc: &Location, default: ViewMode) -> ViewMode {
    if *loc == Location::Gallery { ViewMode::Large } else { default }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &Context, raw: &mut egui::RawInput) {
        #[cfg(debug_assertions)]
        if let Some(d) = &mut self.dev {
            d.feed(raw);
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
        if !self.styled {
            self.styled = true;
            ops::style_window(self.st.hwnd);
        }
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
        ui::sidebar::show(root, &mut self.st, &mut out);
        if self.st.settings.details_pane {
            ui::details_pane::show(root, &mut self.st, &mut out);
        }
        CentralPanel::default().frame(Frame::NONE.fill(theme::BG)).show(root, |ui| {
            let searching = self.st.tab().search_active.is_some();
            match self.st.tab().location {
                Location::Home if !searching => ui::home::show_home(ui, &mut self.st, &mut out),
                Location::ThisPc if !searching => ui::home::show_this_pc(ui, &mut self.st, &mut out),
                _ => ui::files::show(ui, &mut self.st, &mut out),
            }
        });
        if self.st.context_menu.is_some() {
            ui::context_menu::show(&ctx, &mut self.st, &mut out);
        }
        self.show_toasts(&ctx);
        self.resize_edges(&ctx);

        // 從其他程式拖進來的檔案：放進目前資料夾
        let dropped: Vec<PathBuf> =
            ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty()
            && let Some(dest) = self.current_dir()
        {
            // 系統沒有告訴我們放開的位置，一律放進目前資料夾；所以預設用複製，來源不會消失
            let (ctrl, shift) = ctx.input(|i| (i.modifiers.ctrl, i.modifiers.shift));
            // 從這裡拖出去又拖回來，不該產生複本
            let same_dir = dropped.iter().all(|p| p.parent() == Some(dest.as_path()));
            if !same_dir || ctrl {
                let verb = if shift { "移動" } else { "複製" };
                self.toast(&ctx, format!("{verb} {} 個項目到「{}」", dropped.len(), places::display_name(&dest)), false);
                out.push(Action::DropFiles { paths: dropped, dest, copy: !shift });
            }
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
            self.st.settings.save();
            self.saved_settings = self.st.settings.clone();
        }
        let title = self.st.tab().title();
        ctx.send_viewport_cmd_title(&title);
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        theme::BG.to_normalized_gamma_f32()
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

