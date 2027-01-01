//! 檔案操作（IFileOperation）、剪貼簿、開啟、內容、原生右鍵選單、OLE 拖曳。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use eframe::egui::Context;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HRESULT, HSTRING, Interface, PCSTR, PCWSTR, PWSTR, Result as WinResult, w};

use archive::{compress_job, extract_items_job, extract_job};
pub(super) use archive::{from_acp, mark_of_the_web};
pub(super) use clip::parse_hdrop;
use sink::SINK_VTBL;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpKind {
    Copy,
    Move,
    Delete,
    Rename,
    NewFolder,
    NewFile,
    Compress,
    Extract,
    /// 只解出 ZIP 裡選取的項目
    ExtractItems,
    /// 自訂插件排好的一串動作
    Plan,
    Undo,
    Redo,
}

#[derive(Clone, Debug)]
pub enum OpEvent {
    /// 完成；`created` 是產生的新路徑（貼上後要選取、新增後要進入重新命名）
    Done { kind: OpKind, created: Vec<PathBuf> },
    #[allow(dead_code)]
    Failed { kind: OpKind, message: String },
    Cancelled,
}

// ───────────── 復原紀錄 ─────────────

/// 一個已完成、可以反轉的步驟。反轉後得到的也是 `Step`，因此復原與重做是同一套程式。
#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// 重新命名或移動；反轉 = 搬回去
    Moved { from: PathBuf, to: PathBuf },
    /// 我們讓它出現的項目；反轉 = 丟到資源回收筒
    Present(PathBuf),
    /// 我們新增的空資料夾；反轉 = 移除，裡面有別的東西就不動
    Folder(PathBuf),
    /// 移除了的空資料夾；反轉 = 重新建立
    NoFolder(PathBuf),
    /// 在資源回收筒裡的項目；反轉 = 還原。`bin` 是 $Recycle.Bin 內的實際路徑
    Binned { original: PathBuf, bin: Option<PathBuf> },
}

type Record = Vec<Step>;
const HISTORY_LIMIT: usize = 100;

struct JobOut {
    event: OpEvent,
    /// 完成的步驟（一般操作 → 復原堆疊；復原 → 重做堆疊，反之亦然）
    steps: Record,
    /// 復原／重做沒做完、之後還能再試的部分，放回原本的堆疊
    leftover: Record,
}

impl JobOut {
    fn done(kind: OpKind, created: Vec<PathBuf>, steps: Record) -> Self {
        JobOut { event: OpEvent::Done { kind, created }, steps, leftover: vec![] }
    }
    fn failed(kind: OpKind, message: impl Into<String>) -> Self {
        JobOut { event: OpEvent::Failed { kind, message: message.into() }, steps: vec![], leftover: vec![] }
    }
}

#[derive(Clone, Copy)]
struct Env {
    hwnd: isize,
    /// 不顯示任何系統介面（只給測試用）
    quiet: bool,
}

#[derive(Default)]
struct Shared {
    active: AtomicUsize,
    /// 程式正在結束：不再啟動子程式，做到一半的壓縮／解壓縮一律當成失敗並清掉
    closing: std::sync::atomic::AtomicBool,
    /// 執行中的 tar／powershell，結束程式時要能中止
    kids: Mutex<HashMap<usize, std::process::Child>>,
}

pub struct Ops {
    ctx: Context,
    env: Env,
    shared: Arc<Shared>,
    tx: Sender<(OpKind, JobOut)>,
    rx: Receiver<(OpKind, JobOut)>,
    undo: Vec<Record>,
    redo: Vec<Record>,
    /// 復原／重做必須依序執行，否則連按兩次 Ctrl+Z 會互相踩到
    history_busy: bool,
    history_queue: VecDeque<OpKind>,
    /// 進行中的一般操作數（不含復原／重做）
    running: usize,
    /// 改了位置的項目，讓標籤之類依路徑記錄的東西能跟著更新
    moved: Vec<(PathBuf, PathBuf)>,
    /// 剛才的復原或重做一步也沒退成；再按一次就略過，否則更早的步驟永遠輪不到
    stuck: Option<OpKind>,
}

impl Ops {
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        Ops {
            ctx: ctx.clone(),
            env: Env { hwnd: 0, quiet: false },
            shared: Arc::default(),
            tx,
            rx,
            undo: vec![],
            redo: vec![],
            history_busy: false,
            history_queue: VecDeque::new(),
            running: 0,
            moved: vec![],
            stuck: None,
        }
    }
    /// 系統對話框（進度、衝突、確認）的擁有者視窗
    pub fn set_hwnd(&mut self, hwnd: isize) {
        self.env.hwnd = hwnd;
    }
    pub fn poll(&mut self) -> Vec<OpEvent> {
        let mut out = vec![];
        while let Ok((kind, mut job)) = self.rx.try_recv() {
            if !matches!(kind, OpKind::Undo | OpKind::Redo) {
                self.running = self.running.saturating_sub(1);
            }
            let mut moved: Vec<_> = job
                .steps
                .iter()
                .filter_map(|s| match s {
                    Step::Moved { from, to } => Some((from.clone(), to.clone())),
                    _ => None,
                })
                .collect();
            self.moved.append(&mut moved);
            let before = self.stuck.take();
            if let (OpKind::Undo | OpKind::Redo, OpEvent::Failed { message, .. }) = (kind, &mut job.event)
                && job.steps.is_empty()
                && !job.leftover.is_empty()
            {
                // 連按的後面幾下是在看到訊息之前按的，不能當成同意略過
                self.history_queue.clear();
                if before == Some(kind) {
                    job.leftover.clear();
                    *message = trf!("{}（已略過這一步）", message);
                } else {
                    self.stuck = Some(kind);
                    *message = trf!("{}（再按一次會略過這一步）", message);
                }
            }
            match kind {
                OpKind::Undo | OpKind::Redo => {
                    self.history_busy = false;
                    let (origin, other) = match kind {
                        OpKind::Undo => (&mut self.undo, &mut self.redo),
                        _ => (&mut self.redo, &mut self.undo),
                    };
                    push_record(other, job.steps);
                    push_record(origin, job.leftover);
                }
                _ if !job.steps.is_empty() => {
                    push_record(&mut self.undo, job.steps);
                    self.redo.clear();
                }
                _ => {}
            }
            out.push(job.event);
        }
        while !self.history_busy
            && let Some(kind) = self.history_queue.pop_front()
        {
            self.start_history(kind);
        }
        out
    }

    /// 上次呼叫之後搬過或改過名的項目，依發生順序
    pub fn take_moved(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.moved)
    }

    /// 還有檔案操作在進行（關閉視窗前可用來提醒使用者）
    #[allow(dead_code)]
    pub fn is_busy(&self) -> bool {
        self.shared.active.load(Ordering::SeqCst) > 0
    }

    fn spawn(&mut self, kind: OpKind, job: impl FnOnce(Env, &Arc<Shared>) -> JobOut + Send + 'static) {
        if !matches!(kind, OpKind::Undo | OpKind::Redo) {
            self.running += 1;
        }
        let (tx, ctx, env, shared) = (self.tx.clone(), self.ctx.clone(), self.env, self.shared.clone());
        shared.active.fetch_add(1, Ordering::SeqCst);
        let run = move || {
            let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sta(|| job(env, &shared))))
                .unwrap_or_else(|_| JobOut::failed(kind, tr!("操作發生未預期的錯誤")));
            let _ = tx.send((kind, out));
            shared.active.fetch_sub(1, Ordering::SeqCst);
            ctx.request_repaint();
        };
        if std::thread::Builder::new().name(format!("op-{kind:?}")).spawn(run).is_err() {
            self.shared.active.fetch_sub(1, Ordering::SeqCst);
            let _ = self.tx.send((kind, JobOut::failed(kind, tr!("無法建立背景執行緒"))));
        }
    }

    // 以下全部立即返回，在背景執行，完成後由 poll() 回報
    pub fn copy(&mut self, src: Vec<PathBuf>, dest: PathBuf) {
        self.spawn(OpKind::Copy, move |env, _| copy_job(env, src, dest));
    }
    pub fn move_to(&mut self, src: Vec<PathBuf>, dest: PathBuf) {
        self.spawn(OpKind::Move, move |env, _| move_job(env, src, dest));
    }
    pub fn delete(&mut self, paths: Vec<PathBuf>, permanent: bool) {
        self.spawn(OpKind::Delete, move |env, _| delete_job(env, paths, permanent));
    }
    pub fn rename(&mut self, path: PathBuf, new_name: String) {
        self.spawn(OpKind::Rename, move |env, _| rename_job(env, path, new_name));
    }
    /// 一次改很多個名稱；整批算一個復原步驟
    pub fn rename_many(&mut self, items: Vec<(PathBuf, String)>) {
        self.spawn(OpKind::Rename, move |env, _| rename_many_job(env, items));
    }
    /// 依序執行自訂插件的動作；整批算一個復原步驟，其中一個失敗就停在那裡。
    /// `then` 在背景執行緒呼叫，true = 全部成功。
    pub fn run_plan(&mut self, steps: Vec<Planned>, guard: Bounds, then: impl FnOnce(bool) + Send + 'static) {
        self.spawn(OpKind::Plan, move |env, _| {
            let out = plan_job(env, steps, &guard);
            then(matches!(out.event, OpEvent::Done { .. }));
            out
        });
    }
    pub fn new_folder(&mut self, dir: PathBuf) {
        self.spawn(OpKind::NewFolder, move |env, _| new_job(env, dir, true));
    }
    pub fn new_text_file(&mut self, dir: PathBuf) {
        self.spawn(OpKind::NewFile, move |env, _| new_job(env, dir, false));
    }
    /// 壓縮成同資料夾的 .zip
    pub fn compress(&mut self, paths: Vec<PathBuf>) {
        self.spawn(OpKind::Compress, move |_, sh| compress_job(sh, paths));
    }
    /// 解壓縮到同名資料夾
    pub fn extract(&mut self, zip: PathBuf) {
        self.spawn(OpKind::Extract, move |_, sh| extract_job(sh, zip));
    }
    /// 把 ZIP 裡選取的項目（假路徑）解到 `dest`
    pub fn extract_items(&mut self, zip: PathBuf, items: Vec<PathBuf>, dest: PathBuf) {
        self.spawn(OpKind::ExtractItems, move |_, sh| extract_items_job(sh, zip, items, dest));
    }
    /// 一般操作進行中時，堆疊頂端還是更早的操作；這時復原會動到使用者沒想到的檔案。
    pub fn history_ready(&self) -> bool {
        self.running == 0
    }
    pub fn undo(&mut self) {
        self.history_queue.push_back(OpKind::Undo);
        if !self.history_busy {
            self.next_history();
        }
    }
    pub fn redo(&mut self) {
        self.history_queue.push_back(OpKind::Redo);
        if !self.history_busy {
            self.next_history();
        }
    }
    #[allow(dead_code)]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    #[allow(dead_code)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn next_history(&mut self) {
        if let Some(kind) = self.history_queue.pop_front() {
            self.start_history(kind);
        }
    }
    fn start_history(&mut self, kind: OpKind) {
        let stack = if kind == OpKind::Undo { &mut self.undo } else { &mut self.redo };
        if let Some(rec) = stack.pop() {
            self.history_busy = true;
            self.spawn(kind, move |env, _| invert_job(env, kind, rec));
        }
    }
}

impl Drop for Ops {
    /// 直接結束行程會留下複製到一半的檔案，所以先隱藏主視窗、等操作做完（進度視窗仍看得到、可取消）。
    fn drop(&mut self) {
        if !self.is_busy() {
            return;
        }
        self.shared.closing.store(true, Ordering::SeqCst);
        for k in lock(&self.shared.kids).values_mut() {
            let _ = k.kill();
        }
        if self.env.hwnd != 0 {
            unsafe { _ = ShowWindow(hwnd(self.env.hwnd), SW_HIDE) };
        }
        while self.is_busy() {
            // 對話框的擁有者在本執行緒，必須持續處理送來的訊息，否則會互相卡死
            unsafe {
                let mut m = MSG::default();
                _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn push_record(stack: &mut Vec<Record>, rec: Record) {
    if !rec.is_empty() {
        stack.push(rec);
        if stack.len() > HISTORY_LIMIT {
            stack.remove(0);
        }
    }
}

// ───────────── 小工具 ─────────────

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn opt_hwnd(h: isize) -> Option<HWND> {
    (h != 0).then(|| hwnd(h))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 在目前執行緒初始化 OLE（STA）後執行。
pub(super) fn sta<R>(f: impl FnOnce() -> R) -> R {
    let ok = unsafe { OleInitialize(None).is_ok() };
    let r = f();
    if ok {
        unsafe { OleUninitialize() };
    }
    r
}

fn sta_thread(f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("shell".into()).spawn(move || sta(f));
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

/// Shell 不接受 `\\?\` 前綴與正斜線
fn shell_path(p: &Path) -> HSTRING {
    HSTRING::from(plain_path(p))
}

fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned(),
    }
}

/// 比較路徑用的鍵：不分大小寫、忽略結尾反斜線
pub(super) fn key(p: &Path) -> String {
    plain_path(p).trim_end_matches('\\').to_lowercase()
}

/// 不跟隨連結的存在檢查
fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn take_pwstr(p: PWSTR) -> String {
    unsafe {
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const c_void));
        s
    }
}

fn shell_item(p: &Path) -> WinResult<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&shell_path(p), None) }
}

fn item_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        item.GetDisplayName(SIGDN_FILESYSPATH)
            .or_else(|_| item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING))
            .ok()
            .map(|s| PathBuf::from(take_pwstr(s)))
    }
}

/// 產生「名稱」「名稱 (2)」「名稱 (3)」…
fn numbered(stem: &str, ext: &str, n: usize) -> String {
    if n <= 1 { format!("{stem}{ext}") } else { format!("{stem} ({n}){ext}") }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

fn from_win32(code: u32) -> HRESULT {
    WIN32_ERROR(code).to_hresult()
}

fn is_cancel(hr: HRESULT) -> bool {
    hr == from_win32(ERROR_CANCELLED.0)
        || hr == E_ABORT
        || hr == COPYENGINE_E_USER_CANCELLED
        || hr == COPYENGINE_E_CANCELLED
}

/// 複製引擎的錯誤碼不在系統訊息表裡，常見的自己翻譯
fn hr_message(hr: HRESULT) -> String {
    let s = match hr {
        COPYENGINE_E_ACCESS_DENIED_SRC | COPYENGINE_E_ACCESS_DENIED_DEST | COPYENGINE_E_ACCESSDENIED_READONLY => {
            tr!("沒有權限執行這個操作")
        }
        COPYENGINE_E_REQUIRES_ELEVATION => tr!("需要系統管理員權限"),
        COPYENGINE_E_SHARING_VIOLATION_SRC | COPYENGINE_E_SHARING_VIOLATION_DEST => tr!("檔案正由另一個程式使用"),
        COPYENGINE_E_PATH_NOT_FOUND_SRC | COPYENGINE_E_CANT_REACH_SOURCE => tr!("找不到來源項目"),
        COPYENGINE_E_PATH_NOT_FOUND_DEST => tr!("找不到目的地資料夾"),
        COPYENGINE_E_DISK_FULL | COPYENGINE_E_DISK_FULL_CLEAN | COPYENGINE_E_REMOVABLE_FULL => tr!("磁碟空間不足"),
        COPYENGINE_E_SAME_FILE => tr!("來源與目的地是同一個檔案"),
        COPYENGINE_E_DEST_SUBTREE | COPYENGINE_E_DEST_SAME_TREE => tr!("目的地資料夾是來源資料夾本身或其子資料夾"),
        COPYENGINE_E_ALREADY_EXISTS_NORMAL
        | COPYENGINE_E_ALREADY_EXISTS_READONLY
        | COPYENGINE_E_ALREADY_EXISTS_SYSTEM
        | COPYENGINE_E_ALREADY_EXISTS_FOLDER
        | COPYENGINE_E_FILE_IS_FLD_DEST
        | COPYENGINE_E_FLD_IS_FILE_DEST => tr!("目的地已有同名的項目"),
        COPYENGINE_E_PATH_TOO_DEEP_SRC
        | COPYENGINE_E_PATH_TOO_DEEP_DEST
        | COPYENGINE_E_NEWFILE_NAME_TOO_LONG
        | COPYENGINE_E_NEWFOLDER_NAME_TOO_LONG
        | COPYENGINE_E_RECYCLE_PATH_TOO_LONG => tr!("檔名或路徑太長"),
        COPYENGINE_E_FILE_TOO_LARGE => tr!("檔案太大，目的地檔案系統無法存放"),
        COPYENGINE_E_RECYCLE_FORCE_NUKE | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => {
            tr!("這個位置無法使用資源回收筒")
        }
        _ => {
            let m = hr.message();
            let m = m.trim();
            return if m.is_empty() { trf!("操作失敗（0x{}）", format!("{:08X}", hr.0)) } else { m.to_owned() };
        }
    };
    s.to_owned()
}

pub fn io_message(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(c) => hr_message(from_win32(c as u32)),
        None => e.to_string(),
    }
}

// ───────────── IFileOperation ─────────────

enum Act {
    Copy { src: PathBuf, dir: PathBuf },
    Move { src: PathBuf, dir: PathBuf, name: Option<String> },
    Rename { src: PathBuf, name: String },
    Delete { src: PathBuf },
    /// 來源是資源回收筒的 Shell 項目
    Restore { item: IShellItem, dir: PathBuf, name: String },
}

/// 復原時的安全限制；在引擎真正動手前最後一次檢查
#[derive(Default)]
struct Guard {
    /// 來源鍵 → 目的地；目的地已存在就中止，絕不覆蓋
    no_overwrite: HashMap<String, PathBuf>,
    /// 不能進資源回收筒就中止，絕不永久刪除
    must_recycle: bool,
}

#[derive(Default)]
struct Log {
    /// 使用者直接指定的來源（引擎也會回報子項目，要濾掉）
    wanted: HashSet<String>,
    /// 來源鍵 → 新路徑
    done: HashMap<String, Option<PathBuf>>,
    error: Option<HRESULT>,
    refused: Option<&'static str>,
    cancelled: bool,
    aborted: bool,
}

impl Log {
    fn new_path(&self, src: &Path) -> Option<&PathBuf> {
        self.done.get(&key(src)).and_then(Option::as_ref)
    }
    /// 把結果轉成事件；`any` = 有沒有任何項目完成
    fn event(&self, kind: OpKind, created: Vec<PathBuf>, any: bool) -> OpEvent {
        if let Some(m) = self.refused {
            return OpEvent::Failed { kind, message: m.into() };
        }
        if self.cancelled || (self.aborted && self.error.is_none() && !any) {
            return OpEvent::Cancelled;
        }
        match self.error {
            Some(hr) => OpEvent::Failed { kind, message: hr_message(hr) },
            None => OpEvent::Done { kind, created },
        }
    }
}

/// 接收引擎回報的 COM 物件。`#[implement]` 巨集需要直接相依 windows-core，
/// 為了不增加相依套件而手寫 vtable。只在建立它的 STA 執行緒使用。
#[repr(C)]
struct Sink {
    vtbl: *const IFileOperationProgressSink_Vtbl,
    refs: AtomicUsize,
    log: Rc<RefCell<Log>>,
    guard: Guard,
}

impl Sink {
    fn create(log: Rc<RefCell<Log>>, guard: Guard) -> IFileOperationProgressSink {
        let b = Box::new(Sink { vtbl: &SINK_VTBL, refs: AtomicUsize::new(1), log, guard });
        unsafe { IFileOperationProgressSink::from_raw(Box::into_raw(b) as *mut c_void) }
    }
    fn check(&self, item: Option<&IShellItem>) -> HRESULT {
        if let Some(src) = item.and_then(item_path) {
            let k = key(&src);
            // 只改大小寫的重新命名，目的地就是自己
            if self.guard.no_overwrite.get(&k).is_some_and(|t| key(t) != k && exists(t)) {
                self.log.borrow_mut().refused = Some(tr!("目的地已有同名的項目，已停止以免覆蓋"));
                return E_ABORT;
            }
        }
        S_OK
    }
    fn check_delete(&self, flags: u32) -> HRESULT {
        // 引擎判斷這個項目無法回收時，不會帶這個旗標
        if self.guard.must_recycle && flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.log.borrow_mut().refused = Some(tr!("這個位置無法使用資源回收筒，已停止以免永久刪除"));
            return E_ABORT;
        }
        S_OK
    }
    fn post(&self, item: Option<&IShellItem>, hr: HRESULT, new: Option<&IShellItem>) {
        // 查詢路徑可能重入，所以先查完再借用
        let k = item.and_then(item_path).map(|p| key(&p));
        let new = new.and_then(item_path);
        let mut log = self.log.borrow_mut();
        if hr.is_err() {
            if !is_cancel(hr) {
                log.error.get_or_insert(hr);
            }
            return;
        }
        // 使用者按了「略過」：是成功碼，但什麼都沒做
        if hr == COPYENGINE_S_USER_IGNORED {
            return;
        }
        if let Some(k) = k
            && log.wanted.contains(&k)
        {
            log.done.insert(k, new);
        }
    }
}

/// COM 進入點：panic 不可穿出 FFI
fn guarded(f: impl FnOnce() -> HRESULT) -> HRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(E_FAIL)
}

mod sink {
    use super::*;
    type P = *mut c_void;
    type H = HRESULT;

    unsafe fn this<'a>(p: P) -> &'a Sink {
        unsafe { &*(p as *const Sink) }
    }
    fn item(p: &P) -> Option<&IShellItem> {
        unsafe { IShellItem::from_raw_borrowed(p) }
    }

    unsafe extern "system" fn query(t: P, iid: *const windows::core::GUID, out: *mut P) -> H {
        unsafe {
            if out.is_null() || iid.is_null() {
                return E_POINTER;
            }
            if *iid == windows::core::IUnknown::IID || *iid == IFileOperationProgressSink::IID {
                add_ref(t);
                *out = t;
                S_OK
            } else {
                *out = std::ptr::null_mut();
                E_NOINTERFACE
            }
        }
    }
    unsafe extern "system" fn add_ref(t: P) -> u32 {
        unsafe { this(t).refs.fetch_add(1, Ordering::Relaxed) as u32 + 1 }
    }
    unsafe extern "system" fn release(t: P) -> u32 {
        unsafe {
            let n = this(t).refs.fetch_sub(1, Ordering::AcqRel) - 1;
            if n == 0 {
                drop(Box::from_raw(t as *mut Sink));
            }
            n as u32
        }
    }
    unsafe extern "system" fn nop(_: P) -> H {
        S_OK
    }
    unsafe extern "system" fn finish(_: P, _: H) -> H {
        S_OK
    }
    unsafe extern "system" fn progress(_: P, _: u32, _: u32) -> H {
        S_OK
    }
    unsafe extern "system" fn pre_rename(t: P, _: u32, i: P, _: PCWSTR) -> H {
        guarded(|| unsafe { this(t).check(item(&i)) })
    }
    unsafe extern "system" fn post_rename(t: P, _: u32, i: P, _: PCWSTR, hr: H, n: P) -> H {
        guarded(|| {
            unsafe { this(t).post(item(&i), hr, item(&n)) };
            S_OK
        })
    }
    unsafe extern "system" fn pre_transfer(t: P, _: u32, i: P, _: P, _: PCWSTR) -> H {
        guarded(|| unsafe { this(t).check(item(&i)) })
    }
    unsafe extern "system" fn post_transfer(t: P, _: u32, i: P, _: P, _: PCWSTR, hr: H, n: P) -> H {
        guarded(|| {
            unsafe { this(t).post(item(&i), hr, item(&n)) };
            S_OK
        })
    }
    unsafe extern "system" fn pre_delete(t: P, flags: u32, _: P) -> H {
        guarded(|| unsafe { this(t).check_delete(flags) })
    }
    unsafe extern "system" fn post_delete(t: P, _: u32, i: P, hr: H, n: P) -> H {
        guarded(|| {
            unsafe { this(t).post(item(&i), hr, item(&n)) };
            S_OK
        })
    }
    unsafe extern "system" fn pre_new(_: P, _: u32, _: P, _: PCWSTR) -> H {
        S_OK
    }
    unsafe extern "system" fn post_new(t: P, _: u32, _: P, _: PCWSTR, _: PCWSTR, _: u32, hr: H, _: P) -> H {
        guarded(|| {
            unsafe { this(t).post(None, hr, None) };
            S_OK
        })
    }

    pub(super) static SINK_VTBL: IFileOperationProgressSink_Vtbl = IFileOperationProgressSink_Vtbl {
        base__: windows::core::IUnknown_Vtbl { QueryInterface: query, AddRef: add_ref, Release: release },
        StartOperations: nop,
        FinishOperations: finish,
        PreRenameItem: pre_rename,
        PostRenameItem: post_rename,
        PreMoveItem: pre_transfer,
        PostMoveItem: post_transfer,
        PreCopyItem: pre_transfer,
        PostCopyItem: post_transfer,
        PreDeleteItem: pre_delete,
        PostDeleteItem: post_delete,
        PreNewItem: pre_new,
        PostNewItem: post_new,
        UpdateProgress: progress,
        ResetTimer: nop,
        PauseTimer: nop,
        ResumeTimer: nop,
    };
}

fn file_operation(env: Env, flags: FILEOPERATION_FLAGS) -> WinResult<IFileOperation> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        let ui = if env.quiet { FOF_NO_UI } else { FILEOPERATION_FLAGS(0) };
        op.SetOperationFlags(FILEOPERATION_FLAGS(FOF_NOCONFIRMMKDIR.0 | flags.0 | ui.0))?;
        if env.hwnd != 0 {
            op.SetOwnerWindow(hwnd(env.hwnd))?;
        }
        Ok(op)
    }
}

/// 把一批動作放進同一個 IFileOperation 執行（一個進度視窗）。
fn perform(env: Env, flags: FILEOPERATION_FLAGS, guard: Guard, acts: &[Act]) -> Log {
    let log = Rc::new(RefCell::new(Log::default()));
    let run = || -> WinResult<()> {
        unsafe {
            let op = file_operation(env, flags)?;
            let sink = Sink::create(log.clone(), guard);
            let cookie = op.Advise(&sink)?;
            let mut queued = 0;
            for a in acts {
                match queue(&op, a) {
                    Ok(src) => {
                        queued += 1;
                        log.borrow_mut().wanted.extend(src.map(|p| key(&p)));
                    }
                    Err(e) => {
                        log.borrow_mut().error.get_or_insert(e.code());
                    }
                }
            }
            let r = if queued > 0 { op.PerformOperations() } else { Ok(()) };
            log.borrow_mut().aborted = queued > 0 && op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool());
            let _ = op.Unadvise(cookie);
            r
        }
    };
    if let Err(e) = run() {
        let mut l = log.borrow_mut();
        if is_cancel(e.code()) {
            // 有具體錯誤時，E_ABORT 只是後果
            l.cancelled = l.error.is_none();
        } else {
            l.error.get_or_insert(e.code());
        }
    }
    log.take()
}

/// 回傳引擎眼中的來源路徑，供比對回報用
/// 要被複製、搬移或刪除的項目。結尾是句點或空白的名稱會被 Win32 去掉結尾，
/// 變成同資料夾裡的另一個檔案，所以直接拒絕。
fn source_item(p: &Path) -> WinResult<IShellItem> {
    const ERROR_INVALID_NAME: u32 = 123;
    if file_name(p).ends_with(['.', ' ']) {
        return Err(from_win32(ERROR_INVALID_NAME).into());
    }
    shell_item(p)
}

fn queue(op: &IFileOperation, a: &Act) -> WinResult<Option<PathBuf>> {
    unsafe {
        let none = None::<&IFileOperationProgressSink>;
        let item = match a {
            Act::Copy { src, dir } => {
                let i = source_item(src)?;
                op.CopyItem(&i, &shell_item(dir)?, None, none)?;
                i
            }
            Act::Move { src, dir, name } => {
                let i = source_item(src)?;
                let d = shell_item(dir)?;
                match name {
                    Some(n) => op.MoveItem(&i, &d, &HSTRING::from(n), none)?,
                    None => op.MoveItem(&i, &d, None, none)?,
                }
                i
            }
            Act::Rename { src, name } => {
                let i = source_item(src)?;
                op.RenameItem(&i, &HSTRING::from(name), none)?;
                i
            }
            Act::Delete { src } => {
                let i = source_item(src)?;
                op.DeleteItem(&i, none)?;
                i
            }
            Act::Restore { item, dir, name } => {
                op.MoveItem(item, &shell_item(dir)?, &HSTRING::from(name), none)?;
                item.clone()
            }
        };
        Ok(item_path(&item))
    }
}

const RECYCLE: FILEOPERATION_FLAGS =
    // 能回收就不詢問；無法回收、會變成永久刪除時仍由系統警告
    FILEOPERATION_FLAGS(FOFX_RECYCLEONDELETE.0 | FOF_NOCONFIRMATION.0 | FOF_WANTNUKEWARNING.0);

/// 目的地資料夾用呼叫端的寫法，讓 app 能直接與清單中的路徑比對
fn in_dir(dir: &Path, new: &Path) -> PathBuf {
    dir.join(new.file_name().unwrap_or_default())
}

fn copy_job(env: Env, src: Vec<PathBuf>, dest: PathBuf) -> JobOut {
    let kind = OpKind::Copy;
    if !dest.is_dir() {
        return JobOut::failed(kind, tr!("找不到目的地資料夾"));
    }
    // FOF_RENAMEONCOLLISION 對整批有效，所以「複製到原資料夾」要與一般複製分開執行
    let dk = key(&dest);
    let (same, other): (Vec<_>, Vec<_>) =
        src.into_iter().partition(|p| p.parent().is_some_and(|d| key(d) == dk));
    let (mut created, mut steps) = (vec![], vec![]);
    let mut event = None;
    for (batch, flags) in [(same, FOF_RENAMEONCOLLISION), (other, FILEOPERATION_FLAGS(0))] {
        if batch.is_empty() || matches!(event, Some(OpEvent::Cancelled)) {
            continue;
        }
        let before = existing_targets(&batch, &dest, flags == FOF_RENAMEONCOLLISION);
        let acts: Vec<_> = batch.iter().map(|s| Act::Copy { src: s.clone(), dir: dest.clone() }).collect();
        let log = perform(env, flags, Guard::default(), &acts);
        let n = created.len();
        for new in batch.iter().filter_map(|s| log.new_path(s)).map(|p| in_dir(&dest, p)) {
            // 併入／取代了原有項目的，不能用「刪掉複本」來復原
            if !before.contains(&key(&new)) {
                steps.push(Step::Present(new.clone()));
            }
            created.push(new);
        }
        let ev = log.event(kind, vec![], created.len() > n);
        if event.is_none() || !matches!(ev, OpEvent::Done { .. }) {
            event = Some(ev);
        }
    }
    let event = match event {
        Some(OpEvent::Done { .. }) | None => OpEvent::Done { kind, created },
        Some(e) => e,
    };
    JobOut { event, steps, leftover: vec![] }
}

/// 操作前就已經在目的地的同名項目
fn existing_targets(src: &[PathBuf], dest: &Path, renaming: bool) -> HashSet<String> {
    if renaming {
        return HashSet::new();
    }
    src.iter().filter_map(|s| s.file_name()).map(|n| dest.join(n)).filter(|p| exists(p)).map(|p| key(&p)).collect()
}

fn move_job(env: Env, src: Vec<PathBuf>, dest: PathBuf) -> JobOut {
    let kind = OpKind::Move;
    if !dest.is_dir() {
        return JobOut::failed(kind, tr!("找不到目的地資料夾"));
    }
    // 移動到原本的資料夾：不做事，但仍回報完成讓畫面更新
    let dk = key(&dest);
    let (mut created, src): (Vec<_>, Vec<_>) =
        src.into_iter().partition(|p| p.parent().is_some_and(|d| key(d) == dk));
    if src.is_empty() {
        return JobOut::done(kind, created, vec![]);
    }
    let before = existing_targets(&src, &dest, false);
    let acts: Vec<_> = src.iter().map(|s| Act::Move { src: s.clone(), dir: dest.clone(), name: None }).collect();
    let log = perform(env, FILEOPERATION_FLAGS(0), Guard::default(), &acts);
    let (mut steps, n) = (vec![], created.len());
    for s in &src {
        let Some(new) = log.new_path(s).map(|p| in_dir(&dest, p)) else { continue };
        if !before.contains(&key(&new)) && !exists(s) {
            steps.push(Step::Moved { from: s.clone(), to: new.clone() });
        }
        created.push(new);
    }
    let any = created.len() > n;
    JobOut { event: log.event(kind, created, any), steps, leftover: vec![] }
}

fn delete_job(env: Env, paths: Vec<PathBuf>, permanent: bool) -> JobOut {
    let acts: Vec<_> = paths.iter().map(|p| Act::Delete { src: p.clone() }).collect();
    let flags = if permanent { FILEOPERATION_FLAGS(0) } else { RECYCLE };
    let log = perform(env, flags, Guard { must_recycle: !permanent && env.quiet, ..Default::default() }, &acts);
    let steps = if permanent { vec![] } else { binned(&log, &paths) };
    let any = !log.done.is_empty();
    JobOut { event: log.event(OpKind::Delete, vec![], any), steps, leftover: vec![] }
}

/// 沒有新位置 = 被永久刪除，無法還原，不留紀錄
fn binned(log: &Log, paths: &[PathBuf]) -> Record {
    paths
        .iter()
        .filter_map(|p| log.new_path(p).map(|b| Step::Binned { original: p.clone(), bin: Some(b.clone()) }))
        .collect()
}

fn rename_job(env: Env, path: PathBuf, name: String) -> JobOut {
    let kind = OpKind::Rename;
    if name.trim().is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return JobOut::failed(kind, tr!("檔案名稱無效"));
    }
    let target = path.parent().map(|d| d.join(&name));
    let taken = target.as_ref().is_some_and(|t| key(t) != key(&path) && exists(t));
    let mut guard = Guard::default();
    if env.quiet && let Some(t) = &target {
        guard.no_overwrite.insert(key(&path), t.clone());
    }
    let log = perform(env, FILEOPERATION_FLAGS(0), guard, &[Act::Rename { src: path.clone(), name }]);
    let (mut created, mut steps) = (vec![], vec![]);
    if let (Some(dir), Some(new)) = (path.parent(), log.new_path(&path)) {
        let new = in_dir(dir, new);
        if !taken || target.as_ref().is_some_and(|t| key(t) != key(&new)) {
            steps.push(Step::Moved { from: path.clone(), to: new.clone() });
        }
        created.push(new);
    }
    let any = !log.done.is_empty();
    JobOut { event: log.event(kind, created, any), steps, leftover: vec![] }
}

/// 新名稱可能正好是另一個項目目前的名稱（1→2、2→3），這些要先改成暫時的名稱再改到定位。
fn rename_many_job(env: Env, items: Vec<(PathBuf, String)>) -> JobOut {
    let kind = OpKind::Rename;
    let mut plan: Vec<(PathBuf, PathBuf)> = vec![];
    let mut seen = HashSet::new();
    let sources: HashSet<String> = items.iter().map(|(p, _)| key(p)).collect();
    for (p, name) in items {
        if let Some(m) = bad_name(&name) {
            return JobOut::failed(kind, trf!("「{}」{}", name, m));
        }
        let Some(to) = p.parent().map(|d| d.join(&name)) else { continue };
        if to == p {
            // 不必改，但位置仍然有人佔著
            seen.insert(key(&to));
            continue;
        }
        if !seen.insert(key(&to)) {
            return JobOut::failed(kind, trf!("有兩個以上的項目會叫做「{}」", name));
        }
        if exists(&to) && !sources.contains(&key(&to)) {
            return JobOut::failed(kind, trf!("已經有名為「{}」的項目", name));
        }
        plan.push((p, to));
    }
    let mut steps: Record = vec![];
    let mut event = None;
    let mut batch = |list: &[(PathBuf, PathBuf)], steps: &mut Record| -> Vec<PathBuf> {
        if list.is_empty() {
            return vec![];
        }
        let mut guard = Guard::default();
        let acts: Vec<Act> = list
            .iter()
            .map(|(from, to)| {
                if key(from) != key(to) {
                    guard.no_overwrite.insert(key(from), to.clone());
                }
                Act::Rename { src: from.clone(), name: file_name(to) }
            })
            .collect();
        let log = perform(env, FILEOPERATION_FLAGS(0), guard, &acts);
        let mut done = vec![];
        for (from, _) in list {
            if let (Some(d), Some(new)) = (from.parent(), log.new_path(from)) {
                let new = in_dir(d, new);
                steps.push(Step::Moved { from: from.clone(), to: new.clone() });
                done.push(new);
            }
        }
        if done.len() < list.len() && event.is_none() {
            event = Some(log.event(kind, vec![], false));
        }
        done
    };
    let targets: HashSet<String> = plan.iter().map(|(_, to)| key(to)).collect();
    let (mut first, mut second) = (vec![], vec![]);
    let mut n = 0;
    for (from, to) in plan {
        // 只改大小寫的不算擋到別人
        if targets.contains(&key(&from)) && key(&from) != key(&to) {
            let tmp = loop {
                n += 1;
                let t = from.with_file_name(format!("~rename-{}-{n}", std::process::id()));
                if !exists(&t) {
                    break t;
                }
            };
            first.push((from, tmp.clone()));
            second.push((tmp, to));
        } else {
            second.push((from, to));
        }
    }
    let parked = batch(&first, &mut steps);
    let created = if parked.len() == first.len() { batch(&second, &mut steps) } else { vec![] };
    if event.is_some() && !first.is_empty() {
        // 名稱互相接續時不能只做一半，否則會留下暫時的名稱：全部改回去
        let mut back = Inverted::default();
        invert_moved(env, kind, steps.drain(..).rev().collect(), &mut back);
        // 改不回去的（例如檔案正在使用）仍可由使用者復原
        back.leftover.reverse();
        steps = back.leftover;
    }
    let event = event.unwrap_or(OpEvent::Done { kind, created });
    JobOut { event, steps, leftover: vec![] }
}

/// 自訂插件的檔案動作；別的動作不會送到這裡
use crate::script::{Guard as Bounds, Step as Planned};

/// 取出接下來可以一起做的同類動作：名稱可以互換，進度也只顯示一次。
///
/// 每一批動手前才檢查有沒有經由連結跑到外面，所以同一批裡不能有會改變後面路徑意義的動作。
/// 只合併同一個資料夾裡的項目，而且上層都沒有在這一批出現過；看不出來時就另開一批。
fn next_batch(steps: &mut std::iter::Peekable<std::vec::IntoIter<Planned>>) -> Vec<Planned> {
    use Planned::*;
    fn from(s: &Planned) -> Option<(&PathBuf, Option<&PathBuf>)> {
        match s {
            Rename(p, _) | Recycle(p) | Replace(p, _) => Some((p, None)),
            CopyTo(p, d) | MoveTo(p, d) => Some((p, Some(d))),
            _ => None,
        }
    }
    let mut v: Vec<Planned> = steps.next().into_iter().collect();
    let Some((first, dest)) = v.first().and_then(from).map(|(p, d)| (p.clone(), d.cloned())) else { return v };
    // 這一批會動到的項目，和它們共同的上層
    let mut touched: HashSet<String> = HashSet::new();
    let mut above: Vec<String> = vec![];
    for a in first.ancestors().skip(1).chain(dest.iter().flat_map(|d| d.ancestors())) {
        let Some(k) = super::places::sure_form(a) else { return v };
        above.push(k);
    }
    let mut touch = |s: &Planned| -> bool {
        for p in from(s).map(|x| x.0.clone()).into_iter().chain(s.makes()) {
            let Some(k) = super::places::sure_form(&p) else { return false };
            if above.contains(&k) {
                return false;
            }
            touched.insert(k);
        }
        true
    };
    let mut more = touch(&v[0]);
    while more {
        let next = steps.next_if(|s| {
            std::mem::discriminant(&v[0]) == std::mem::discriminant(s)
                && from(s).is_some_and(|(p, d)| p.parent() == first.parent() && d == dest.as_ref() && exists(p))
        });
        let Some(s) = next else { break };
        // 這一步可能改變後面的，但不影響它自己和前面的
        more = touch(&s);
        v.push(s);
    }
    v
}

fn plan_job(env: Env, steps: Vec<Planned>, guard: &Bounds) -> JobOut {
    let kind = OpKind::Plan;
    let (mut record, mut created) = (vec![], vec![]);
    let mut steps = steps.into_iter().peekable();
    while steps.peek().is_some() {
        let batch = next_batch(&mut steps);
        // 排好計畫之後，前面的動作或別的程式都可能讓同一個路徑指到別處
        if let Some(message) = batch.iter().find_map(|s| guard.check(s).err()) {
            return JobOut { event: OpEvent::Failed { kind, message }, steps: record, leftover: vec![] };
        }
        let sources = |v: &[Planned]| -> Vec<PathBuf> {
            let from = |s: &Planned| match s {
                Planned::CopyTo(p, _) | Planned::MoveTo(p, _) | Planned::Recycle(p) => Some(p.clone()),
                _ => None,
            };
            v.iter().filter_map(from).collect()
        };
        let out = match &batch[0] {
            Planned::Rename(..) => {
                let item = |s| if let Planned::Rename(p, n) = s { Some((p, n)) } else { None };
                rename_many_job(env, batch.into_iter().filter_map(item).collect())
            }
            Planned::CopyTo(_, d) => copy_job(env, sources(&batch), d.clone()),
            Planned::MoveTo(_, d) => move_job(env, sources(&batch), d.clone()),
            Planned::Recycle(_) => delete_job(env, sources(&batch), false),
            Planned::NewFolder(p) if p.is_dir() => continue,
            Planned::NewFolder(p) => made(kind, p, true, fs::create_dir(p)),
            Planned::WriteText(p, t) => made(kind, p, false, write_new(p, t.as_bytes())),
            Planned::WriteBytes(p, b) => made(kind, p, false, write_new(p, b)),
            Planned::Replace(..) => {
                let item = |s| if let Planned::Replace(p, b) = s { Some((p, b)) } else { None };
                replace_job(env, batch.into_iter().filter_map(item).collect())
            }
            _ => continue,
        };
        record.extend(out.steps);
        match out.event {
            OpEvent::Done { created: c, .. } => created.extend(c),
            OpEvent::Failed { message, .. } => {
                return JobOut { event: OpEvent::Failed { kind, message }, steps: record, leftover: vec![] };
            }
            OpEvent::Cancelled => return JobOut { event: OpEvent::Cancelled, steps: record, leftover: vec![] },
        }
    }
    JobOut::done(kind, created, record)
}

/// 用新內容取代現有的檔案。舊檔一定先進資源回收筒，進不去就不取代；復原時會換回舊檔。
fn replace_job(env: Env, items: Vec<(PathBuf, Arc<Vec<u8>>)>) -> JobOut {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    static SEQ: AtomicUsize = AtomicUsize::new(1);
    let kind = OpKind::Plan;
    // 同一個檔案寫了好幾次時，只有最後一次算數
    let mut last: Vec<(PathBuf, Arc<Vec<u8>>)> = vec![];
    for (p, b) in items {
        last.retain(|(q, _)| key(q) != key(&p));
        last.push((p, b));
    }
    let mut message = None;
    let mut ready: Vec<(PathBuf, PathBuf)> = vec![];
    for (p, b) in last {
        if !p.is_file() {
            message = Some(trf!("找不到「{}」", file_name(&p)));
            break;
        }
        // 先完整寫好新內容；磁碟滿了之類的錯誤發生在這裡，舊檔還沒動到
        let tmp = p.with_file_name(format!("~replace-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let r = write_new(&tmp, &b);
        ready.push((p, tmp));
        if let Err(e) = r {
            message = Some(trf!("無法寫入「{}」：{}", file_name(&ready[ready.len() - 1].0), io_message(&e)));
            break;
        }
    }
    if message.is_some() {
        ready.iter().for_each(|(_, tmp)| _ = fs::remove_file(tmp));
        return JobOut::failed(kind, message.unwrap_or_default());
    }

    let acts: Vec<Act> = ready.iter().map(|(p, _)| Act::Delete { src: p.clone() }).collect();
    let log = perform(env, RECYCLE, Guard { must_recycle: true, ..Default::default() }, &acts);
    let (mut old, mut new, mut created) = (vec![], vec![], vec![]);
    for (p, tmp) in ready {
        let Some(bin) = log.new_path(&p) else {
            let _ = fs::remove_file(&tmp);
            message.get_or_insert_with(|| trf!("無法把「{}」原本的內容留在資源回收筒，所以沒有取代它", file_name(&p)));
            continue;
        };
        let binned = Step::Binned { original: p.clone(), bin: Some(bin.clone()) };
        // 沒有加覆蓋旗標：這段時間內又出現同名檔案時會失敗，不會蓋掉它
        let moved = unsafe { MoveFileExW(PCWSTR(wide(&tmp).as_ptr()), PCWSTR(wide(&p).as_ptr()), MOVE_FILE_FLAGS(0)) };
        if moved.is_ok() {
            old.push(binned);
            new.push(Step::Present(p.clone()));
            created.push(p);
            continue;
        }
        let _ = fs::remove_file(&tmp);
        message.get_or_insert_with(|| trf!("無法取代「{}」", file_name(&p)));
        let mut back = Inverted::default();
        invert_binned(env, kind, vec![binned], &mut back);
        // 放不回去的還在資源回收筒，留著讓使用者能復原
        old.extend(back.leftover);
    }
    old.extend(new);
    let event = match message {
        Some(message) => OpEvent::Failed { kind, message },
        None => OpEvent::Done { kind, created },
    };
    JobOut { event, steps: old, leftover: vec![] }
}

/// 檢查之後可能又多了同名的檔案，所以在這裡保證不覆蓋。
fn write_new(p: &Path, b: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new().write(true).create_new(true).open(p)?;
    f.write_all(b).inspect_err(|_| {
        // 磁碟滿了之類的；不留下寫到一半的檔案
        drop(f);
        let _ = fs::remove_file(p);
    })
}

fn new_step(p: PathBuf, folder: bool) -> Step {
    if folder { Step::Folder(p) } else { Step::Present(p) }
}

fn made(kind: OpKind, p: &Path, folder: bool, r: std::io::Result<()>) -> JobOut {
    match r {
        Ok(()) => JobOut::done(kind, vec![p.to_path_buf()], vec![new_step(p.to_path_buf(), folder)]),
        Err(e) => JobOut::failed(kind, trf!("無法建立「{}」：{}", p.display(), io_message(&e))),
    }
}

/// 不能當成檔名的原因
pub fn bad_name(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some(tr!("不能是空白"))
    } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.chars().any(|c| c < ' ') {
        Some(tr!("不能包含 \\ / : * ? \" < > |"))
    } else if name.ends_with(['.', ' ']) {
        Some(tr!("結尾不能是句點或空白"))
    } else {
        None
    }
}

fn new_job(env: Env, dir: PathBuf, folder: bool) -> JobOut {
    let (kind, stem, ext) =
        if folder { (OpKind::NewFolder, tr!("新增資料夾"), "") } else { (OpKind::NewFile, tr!("新增 文字文件"), ".txt") };
    for n in 1..10_000 {
        let name = numbered(stem, ext, n);
        let p = dir.join(&name);
        // 直接建立才能保證「不存在才建立」；同時按兩次也不會撞名
        let r = if folder {
            fs::create_dir(&p)
        } else {
            fs::OpenOptions::new().write(true).create_new(true).open(&p).map(drop)
        };
        match r {
            Ok(()) => return JobOut::done(kind, vec![p.clone()], vec![new_step(p, folder)]),
            Err(_) if exists(&p) => continue,
            // 受保護的位置交給系統處理提升權限
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && !env.quiet => {
                let log = perform_new(env, &dir, &name, folder);
                let ok = exists(&p);
                let steps = if ok { vec![new_step(p.clone(), folder)] } else { vec![] };
                return JobOut { event: log.event(kind, vec![p], ok), steps, leftover: vec![] };
            }
            Err(e) => return JobOut::failed(kind, io_message(&e)),
        }
    }
    JobOut::failed(kind, tr!("無法產生不重複的名稱"))
}

fn perform_new(env: Env, dir: &Path, name: &str, folder: bool) -> Log {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
    let log = Rc::new(RefCell::new(Log::default()));
    let run = || -> WinResult<()> {
        unsafe {
            let op = file_operation(env, FILEOPERATION_FLAGS(0))?;
            let sink = Sink::create(log.clone(), Guard::default());
            let attr = if folder { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
            op.NewItem(&shell_item(dir)?, attr.0 as u32, &HSTRING::from(name), None, &sink)?;
            let r = op.PerformOperations();
            log.borrow_mut().aborted = op.GetAnyOperationsAborted().is_ok_and(|b| b.as_bool());
            r
        }
    };
    if let Err(e) = run() {
        let mut l = log.borrow_mut();
        if is_cancel(e.code()) { l.cancelled = true } else { l.error = Some(e.code()) }
    }
    log.take()
}

// ───────────── 復原／重做 ─────────────

#[derive(Default)]
struct Inverted {
    steps: Record,
    leftover: Record,
    created: Vec<PathBuf>,
    /// 狀況已變、無法處理的項目說明
    stale: Vec<String>,
    event: Option<OpEvent>,
}

fn invert_job(env: Env, kind: OpKind, rec: Record) -> JobOut {
    let mut out = Inverted::default();
    // 照發生順序倒著退：插件的一批動作會混合好幾種，後面的常常依賴前面的。相鄰的同類一起做
    let mut rest = rec.into_iter().rev().peekable();
    while let Some(s) = rest.next() {
        let kind_of = std::mem::discriminant(&s);
        let mut run = vec![s];
        while let Some(s) = rest.next_if(|s| std::mem::discriminant(s) == kind_of) {
            run.push(s);
        }
        match run[0] {
            Step::Moved { .. } => invert_moved(env, kind, run, &mut out),
            Step::Present(_) => invert_present(env, kind, run, &mut out),
            Step::Binned { .. } => invert_binned(env, kind, run, &mut out),
            Step::Folder(_) | Step::NoFolder(_) => invert_folder(env, kind, run, &mut out),
        }
        if out.event.is_some() || !out.leftover.is_empty() {
            // 失敗、取消，或有東西退不回去：更早的步驟先不動，之後可以再試
            if out.event.is_none() && out.stale.is_empty() && rest.peek().is_some() {
                out.stale.push(tr!("有項目沒有放回原位，其餘的先不動").into());
            }
            out.leftover.extend(rest);
            break;
        }
    }
    let event = match out.event {
        Some(e) => e,
        None if !out.stale.is_empty() => {
                let more = if out.stale.len() > 1 { trf!("（另有 {} 個項目）", out.stale.len() - 1) } else { String::new() };
            OpEvent::Failed { kind, message: if kind == OpKind::Undo { trf!("無法復原：{}{}", out.stale[0], more) } else { trf!("無法重做：{}{}", out.stale[0], more) } }
        }
        None => OpEvent::Done { kind, created: out.created },
    };
    // `steps` 依實際執行的順序存，下次反向走訪才會一步步退回；`leftover` 是反向走訪時留下的，要轉回來
    out.leftover.reverse();
    JobOut { event, steps: out.steps, leftover: out.leftover }
}

/// 搬回原處前的檢查
fn check_target(target: &Path, from: Option<&Path>) -> Result<(), String> {
    if !target.parent().is_some_and(Path::is_dir) {
        return Err(trf!("「{}」原本所在的資料夾已不存在", file_name(target)));
    }
    if from.is_none_or(|f| key(f) != key(target)) && exists(target) {
        return Err(trf!("原位置已有「{}」", file_name(target)));
    }
    Ok(())
}

/// 執行一批並整理結果；`make` 由新路徑產生反向步驟
fn run_batch(
    env: Env,
    kind: OpKind,
    flags: FILEOPERATION_FLAGS,
    guard: Guard,
    batch: Vec<(Step, PathBuf, Act)>,
    out: &mut Inverted,
    make: impl Fn(&Step, &Path) -> Step,
) {
    if batch.is_empty() {
        return;
    }
    let (mut steps, mut acts) = (vec![], vec![]);
    for (s, src, a) in batch {
        steps.push((s, src));
        acts.push(a);
    }
    let log = perform(env, flags, guard, &acts);
    let mut any = false;
    for (s, src) in steps {
        match log.new_path(&src) {
            Some(new) => {
                any = true;
                let inv = make(&s, new);
                if let Step::Moved { to: p, .. } | Step::Present(p) = &inv {
                    out.created.push(p.clone());
                }
                out.steps.push(inv);
            }
            // 沒動到的保留，之後可以再試一次
            None if exists(&src) => out.leftover.push(s),
            None => {}
        }
    }
    let ev = log.event(kind, vec![], any);
    if !matches!(ev, OpEvent::Done { .. }) {
        out.event.get_or_insert(ev);
    }
}

fn invert_moved(env: Env, kind: OpKind, steps: Record, out: &mut Inverted) {
    let make = |s: &Step, new: &Path| match s {
        Step::Moved { from, to } => {
            Step::Moved { from: to.clone(), to: in_dir(from.parent().unwrap_or(Path::new("")), new) }
        }
        _ => unreachable!(),
    };
    let mut batch = vec![];
    let mut guard = Guard::default();
    let mut busy: HashSet<String> = HashSet::new();
    // 放不回去的項目；它們的上層資料夾要留在原地，之後再試才找得到路
    let mut kept: Vec<PathBuf> = vec![];
    let mut steps = steps.into_iter();
    while let Some(s) = steps.next() {
        let Step::Moved { from, to } = &s else { continue };
        if kept.iter().any(|k| k.ancestors().any(|a| key(a) == key(from) || key(a) == key(to))) {
            kept.extend([from.clone(), to.clone()]);
            out.leftover.push(s);
            continue;
        }
        // 這一步可能要等前面的做完才成立：批次改名會接續使用彼此的名稱，資料夾搬回來後裡面的東西才找得到
        if [from, to].iter().any(|p| p.ancestors().any(|a| busy.contains(&key(a)))) {
            let before = out.leftover.len();
            run_batch(env, kind, FILEOPERATION_FLAGS(0), std::mem::take(&mut guard), std::mem::take(&mut batch), out, make);
            busy.clear();
            if out.leftover.len() > before {
                // 前面的沒做成，後面接續的都先保留，之後可以再試一次
                out.leftover.push(s);
                out.leftover.extend(steps);
                return;
            }
        }
        busy.extend([key(from), key(to)]);
        let ok = if exists(to) { check_target(from, Some(to)) } else { Err(trf!("找不到「{}」", file_name(to))) };
        if let Err(m) = ok {
            out.stale.push(m);
            if exists(to) {
                // 原位置空出來後可以再試
                kept.extend([from.clone(), to.clone()]);
                out.leftover.push(s);
            }
            continue;
        }
        let (Some(dir), Some(name)) = (from.parent(), from.file_name()) else { continue };
        let name = name.to_string_lossy().into_owned();
        guard.no_overwrite.insert(key(to), from.clone());
        let act = if to.parent().is_some_and(|d| key(d) == key(dir)) {
            Act::Rename { src: to.clone(), name }
        } else {
            Act::Move { src: to.clone(), dir: dir.to_path_buf(), name: Some(name) }
        };
        let src = to.clone();
        batch.push((s, src, act));
    }
    run_batch(env, kind, FILEOPERATION_FLAGS(0), guard, batch, out, make);
}

fn invert_folder(env: Env, kind: OpKind, steps: Record, out: &mut Inverted) {
    for s in steps {
        match s {
            // 只會移除空的，所以不會弄丟後來放進去的東西
            Step::Folder(p) => match fs::remove_dir(&p) {
                Ok(()) => out.steps.push(Step::NoFolder(p)),
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                    out.stale.push(trf!("「{}」裡面還有其他項目，所以留著", file_name(&p)));
                }
                // 受保護的位置交給系統處理提升權限
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && fs::read_dir(&p).is_ok_and(|mut d| d.next().is_none()) => {
                    invert_present(env, kind, vec![Step::Present(p)], out);
                }
                Err(e) => {
                    out.stale.push(trf!("無法移除「{}」：{}", file_name(&p), io_message(&e)));
                    if exists(&p) {
                        out.leftover.push(Step::Folder(p));
                    }
                }
            },
            Step::NoFolder(p) => match fs::create_dir(&p) {
                Ok(()) => {
                    out.created.push(p.clone());
                    out.steps.push(Step::Folder(p));
                }
                Err(e) => {
                    out.stale.push(trf!("無法建立「{}」：{}", p.display(), io_message(&e)));
                    out.leftover.push(Step::NoFolder(p));
                }
            },
            _ => {}
        }
    }
}

fn invert_present(env: Env, kind: OpKind, steps: Record, out: &mut Inverted) {
    let mut batch = vec![];
    for s in steps {
        let Step::Present(p) = &s else { continue };
        if !exists(p) {
            out.stale.push(trf!("找不到「{}」", file_name(p)));
            continue;
        }
        let p = p.clone();
        batch.push((s, p.clone(), Act::Delete { src: p }));
    }
    let guard = Guard { must_recycle: true, ..Default::default() };
    run_batch(env, kind, RECYCLE, guard, batch, out, |s, new| match s {
        Step::Present(p) => Step::Binned { original: p.clone(), bin: Some(new.to_path_buf()) },
        _ => unreachable!(),
    });
}

fn invert_binned(env: Env, kind: OpKind, steps: Record, out: &mut Inverted) {
    if steps.is_empty() {
        return;
    }
    let bin = match BinIndex::load(&steps) {
        Ok(b) => b,
        Err(e) => {
            out.event = Some(OpEvent::Failed { kind, message: trf!("無法讀取資源回收筒：{}", hr_message(e.code())) });
            out.leftover.extend(steps);
            return;
        }
    };
    let mut batch = vec![];
    let mut guard = Guard::default();
    for s in steps {
        let Step::Binned { original, bin: loc } = &s else { continue };
        let Some((item, path)) = bin.find(original, loc.as_deref()) else {
            out.stale.push(trf!("「{}」已不在資源回收筒中", file_name(original)));
            continue;
        };
        if let Err(m) = check_target(original, None) {
            out.stale.push(m);
            // 東西還在回收筒裡，使用者把位置空出來後可以再試
            out.leftover.push(s);
            continue;
        }
        let dir = original.parent().unwrap_or(Path::new("")).to_path_buf();
        let act = Act::Restore { item: item.clone(), dir, name: file_name(original) };
        guard.no_overwrite.insert(key(path), original.clone());
        let path = path.clone();
        batch.push((s, path, act));
    }
    run_batch(env, kind, FILEOPERATION_FLAGS(0), guard, batch, out, |s, new| match s {
        Step::Binned { original, .. } => {
            Step::Present(in_dir(original.parent().unwrap_or(Path::new("")), new))
        }
        _ => unreachable!(),
    });
}

/// 資源回收筒中與這次復原有關的項目
struct BinIndex(Vec<BinEntry>);

struct BinEntry {
    item: IShellItem,
    path: PathBuf,
    original: String,
    deleted: u64,
}

impl BinIndex {
    fn load(steps: &[Step]) -> WinResult<Self> {
        const FROM: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: PID_DISPLACED_FROM };
        const DATE: PROPERTYKEY = PROPERTYKEY { fmtid: PSGUID_DISPLACED, pid: PID_DISPLACED_DATE };
        let (mut locs, mut origs) = (HashSet::new(), HashSet::new());
        for s in steps {
            if let Step::Binned { original, bin } = s {
                match bin {
                    Some(b) => _ = locs.insert(key(b)),
                    None => _ = origs.insert(key(original)),
                }
            }
        }
        let mut v = vec![];
        unsafe {
            let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)?;
            let en: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut one = [None];
                let mut got = 0;
                if en.Next(&mut one, Some(&mut got)).is_err() || got == 0 {
                    break;
                }
                let [Some(item)] = one else { break };
                let Some(path) = item_path(&item) else { continue };
                let by_loc = locs.contains(&key(&path));
                // 讀屬性較慢，知道確切位置時不需要
                if !by_loc && origs.is_empty() {
                    continue;
                }
                let Ok(i2) = item.cast::<IShellItem2>() else { continue };
                let from = i2.GetString(&FROM).map(take_pwstr).unwrap_or_default();
                let name = item.GetDisplayName(SIGDN_PARENTRELATIVEEDITING).map(take_pwstr).unwrap_or_default();
                let original = key(&Path::new(&from).join(name));
                if by_loc || origs.contains(&original) {
                    let t = i2.GetFileTime(&DATE).unwrap_or_default();
                    let deleted = (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
                    v.push(BinEntry { item, path, original, deleted });
                }
            }
        }
        Ok(BinIndex(v))
    }
    /// 知道確切位置就只認那一個；否則取同一原路徑中最近刪除的
    fn find(&self, original: &Path, loc: Option<&Path>) -> Option<(&IShellItem, &PathBuf)> {
        let hit = match loc {
            Some(l) => self.0.iter().find(|e| key(&e.path) == key(l)),
            None => {
                let k = key(original);
                self.0.iter().filter(|e| e.original == k).max_by_key(|e| e.deleted)
            }
        };
        hit.map(|e| (&e.item, &e.path))
    }
}

// ───────────── 壓縮／解壓縮 ─────────────

mod archive {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows::Win32::Globalization::*;
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    static SEQ: AtomicUsize = AtomicUsize::new(1);

    /// 系統工具用完整路徑，避免 PATH 上的同名程式
    fn system32(rel: &str) -> PathBuf {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        PathBuf::from(root).join("System32").join(rel)
    }

    /// 轉成 ANSI 字碼頁。內建 tar.exe 遇到字碼頁以外的字元（例如 emoji）會當掉，所以必須先檢查。
    pub(super) fn to_acp(s: &str) -> Option<Vec<u8>> {
        unsafe {
            if s.is_ascii() || GetACP() == CP_UTF8 {
                return Some(s.as_bytes().to_vec());
            }
            let w: Vec<u16> = s.encode_utf16().collect();
            let mut buf = vec![0u8; w.len() * 4];
            let mut bad = windows::core::BOOL(0);
            let n = WideCharToMultiByte(CP_ACP, WC_NO_BEST_FIT_CHARS, &w, Some(&mut buf), None, Some(&mut bad));
            buf.truncate(n.max(0) as usize);
            (n > 0 && !bad.as_bool()).then_some(buf)
        }
    }

    pub(in crate::backend) fn from_acp(b: &[u8]) -> String {
        if let Ok(s) = std::str::from_utf8(b) {
            return s.to_owned();
        }
        unsafe {
            let mut w = vec![0u16; b.len()];
            let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), b, Some(&mut w));
            String::from_utf16_lossy(&w[..n.max(0) as usize])
        }
    }

    /// 走訪整棵樹（不進入連結），`f` 回傳 false 就停止
    fn walk(p: &Path, f: &mut dyn FnMut(&Path, &fs::Metadata) -> bool) -> bool {
        let Ok(m) = fs::symlink_metadata(p) else { return true };
        if !f(p, &m) {
            return false;
        }
        if m.is_dir()
            && let Ok(rd) = fs::read_dir(p)
        {
            return rd.flatten().all(|e| walk(&e.path(), f));
        }
        true
    }

    fn all_acp(paths: &[PathBuf]) -> bool {
        paths.iter().all(|p| walk(p, &mut |q, _| to_acp(&file_name(q)).is_some()))
    }

    struct Output {
        ok: bool,
        stderr: String,
    }

    /// 執行子程式並等待；登記到 `shared` 讓程式結束時能中止它
    fn run(shared: &Arc<Shared>, mut cmd: Command, input: Option<Vec<u8>>) -> std::io::Result<Output> {
        let closing = || shared.closing.load(Ordering::SeqCst);
        let aborted = || std::io::Error::other(tr!("程式正在結束"));
        if closing() {
            return Err(aborted());
        }
        cmd.creation_flags(CREATE_NO_WINDOW).stderr(Stdio::piped());
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn()?;
        let (stdin, stderr) = (child.stdin.take(), child.stderr.take());
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        lock(&shared.kids).insert(id, child);
        // 剛好在 Drop 清點之後才啟動的，自己中止
        if closing()
            && let Some(c) = lock(&shared.kids).get_mut(&id)
        {
            let _ = c.kill();
        }
        // 分開寫入，避免清單很長時與 stderr 互相等待
        let writer = std::thread::spawn(move || {
            if let (Some(mut i), Some(data)) = (stdin, input) {
                let _ = i.write_all(&data);
            }
        });
        let mut err = vec![];
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut err);
        }
        let _ = writer.join();
        // 等待期間不能持有鎖，否則會擋住其他操作
        let child = lock(&shared.kids).remove(&id);
        let ok = match child {
            Some(mut c) => c.wait()?.success(),
            None => false,
        };
        if closing() && !ok {
            return Err(aborted());
        }
        Ok(Output { ok, stderr: from_acp(&err) })
    }

    /// 用 .NET 處理 tar.exe 做不到的情況。參數以暫存檔傳遞，避開命令列長度與跳脫問題。
    fn powershell(shared: &Arc<Shared>, script: &str, args: &[String]) -> std::io::Result<Output> {
        let list = std::env::temp_dir().join(format!(
            "explorer-{}-{}.txt",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&list, args.join("\n"))?;
        let full = format!(
            "$ErrorActionPreference='Stop'; try {{ \
             $a=[IO.File]::ReadAllLines($env:EXPLORER_LIST,[Text.Encoding]::UTF8); \
             Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem; {script} \
             }} catch {{ [Console]::OutputEncoding=[Text.Encoding]::UTF8; \
             [Console]::Error.WriteLine($_.Exception.GetBaseException().Message); exit 1 }}"
        );
        let mut c = Command::new(system32(r"WindowsPowerShell\v1.0\powershell.exe"));
        c.args(["-NoProfile", "-NonInteractive", "-Command", &full]).env("EXPLORER_LIST", &list);
        c.stdin(Stdio::null()).stdout(Stdio::null());
        let r = run(shared, c, None);
        let _ = fs::remove_file(&list);
        r
    }

    /// $a[0] = 輸出檔，其餘是要加入的項目
    const ZIP: &str = "$fs=[IO.File]::Open($a[0],'Create'); \
        $z=New-Object IO.Compression.ZipArchive($fs,[IO.Compression.ZipArchiveMode]::Create,$false,[Text.Encoding]::UTF8); \
        function Add($p,$n) { $i=Get-Item -LiteralPath $p -Force; \
          if ($i.PSIsContainer) { [void]$z.CreateEntry($n+'/'); \
            if ($i.LinkType) { [Console]::Error.WriteLine('SKIPPED-LINK') } else { \
              foreach ($c in $i.GetFileSystemInfos()) { Add $c.FullName ($n+'/'+$c.Name) } } } \
          else { [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($z,$p,$n) } }; \
        try { for ($k=1;$k -lt $a.Count;$k++) { Add $a[$k] ([IO.Path]::GetFileName($a[$k])) } } \
        finally { $z.Dispose(); $fs.Dispose() }";
    /// $a[0] = zip，$a[1] = 目的地（結尾要有反斜線，.NET 的越界檢查才完整）
    const UNZIP: &str = "[IO.Compression.ZipFile]::ExtractToDirectory($a[0],$a[1])";
    /// 單一檔案的 .gz（不是 tar）；$a[1] = 輸出檔
    const GUNZIP: &str = "$i=[IO.File]::OpenRead($a[0]); \
        $g=New-Object IO.Compression.GZipStream($i,[IO.Compression.CompressionMode]::Decompress); \
        $o=[IO.File]::Open($a[1],'CreateNew'); try { $g.CopyTo($o) } finally { $o.Dispose(); $g.Dispose() }";

    fn temp_beside(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("~{name}.{}-{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)))
    }

    /// 改成最終名稱；已存在就換 (2)、(3)…。std::fs::rename 會覆蓋既有檔案，不能用。
    fn finalize(tmp: &Path, dir: &Path, stem: &str, ext: &str) -> Result<PathBuf, String> {
        let from = HSTRING::from(tmp);
        let (mut n, mut retries) = (1, 0);
        loop {
            let to = dir.join(numbered(stem, ext, n));
            if exists(&to) {
                n += 1;
                continue;
            }
            match unsafe { MoveFileExW(&from, &HSTRING::from(to.as_path()), MOVE_FILE_FLAGS(0)) } {
                Ok(()) => return Ok(to),
                Err(_) if exists(&to) => n += 1,
                // 剛寫好的檔案常被防毒軟體短暫鎖住
                Err(_) if retries < 20 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(hr_message(e.code())),
            }
        }
    }

    pub(super) fn compress_job(shared: &Arc<Shared>, paths: Vec<PathBuf>) -> JobOut {
        let kind = OpKind::Compress;
        if let Some(p) = paths.iter().find(|p| !exists(p)) {
            return JobOut::failed(kind, trf!("找不到「{}」", file_name(p)));
        }
        // 搜尋結果可能跨資料夾：放在最上層的那個，輸出檔才不會落在被壓縮的資料夾裡
        let Some(dir) = paths.iter().filter_map(|p| p.parent()).min_by_key(|d| d.components().count()) else {
            return JobOut::failed(kind, tr!("無法壓縮這個項目"));
        };
        let mut seen = HashSet::new();
        if let Some(p) = paths.iter().find(|p| !seen.insert(file_name(p).to_lowercase())) {
            return JobOut::failed(kind, trf!("選取的項目中有多個「{}」，無法放進同一個壓縮檔", file_name(p)));
        }
        let first = &paths[0];
        let stem = if first.is_dir() { first.file_name() } else { first.file_stem() };
        let stem = stem.unwrap_or_default().to_string_lossy().into_owned();
        let tmp = temp_beside(dir, &stem);

        let one_dir = paths.iter().all(|p| p.parent() == Some(dir));
        let r = if one_dir && all_acp(&paths) {
            tar_zip(shared, dir, &paths, &tmp)
        } else {
            let mut args = vec![tmp.to_string_lossy().into_owned()];
            args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
            powershell(shared, ZIP, &args)
        };
        let skipped = r.as_ref().is_ok_and(|o| o.stderr.contains("SKIPPED-LINK"));
        let r = match r {
            Ok(o) if o.ok => finalize(&tmp, dir, &stem, ".zip"),
            Ok(o) => Err(last_line(&o.stderr)),
            Err(e) => Err(io_message(&e)),
        };
        match r {
            Ok(p) if skipped => JobOut {
                event: OpEvent::Failed { kind, message: tr!("已建立壓縮檔，但連結資料夾的內容沒有包含在內").into() },
                steps: vec![Step::Present(p)],
                leftover: vec![],
            },
            Ok(p) => JobOut::done(kind, vec![p.clone()], vec![Step::Present(p)]),
            Err(m) => {
                let _ = fs::remove_file(&tmp);
                JobOut::failed(kind, trf!("壓縮失敗：{}", m))
            }
        }
    }

    fn tar_zip(shared: &Arc<Shared>, dir: &Path, paths: &[PathBuf], tmp: &Path) -> std::io::Result<Output> {
        let out = File::options().write(true).create_new(true).open(tmp)?;
        let mut c = Command::new(system32("tar.exe"));
        // 名稱走 stdin：沒有命令列長度限制，「-」「@」開頭的檔名也不會被當成選項
        c.args(["-c", "-f", "-", "--format", "zip", "--options", "zip:hdrcharset=UTF-8", "--null", "-T", "-"]);
        c.current_dir(dir).stdout(out);
        let mut list = vec![];
        for p in paths {
            list.extend(to_acp(&file_name(p)).unwrap_or_default());
            list.push(0);
        }
        run(shared, c, Some(list))
    }

    fn last_line(s: &str) -> String {
        let l = s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains("Error exit delayed")).next_back();
        l.map(|l| l.trim_start_matches("tar.exe: ").to_owned()).unwrap_or_else(|| tr!("未知的錯誤").into())
    }

    /// 「a.tar.gz」→「a」
    pub(super) fn archive_stem(p: &Path) -> String {
        let name = file_name(p);
        let lower = name.to_ascii_lowercase();
        for e in [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tar.lzma", ".tar.z"] {
            if lower.len() > e.len() && lower.ends_with(e) {
                return name[..name.len() - e.len()].to_owned();
            }
        }
        let stem = p.file_stem().unwrap_or_default().to_string_lossy();
        stem.trim_end_matches([' ', '.']).to_owned()
    }

    pub(super) fn extract_job(shared: &Arc<Shared>, file: PathBuf) -> JobOut {
        let kind = OpKind::Extract;
        let Some(dir) = file.parent().filter(|_| file.is_file()) else {
            return JobOut::failed(kind, trf!("找不到「{}」", file_name(&file)));
        };
        let stem = match archive_stem(&file) {
            s if s.is_empty() => tr!("解壓縮").into(),
            s => s,
        };
        let r = unpack(shared, &file, dir, &stem);
        match r {
            Ok((tmp, warning)) => {
                mark_of_the_web(&file, &tmp);
                match finalize(&tmp, dir, &stem, "") {
                    Ok(p) => {
                        let steps = vec![Step::Present(p.clone())];
                        match warning {
                            None => JobOut::done(kind, vec![p], steps),
                            Some(w) => JobOut {
                                event: OpEvent::Failed { kind, message: trf!("部分項目無法解壓縮：{}", w) },
                                steps,
                                leftover: vec![],
                            },
                        }
                    }
                    Err(m) => {
                        let _ = fs::remove_dir_all(&tmp);
                        JobOut::failed(kind, trf!("解壓縮失敗：{}", m))
                    }
                }
            }
            Err(m) => JobOut::failed(kind, trf!("解壓縮失敗：{}", m)),
        }
    }

    pub(super) fn extract_items_job(shared: &Arc<Shared>, file: PathBuf, items: Vec<PathBuf>, dest: PathBuf) -> JobOut {
        let kind = OpKind::ExtractItems;
        let tmp = temp_beside(&dest, "zip");
        if let Err(e) = fs::create_dir(&tmp) {
            return JobOut::failed(kind, trf!("無法解壓縮到「{}」：{}", file_name(&dest), io_message(&e)));
        }
        let stop = || shared.closing.load(Ordering::SeqCst);
        let r = super::super::zipfs::extract(&file, &items, &tmp, stop).map(|top| {
            mark_of_the_web(&file, &tmp);
            let (mut made, mut error) = (vec![], None);
            for p in top {
                let name = file_name(&p);
                // 資料夾名稱裡的句點不是副檔名
                let (stem, ext) = match name.rfind('.').filter(|&i| i > 0 && !p.is_dir()) {
                    Some(i) => name.split_at(i),
                    None => (name.as_str(), ""),
                };
                match finalize(&p, &dest, stem, ext) {
                    Ok(to) => made.push(to),
                    Err(m) => error = Some(m),
                }
            }
            (made, error)
        });
        // 只刪掉沒有搬出去的部分
        let _ = fs::remove_dir_all(&tmp);
        match r {
            Ok((made, None)) => {
                let steps = made.iter().cloned().map(Step::Present).collect();
                JobOut::done(kind, made, steps)
            }
            Ok((made, Some(m))) => JobOut {
                event: OpEvent::Failed { kind, message: trf!("部分項目無法解壓縮：{}", m) },
                steps: made.into_iter().map(Step::Present).collect(),
                leftover: vec![],
            },
            Err(m) => JobOut::failed(kind, trf!("解壓縮失敗：{}", m)),
        }
    }

    /// 解到新的暫存資料夾。回傳 (資料夾, 警告)；失敗時不留下任何東西。
    fn unpack(shared: &Arc<Shared>, file: &Path, dir: &Path, stem: &str) -> Result<(PathBuf, Option<String>), String> {
        let new_dir = || -> Result<PathBuf, String> {
            let t = temp_beside(dir, stem);
            fs::create_dir(&t).map_err(|e| io_message(&e))?;
            Ok(t)
        };
        let ext = file.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        let tmp = new_dir()?;
        let fail = |tmp: &Path, m: String| {
            let _ = fs::remove_dir_all(tmp);
            Err(m)
        };

        // 不加 -P：tar 會拒絕「..」、去掉磁碟機與開頭斜線，也不會穿過符號連結寫出去
        let mut c = Command::new(system32("tar.exe"));
        c.arg("-x").arg("-f").stdout(Stdio::null()).current_dir(&tmp);
        let shown = file.to_string_lossy();
        if to_acp(&shown).is_some() {
            c.arg(file).stdin(Stdio::null());
        } else {
            match File::open(file) {
                Ok(f) => _ = c.arg("-").stdin(f),
                Err(e) => return fail(&tmp, io_message(&e)),
            }
        }
        let out = match run(shared, c, None) {
            Ok(o) => o,
            Err(e) => return fail(&tmp, io_message(&e)),
        };
        if out.ok {
            return Ok((tmp, None));
        }
        if out.stderr.to_ascii_lowercase().contains("passphrase") {
            return fail(&tmp, tr!("壓縮檔受密碼保護").into());
        }
        let path = file.to_string_lossy().into_owned();
        // tar 讀不出字碼頁以外的檔名，zip 改用 .NET 再試一次；它遇到越界路徑會整個拒絕
        if ext == "zip" {
            let alt = new_dir()?;
            let dest = format!("{}\\", alt.display());
            if powershell(shared, UNZIP, &[path.clone(), dest]).is_ok_and(|o| o.ok) {
                let _ = fs::remove_dir_all(&tmp);
                return Ok((alt, None));
            }
            let _ = fs::remove_dir_all(&alt);
        }
        if ext == "gz" && is_empty(&tmp) {
            let dest = tmp.join(stem).to_string_lossy().into_owned();
            if powershell(shared, GUNZIP, &[path, dest]).is_ok_and(|o| o.ok) {
                return Ok((tmp, None));
            }
            return fail(&tmp, tr!("檔案已損毀或不是支援的壓縮格式").into());
        }
        let msg = last_line(&out.stderr);
        if is_empty(&tmp) {
            let msg = if msg.contains("Unrecognized archive") { tr!("檔案已損毀或不是支援的壓縮格式").into() } else { msg };
            return fail(&tmp, msg);
        }
        Ok((tmp, Some(msg)))
    }

    fn is_empty(d: &Path) -> bool {
        fs::read_dir(d).is_ok_and(|mut r| r.next().is_none())
    }

    /// 與檔案總管相同：把「來自網際網路」標記傳給解出來的檔案，SmartScreen 才會生效
    pub(in crate::backend) fn mark_of_the_web(archive: &Path, dir: &Path) {
        let stream = |p: &Path| {
            let mut s = p.as_os_str().to_owned();
            s.push(":Zone.Identifier");
            PathBuf::from(s)
        };
        let Ok(zone) = fs::read(stream(archive)) else { return };
        walk(dir, &mut |p, m| {
            if m.is_file() {
                let _ = fs::write(stream(p), &zone);
                // 寫入資料流會更新修改時間，改回壓縮檔記錄的時間
                if let (Ok(t), Ok(f)) = (m.modified(), File::options().write(true).open(p)) {
                    let _ = f.set_modified(t);
                }
            }
            true
        });
    }
}

// ───────────── 開啟（都不得阻塞 UI 執行緒）─────────────

fn shell_execute(h: isize, path: &Path, verb: PCWSTR, mask: u32) -> bool {
    let file = shell_path(path);
    let dir = path.parent().map(shell_path).unwrap_or_default();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // 執行緒隨即結束，要求 Shell 在返回前完成（DDE 等）
        fMask: SEE_MASK_NOASYNC | mask,
        hwnd: hwnd(h),
        lpVerb: verb,
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info).is_ok() }
}

pub fn open(hwnd: isize, path: &Path) {
    let path = path.to_path_buf();
    // 找不到關聯程式等錯誤由 Shell 自己顯示
    sta_thread(move || _ = shell_execute(hwnd, &path, PCWSTR::null(), 0));
}

/// 用預設瀏覽器打開；呼叫前要先確認是 http／https。
pub fn open_url(h: isize, url: &str) {
    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    sta_thread(move || {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: hwnd(h),
            lpFile: PCWSTR(url.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = unsafe { ShellExecuteExW(&mut info) };
    });
}

/// 網址列輸入的程式名稱（`cmd`、`notepad 筆記.txt`），在 `dir` 裡執行。false = 沒有這個程式。
///
/// 只找 PATH 和 Windows 登記的程式，不找 `dir` 本身，免得「下載」裡剛好叫 cmd.exe 的檔案被執行。
/// 會讀磁碟，不可在 UI 執行緒呼叫。
pub fn run_command(h: isize, text: &str, dir: Option<&Path>) -> bool {
    let text = super::places::expand_env(text.trim());
    let (name, args) = split_command(&text);
    let Some(program) = find_program(name) else { return false };
    sta(|| {
        let (file, args) = (shell_path(&program), HSTRING::from(args));
        let dir = dir.map(shell_path).unwrap_or_default();
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            hwnd: hwnd(h),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            lpDirectory: PCWSTR(dir.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // 權限不足、使用者取消等由 Shell 自己顯示
        let _ = unsafe { ShellExecuteExW(&mut info) };
    });
    true
}

/// 第一個詞是程式名稱（可以加引號），其餘原樣當成參數
fn split_command(text: &str) -> (&str, &str) {
    let (name, args) = match text.strip_prefix('"') {
        Some(rest) => rest.split_once('"').unwrap_or((rest, "")),
        None => text.split_once(char::is_whitespace).unwrap_or((text, "")),
    };
    (name.trim(), args.trim())
}

fn find_program(name: &str) -> Option<PathBuf> {
    // 只接受單純的名稱；路徑由網址列當成位置處理
    if name.is_empty() || name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.trim_matches('.').is_empty() {
        return None;
    }
    let mut names = vec![];
    if Path::new(name).extension().is_some() {
        names.push(name.to_owned());
    }
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    names.extend(exts.split(';').filter(|e| e.starts_with('.')).map(|e| format!("{name}{}", e.to_lowercase())));
    // Microsoft Store 的程式別名（wt.exe）是特殊連結，不能跟進去看
    let is_file = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir());
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .find_map(|d| names.iter().map(|n| d.join(n)).find(|p| is_file(p)))
        .map(|p| super::places::real_case(&p))
        .or_else(|| {
            use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
            let exe = if name.to_ascii_lowercase().ends_with(".exe") { name.to_owned() } else { format!("{name}.exe") };
            let key = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
            [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().find_map(|root| {
                let v = super::places::registry_string_at(root, &key, "")?;
                let p = PathBuf::from(super::places::expand_env(v.trim().trim_matches('"')));
                (p.is_absolute() && is_file(&p)).then_some(p)
            })
        })
}

/// 啟動程式，不等它結束。參數逐一傳遞，不經過命令列直譯器。
pub fn launch(program: &str, args: &[String], dir: Option<&Path>) -> Result<(), String> {
    let mut c = std::process::Command::new(program);
    c.args(args);
    if let Some(d) = dir {
        c.current_dir(d);
    }
    c.spawn().map(|_| ()).map_err(|e| trf!("無法執行「{}」：{}", program, io_message(&e)))
}

pub fn open_with(hwnd: isize, path: &Path) {
    let path = path.to_path_buf();
    sta_thread(move || unsafe {
        let file = shell_path(&path);
        let info = OPENASINFO {
            pcszFile: PCWSTR(file.as_ptr()),
            pcszClass: PCWSTR::null(),
            oaifInFlags: OPEN_AS_INFO_FLAGS(OAIF_ALLOW_REGISTRATION.0 | OAIF_REGISTER_EXT.0 | OAIF_EXEC.0),
        };
        if let Err(e) = SHOpenWithDialog(opt_hwnd(hwnd), &info)
            && !is_cancel(e.code())
        {
            shell_execute(hwnd, &path, w!("openas"), 0);
        }
    });
}

/// Locate VS Code through its registered executable path. Cache both hits and misses:
/// this function is called while building context menus and must stay inexpensive.
pub fn vscode_executable() -> Option<PathBuf> {
    static VSCODE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    VSCODE
        .get_or_init(|| {
            use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

            let key = r"Software\Microsoft\Windows\CurrentVersion\App Paths\Code.exe";
            let registered = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
                .into_iter()
                .find_map(|root| {
                    let value = super::places::registry_string_at(root, key, "")?;
                    let path = PathBuf::from(super::places::expand_env(value.trim().trim_matches('"')));
                    (path.is_absolute() && path.is_file()).then_some(path)
                });

            // Older VS Code installers (before 1.109) may not register App Paths.
            // Fall back to the standard per-user and per-machine installation locations.
            registered.or_else(|| {
                let candidates = [
                    std::env::var_os("LOCALAPPDATA").map(|root| {
                        PathBuf::from(root)
                            .join("Programs")
                            .join("Microsoft VS Code")
                            .join("Code.exe")
                    }),
                    std::env::var_os("ProgramFiles").map(|root| {
                        PathBuf::from(root)
                            .join("Microsoft VS Code")
                            .join("Code.exe")
                    }),
                    std::env::var_os("ProgramFiles(x86)").map(|root| {
                        PathBuf::from(root)
                            .join("Microsoft VS Code")
                            .join("Code.exe")
                    }),
                ];

                candidates.into_iter().flatten().find(|path| path.is_file())
            })
        })
        .clone()
}

/// Open a file or folder in Visual Studio Code when installed.
pub fn open_with_code(path: &Path) {
    let Some(exe) = vscode_executable() else { return };
    let path = path.to_path_buf();
    sta_thread(move || {
        let _ = std::process::Command::new(exe).arg(path).spawn();
    });
}

pub fn open_terminal(dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    let dir = dir.to_path_buf();
    sta_thread(move || {
        // 用目前目錄傳遞路徑：wt 會把參數裡的「;」當成分隔符號
        let wt = std::process::Command::new("wt.exe").args(["-d", "."]).current_dir(&dir).spawn();
        if wt.is_err() {
            let _ = std::process::Command::new("powershell.exe")
                .arg("-NoLogo")
                .current_dir(&dir)
                .creation_flags(CREATE_NEW_CONSOLE)
                .spawn();
        }
    });
}

pub fn properties(hwnd: isize, paths: &[PathBuf]) {
    let paths = paths.to_vec();
    sta_thread(move || _ = show_properties(hwnd, &paths));
}

/// 顯示內容視窗並等到它關閉
fn show_properties(h: isize, paths: &[PathBuf]) -> WinResult<()> {
    unsafe {
        // 內容視窗可能開在 Shell 自己的執行緒；它們會持有這個參考，歸零才代表都關了
        let mut refs = 0i32;
        let mut unk = None;
        SHCreateThreadRef(&mut refs, &mut unk)?;
        SHSetThreadRef(unk.as_ref())?;
        let before = process_dialogs();
        let r = match paths {
            [one] => {
                if SHObjectProperties(opt_hwnd(h), SHOP_FILEPATH, &shell_path(one), None).as_bool() {
                    Ok(())
                } else {
                    Err(windows::core::Error::from_thread())
                }
            }
            _ => data_object(paths).and_then(|d| SHMultiFileProperties(&d, 0)),
        };
        SHSetThreadRef(None)?;
        drop(unk);
        let refs = &raw const refs;
        // 多選時 Shell 執行緒會用到本執行緒的資料物件，所以視窗關閉前不能結束
        let mut seen = false;
        let start = std::time::Instant::now();
        loop {
            let open = process_dialogs().iter().any(|w| !before.contains(w));
            seen |= open;
            let starting = !seen && r.is_ok() && start.elapsed() < Duration::from_secs(10);
            if refs.read_volatile() <= 0 && !open && !starting {
                break;
            }
            pump(100);
        }
        r
    }
}

/// 本行程目前看得到的對話框
fn process_dialogs() -> Vec<isize> {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let mut class = [0u16; 16];
            let n = GetClassNameW(h, &mut class) as usize;
            if pid == std::process::id()
                && IsWindowVisible(h).as_bool()
                && String::from_utf16_lossy(&class[..n]) == "#32770"
            {
                (*(l.0 as *mut Vec<isize>)).push(h.0 as isize);
            }
        }
        true.into()
    }
    let mut v: Vec<isize> = vec![];
    unsafe { _ = EnumWindows(Some(cb), LPARAM(&raw mut v as isize)) };
    v
}

/// 處理訊息，最多等待 `ms`
fn pump(ms: u32) {
    unsafe {
        MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            // 內容頁的 Tab 等鍵盤操作要經過 IsDialogMessage
            let root = GetAncestor(m.hwnd, GA_ROOT);
            if root.is_invalid() || !IsDialogMessageW(root, &m).as_bool() {
                _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

/// Windows 11 的分享介面。必須在擁有 `hwnd` 的 UI 執行緒呼叫，否則系統會拒絕。
pub fn share(hwnd: isize, paths: &[PathBuf]) {
    let _ = sta(|| modern_share(hwnd, paths));
}

fn modern_share(h: isize, paths: &[PathBuf]) -> WinResult<()> {
    // Windows.ModernShare 的處理常式；直接建立它，不必載入所有第三方選單擴充
    const MODERN_SHARE: windows::core::GUID = windows::core::GUID::from_u128(0xe2bf9676_5f8f_435c_97eb_11607a5bedf7);
    unsafe {
        let data = data_object(paths)?;
        let ext: IShellExtInit = CoCreateInstance(&MODERN_SHARE, None, CLSCTX_INPROC_SERVER)?;
        ext.Initialize(None, &data, Default::default())?;
        let cm: IContextMenu = ext.cast()?;
        let _site = Sited::new(&cm, h);
        let menu = Menu(CreatePopupMenu()?);
        cm.QueryContextMenu(menu.0, 0, 1, 0x7fff, CMF_NORMAL).ok()?;
        invoke(&cm, h, 0, None)
    }
}

// ───────────── Shell 物件 ─────────────

struct Pidl(*mut ITEMIDLIST);

impl Pidl {
    fn new(p: &Path) -> WinResult<Self> {
        let mut out = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&shell_path(p), None, &mut out, 0, None)? };
        Ok(Pidl(out))
    }
}
impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

/// 解析不到的項目略過；全部失敗才算錯誤
fn item_array(paths: &[PathBuf]) -> WinResult<IShellItemArray> {
    let pidls: Vec<Pidl> = paths.iter().filter_map(|p| Pidl::new(p).ok()).collect();
    if pidls.is_empty() {
        return Err(from_win32(ERROR_FILE_NOT_FOUND.0).into());
    }
    let raw: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&raw) }
}

fn data_object(paths: &[PathBuf]) -> WinResult<IDataObject> {
    unsafe { item_array(paths)?.BindToHandler(None, &BHID_DataObject) }
}

// ───────────── 剪貼簿 ─────────────

mod clip {
    use super::*;
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;

    pub(super) const HDROP: u32 = CF_HDROP.0 as u32;
    pub(super) const TEXT: u32 = CF_UNICODETEXT.0 as u32;

    /// CF_HDROP 的內容：DROPFILES 標頭 + 以 NUL 分隔、雙 NUL 結尾的 UTF-16 路徑
    pub(super) fn build_hdrop(paths: &[PathBuf]) -> Vec<u8> {
        const HEADER: u32 = size_of::<DROPFILES>() as u32;
        let mut v = Vec::new();
        v.extend(HEADER.to_le_bytes()); // pFiles
        v.extend([0u8; 12]); // pt、fNC
        v.extend(1u32.to_le_bytes()); // fWide
        for p in paths {
            v.extend(wide(p).into_iter().flat_map(u16::to_le_bytes));
        }
        v.extend([0, 0]);
        v
    }

    pub(in crate::backend) fn parse_hdrop(b: &[u8]) -> Vec<PathBuf> {
        let u32_at = |i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
        let (Some(off), Some(is_wide)) = (u32_at(0), u32_at(16)) else { return vec![] };
        let Some(data) = b.get(off as usize..) else { return vec![] };
        let units: Vec<u16> = if is_wide != 0 {
            data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
        } else {
            return data
                .split(|&c| c == 0)
                .take_while(|s| !s.is_empty())
                .map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned()))
                .collect();
        };
        units
            .split(|&c| c == 0)
            .take_while(|s| !s.is_empty())
            .map(|s| PathBuf::from(std::ffi::OsString::from_wide(s)))
            .collect()
    }

    /// 「Preferred DropEffect」：只有移動、沒有複製才是剪下
    pub(super) fn is_cut(effect: &[u8]) -> bool {
        let e = effect.first().copied().unwrap_or(0) as u32;
        e & DROPEFFECT_MOVE.0 as u32 != 0 && e & DROPEFFECT_COPY.0 as u32 == 0
    }

    pub(super) fn drop_effect_format() -> u32 {
        unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
    }

    pub(super) struct Open;
    impl Open {
        /// 其他程式（剪貼簿歷程記錄、遠端桌面…）常短暫占用，稍等再試
        pub(super) fn new(owner: Option<HWND>) -> Option<Self> {
            for i in 0..10 {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(10));
                }
                if unsafe { OpenClipboard(owner).is_ok() } {
                    return Some(Open);
                }
            }
            None
        }
        pub(super) fn clear(&self) -> bool {
            unsafe { EmptyClipboard().is_ok() }
        }
        pub(super) fn set(&self, format: u32, data: &[u8]) -> bool {
            unsafe {
                let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return false };
                let p = GlobalLock(h) as *mut u8;
                if p.is_null() {
                    let _ = GlobalFree(Some(h));
                    return false;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
                let _ = GlobalUnlock(h);
                // 成功後記憶體歸系統所有
                let ok = SetClipboardData(format, Some(HANDLE(h.0))).is_ok();
                if !ok {
                    let _ = GlobalFree(Some(h));
                }
                ok
            }
        }
        pub(super) fn get(&self, format: u32) -> Option<Vec<u8>> {
            unsafe {
                let h = HGLOBAL(GetClipboardData(format).ok()?.0);
                let p = GlobalLock(h) as *const u8;
                if p.is_null() {
                    return None;
                }
                let v = std::slice::from_raw_parts(p, GlobalSize(h)).to_vec();
                let _ = GlobalUnlock(h);
                Some(v)
            }
        }
    }
    impl Drop for Open {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }

    pub(super) fn available(format: u32) -> bool {
        unsafe { IsClipboardFormatAvailable(format).is_ok() }
    }
}

pub fn clipboard_set_files(hwnd: isize, paths: &[PathBuf], cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    let Some(c) = clip::Open::new(opt_hwnd(hwnd)) else { return false };
    let effect = if cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 } as u32;
    c.clear() && c.set(clip::HDROP, &clip::build_hdrop(paths)) && c.set(clip::drop_effect_format(), &effect.to_le_bytes())
}

/// (檔案, 是否為剪下)
pub fn clipboard_get_files() -> Option<(Vec<PathBuf>, bool)> {
    if !clip::available(clip::HDROP) {
        return None;
    }
    let c = clip::Open::new(None)?;
    let files = clip::parse_hdrop(&c.get(clip::HDROP)?);
    let cut = c.get(clip::drop_effect_format()).is_some_and(|e| clip::is_cut(&e));
    (!files.is_empty()).then_some((files, cut))
}

/// 剪貼簿內容每換一次就會改變的編號
pub fn clipboard_sequence() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// 便宜的檢查，不開啟剪貼簿
pub fn clipboard_has_files() -> bool {
    clip::available(clip::HDROP)
}

pub fn clipboard_clear(hwnd: isize) {
    if let Some(c) = clip::Open::new(opt_hwnd(hwnd)) {
        c.clear();
    }
}

pub fn clipboard_get_text() -> Option<String> {
    if !clip::available(clip::TEXT) {
        return None;
    }
    let b = clip::Open::new(None)?.get(clip::TEXT)?;
    let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some(String::from_utf16_lossy(&u))
}

// ───────────── 原生右鍵選單 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeMenuResult {
    None,
    Rename,
    /// 執行了某個命令，畫面應重新整理
    Invoked,
}

struct Menu(HMENU);
impl Drop for Menu {
    fn drop(&mut self) {
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// 選單擴充的「站台」：有些處理常式（例如「共用」）只從這裡取得擁有者視窗。
/// 與 `Sink` 相同，手寫 vtable 以免增加相依套件。
#[repr(C)]
struct Site {
    vtbl: *const IOleWindow_Vtbl,
    refs: AtomicUsize,
    hwnd: HWND,
}

impl Site {
    fn create(h: isize) -> IOleWindow {
        let b = Box::new(Site { vtbl: &site::VTBL, refs: AtomicUsize::new(1), hwnd: hwnd(h) });
        unsafe { IOleWindow::from_raw(Box::into_raw(b) as *mut c_void) }
    }
}

mod site {
    use super::*;
    type P = *mut c_void;

    unsafe extern "system" fn query(t: P, iid: *const windows::core::GUID, out: *mut P) -> HRESULT {
        unsafe {
            if out.is_null() || iid.is_null() {
                return E_POINTER;
            }
            if *iid == windows::core::IUnknown::IID || *iid == IOleWindow::IID {
                add_ref(t);
                *out = t;
                S_OK
            } else {
                *out = std::ptr::null_mut();
                E_NOINTERFACE
            }
        }
    }
    unsafe extern "system" fn add_ref(t: P) -> u32 {
        unsafe { (*(t as *const Site)).refs.fetch_add(1, Ordering::Relaxed) as u32 + 1 }
    }
    unsafe extern "system" fn release(t: P) -> u32 {
        unsafe {
            let n = (*(t as *const Site)).refs.fetch_sub(1, Ordering::AcqRel) - 1;
            if n == 0 {
                drop(Box::from_raw(t as *mut Site));
            }
            n as u32
        }
    }
    unsafe extern "system" fn get_window(t: P, out: *mut HWND) -> HRESULT {
        unsafe {
            if out.is_null() {
                return E_POINTER;
            }
            *out = (*(t as *const Site)).hwnd;
            S_OK
        }
    }
    unsafe extern "system" fn help(_: P, _: windows::core::BOOL) -> HRESULT {
        E_NOTIMPL
    }

    pub(super) static VTBL: IOleWindow_Vtbl = IOleWindow_Vtbl {
        base__: windows::core::IUnknown_Vtbl { QueryInterface: query, AddRef: add_ref, Release: release },
        GetWindow: get_window,
        ContextSensitiveHelp: help,
    };
}

/// 設定站台；離開時清掉，避免循環參考
struct Sited(Option<IObjectWithSite>);
impl Sited {
    fn new(cm: &IContextMenu, h: isize) -> Self {
        let o: Option<IObjectWithSite> = cm.cast().ok();
        if let Some(o) = &o {
            let _ = unsafe { o.SetSite(&Site::create(h)) };
        }
        Sited(o)
    }
}
impl Drop for Sited {
    fn drop(&mut self) {
        if let Some(o) = &self.0 {
            let _ = unsafe { o.SetSite(None) };
        }
    }
}

const FIRST_ID: u32 = 1;
const LAST_ID: u32 = 0x7fff;

/// 顯示系統原生的完整右鍵選單（在 UI 執行緒執行，會阻塞到選單關閉）。
/// `items` 為空時顯示 `dir` 的背景選單。使用者選了「重新命名」時回傳 `NativeMenuResult::Rename`。
pub fn native_context_menu(hwnd: isize, dir: Option<&Path>, items: &[PathBuf]) -> NativeMenuResult {
    sta(|| track_menu(hwnd, dir, items, None).unwrap_or(NativeMenuResult::None))
}

fn shell_menu(h: isize, dir: Option<&Path>, items: &[PathBuf]) -> WinResult<(IContextMenu, Menu)> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
    unsafe {
        let mut flags = CMF_NORMAL;
        if GetKeyState(VK_SHIFT.0 as i32) < 0 {
            flags |= CMF_EXTENDEDVERBS;
        }
        let cm: IContextMenu = if items.is_empty() {
            let dir = dir.ok_or(E_INVALIDARG)?;
            let folder: IShellFolder = shell_item(dir)?.BindToHandler(None, &BHID_SFObject)?;
            folder.CreateViewObject(hwnd(h))?
        } else {
            flags |= CMF_CANRENAME | CMF_ITEMMENU;
            // 項目陣列可以跨資料夾（搜尋結果）；做不到時退回只處理與第一個同資料夾的
            item_array(items)?.BindToHandler(None, &BHID_SFUIObject).or_else(|_| {
                let same: Vec<_> = items.iter().filter(|p| p.parent() == items[0].parent()).cloned().collect();
                item_array(&same)?.BindToHandler(None, &BHID_SFUIObject)
            })?
        };
        let menu = Menu(CreatePopupMenu()?);
        cm.QueryContextMenu(menu.0, 0, FIRST_ID, LAST_ID, flags).ok()?;
        Ok((cm, menu))
    }
}

thread_local! {
    /// 目前開啟中的選單，供 owner 視窗轉發 owner-draw 訊息
    static OPEN_MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

unsafe extern "system" fn menu_owner_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ours = match msg {
            WM_INITMENUPOPUP | WM_MENUCHAR => true,
            WM_DRAWITEM | WM_MEASUREITEM => wp.0 == 0,
            _ => false,
        };
        // 先複製出來再呼叫：處理過程可能重入這裡
        if ours && let Some(cm) = OPEN_MENU.with_borrow(Clone::clone) {
            if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                let mut r = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wp, lp, Some(&mut r)).is_ok() {
                    return if msg == WM_MENUCHAR { r } else { LRESULT((msg != WM_INITMENUPOPUP) as isize) };
                }
            } else if msg != WM_MENUCHAR
                && let Ok(cm2) = cm.cast::<IContextMenu2>()
                && cm2.HandleMenuMsg(msg, wp, lp).is_ok()
            {
                return LRESULT((msg != WM_INITMENUPOPUP) as isize);
            }
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}

/// 隱藏的選單擁有者；不用主視窗，才不必介入 winit 的訊息處理
struct MenuOwner(HWND);
impl MenuOwner {
    fn new(parent: isize) -> WinResult<Self> {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        static REGISTER: Once = Once::new();
        const CLASS: PCWSTR = w!("RustExplorerMenuOwner");
        unsafe {
            let inst = HINSTANCE(GetModuleHandleW(None)?.0);
            REGISTER.call_once(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(menu_owner_proc),
                    hInstance: inst,
                    lpszClassName: CLASS,
                    ..Default::default()
                });
            });
            let h = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                opt_hwnd(parent),
                None,
                Some(inst),
                None,
            )?;
            Ok(MenuOwner(h))
        }
    }
}
impl Drop for MenuOwner {
    fn drop(&mut self) {
        OPEN_MENU.set(None);
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// `at` 為 None 時顯示在滑鼠位置
fn track_menu(h: isize, dir: Option<&Path>, items: &[PathBuf], at: Option<POINT>) -> WinResult<NativeMenuResult> {
    let (cm, menu) = shell_menu(h, dir, items)?;
    let _site = Sited::new(&cm, h);
    let owner = MenuOwner::new(h)?;
    OPEN_MENU.set(Some(cm.clone()));
    unsafe {
        let mut pt = POINT::default();
        match at {
            Some(p) => pt = p,
            None => GetCursorPos(&mut pt)?,
        }
        let id = TrackPopupMenuEx(menu.0, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, owner.0, None).0 as u32;
        // 讓系統結束選單模式（Win32 的已知要求）
        let _ = PostMessageW(Some(owner.0), WM_NULL, WPARAM(0), LPARAM(0));
        OPEN_MENU.set(None);
        if id < FIRST_ID {
            return Ok(NativeMenuResult::None);
        }
        let cmd = id - FIRST_ID;
        if verb(&cm, cmd).is_some_and(|v| v.eq_ignore_ascii_case("rename")) {
            return Ok(NativeMenuResult::Rename);
        }
        invoke(&cm, h, cmd, Some(pt))?;
        Ok(NativeMenuResult::Invoked)
    }
}

fn verb(cm: &IContextMenu, cmd: u32) -> Option<String> {
    let mut buf = [0u16; 128];
    unsafe {
        let p = windows::core::PSTR(buf.as_mut_ptr() as *mut u8);
        cm.GetCommandString(cmd as usize, GCS_VERBW, None, p, buf.len() as u32 - 1).ok()?;
    }
    let n = buf.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn invoke(cm: &IContextMenu, h: isize, cmd: u32, at: Option<POINT>) -> WinResult<()> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
    unsafe {
        let mut mask = SEE_MASK_UNICODE | SEE_MASK_ASYNCOK;
        if at.is_some() {
            mask |= CMIC_MASK_PTINVOKE;
        }
        if GetKeyState(VK_CONTROL.0 as i32) < 0 {
            mask |= CMIC_MASK_CONTROL_DOWN;
        }
        if GetKeyState(VK_SHIFT.0 as i32) < 0 {
            mask |= CMIC_MASK_SHIFT_DOWN;
        }
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: mask,
            hwnd: hwnd(h),
            lpVerb: PCSTR(cmd as usize as *const u8),
            lpVerbW: PCWSTR(cmd as usize as *const u16),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: at.unwrap_or_default(),
            ..Default::default()
        };
        cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO)
    }
}

// ───────────── 拖曳 ─────────────

/// 開始 OLE 拖曳（在 UI 執行緒執行，會阻塞到放開）。回傳 true 表示檔案被移走。
pub fn drag_out(h: isize, paths: &[PathBuf], allow_move: bool) -> Result<bool, String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON};
    let failed = |e: windows::core::Error| trf!("無法拖曳：{}", hr_message(e.code()));
    sta(|| unsafe {
        let data = data_object(paths);
        #[cfg(debug_assertions)]
        let data = data.or_else(|_| super::drop::plain_data(paths));
        let data = data.map_err(failed)?;
        // 按鍵已放開時，OLE 會立刻把檔案丟到游標底下的任何視窗
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 && GetAsyncKeyState(VK_RBUTTON.0 as i32) >= 0 {
            return Ok(false);
        }
        // winit 按下滑鼠時捕捉了游標，OLE 要自己來
        let _ = ReleaseCapture();
        let moving = if allow_move { DROPEFFECT_MOVE.0 } else { 0 };
        let allowed = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 | moving);
        super::drop::set_own(true);
        let effect = SHDoDragDrop(None, &data, None, allowed);
        #[cfg(debug_assertions)]
        let effect = effect.or_else(|_| super::drop::plain_drag(&data, allowed));
        super::drop::set_own(false);
        let refused = matches!(effect, Ok(DROPEFFECT_NONE)) && GetAsyncKeyState(VK_ESCAPE.0 as i32) >= 0 && super::drop::blocked_by_admin();
        // 前景可能已經換成別的程式，所以指定我們自己的視窗
        if let Some(win) = Some(hwnd(h)).filter(|w| !w.is_invalid()) {
            // 放開滑鼠的訊息被 OLE 吃掉了，補一個給 winit，否則 egui 會以為按鍵還按著。
            // 位置固定在左上角，避免被當成放到某個資料夾上
            let _ = PostMessageW(Some(win), WM_MOUSEMOVE, WPARAM(0), LPARAM(0));
            let _ = PostMessageW(Some(win), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
        }
        // 只回報、不自行刪除來源：Shell 目標會自己搬走，其他程式回報「移動」時未必真的保存了檔案
        let moved = effect.map_err(failed)? == DROPEFFECT_MOVE || paths.iter().any(|p| !exists(p));
        if refused && !moved {
            return Err(tr!("兩個程式有一個是以系統管理員身分執行，Windows 不允許在它們之間拖放檔案。").into());
        }
        Ok(moved)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// 只找程式在哪裡，不會執行
    #[test]
    fn typed_programs() {
        assert_eq!(split_command("cmd"), ("cmd", ""));
        assert_eq!(split_command(r#"cmd  /k "echo a""#), ("cmd", r#"/k "echo a""#));
        assert_eq!(split_command(r#""my tool" x"#), ("my tool", "x"));
        for name in ["CMD", "cmd", "cmd.exe"] {
            let p = find_program(name).unwrap().to_string_lossy().to_lowercase();
            assert!(p.ends_with(r"\system32\cmd.exe"), "{p}");
        }
        assert!(find_program("powershell").is_some());
        for bad in ["", ".", "..", "no_such_program_x", r"C:\Windows\notepad.exe", r"..\cmd", "a:b", "*"] {
            assert_eq!(find_program(bad), None, "{bad}");
        }
    }

    /// 每個測試一個獨立資料夾，放在 crate 的 target 底下
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Self {
            let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("ops_test").join(name);
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Tmp(d)
        }
        fn file(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            p
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(&p).unwrap();
            p
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// 一次 poll 可能回報多個事件，先收著逐一檢查
    struct T(Ops, VecDeque<OpEvent>);
    impl std::ops::Deref for T {
        type Target = Ops;
        fn deref(&self) -> &Ops {
            &self.0
        }
    }
    impl std::ops::DerefMut for T {
        fn deref_mut(&mut self) -> &mut Ops {
            &mut self.0
        }
    }
    fn quiet_ops() -> T {
        let mut o = Ops::new(&Context::default());
        o.env.quiet = true;
        T(o, VecDeque::new())
    }
    fn wait(o: &mut T) -> OpEvent {
        let t = Instant::now();
        loop {
            let new = o.0.poll();
            o.1.extend(new);
            if let Some(e) = o.1.pop_front() {
                return e;
            }
            assert!(t.elapsed() < Duration::from_secs(40), "操作逾時");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn done(o: &mut T) -> Vec<PathBuf> {
        match wait(o) {
            OpEvent::Done { created, .. } => created,
            e => panic!("{e:?}"),
        }
    }
    fn failed(o: &mut T) -> String {
        match wait(o) {
            OpEvent::Failed { message, .. } => message,
            e => panic!("{e:?}"),
        }
    }
    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }
    /// 只清掉這次測試放進資源回收筒、紀錄裡有確切位置的項目
    fn purge(recs: &[Record]) {
        for s in recs.iter().flatten() {
            if let Step::Binned { bin: Some(b), .. } = s {
                let name = file_name(b);
                assert!(name.starts_with("$R") && b.to_string_lossy().contains("$Recycle.Bin"), "{b:?}");
                let _ = fs::remove_file(b).or_else(|_| fs::remove_dir_all(b));
                let _ = fs::remove_file(b.with_file_name(format!("$I{}", &name[2..])));
            }
        }
    }

    #[test]
    fn hdrop_roundtrip() {
        let v = vec![PathBuf::from(r"C:\中文 😀\a.txt"), PathBuf::from(r"D:\b")];
        let b = clip::build_hdrop(&v);
        assert_eq!(b[0], 20);
        assert_eq!(&b[b.len() - 4..], &[0; 4]);
        assert_eq!(clip::parse_hdrop(&b), v);
        // 其他程式的記憶體區塊可能比內容長，或根本是壞的
        assert_eq!(clip::parse_hdrop(&[b.clone(), vec![0; 13]].concat()), v);
        assert!(clip::parse_hdrop(&b[..10]).is_empty());
        assert!(clip::parse_hdrop(&[255; 24]).is_empty());
        assert!(clip::is_cut(&[2, 0, 0, 0]));
        assert!(!clip::is_cut(&[5, 0, 0, 0]) && !clip::is_cut(&[3, 0, 0, 0]) && !clip::is_cut(&[]));
    }

    #[test]
    fn names() {
        assert_eq!(numbered("a", ".txt", 1), "a.txt");
        assert_eq!(numbered("a", ".txt", 3), "a (3).txt");
        assert_eq!(archive::archive_stem(Path::new(r"C:\備份.TAR.gz")), "備份");
        assert_eq!(archive::archive_stem(Path::new(r"C:\v1.2.zip")), "v1.2");
        assert_eq!(key(Path::new(r"\\?\C:\A\b\")), key(Path::new("c:/a/B")));
        assert_eq!(plain_path(Path::new(r"\\?\UNC\s\x")), r"\\s\x");
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn copy_undo_redo() {
        let t = Tmp::new("copy");
        let mut o = quiet_ops();
        let a = t.file("來源/檔案.txt", "1");
        t.file("來源/夾/內.txt", "2");
        let src = t.0.join("來源");
        let dst = t.dir("目的");
        o.copy(vec![a.clone(), src.join("夾")], dst.clone());
        assert_eq!(done(&mut o), vec![dst.join("檔案.txt"), dst.join("夾")]);
        assert_eq!(read(&dst.join("夾/內.txt")), "2");
        // 同資料夾 → 「 - 複製」
        o.copy(vec![a.clone()], src.clone());
        let dup = done(&mut o);
        assert_eq!(dup, vec![src.join("檔案 - 複製.txt")]);
        o.undo();
        done(&mut o);
        assert!(!exists(&dup[0]) && exists(&a));
        o.undo();
        done(&mut o);
        assert!(!exists(&dst.join("夾")) && !exists(&dst.join("檔案.txt")));
        assert!(!o.can_undo() && o.can_redo());
        // 連按兩次重做，會依序執行
        o.redo();
        o.redo();
        done(&mut o);
        done(&mut o);
        assert_eq!(read(&dst.join("夾/內.txt")), "2");
        assert_eq!(read(&dup[0]), "1");
        assert!(o.can_undo() && !o.can_redo());
        // 清理：全部再復原一次，只刪掉回收筒中的這幾個
        o.undo();
        o.undo();
        done(&mut o);
        done(&mut o);
        purge(&o.redo);
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn move_undo_and_conflict() {
        let t = Tmp::new("move");
        let mut o = quiet_ops();
        let a = t.file("a/x.txt", "x");
        t.file("a/d/y.txt", "y");
        let (dir, dst) = (t.0.join("a"), t.dir("b"));
        o.move_to(vec![a.clone(), dir.join("d")], dst.clone());
        assert_eq!(done(&mut o), vec![dst.join("x.txt"), dst.join("d")]);
        assert!(!exists(&a) && exists(&dst.join("d/y.txt")));
        o.undo();
        done(&mut o);
        assert!(exists(&a) && exists(&dir.join("d/y.txt")) && !exists(&dst.join("d")));
        o.redo();
        done(&mut o);
        assert!(!exists(&a));
        // 原位置被占用：不可覆蓋，其餘項目照常搬回
        fs::write(&a, "別人的").unwrap();
        o.undo();
        let m = failed(&mut o);
        assert!(m.contains("原位置已有「x.txt」"), "{m}");
        assert_eq!(read(&a), "別人的");
        assert_eq!(read(&dst.join("x.txt")), "x");
        assert!(exists(&dir.join("d/y.txt")));
        // 移動到原資料夾不做事也不留紀錄
        let n = o.undo.len();
        o.move_to(vec![a.clone()], dir.clone());
        assert_eq!(done(&mut o), vec![a]);
        assert_eq!(o.undo.len(), n);
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn merge_is_not_undoable() {
        let t = Tmp::new("merge");
        let mut o = quiet_ops();
        t.file("src/夾/新.txt", "new");
        let old = t.file("dst/夾/舊.txt", "old");
        o.copy(vec![t.0.join("src/夾")], t.0.join("dst"));
        done(&mut o);
        assert!(exists(&old) && exists(&t.0.join("dst/夾/新.txt")));
        // 若允許復原，會把使用者原有的「舊.txt」一起丟掉
        assert!(!o.can_undo());
    }

    /// 插件的動作依序執行，中途失敗就停，做完的部分仍可復原
    #[test]
    fn plans_run_in_order_and_stop() {
        use crate::script::Step as P;
        let t = Tmp::new("plan");
        let mut o = quiet_ops();
        let f = |n: &str| t.0.join(n);
        fs::write(f("b"), "2").unwrap();
        let inner = f("new").join("c");
        let told = Arc::new(Mutex::new(None));
        let tell = |t: &Arc<Mutex<Option<bool>>>| {
            let t = t.clone();
            move |ok| *t.lock().unwrap() = Some(ok)
        };
        let plan = vec![
            P::NewFolder(f("new")),
            P::WriteText(inner.clone(), "3".into()),
            P::WriteBytes(f("d"), Arc::new(b"4".to_vec())),
            P::WriteBytes(f("b"), Arc::new(b"x".to_vec())),
            P::NewFolder(f("never")),
        ];
        o.run_plan(plan, Bounds::of(std::slice::from_ref(&t.0)), tell(&told));
        failed(&mut o);
        assert_eq!(told.lock().unwrap().take(), Some(false));
        assert_eq!((read(&inner), read(&f("d")), read(&f("b"))), ("3".into(), "4".into(), "2".into()));
        assert!(!f("never").exists());
        assert!(o.can_undo());
        o.run_plan(vec![P::NewFolder(f("ok"))], Bounds::of(std::slice::from_ref(&t.0)), tell(&told));
        done(&mut o);
        assert_eq!(told.lock().unwrap().take(), Some(true));
    }

    #[test]
    fn plans_cannot_leave_through_a_link() {
        use crate::script::Step as P;
        let (t, out) = (Tmp::new("plan_link"), Tmp::new("plan_outside"));
        let f = |n: &str| t.0.join(n);
        fs::create_dir(f("dir")).unwrap();
        fs::write(out.0.join("secret"), "1").unwrap();
        if std::os::windows::fs::symlink_dir(&out.0, f("dir").join("j")).is_err() {
            return; // 沒有建立連結的權限
        }
        let guard = Bounds::of(std::slice::from_ref(&t.0));
        // 正常情況下 dir2 還不存在，所以排計畫時看不出它會通到外面
        fs::rename(f("dir"), f("dir2")).unwrap();
        for s in [
            P::CopyTo(f("dir2").join("j").join("secret"), t.0.clone()),
            P::WriteText(f("dir2").join("j").join("new"), "x".into()),
            P::Rename(f("dir2").join("j").join("secret"), "x".into()),
            P::Recycle(f("dir2").join("j").join("secret")),
        ] {
            let mut o = quiet_ops();
            o.run_plan(vec![s], guard.clone(), |ok| assert!(!ok));
            failed(&mut o);
        }
        assert_eq!((fs::read_dir(&out.0).unwrap().count(), f("secret").exists()), (1, false));
    }

    /// 放不回去的項目，它的資料夾也不能先改回舊名稱，不然之後就找不到路
    #[test]
    fn folders_wait_for_what_is_stuck_inside() {
        let t = Tmp::new("undo_parent");
        let (d, e) = (t.0.join("D"), t.dir("E"));
        let (x, moved) = (t.file("E/x", "別人的"), t.file("F/x", "我的"));
        let rec = vec![Step::Moved { from: d.clone(), to: e.clone() }, Step::Moved { from: x, to: moved.clone() }];
        let out = sta(|| invert_job(Env { hwnd: 0, quiet: true }, OpKind::Undo, rec));
        assert!(e.is_dir() && !exists(&d) && exists(&moved));
        assert!(out.steps.is_empty() && matches!(&out.leftover[..], [Step::Moved { from, .. }, _] if *from == d));
    }

    /// 有一步退不回去時，再按一次就略過，更早的才輪得到
    #[test]
    fn stuck_undo_can_be_skipped() {
        let t = Tmp::new("undo_stuck");
        let (a, inside) = (t.file("a", "別人的"), t.file("d/a", "我的"));
        let empty = t.dir("early");
        let mut o = quiet_ops();
        o.undo = vec![vec![Step::Folder(empty.clone())], vec![Step::Moved { from: a, to: inside.clone() }]];
        // 連按兩下時，第二下不算同意略過
        o.undo();
        o.undo();
        failed(&mut o);
        assert_eq!(o.undo.len(), 2);
        o.undo();
        failed(&mut o);
        assert_eq!((o.undo.len(), read(&inside)), (1, "我的".into()));
        o.undo();
        done(&mut o);
        assert!(!exists(&empty) && !o.can_undo());
    }

    /// 搬進新資料夾的檔案放不回去時，不能連同資料夾一起丟掉
    #[test]
    fn undo_keeps_what_cannot_go_back() {
        let t = Tmp::new("undo_kept");
        let env = Env { hwnd: 0, quiet: true };
        let (d, a) = (t.dir("d"), t.file("a", "別人的"));
        let inside = t.file("d/a", "我的");
        let rec = || vec![Step::Folder(d.clone()), Step::Moved { from: a.clone(), to: inside.clone() }];
        let out = sta(|| invert_job(env, OpKind::Undo, rec()));
        assert!(matches!(&out.event, OpEvent::Failed { message, .. } if message.contains("原位置已有")));
        assert_eq!((read(&a), read(&inside)), ("別人的".into(), "我的".into()));
        // 全部留著，空出位置後能再試
        assert!(out.steps.is_empty());
        assert!(matches!(&out.leftover[..], [Step::Folder(_), Step::Moved { .. }]), "{}", out.leftover.len());
        // 後來放進去的東西也不能跟著不見
        let out = sta(|| invert_job(env, OpKind::Undo, vec![Step::Folder(d.clone())]));
        assert!(matches!(out.event, OpEvent::Failed { .. }) && exists(&inside));
        // 空的就移除，重做會再建立
        fs::remove_file(&inside).unwrap();
        let out = sta(|| invert_job(env, OpKind::Undo, vec![Step::Folder(d.clone())]));
        assert!(matches!(out.event, OpEvent::Done { .. }) && !exists(&d));
        let out = sta(|| invert_job(env, OpKind::Redo, out.steps));
        assert!(matches!((&out.event, &out.steps[..]), (OpEvent::Done { .. }, [Step::Folder(_)])) && d.is_dir());
    }

    #[test]
    fn batches_stop_where_a_link_could_appear() {
        use crate::script::Step as P;
        let t = Tmp::new("plan_batch");
        let f = |n: &str| t.0.join(n);
        for n in ["a", "b"] {
            fs::write(f(n), "").unwrap();
        }
        for n in ["dir", "dir2"] {
            fs::create_dir(f(n)).unwrap();
            fs::write(f(n).join("x"), "").unwrap();
        }
        let sizes = |v: Vec<P>| {
            let mut it = v.into_iter().peekable();
            std::iter::from_fn(|| Some(next_batch(&mut it).len()).filter(|n| *n > 0)).collect::<Vec<_>>()
        };
        let ren = |p: PathBuf, n: &str| P::Rename(p, n.into());
        assert_eq!(sizes(vec![ren(f("a"), "b"), ren(f("b"), "a")]), [2]);
        assert_eq!(sizes(vec![ren(f("a"), "c"), P::Recycle(f("b"))]), [1, 1]);
        // 還不存在的，和換成別的資料夾的
        assert_eq!(sizes(vec![ren(f("dir"), "dir3"), ren(f("dir3").join("x"), "y")]), [1, 1]);
        assert_eq!(sizes(vec![ren(f("dir2"), "dir3"), ren(f("dir"), "dir2"), ren(f("DIR2").join("x"), "y")]), [2, 1]);
        // 同一個資料夾的其他寫法
        for other in ["dir2.", "dir2 ", "dir2. .", "DIR2~1", r".\dir2"] {
            let p = f(other).join("x");
            assert_eq!(sizes(vec![ren(f("dir2"), "dir3"), ren(f("dir"), "dir2"), ren(p.clone(), "y")]), [2, 1], "{other}");
            assert_eq!(sizes(vec![P::MoveTo(f("dir"), f("new")), P::MoveTo(p, f("new"))]), [1, 1], "{other}");
        }
        // 目的地會和共同的上層合併
        let v = ["x", "x"].map(|n| P::CopyTo(f("dir").join(n), f("a")));
        assert_eq!(sizes(v.to_vec()), [2]);
        fs::create_dir(f("dir").join("dir")).unwrap();
        let v = ["dir", "x"].map(|n| P::CopyTo(f("dir").join(n), t.0.clone()));
        assert_eq!(sizes(v.to_vec()), [1, 1]);
        assert_eq!(sizes(vec![ren(f("a"), "q~1"), ren(f("b"), "c")]), [1, 1]);
    }

    /// 舊檔進不了資源回收筒時，不能動到它，也不能留下暫存檔
    #[test]
    fn replace_needs_the_recycle_bin() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Tmp::new("replace_fail");
        let (p, other) = (t.0.join("a"), t.0.join("none"));
        fs::write(&p, "舊").unwrap();
        // 不允許別人刪除
        let hold = fs::OpenOptions::new().read(true).share_mode(1).open(&p).unwrap();
        let env = Env { hwnd: 0, quiet: true };
        for items in [vec![(p.clone(), Arc::new(b"new".to_vec()))], vec![(p.clone(), Arc::default()), (other, Arc::default())]] {
            let out = sta(|| replace_job(env, items));
            assert!(matches!(out.event, OpEvent::Failed { .. }) && out.steps.is_empty());
            assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);
        }
        drop(hold);
        assert_eq!(read(&p), "舊");
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn replace_and_undo() {
        let t = Tmp::new("replace");
        let (a, b) = (t.0.join("a"), t.0.join("b"));
        fs::write(&a, "1").unwrap();
        fs::write(&b, "2").unwrap();
        let env = Env { hwnd: 0, quiet: true };
        let all = || (read(&a), read(&b), fs::read_dir(&t.0).unwrap().count());
        let items = [(&a, "x"), (&b, "y"), (&a, "z")].map(|(p, t)| (p.clone(), Arc::new(t.into()))).to_vec();
        let out = sta(|| replace_job(env, items));
        assert_eq!(all(), ("z".into(), "y".into(), 2));
        let back = sta(|| invert_job(env, OpKind::Undo, out.steps));
        assert_eq!(all(), ("1".into(), "2".into(), 2));
        assert!(matches!(back.event, OpEvent::Done { .. }));
        sta(|| invert_job(env, OpKind::Redo, back.steps));
        assert_eq!(all(), ("z".into(), "y".into(), 2));
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn plan_is_one_undo_step() {
        use crate::script::Step as P;
        let t = Tmp::new("plan_undo");
        let mut o = quiet_ops();
        let f = |n: &str| t.0.join(n);
        fs::write(f("a"), "1").unwrap();
        fs::write(f("b"), "2").unwrap();
        let plan = vec![P::NewFolder(f("d")), P::Rename(f("a"), "b".into()), P::Rename(f("b"), "a".into()), P::MoveTo(f("a"), f("d"))];
        o.run_plan(plan, Bounds::of(std::slice::from_ref(&t.0)), |_| {});
        done(&mut o);
        assert_eq!((read(&f("d").join("a")), read(&f("b"))), ("2".into(), "1".into()));
        o.undo();
        done(&mut o);
        assert_eq!((read(&f("a")), read(&f("b")), f("d").exists()), ("1".into(), "2".into(), false));
        assert!(!o.can_undo());
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn rename_many_chain() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = Tmp::new("rename_many");
        let mut o = quiet_ops();
        let f: Vec<PathBuf> = (1..=4).map(|i| t.0.join(format!("{i}.bin"))).collect();
        (0..3).for_each(|i| fs::write(&f[i], format!("{i}")).unwrap());
        let state = || {
            let mut v: Vec<String> =
                fs::read_dir(&t.0).unwrap().map(|e| e.unwrap().path()).map(|p| format!("{}={}", file_name(&p), read(&p))).collect();
            v.sort();
            v.join(" ")
        };
        let (before, after) = ("1.bin=0 2.bin=1 3.bin=2", "2.bin=0 3.bin=1 4.bin=2");
        let plan = || (0..3).map(|i| (f[i].clone(), format!("{}.bin", i + 2))).collect::<Vec<_>>();
        // 順著回報的步驟走，每個檔案最後都要在正確的位置
        let follow = |o: &mut T, mut at: Vec<PathBuf>| {
            for (from, to) in o.0.take_moved() {
                at.iter_mut().filter(|p| **p == from).for_each(|p| *p = to.clone());
            }
            at
        };
        o.rename_many(plan());
        done(&mut o);
        assert_eq!(state(), after);
        assert_eq!(follow(&mut o, f[..3].to_vec()), f[1..]);
        o.undo();
        done(&mut o);
        assert_eq!(state(), before);
        assert_eq!(follow(&mut o, f[1..].to_vec()), f[..3]);
        o.redo();
        done(&mut o);
        assert_eq!(state(), after);
        assert_eq!(follow(&mut o, f[..3].to_vec()), f[1..]);
        o.undo();
        done(&mut o);
        o.0.take_moved();
        // 其中一個正在使用：不可以只做一半，也不可以留下暫時的名稱
        for i in 0..3 {
            let lock = fs::OpenOptions::new().read(true).share_mode(1).open(&f[i]).unwrap();
            o.rename_many(plan());
            failed(&mut o);
            drop(lock);
            assert_eq!(state(), before, "{i}");
            assert_eq!(follow(&mut o, f[..3].to_vec()), f[..3]);
        }
        // 互換
        o.rename_many(vec![(f[0].clone(), "2.bin".into()), (f[1].clone(), "1.bin".into())]);
        done(&mut o);
        assert_eq!(state(), "1.bin=1 2.bin=0 3.bin=2");
        o.undo();
        done(&mut o);
        assert_eq!(state(), before);
        o.rename_many(vec![(f[0].clone(), "3.bin".into())]);
        failed(&mut o);
        o.rename_many(vec![(f[0].clone(), "a.bin".into()), (f[1].clone(), "A.BIN".into())]);
        failed(&mut o);
        assert_eq!(state(), before);
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn rename_undo() {
        let t = Tmp::new("rename");
        let mut o = quiet_ops();
        let a = t.file("a.txt", "1");
        o.rename(a.clone(), "新名稱.md".into());
        let b = t.0.join("新名稱.md");
        assert_eq!(done(&mut o), vec![b.clone()]);
        // 只改大小寫
        o.rename(b.clone(), "新名稱.MD".into());
        done(&mut o);
        assert_eq!(file_name(&fs::read_dir(&t.0).unwrap().next().unwrap().unwrap().path()), "新名稱.MD");
        o.undo();
        o.undo();
        done(&mut o);
        assert_eq!(done(&mut o), vec![a.clone()]);
        assert_eq!(read(&a), "1");
        // 撞名不可覆蓋
        let c = t.file("c.txt", "3");
        o.rename(a.clone(), "c.txt".into());
        failed(&mut o);
        assert_eq!((read(&a), read(&c)), ("1".into(), "3".into()));
        o.rename(a.clone(), r"..\x.txt".into());
        failed(&mut o);
        let l = t.file("連結.lnk", "");
        o.rename(l, "改名.lnk".into());
        assert_eq!(done(&mut o), vec![t.0.join("改名.lnk")]);
        assert!(exists(&t.0.join("改名.lnk")));
        let d = t.dir("夾");
        o.rename(d, "夾2".into());
        assert_eq!(done(&mut o), vec![t.0.join("夾2")]);
        fs::remove_dir(t.0.join("夾2")).unwrap();
        o.undo();
        assert!(failed(&mut o).contains("找不到"));
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn new_items() {
        let t = Tmp::new("new");
        let mut o = quiet_ops();
        // 並行也不會撞名
        o.new_folder(t.0.clone());
        o.new_folder(t.0.clone());
        o.new_text_file(t.0.clone());
        for _ in 0..3 {
            assert_eq!(done(&mut o).len(), 1);
        }
        for n in ["新增資料夾", "新增資料夾 (2)", "新增 文字文件.txt"] {
            assert!(exists(&t.0.join(n)), "{n}");
        }
        for _ in 0..3 {
            o.undo();
        }
        for _ in 0..3 {
            done(&mut o);
        }
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 0);
        purge(&o.redo);
        o.new_folder(t.0.join("不存在"));
        failed(&mut o);
    }

    #[test]
    #[ignore = "真的操作檔案，Windows 會記進「最近使用」並影響快速存取"]
    fn delete_undo_redo() {
        let t = Tmp::new("delete");
        let mut o = quiet_ops();
        let a = t.file("刪除.txt", "內容");
        let d = t.file("資料夾/子/b.txt", "b");
        let dir = t.0.join("資料夾");
        o.delete(vec![a.clone(), dir.clone()], false);
        done(&mut o);
        assert!(!exists(&a) && !exists(&dir));
        assert_eq!(o.undo[0].len(), 2, "{:?}", o.undo);
        // 沒有確切位置時，改用原路徑尋找
        let mut rec = o.undo[0].clone();
        for s in &mut rec {
            if let Step::Binned { bin, .. } = s {
                *bin = None;
            }
        }
        sta(|| {
            let idx = BinIndex::load(&rec).unwrap();
            assert!(idx.find(&a, None).is_some() && idx.find(&dir, None).is_some());
        });
        // 原位置被占用 → 不覆蓋、可再試
        fs::write(&a, "別人的").unwrap();
        o.undo();
        failed(&mut o);
        assert_eq!(read(&a), "別人的");
        assert!(exists(&d));
        fs::remove_file(&a).unwrap();
        o.undo();
        assert_eq!(done(&mut o), vec![a.clone()]);
        assert_eq!(read(&a), "內容");
        o.redo();
        done(&mut o);
        assert!(!exists(&a));
        // 已從回收筒清掉
        let recs = o.undo.clone();
        purge(&recs);
        o.undo();
        assert!(failed(&mut o).contains("資源回收筒"));
        // 清掉 redo 裡剩下的資料夾
        o.redo();
        done(&mut o);
        purge(&o.undo);
        o.delete(vec![t.0.join("沒有這個")], false);
        failed(&mut o);
    }

    #[test]
    fn compress_extract() {
        let t = Tmp::new("zip");
        let mut o = quiet_ops();
        for name in ["專案 資料", "表情😀简体"] {
            let d = t.dir(name);
            t.file(&format!("{name}/中文 檔.txt"), "內容");
            t.dir(&format!("{name}/空的"));
            t.file(&format!("{name}/@at.txt"), "at");
            let big = vec![b'z'; 3_000_000];
            fs::write(d.join("子大檔.bin"), &big).unwrap();
            o.compress(vec![d.clone()]);
            let z = done(&mut o);
            assert_eq!(z, vec![t.0.join(format!("{name}.zip"))]);
            assert!(fs::metadata(&z[0]).unwrap().len() < 100_000);
            let raw = fs::read(&z[0]).unwrap();
            let want = format!("{name}/中文 檔.txt");
            assert!(raw.windows(want.len()).any(|w| w == want.as_bytes()), "檔名不是 UTF-8");
            o.compress(vec![d.clone()]);
            assert_eq!(done(&mut o), vec![t.0.join(format!("{name} (2).zip"))]);
            o.extract(z[0].clone());
            let x = done(&mut o);
            assert_eq!(x, vec![t.0.join(format!("{name} (2)"))]);
            let inner = x[0].join(name);
            assert_eq!(read(&inner.join("中文 檔.txt")), "內容");
            assert_eq!(read(&inner.join("@at.txt")), "at");
            assert!(inner.join("空的").is_dir());
            assert_eq!(fs::read(inner.join("子大檔.bin")).unwrap(), big);
            assert_eq!(file_name(&x[0]), format!("{name} (2)"));
        }
        // 多選、特殊檔名、不同資料夾
        let (a, b) = (t.file("m/-C x.txt", "1"), t.file("m/@y.txt", "2"));
        o.compress(vec![a.clone(), b.clone()]);
        assert_eq!(done(&mut o), vec![t.0.join("m/-C x.zip")]);
        let c = t.file("m/n/c.txt", "3");
        o.compress(vec![c, a]);
        assert_eq!(done(&mut o), vec![t.0.join("m/c.zip")]);
        o.extract(t.0.join("m/c.zip"));
        let x = done(&mut o);
        assert_eq!((read(&x[0].join("c.txt")), read(&x[0].join("-C x.txt"))), ("3".into(), "1".into()));
        assert_eq!(leftovers(&t.0), 0);
    }

    fn leftovers(d: &Path) -> usize {
        fs::read_dir(d).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count()
    }

    fn zip_store(entries: &[(&str, &str)]) -> Vec<u8> {
        // 最小的未壓縮 zip，用來做出 tar.exe 不肯產生的惡意路徑
        fn crc(b: &[u8]) -> u32 {
            !b.iter().fold(!0u32, |c, &x| {
                (0..8).fold(c ^ x as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 })
            })
        }
        let (mut out, mut cd) = (vec![], vec![]);
        for (n, d) in entries {
            let off = out.len() as u32;
            let mut h = vec![];
            for v in [20u16, 0x800, 0, 0, 0x21] {
                h.extend(v.to_le_bytes());
            }
            for v in [crc(d.as_bytes()), d.len() as u32, d.len() as u32] {
                h.extend(v.to_le_bytes());
            }
            h.extend((n.len() as u16).to_le_bytes());
            h.extend([0, 0]);
            out.extend(b"PK\x03\x04");
            out.extend(&h);
            out.extend(n.as_bytes());
            out.extend(d.as_bytes());
            cd.extend(b"PK\x01\x02\x14\x00");
            cd.extend(&h);
            cd.extend([0u8; 10]);
            cd.extend(off.to_le_bytes());
            cd.extend(n.as_bytes());
        }
        let (off, n) = (out.len() as u32, entries.len() as u16);
        out.extend(&cd);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(off.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn extract_hostile_and_formats() {
        let t = Tmp::new("hostile");
        let mut o = quiet_ops();
        let z = t.0.join("in/惡意😀.zip");
        fs::create_dir_all(z.parent().unwrap()).unwrap();
        let body = [("ok.txt", "ok"), ("../esc1.txt", "x"), ("..\\esc2.txt", "x"), ("a/../../esc3.txt", "x")];
        fs::write(&z, zip_store(&body)).unwrap();
        o.extract(z.clone());
        let m = failed(&mut o);
        assert!(m.starts_with("部分項目無法解壓縮"), "{m}");
        assert_eq!(read(&t.0.join("in/惡意😀/ok.txt")), "ok");
        assert_eq!(fs::read_dir(t.0.join("in")).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 1);

        // 純 .gz、.tar.gz、.7z、壞檔
        // 命令列傳不了字碼頁以外的檔名，不是中文的 Windows 改用英文檔名
        let name = if archive::to_acp("甲.txt").is_some() { "甲.txt" } else { "a.txt" };
        t.file(&format!("f/{name}"), "甲");
        let tar = |args: &[&str]| {
            let ok = std::process::Command::new(r"C:\Windows\System32\tar.exe").args(args).current_dir(t.0.join("f")).status();
            assert!(ok.unwrap().success());
        };
        tar(&["-czf", "../t.tar.gz", name]);
        tar(&["-caf", "../s.7z", name]);
        for (f, d) in [("t.tar.gz", "t"), ("s.7z", "s")] {
            o.extract(t.0.join(f));
            assert_eq!(done(&mut o), vec![t.0.join(d)]);
            assert_eq!(read(&t.0.join(d).join(name)), "甲", "{f}");
        }
        // gzip 的「未壓縮」區塊
        let mut gz = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0, 0xfd, 0xff];
        gz.extend(b"hi");
        gz.extend([0xac, 0x2a, 0x93, 0xd8, 2, 0, 0, 0]);
        fs::write(t.0.join("記錄.log.gz"), gz).unwrap();
        o.extract(t.0.join("記錄.log.gz"));
        assert_eq!(done(&mut o), vec![t.0.join("記錄.log")]);
        assert_eq!(read(&t.0.join("記錄.log/記錄.log")), "hi");
        let bad = t.file("壞.zip", "not a zip");
        fs::write(t.0.join("壞.zip:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        o.extract(bad);
        assert!(failed(&mut o).contains("不是支援的壓縮格式"));
        assert!(!exists(&t.0.join("壞")));
        assert_eq!(leftovers(&t.0), 0);

        // 網路標記要傳給解出來的檔案
        fs::write(t.0.join("s.7z:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        o.extract(t.0.join("s.7z"));
        let x = done(&mut o);
        let mut zone = x[0].join(name).into_os_string();
        zone.push(":Zone.Identifier");
        assert!(read(Path::new(&zone)).contains("ZoneId=3"));
    }

    #[test]
    fn shell_objects() {
        let t = Tmp::new("shell");
        let (a, b) = (t.file("甲.txt", "1"), t.file("子/乙.txt", "2"));
        sta(|| {
            // 別的程式多半只看 CF_HDROP；不同資料夾的項目也要有
            let data = data_object(&[a.clone(), b.clone()]).unwrap();
            assert_eq!(super::super::drop::files(&data), [a.clone(), b.clone()]);
            assert!(data_object(&[t.0.join("沒有")]).is_err());
            let has = |items: &[PathBuf], v: &str| {
                let (cm, menu) = shell_menu(0, Some(&t.0), items).unwrap();
                let n = unsafe { GetMenuItemCount(Some(menu.0)) };
                assert!(n > 2, "{n}");
                (0..n).any(|i| {
                    let id = unsafe { GetMenuItemID(menu.0, i) };
                    (FIRST_ID..=LAST_ID).contains(&id) && verb(&cm, id - FIRST_ID).is_some_and(|x| x == v)
                })
            };
            assert!(has(&[a.clone()], "rename") && has(&[a.clone()], "properties"));
            assert!(has(&[a.clone(), b.clone()], "copy"));
            assert!(has(&[], "properties"));
        });
    }

    // ── 以下會短暫顯示真正的系統視窗，只在需要時手動執行（--ignored）──

    /// 一般模式（有系統介面）下，可復原的操作不應跳出任何詢問
    #[test]
    #[ignore = "失敗時會跳出系統對話框"]
    fn ui_mode_does_not_prompt() {
        let t = Tmp::new("uimode");
        let mut o = quiet_ops();
        o.env.quiet = false;
        let a = t.file("a.txt", "1");
        t.file("d/b.txt", "2");
        o.delete(vec![a.clone(), t.0.join("d")], false);
        done(&mut o);
        o.undo();
        done(&mut o);
        o.copy(vec![a.clone()], t.0.join("d"));
        done(&mut o);
        o.undo();
        done(&mut o);
        // 新操作會清掉重做紀錄，要先清理
        purge(&o.redo);
        o.rename(a.clone(), "z.txt".into());
        done(&mut o);
        o.undo();
        done(&mut o);
        assert!(exists(&a) && !exists(&t.0.join("d/a.txt")));
    }

    /// 螢幕外的測試視窗
    fn test_window() -> MenuOwner {
        let w = MenuOwner::new(0).unwrap();
        unsafe {
            SetWindowPos(w.0, None, -5000, 0, 300, 200, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW).unwrap();
        }
        w
    }

    fn own_window(class: PCWSTR, title: &str) -> Option<HWND> {
        unsafe {
            let mut h = None;
            while let Ok(w) = FindWindowExW(None, h, class, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(w, Some(&mut pid));
                let mut buf = [0u16; 256];
                let n = GetWindowTextW(w, &mut buf) as usize;
                if pid == std::process::id()
                    && IsWindowVisible(w).as_bool()
                    && String::from_utf16_lossy(&buf[..n]).contains(title)
                {
                    return Some(w);
                }
                h = Some(w);
            }
            None
        }
    }

    fn wait_window(class: PCWSTR, title: &str) -> HWND {
        let t = Instant::now();
        loop {
            if let Some(h) = own_window(class, title) {
                return h;
            }
            assert!(t.elapsed() < Duration::from_secs(15), "視窗沒有出現");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 只擷取指定視窗本身的內容
    fn shot(h: HWND, file: &str) {
        use windows::Win32::Graphics::Gdi::*;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn PrintWindow(h: HWND, dc: HDC, flags: u32) -> i32;
        }
        unsafe {
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).unwrap();
            let (w, hh) = (r.right - r.left, r.bottom - r.top);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, w, hh);
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            PrintWindow(h, dc, 2);
            SelectObject(dc, old);
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -hh,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let mut px = vec![0u8; (w * hh * 4) as usize];
            GetDIBits(dc, bmp, 0, hh as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2);
                p[3] = 255;
            }
            _ = DeleteObject(HGDIOBJ(bmp.0));
            _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join(file);
            let mut e = png::Encoder::new(fs::File::create(out).unwrap(), w as u32, hh as u32);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header().unwrap().write_image_data(&px).unwrap();
        }
    }

    #[test]
    #[ignore = "會短暫顯示內容視窗"]
    fn properties_windows() {
        let t = Tmp::new("props");
        let (a, b) = (t.file("內容測試甲.txt", "1"), t.file("內容測試乙.txt", "2"));
        for paths in [vec![a.clone()], vec![a, b]] {
            let n = paths.len();
            let th = std::thread::spawn(move || sta(|| show_properties(0, &paths).is_ok()));
            let h = wait_window(w!("#32770"), "內容測試");
            std::thread::sleep(Duration::from_millis(500));
            shot(h, &format!("ops_props{n}.png"));
            assert!(!th.is_finished(), "視窗還開著，執行緒不可結束");
            unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
            assert!(th.join().unwrap());
        }
    }

    #[test]
    #[ignore = "會短暫顯示右鍵選單"]
    fn native_menu() {
        let t = Tmp::new("menu");
        let a = t.file("甲.txt", "1");
        let win = test_window();
        let h = win.0.0 as isize;
        // 由下往上數到「重新命名」要按幾次（分隔線沒有文字，會被跳過）
        let ups = sta(|| {
            let (cm, menu) = shell_menu(h, None, &[a.clone()]).unwrap();
            let n = unsafe { GetMenuItemCount(Some(menu.0)) };
            let text = |i: i32| unsafe { GetMenuStringW(menu.0, i as u32, None, MF_BYPOSITION) };
            let ids: Vec<u32> =
                (0..n).rev().filter(|&i| text(i) > 0).map(|i| unsafe { GetMenuItemID(menu.0, i) }).collect();
            let name = |i: u32| (i <= LAST_ID).then(|| verb(&cm, i - FIRST_ID)).flatten();
            ids.iter().position(|&i| name(i).as_deref() == Some("rename")).unwrap() + 1
        });
        for (keys, items, want, file) in [
            (None, vec![a.clone()], NativeMenuResult::None, "ops_menu1.png"),
            (None, vec![], NativeMenuResult::None, "ops_menu2.png"),
            (Some(ups), vec![a.clone()], NativeMenuResult::Rename, "ops_menu3.png"),
        ] {
            let th = std::thread::spawn(move || {
                let m = wait_window(w!("#32768"), "");
                std::thread::sleep(Duration::from_millis(400));
                unsafe {
                    let post = |k: usize| {
                        let owner = own_owner();
                        PostMessageW(Some(owner), WM_KEYDOWN, WPARAM(k), LPARAM(1)).unwrap();
                    };
                    for _ in 0..keys.unwrap_or(0) {
                        post(0x26);
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    shot(m, file);
                    post(if keys.is_some() { 0x0D } else { 0x1B });
                }
            });
            let r = sta(|| track_menu(h, Some(&t.0), &items, Some(POINT { x: 40, y: 40 })).unwrap());
            th.join().unwrap();
            assert_eq!(r, want);
        }
    }
    /// 選單開啟期間的隱藏 owner（測試視窗本身看得見，藉此區分）
    fn own_owner() -> HWND {
        unsafe {
            let mut h = None;
            loop {
                let w = FindWindowExW(None, h, w!("RustExplorerMenuOwner"), None).unwrap();
                if !IsWindowVisible(w).as_bool() {
                    return w;
                }
                h = Some(w);
            }
        }
    }

    #[test]
    #[ignore = "會短暫顯示分享介面"]
    fn share_ui() {
        let t = Tmp::new("share");
        let a = t.file("分享測試.txt", "1");
        let win = test_window();
        unsafe {
            SetWindowLongPtrW(win.0, GWL_EXSTYLE, 0);
            SetWindowLongPtrW(win.0, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as isize);
            SetWindowPos(win.0, None, 100, 100, 300, 200, SWP_NOZORDER | SWP_FRAMECHANGED).unwrap();
            eprintln!("fg {:?}", SetForegroundWindow(win.0));
        }
        pump(200);
        let r = sta(|| {
            let r = modern_share(win.0.0 as isize, &[a]);
            let end = Instant::now() + Duration::from_secs(2);
            while Instant::now() < end {
                pump(50);
            }
            eprintln!("前景視窗 = {}", foreground());
            r
        });
        r.unwrap();
    }
    fn foreground() -> String {
        let mut b = [0u16; 128];
        let n = unsafe { GetClassNameW(GetForegroundWindow(), &mut b) } as usize;
        String::from_utf16_lossy(&b[..n])
    }
}
