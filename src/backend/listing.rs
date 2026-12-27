//! 列目錄、搜尋、排序／分組／篩選、格式化、資料夾監看。

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::Context;
use notify::Watcher as _;
use windows::Win32::Foundation::{FILETIME, HANDLE, LPARAM, SYSTEMTIME};
use windows::Win32::Globalization::{LCMAP_SORTKEY, LCMapStringEx, SORT_DIGITSASNUMBERS};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW};
use windows::core::{HRESULT, HSTRING, PCWSTR};

use super::{places, zipfs};
use crate::model::{Entry, EntryKind, FileCategory, Group, Location, SortKey};

pub enum LoadMsg {
    Batch(Vec<Entry>),
    Done,
    Error(String),
}

/// 背景載入工作；丟掉就會取消。
pub struct Loader {
    rx: Receiver<LoadMsg>,
    cancel: Arc<AtomicBool>,
}

impl Loader {
    pub fn poll(&self) -> Vec<LoadMsg> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// 鎖中毒時資料仍然可用（都是快取），不要讓整個程式跟著 panic。
pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ───────────── 分批送出 ─────────────

const FIRST_BATCH: Duration = Duration::from_millis(12);
const NEXT_BATCH: Duration = Duration::from_millis(50);
const SEARCH_LIMIT: usize = 10_000;
/// 網路探索最久等多久
const NETWORK_TIMEOUT: Duration = Duration::from_secs(12);

/// 累積項目並定時送出：第一批要快，之後以時間為準，避免 UI 每一小批都重新排序。
struct Batcher {
    tx: Sender<LoadMsg>,
    ctx: Context,
    cancel: Arc<AtomicBool>,
    buf: Vec<Entry>,
    due: Instant,
}

impl Batcher {
    fn new(tx: &Sender<LoadMsg>, ctx: &Context, cancel: &Arc<AtomicBool>) -> Self {
        Batcher {
            tx: tx.clone(),
            ctx: ctx.clone(),
            cancel: cancel.clone(),
            buf: Vec::new(),
            due: Instant::now() + FIRST_BATCH,
        }
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn push(&mut self, e: Entry) {
        self.buf.push(e);
        self.tick();
    }
    fn tick(&mut self) {
        if Instant::now() >= self.due {
            self.flush();
        }
    }
    fn flush(&mut self) {
        self.due = Instant::now() + NEXT_BATCH;
        if !self.buf.is_empty() && !self.cancelled() {
            let _ = self.tx.send(LoadMsg::Batch(std::mem::take(&mut self.buf)));
            self.ctx.request_repaint();
        }
    }
}

fn spawn_loader(ctx: &Context, work: impl FnOnce(&mut Batcher) -> Result<(), String> + Send + 'static) -> Loader {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let mut out = Batcher::new(&tx, ctx, &cancel);
    std::thread::spawn(move || {
        let _com = places::Com::new();
        let result = work(&mut out);
        out.flush();
        if let Err(e) = result {
            let _ = out.tx.send(LoadMsg::Error(e));
        }
        let _ = out.tx.send(LoadMsg::Done);
        out.ctx.request_repaint();
    });
    Loader { rx, cancel }
}

pub fn list(loc: &Location, ctx: &Context) -> Loader {
    let loc = loc.clone();
    spawn_loader(ctx, move |out| match loc {
        Location::Path(p) if places::wsl_missing(&p) => Err(tr!("這台電腦沒有安裝 Windows 子系統 Linux 版。").into()),
        Location::Path(p) if is_server_root(&p) => list_shell(places::ShellRoot::Server(p), out),
        Location::Path(p) => list_dir(&p, out),
        Location::Zip { file, inner } => zipfs::list(&file, &inner, |e| {
            out.push(e);
            !out.cancelled()
        }),
        Location::Gallery => list_gallery(out),
        Location::Network => list_shell(places::ShellRoot::Network, out),
        Location::Home | Location::ThisPc => Ok(()),
    })
}

fn list_dir(dir: &Path, out: &mut Batcher) -> Result<(), String> {
    let local = !places::is_remote(dir);
    places::prime_names(dir);
    each_file(dir, |fd| {
        out.push(entry_from(dir, fd, local));
        !out.cancelled()
    })
    .map_err(|e| friendly_error(&e, dir))
}

fn list_gallery(out: &mut Batcher) -> Result<(), String> {
    let Some(root) = places::known_folder(places::Known::Pictures) else { return Ok(()) };
    let mut queue = VecDeque::from([root.clone()]);
    while let Some(dir) = queue.pop_front() {
        let r = each_file(&dir, |fd| {
            if fd.dwFileAttributes & FILE_ATTRIBUTE_HIDDEN.0 == 0 {
                if is_dir(fd) {
                    if !is_link(fd) {
                        queue.push_back(dir.join(file_name(fd)));
                    }
                } else {
                    let ext = lower_ext(&file_name(fd));
                    if matches!(category_of_ext(&ext), FileCategory::Image | FileCategory::Video) {
                        out.push(entry_from(&dir, fd, false));
                    }
                }
            }
            out.tick();
            !out.cancelled()
        });
        if out.cancelled() {
            break;
        }
        // 個別子資料夾打不開就略過，只有根目錄的錯誤才需要告訴使用者
        if let Err(e) = r
            && dir == root
        {
            return Err(friendly_error(&e, &root));
        }
    }
    Ok(())
}

/// 網路位置只能透過 Shell 列舉，可能卡很久；放在另一條執行緒，逾時就用目前收到的。
fn list_shell(root: places::ShellRoot, out: &mut Batcher) -> Result<(), String> {
    let rx = places::enum_shell(root, out.cancel.clone());
    let end = Instant::now() + NETWORK_TIMEOUT;
    while !out.cancelled() && Instant::now() < end {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(e)) => out.push(e),
            Ok(Err(msg)) => return Err(msg),
            Err(RecvTimeoutError::Timeout) => out.tick(),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

// ───────────── FindFirstFile 列舉 ─────────────

struct FindGuard(HANDLE);
impl Drop for FindGuard {
    fn drop(&mut self) {
        let _ = unsafe { FindClose(self.0) };
    }
}

pub(super) fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// 加上 `\\?\` 前綴，才能處理超過 260 字元的路徑。
fn extended(dir: &Path) -> OsString {
    let odd = dir.as_os_str().encode_wide().any(|c| c == u16::from(b'/'))
        || dir.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    let abs = if odd || !dir.is_absolute() { std::path::absolute(dir).unwrap_or_else(|_| dir.into()) } else { dir.into() };
    let w: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let is = |i: usize, c: u8| w.get(i) == Some(&u16::from(c));
    if is(0, b'\\') && is(1, b'\\') {
        if is(2, b'?') || is(2, b'.') {
            return abs.into_os_string();
        }
        let mut s = OsString::from(r"\\?\UNC\");
        s.push(OsString::from_wide(&w[2..]));
        return s;
    }
    let mut s = OsString::from(r"\\?\");
    s.push(abs);
    s
}

fn find(pattern: &std::ffi::OsStr, fd: &mut WIN32_FIND_DATAW) -> windows::core::Result<FindGuard> {
    let w = wide(pattern);
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(w.as_ptr()),
            FindExInfoBasic,
            (fd as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )?
    };
    Ok(FindGuard(h))
}

const ERROR_FILE_NOT_FOUND: HRESULT = HRESULT(0x8007_0002_u32 as i32);
const ERROR_NO_MORE_FILES: HRESULT = HRESULT(0x8007_0012_u32 as i32);

/// 逐一列舉資料夾（不含 `.` 與 `..`）；`f` 回傳 false 就提早停止。不需要對每個檔案另外 stat。
pub(super) fn each_file(dir: &Path, mut f: impl FnMut(&WIN32_FIND_DATAW) -> bool) -> windows::core::Result<()> {
    if places::wsl_missing(dir) {
        return Err(ERROR_FILE_NOT_FOUND.into());
    }
    let mut pattern = extended(dir);
    let ends = pattern.encode_wide().last() == Some(u16::from(b'\\'));
    pattern.push(if ends { "*" } else { r"\*" });
    let mut fd = WIN32_FIND_DATAW::default();
    let h = match find(&pattern, &mut fd) {
        Ok(h) => h,
        // 空的磁碟根目錄沒有 `.`，會回報找不到檔案
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND => return Ok(()),
        Err(e) => return Err(e),
    };
    loop {
        let dot = u16::from(b'.');
        let dots = fd.cFileName[0] == dot && (fd.cFileName[1] == 0 || (fd.cFileName[1] == dot && fd.cFileName[2] == 0));
        if !dots && !f(&fd) {
            return Ok(());
        }
        if let Err(e) = unsafe { FindNextFileW(h.0, &mut fd) } {
            return if e.code() == ERROR_NO_MORE_FILES { Ok(()) } else { Err(e) };
        }
    }
}

pub(super) fn file_name(fd: &WIN32_FIND_DATAW) -> OsString {
    let n = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
    OsString::from_wide(&fd.cFileName[..n])
}
pub(super) fn is_dir(fd: &WIN32_FIND_DATAW) -> bool {
    fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0
}
pub(super) fn is_hidden(fd: &WIN32_FIND_DATAW) -> bool {
    fd.dwFileAttributes & FILE_ATTRIBUTE_HIDDEN.0 != 0
}
/// 符號連結或 junction（name surrogate 位元）；OneDrive 的雲端 reparse point 不算。
fn is_link(fd: &WIN32_FIND_DATAW) -> bool {
    fd.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 && fd.dwReserved0 & 0x2000_0000 != 0
}
/// desktop.ini 只在唯讀或系統屬性的資料夾上生效
pub(super) fn may_be_localized(fd: &WIN32_FIND_DATAW) -> bool {
    is_dir(fd) && fd.dwFileAttributes & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0
}

/// 取得磁碟上真正的檔名（大小寫、8.3 短檔名展開）。
pub(super) fn real_name(p: &Path) -> Option<OsString> {
    let mut fd = WIN32_FIND_DATAW::default();
    find(&extended(p), &mut fd).ok()?;
    Some(file_name(&fd))
}

fn entry_from(dir: &Path, fd: &WIN32_FIND_DATAW, localize: bool) -> Entry {
    let file = file_name(fd);
    let path = dir.join(&file);
    let folder = is_dir(fd);
    let localized = if localize && may_be_localized(fd) { places::localized_folder(&path) } else { None };
    Entry {
        name: localized.unwrap_or_else(|| file.to_string_lossy().into_owned()),
        kind: if folder { EntryKind::Folder } else { EntryKind::File },
        size: (!folder).then_some(u64::from(fd.nFileSizeHigh) << 32 | u64::from(fd.nFileSizeLow)),
        modified: system_time(fd.ftLastWriteTime),
        created: system_time(fd.ftCreationTime),
        type_name: if folder { type_name("", true) } else { type_name(&lower_ext(&file), false) },
        hidden: is_hidden(fd),
        drive: None,
        path,
    }
}

pub(super) fn lower_ext(name: &std::ffi::OsStr) -> String {
    // 與 Shell 一致：「.gitignore」的副檔名是 gitignore
    let s = name.to_string_lossy();
    s.rfind('.').map(|i| s[i + 1..].to_lowercase()).unwrap_or_default()
}

/// 類型說明，每個副檔名只問 Shell 一次。
pub(super) fn type_name(ext: &str, folder: bool) -> String {
    static CACHE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
    // 使用者選了別的語言時，Windows 給的說明會夾雜兩種語言
    if folder && crate::i18n::differs() {
        return tr!("檔案資料夾").to_owned();
    }
    // `/` 不可能出現在副檔名裡，拿來當資料夾的鍵
    let key = if folder { "/" } else { ext };
    if let Some(s) = lock(&CACHE).get(key) {
        return s.clone();
    }
    let fallback = || match (folder, ext) {
        (true, _) => tr!("檔案資料夾").to_owned(),
        (_, "") => tr!("檔案").to_owned(),
        _ => trf!("{} 檔案", ext.to_uppercase()),
    };
    // 雜湊之類的超長「副檔名」不會有登錄類型，也不值得快取
    if ext.len() > 24 {
        return fallback();
    }
    let probe = HSTRING::from(if folder { "x".to_owned() } else if ext.is_empty() { "x".into() } else { format!("x.{ext}") });
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(
            &probe,
            if folder { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL },
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME,
        )
    };
    let raw = info.szTypeName;
    let n = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let name = if ok != 0 && n > 0 { String::from_utf16_lossy(&raw[..n]) } else { fallback() };
    lock(&CACHE).insert(key.to_owned(), name.clone());
    name
}

/// `\\server`（沒有共用名稱）
pub(super) fn is_server_root(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\").is_some_and(|r| {
        let r = r.trim_end_matches('\\');
        !r.is_empty() && !r.contains('\\') && !r.starts_with(['?', '.'])
    })
}

pub(super) fn friendly_error(e: &windows::core::Error, p: &Path) -> String {
    let shown = p.display();
    let code = e.code().0 as u32;
    // 只有 FACILITY_WIN32 的低 16 位元才是 Win32 錯誤碼
    match if code >> 16 == 0x8007 { code & 0xFFFF } else { 0 } {
        2 | 3 => trf!("找不到「{}」。它可能已被移動、重新命名或刪除。", shown),
        5 => trf!("您沒有存取「{}」的權限。", shown),
        15 => trf!("找不到磁碟機「{}」。", shown),
        21 | 1112 => trf!("「{}」尚未就緒，請插入磁片或媒體。", shown),
        1005 => trf!("「{}」沒有可辨識的檔案系統，可能需要格式化。", shown),
        32 | 33 => trf!("「{}」正由另一個程式使用中。", shown),
        53 | 67 | 1203 | 1222 | 1231 => trf!("找不到網路位置「{}」。請檢查名稱與網路連線。", shown),
        64 | 121 | 1236 => trf!("與「{}」的網路連線已中斷。", shown),
        86 | 1326 => trf!("登入「{}」的使用者名稱或密碼不正確。", shown),
        267 => trf!("「{}」不是資料夾。", shown),
        1920 => trf!("系統無法存取「{}」。", shown),
        // Shell 連不上伺服器時常只給 E_FAIL
        _ if code == 0x8000_4005 && is_server_root(p) => {
            trf!("找不到網路位置「{}」。請檢查名稱與網路連線。", shown)
        }
        _ => trf!("無法開啟「{}」：{}", shown, e.message().trim()),
    }
}

// ───────────── 搜尋 ─────────────

/// 一個搜尋詞：沒有萬用字元是「包含」，有的話比對整個檔名。
enum Term {
    Contains(String),
    Glob(Vec<char>),
}

struct Query(Vec<Term>);

impl Query {
    fn parse(q: &str) -> Self {
        let mut terms = Vec::new();
        // 引號內的空白不分詞
        for (i, part) in q.to_lowercase().split('"').enumerate() {
            let words: Vec<&str> = if i % 2 == 1 { vec![part] } else { part.split_whitespace().collect() };
            for w in words.into_iter().filter(|w| !w.is_empty()) {
                terms.push(if w.contains(['*', '?']) {
                    Term::Glob(w.chars().collect())
                } else {
                    Term::Contains(w.to_owned())
                });
            }
        }
        Query(terms)
    }
    /// 搜尋檔案內容用的字：有萬用字元的搜尋只比對檔名，回傳 None。
    fn words(&self) -> Option<Vec<String>> {
        let mut v = vec![];
        for t in &self.0 {
            match t {
                Term::Contains(s) => v.push(s.clone()),
                Term::Glob(_) => return None,
            }
        }
        (!v.is_empty()).then_some(v)
    }

    fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        self.0.iter().all(|t| match t {
            Term::Contains(s) => name.contains(s.as_str()),
            // DOS 慣例：*.* 等同全部
            Term::Glob(g) => g.as_slice() == ['*', '.', '*'] || glob(g, &name.chars().collect::<Vec<_>>()),
        })
    }
}

/// 迭代式萬用字元比對，最壞 O(n·m)，不會指數爆炸。
fn glob(pat: &[char], text: &[char]) -> bool {
    let (mut p, mut t, mut star, mut mark) = (0, 0, None, 0);
    while t < text.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if p < pat.len() && (pat[p] == '?' || pat[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|&c| c == '*')
}

/// 多執行緒共用的待搜尋資料夾。隱藏資料夾（AppData 等）排到最後，讓有用的結果先出現。
#[derive(Default)]
struct Queue {
    normal: VecDeque<PathBuf>,
    hidden: VecDeque<PathBuf>,
    active: usize,
}

struct Search {
    query: Query,
    queue: Mutex<Queue>,
    wake: Condvar,
    found: AtomicUsize,
    /// 也搜尋檔案內容
    content: Option<Content>,
}

/// 搜尋檔案內容時，一個檔案最多讀這麼多
const CONTENT_MAX: u64 = 4 << 20;
/// 等著讀內容的檔案排到這麼多，掃資料夾的就先等一下，記憶體才不會一直漲
const CONTENT_QUEUE: usize = 20_000;
/// 內容只在雲端，讀取會觸發下載
const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

/// 檔名不符合、但可能是文字檔的，排隊讀內容。和掃資料夾分開，機械硬碟上只用一條讀，磁頭才不會來回跳。
struct Content {
    words: Vec<String>,
    /// 排著的檔案，以及資料夾掃完了沒
    files: Mutex<(VecDeque<Entry>, bool)>,
    wake: Condvar,
    /// 結果已經夠多，不再讀
    full: AtomicBool,
}

impl Content {
    /// 刻意不跳過 node_modules、target 這類資料夾：使用者選擇全部都讀，大專案搜內容本來就比較久。
    fn wants(fd: &WIN32_FIND_DATAW, name: &std::ffi::OsStr) -> bool {
        let size = u64::from(fd.nFileSizeHigh) << 32 | u64::from(fd.nFileSizeLow);
        !is_dir(fd)
            && size > 0
            && fd.dwFileAttributes & CLOUD == 0
            && super::text::is_text_ext(&lower_ext(name), &name.to_string_lossy())
    }

    fn add(&self, e: Entry, out: &Batcher) {
        let mut q = lock(&self.files);
        while q.0.len() >= CONTENT_QUEUE && !out.cancelled() && !self.full.load(Ordering::Relaxed) {
            q = self.wake.wait_timeout(q, Duration::from_millis(30)).unwrap_or_else(PoisonError::into_inner).0;
        }
        if !self.full.load(Ordering::Relaxed) {
            q.0.push_back(e);
        }
        self.wake.notify_all();
    }

    /// 掃完了：讀完排著的就結束
    fn done(&self) {
        lock(&self.files).1 = true;
        self.wake.notify_all();
    }

    fn next(&self, out: &Batcher) -> Option<Entry> {
        let mut q = lock(&self.files);
        loop {
            if out.cancelled() {
                return None;
            }
            if let Some(e) = q.0.pop_front() {
                self.wake.notify_all();
                return Some(e);
            }
            if q.1 {
                return None;
            }
            q = self.wake.wait_timeout(q, Duration::from_millis(30)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// 檔案前 `CONTENT_MAX` 位元組裡有沒有全部的字（不分大小寫）。讀不到或不是文字就當作沒有。
fn file_contains(p: &Path, words: &[String]) -> bool {
    use std::io::Read;
    let Ok(f) = std::fs::File::open(p) else { return false };
    let mut b = Vec::new();
    if f.take(CONTENT_MAX).read_to_end(&mut b).is_err() {
        return false;
    }
    let cut = b.len() as u64 == CONTENT_MAX;
    let Some(t) = super::text::decode_text(&b, cut) else { return false };
    let t = t.to_lowercase();
    words.iter().all(|w| t.contains(w.as_str()))
}

impl Search {
    fn next(&self, out: &mut Batcher) -> Option<(PathBuf, bool)> {
        let mut q = lock(&self.queue);
        loop {
            if out.cancelled() || self.found.load(Ordering::Relaxed) >= SEARCH_LIMIT {
                return None;
            }
            let item = match q.normal.pop_front() {
                Some(p) => Some((p, false)),
                None => q.hidden.pop_front().map(|p| (p, true)),
            };
            if item.is_some() {
                q.active += 1;
                return item;
            }
            if q.active == 0 {
                self.wake.notify_all();
                return None;
            }
            out.tick();
            q = self.wake.wait_timeout(q, Duration::from_millis(30)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn scan(&self, dir: &Path, hidden: bool, out: &mut Batcher) -> windows::core::Result<()> {
        const SUPER: u32 = FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0;
        let mut subs = Vec::new();
        let r = each_file(dir, |fd| {
            let name = file_name(fd);
            if self.query.matches(&name.to_string_lossy()) {
                if self.found.fetch_add(1, Ordering::Relaxed) >= SEARCH_LIMIT {
                    return false;
                }
                out.push(entry_from(dir, fd, false));
            } else if let Some(c) = &self.content
                && Content::wants(fd, &name)
            {
                c.add(entry_from(dir, fd, false), out);
            }
            // 不進入連結以免迴圈；資源回收筒之類的系統資料夾也不搜
            if is_dir(fd) && !is_link(fd) && fd.dwFileAttributes & SUPER != SUPER {
                subs.push((dir.join(&name), hidden || is_hidden(fd)));
            }
            out.tick();
            !out.cancelled()
        });
        let mut q = lock(&self.queue);
        for (p, h) in subs {
            if h { q.hidden.push_back(p) } else { q.normal.push_back(p) }
        }
        r
    }

    fn work(&self, out: &mut Batcher) {
        while let Some((dir, hidden)) = self.next(out) {
            let _ = self.scan(&dir, hidden, out);
            lock(&self.queue).active -= 1;
            self.wake.notify_all();
        }
        out.flush();
    }

    /// 讀排隊的檔案內容，符合的加進結果
    fn read(&self, c: &Content, out: &mut Batcher) {
        while let Some(e) = c.next(out) {
            if self.found.load(Ordering::Relaxed) >= SEARCH_LIMIT {
                break;
            }
            if file_contains(&e.path, &c.words) {
                if self.found.fetch_add(1, Ordering::Relaxed) >= SEARCH_LIMIT {
                    break;
                }
                out.push(e);
            }
            out.tick();
        }
        // 不讓掃資料夾的卡在排滿的佇列上
        c.full.store(true, Ordering::Relaxed);
        c.wake.notify_all();
        out.flush();
    }
}

/// 遞迴搜尋 `root` 底下名稱符合 `query` 的項目。`content`：文字檔的內容有全部的字也算（不搜網路位置和 ZIP）。
pub fn search(root: &Location, query: &str, content: bool, ctx: &Context) -> Loader {
    let (root, query) = (root.clone(), Query::parse(query));
    spawn_loader(ctx, move |out| {
        if query.0.is_empty() {
            return Ok(());
        }
        let roots: Vec<PathBuf> = match root {
            Location::Home => places::known_folder(places::Known::Profile).into_iter().collect(),
            Location::ThisPc => places::fixed_drives(),
            Location::Gallery => places::known_folder(places::Known::Pictures).into_iter().collect(),
            Location::Network => return Ok(()),
            Location::Path(p) if is_server_root(&p) => {
                let rx = places::enum_shell(places::ShellRoot::Server(p), out.cancel.clone());
                let mut v = Vec::new();
                while let Ok(r) = rx.recv_timeout(NETWORK_TIMEOUT) {
                    v.push(r?.path);
                }
                v
            }
            Location::Path(p) => vec![p],
            Location::Zip { file, inner } => {
                let mut found = 0;
                return zipfs::search(&file, &inner, |n| query.matches(n), |e| {
                    out.push(e);
                    found += 1;
                    found < SEARCH_LIMIT && !out.cancelled()
                });
            }
        };
        let words = query.words().filter(|_| content && !roots.iter().any(|r| places::is_remote(r)));
        // 機械硬碟上只用一條讀內容
        let spinning = roots.iter().any(|r| drive_letter(r).and_then(super::scan::spinning_disk).is_some());
        let readers = if spinning { 1 } else { 2 };
        let s = Search {
            query,
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
            found: AtomicUsize::new(0),
            content: words.map(|words| Content {
                words,
                files: Mutex::default(),
                wake: Condvar::new(),
                full: AtomicBool::new(false),
            }),
        };
        std::thread::scope(|scope| {
            if let Some(c) = &s.content {
                for _ in 0..readers {
                    let mut o = Batcher::new(&out.tx, &out.ctx, &out.cancel);
                    let s = &s;
                    scope.spawn(move || s.read(c, &mut o));
                }
            }
            let finish = || {
                if let Some(c) = &s.content {
                    c.done();
                }
            };
            // 根目錄先在本執行緒掃，才能回報「找不到／沒有權限」
            let single = roots.len() == 1;
            for r in &roots {
                if let Err(e) = s.scan(r, false, out)
                    && single
                {
                    finish();
                    return Err(friendly_error(&e, r));
                }
            }
            let workers: Vec<_> = (0..3)
                .map(|_| {
                    let mut o = Batcher::new(&out.tx, &out.ctx, &out.cancel);
                    let s = &s;
                    scope.spawn(move || {
                        let _com = places::Com::new();
                        s.work(&mut o);
                    })
                })
                .collect();
            s.work(out);
            for w in workers {
                let _ = w.join();
            }
            finish();
            Ok(())
        })
    })
}

// ───────────── 排序、分組、篩選 ─────────────

pub struct Arrange<'a> {
    pub sort: SortKey,
    pub ascending: bool,
    pub group_by: Option<SortKey>,
    pub show_hidden: bool,
    pub filter: &'a HashSet<FileCategory>,
}

/// 自然排序鍵：位元組比較的結果與 StrCmpLogicalW 相同，但每個名稱只需呼叫一次系統函式。
pub(super) fn natural_key(s: &str) -> Vec<u8> {
    let src: Vec<u16> = s.encode_utf16().collect();
    if src.is_empty() {
        return Vec::new();
    }
    // 排序鍵是位元組，但參數型別是 u16 緩衝區；長度也以位元組計
    let mut buf = vec![0u16; src.len() * 8 + 32];
    let flags = LCMAP_SORTKEY | SORT_KEY_FLAGS;
    unsafe {
        let mut n = LCMapStringEx(PCWSTR::null(), flags, &src, Some(&mut buf), None, None, LPARAM(0));
        if n <= 0 {
            let need = LCMapStringEx(PCWSTR::null(), flags, &src, None, None, None, LPARAM(0));
            if need > 0 {
                buf.resize(need as usize, 0);
                n = LCMapStringEx(PCWSTR::null(), flags, &src, Some(&mut buf), None, None, LPARAM(0));
            }
        }
        if n <= 0 {
            return s.to_lowercase().into_bytes();
        }
        let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), (n as usize).min(buf.len() * 2));
        bytes.to_vec()
    }
}

/// 與 StrCmpLogicalW 內部使用的旗標一致（見測試 key_matches_strcmplogical）
const SORT_KEY_FLAGS: u32 = SORT_DIGITSASNUMBERS.0 | windows::Win32::Globalization::NORM_IGNORECASE.0;

/// 大量項目時分給多條執行緒算。
fn natural_keys(entries: &[Entry], idx: &[usize]) -> Vec<Vec<u8>> {
    let one = |c: &[usize]| c.iter().map(|&i| natural_key(&entries[i].name)).collect::<Vec<_>>();
    if idx.len() < 2000 {
        return one(idx);
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8);
    std::thread::scope(|s| {
        let parts: Vec<_> = idx.chunks(idx.len().div_ceil(threads)).map(|c| (c, s.spawn(move || one(c)))).collect();
        parts.into_iter().flat_map(|(c, h)| h.join().unwrap_or_else(|_| one(c))).collect()
    })
}

/// 100ns 刻度；沒有時間的排在最前面
fn ticks(t: Option<SystemTime>) -> u64 {
    const EPOCH: u64 = 116_444_736_000_000_000;
    match t.map(|t| t.duration_since(UNIX_EPOCH)) {
        None => 0,
        Some(Ok(d)) => EPOCH + (d.as_nanos() / 100) as u64,
        Some(Err(e)) => EPOCH.saturating_sub((e.duration().as_nanos() / 100) as u64).max(1),
    }
}

/// 產生要顯示的索引與分組。資料夾一律排在檔案前面（升冪時）。
pub fn arrange(entries: &[Entry], a: &Arrange) -> (Vec<usize>, Vec<Group>) {
    let shown: Vec<usize> = (0..entries.len())
        .filter(|&i| {
            let e = &entries[i];
            (a.show_hidden || !e.hidden) && (a.filter.is_empty() || a.filter.contains(&category(e)))
        })
        .collect();

    // 類型只有少數幾種，先排好名次，比較時只比數字
    let type_rank: HashMap<&str, u64> = if a.sort == SortKey::Type || a.group_by == Some(SortKey::Type) {
        let mut names: Vec<&str> =
            shown.iter().map(|&i| entries[i].type_name.as_str()).collect::<HashSet<_>>().into_iter().collect();
        names.sort_by_cached_key(|n| natural_key(n));
        names.into_iter().enumerate().map(|(r, n)| (n, r as u64)).collect()
    } else {
        HashMap::new()
    };

    struct Row {
        idx: usize,
        file: bool,
        primary: u64,
        name: Vec<u8>,
        group: u32,
    }
    let days = DayBounds::now();
    let names = natural_keys(entries, &shown);
    let mut rows: Vec<Row> = shown
        .iter()
        .zip(names)
        .map(|(&idx, name)| {
            let e = &entries[idx];
            Row {
                idx,
                file: !e.is_dir(),
                primary: match a.sort {
                    SortKey::Name => 0,
                    SortKey::Modified => ticks(e.modified),
                    SortKey::Created => ticks(e.created),
                    SortKey::Size => e.size.map_or(0, |s| s.saturating_add(1)),
                    SortKey::Type => type_rank.get(e.type_name.as_str()).copied().unwrap_or(0),
                },
                name,
                group: match a.group_by {
                    None => 0,
                    Some(SortKey::Name) => name_group(&e.name),
                    Some(SortKey::Modified) => days.group(e.modified),
                    Some(SortKey::Created) => days.group(e.created),
                    Some(SortKey::Size) => size_group(e.size),
                    Some(SortKey::Type) => type_rank.get(e.type_name.as_str()).copied().unwrap_or(0) as u32,
                },
            }
        })
        .collect();

    // 日期群組的編號越小越新，所以升冪（舊到新）時要反過來；依其他欄位排序時預設新的在上面。
    let group_desc = match a.group_by {
        Some(k @ (SortKey::Modified | SortKey::Created)) => k == a.sort && a.ascending,
        Some(k) => k == a.sort && !a.ascending,
        None => false,
    };
    rows.sort_unstable_by(|x, y| {
        let group = x.group.cmp(&y.group);
        let group = if group_desc { group.reverse() } else { group };
        let main = x.file.cmp(&y.file).then_with(|| x.primary.cmp(&y.primary));
        let name = x.name.cmp(&y.name).then(x.idx.cmp(&y.idx));
        group.then_with(|| match (a.ascending, a.sort) {
            (true, _) => main.then(name),
            (false, SortKey::Name) => main.then(name).reverse(),
            // 降冪時同值的項目仍依名稱升冪
            (false, _) => main.reverse().then(name),
        })
    });

    let mut groups: Vec<Group> = Vec::new();
    if let Some(by) = a.group_by {
        let mut last = None;
        for (i, r) in rows.iter().enumerate() {
            if last != Some(r.group) {
                last = Some(r.group);
                let label = match by {
                    SortKey::Name => crate::i18n::tr(NAME_GROUPS[r.group as usize]).to_owned(),
                    SortKey::Modified | SortKey::Created => crate::i18n::tr(DATE_GROUPS[r.group as usize]).to_owned(),
                    SortKey::Size => crate::i18n::tr(SIZE_GROUPS[r.group as usize]).to_owned(),
                    SortKey::Type => entries[r.idx].type_name.clone(),
                };
                groups.push(Group { label, start: i, end: i });
            }
            if let Some(g) = groups.last_mut() {
                g.end = i + 1;
            }
        }
    }
    (rows.into_iter().map(|r| r.idx).collect(), groups)
}

const NAME_GROUPS: [&str; 5] = ["0 - 9", "A - H", "I - P", "Q - Z", mark!("其他")];
fn name_group(name: &str) -> u32 {
    match name.chars().next().map(|c| c.to_ascii_uppercase()) {
        Some('0'..='9') => 0,
        Some('A'..='H') => 1,
        Some('I'..='P') => 2,
        Some('Q'..='Z') => 3,
        _ => 4,
    }
}

const SIZE_GROUPS: [&str; 7] = [
    mark!("未指定"),
    mark!("空白 (0 KB)"),
    mark!("微小 (0 - 16 KB)"),
    mark!("小 (16 KB - 1 MB)"),
    mark!("中 (1 - 128 MB)"),
    mark!("大 (128 MB - 1 GB)"),
    mark!("巨大 (> 1 GB)"),
];
fn size_group(size: Option<u64>) -> u32 {
    const KB: u64 = 1 << 10;
    match size {
        None => 0,
        Some(0) => 1,
        Some(s) if s <= 16 * KB => 2,
        Some(s) if s <= KB * KB => 3,
        Some(s) if s <= 128 * KB * KB => 4,
        Some(s) if s <= KB * KB * KB => 5,
        Some(_) => 6,
    }
}

const DATE_GROUPS: [&str; 10] =
    [mark!("未來"), mark!("今天"), mark!("昨天"), mark!("本週稍早"), mark!("上週"), mark!("本月稍早"), mark!("上個月"), mark!("今年稍早"), mark!("很久以前"), mark!("未指定")];

/// 各日期群組的起點（UTC）。先算好邊界，就不必逐項轉換成本地時間。
struct DayBounds([u64; 8]);

impl DayBounds {
    fn now() -> Self {
        let Some(n) = to_local(SystemTime::now()) else { return DayBounds([0; 8]) };
        let (y, m) = (i64::from(n.wYear), i64::from(n.wMonth));
        let today = days_from_civil(y, m, i64::from(n.wDay));
        // zh-TW 的一週從星期日開始（wDayOfWeek 的 0 就是星期日）
        let week = today - i64::from(n.wDayOfWeek);
        let (py, pm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
        let starts = [
            today + 1,
            today,
            today - 1,
            week,
            week - 7,
            days_from_civil(y, m, 1),
            days_from_civil(py, pm, 1),
            days_from_civil(y, 1, 1),
        ];
        DayBounds(starts.map(|d| ticks(local_midnight(d))))
    }
    fn group(&self, t: Option<SystemTime>) -> u32 {
        if t.is_none() {
            return 9;
        }
        let t = ticks(t);
        self.0.iter().position(|&b| t >= b).unwrap_or(8) as u32
    }
}

/// 公曆日期與「1970-01-01 起的天數」互換（Howard Hinnant 的演算法）
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

fn local_midnight(day: i64) -> Option<SystemTime> {
    let (y, m, d) = civil_from_days(day);
    local_time([y as u16, m as u16, d as u16, 0, 0, 0])
}

/// 本地時間（年、月、日、時、分、秒）
pub(super) fn local_time(t: [u16; 6]) -> Option<SystemTime> {
    let local = SYSTEMTIME {
        wYear: t[0],
        wMonth: t[1],
        wDay: t[2],
        wHour: t[3],
        wMinute: t[4],
        wSecond: t[5],
        ..Default::default()
    };
    let (mut utc, mut ft) = (SYSTEMTIME::default(), FILETIME::default());
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, &local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
    }
    system_time(ft)
}

pub fn category(e: &Entry) -> FileCategory {
    if e.is_dir() { FileCategory::Folder } else { category_of_ext(&e.ext()) }
}

fn category_of_ext(ext: &str) -> FileCategory {
    use FileCategory::*;
    match ext {
        "txt" | "pdf" | "doc" | "docx" | "docm" | "dot" | "dotx" | "rtf" | "odt" | "wps" | "pages" | "xls" | "xlsx"
        | "xlsm" | "xlsb" | "xltx" | "csv" | "tsv" | "ods" | "numbers" | "ppt" | "pptx" | "pptm" | "pps" | "ppsx"
        | "potx" | "odp" | "key" | "md" | "markdown" | "log" | "epub" | "mobi" | "azw3" | "one" | "vsdx" | "tex"
        | "srt" | "ass" | "xps" | "eml" | "msg" => Document,
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "bmp" | "dib" | "webp" | "tif" | "tiff" | "ico" | "heic"
        | "heif" | "avif" | "jxl" | "svg" | "psd" | "ai" | "eps" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng"
        | "orf" | "rw2" | "tga" | "dds" | "hdr" | "exr" | "kra" | "xcf" | "clip" => Image,
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "flv" | "mpg" | "mpeg" | "3gp" | "3g2" | "m2ts"
        | "mts" | "vob" | "ogv" | "rmvb" => Video,
        "mp3" | "wav" | "flac" | "ogg" | "oga" | "m4a" | "aac" | "wma" | "opus" | "aiff" | "aif" | "mid" | "midi"
        | "ape" | "amr" | "m3u" | "m3u8" | "mka" => Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "tbz2" | "xz" | "txz" | "zst" | "lz4" | "lzh" | "cab"
        | "iso" | "img" | "arj" | "z" | "wim" => Archive,
        "rs" | "py" | "pyw" | "ipynb" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "c" | "h" | "cc" | "cpp"
        | "cxx" | "hpp" | "hh" | "cs" | "java" | "kt" | "kts" | "go" | "rb" | "php" | "swift" | "m" | "mm" | "lua"
        | "pl" | "r" | "jl" | "dart" | "scala" | "hs" | "ex" | "exs" | "erl" | "clj" | "vb" | "fs" | "sql" | "html"
        | "htm" | "css" | "scss" | "sass" | "less" | "vue" | "svelte" | "json" | "jsonc" | "json5" | "xml" | "yaml"
        | "yml" | "toml" | "ini" | "cfg" | "conf" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "psd1"
        | "glsl" | "hlsl" | "wgsl" | "vert" | "frag" | "asm" | "s" | "proto" | "graphql" | "cmake" | "gradle"
        | "lock" | "gitignore" | "gd" | "sln" | "csproj" | "vcxproj" | "wat" | "zig" | "nim" => Code,
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" | "bat" | "cmd" | "com" | "scr" | "lnk" | "url"
        | "appref-ms" | "jar" | "apk" => Program,
        _ => Other,
    }
}

// ───────────── 格式化 ─────────────

/// 「1.23 MB」樣式（狀態列、詳細資料窗格）
pub fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return trf!("{} 個位元組", bytes);
    }
    let (mut unit, mut shift) = ("KB", 10);
    for (u, s) in [("MB", 20), ("GB", 30), ("TB", 40), ("PB", 50), ("EB", 60)] {
        // 顯示到 999 為止，1000 KB 起就進位成 0.97 MB（與 StrFormatByteSizeW 相同）
        if bytes >> shift < 1000 {
            break;
        }
        (unit, shift) = (u, s);
    }
    // 無條件捨去到三位有效數字，用整數運算避免浮點誤差
    let hundredths = ((u128::from(bytes) * 100) >> shift) as u64;
    let (whole, frac) = (hundredths / 100, hundredths % 100);
    match whole {
        0..=9 => format!("{whole}.{frac:02} {unit}"),
        10..=99 => format!("{whole}.{} {unit}", frac / 10),
        _ => format!("{whole} {unit}"),
    }
}

/// 「1,234 KB」樣式（詳細資料欄）
pub fn format_size_kb(bytes: u64) -> String {
    let digits = bytes.div_ceil(1024).to_string();
    let mut s = String::with_capacity(digits.len() + digits.len() / 3 + 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            s.push(',');
        }
        s.push(c);
    }
    s + " KB"
}

pub(super) fn system_time(ft: FILETIME) -> Option<SystemTime> {
    const EPOCH: u64 = 116_444_736_000_000_000;
    let t = u64::from(ft.dwHighDateTime) << 32 | u64::from(ft.dwLowDateTime);
    let span = |n: u64| Duration::new(n / 10_000_000, (n % 10_000_000) as u32 * 100);
    match t {
        0 => None,
        t if t >= EPOCH => UNIX_EPOCH.checked_add(span(t - EPOCH)),
        t => UNIX_EPOCH.checked_sub(span(EPOCH - t)),
    }
}

fn to_local(t: SystemTime) -> Option<SYSTEMTIME> {
    let n = ticks(Some(t));
    let ft = FILETIME { dwLowDateTime: n as u32, dwHighDateTime: (n >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// 日期改寫成「2026-12-25 19:38」
static ISO_DATE: AtomicBool = AtomicBool::new(false);

pub fn set_iso_date(on: bool) {
    ISO_DATE.store(on, Ordering::Relaxed);
}

/// 不受設定影響的固定寫法，給自訂插件用
pub fn iso_date(t: SystemTime) -> String {
    let date = |l: SYSTEMTIME| format!("{:04}-{:02}-{:02} {:02}:{:02}", l.wYear, l.wMonth, l.wDay, l.wHour, l.wMinute);
    to_local(t).map(date).unwrap_or_default()
}

/// 今天的日期「2026-12-25」
pub fn today() -> String {
    iso_date(SystemTime::now()).chars().take(10).collect()
}

/// 本地時間「2026/12/25 下午 07:38」，寫法跟著語言
pub fn format_date(t: SystemTime) -> String {
    let Some(l) = to_local(t) else { return String::new() };
    if ISO_DATE.load(Ordering::Relaxed) {
        return iso_date(t);
    }
    let half = if l.wHour < 12 { tr!("上午") } else { tr!("下午") };
    let hour = if l.wHour % 12 == 0 { 12 } else { l.wHour % 12 };
    trf!("{}/{}/{} {} {}:{}", l.wYear, l.wMonth, l.wDay, half, format!("{hour:02}"), format!("{:02}", l.wMinute))
}

// ───────────── 監看 ─────────────

const QUIET: Duration = Duration::from_millis(250);
const MIN_GAP: Duration = Duration::from_secs(1);

enum WatchMsg {
    Event,
    /// 被監看的資料夾本身不見了；就算馬上又建了一個同名的，也要重新監看
    Gone,
    Stop,
}

/// 監看單一資料夾的變動（不含子資料夾），已做去抖動。
///
/// 每個目標用自己的執行緒：開啟沒有回應的網路路徑可能卡住數十秒，不能拖累 UI 或下一個目標。
pub struct Watcher {
    ctx: Context,
    current: Option<Watch>,
}

struct Watch {
    dir: PathBuf,
    changed: Arc<AtomicBool>,
    tx: Sender<WatchMsg>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.tx.send(WatchMsg::Stop);
    }
}

impl Watcher {
    pub fn new(ctx: &Context) -> Self {
        Watcher { ctx: ctx.clone(), current: None }
    }
    /// 換成監看另一個資料夾；None = 停止。
    pub fn watch(&mut self, dir: Option<&Path>) {
        let dir = dir.filter(|d| !places::wsl_missing(d));
        if self.current.as_ref().map(|w| w.dir.as_path()) == dir {
            return;
        }
        self.current = dir.map(|d| {
            let (tx, rx) = channel();
            let w = Watch { dir: d.to_path_buf(), changed: Arc::default(), tx: tx.clone() };
            let (dir, changed, ctx) = (w.dir.clone(), w.changed.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                watch_loop(&dir, &tx, &rx, || {
                    changed.store(true, Ordering::Release);
                    ctx.request_repaint();
                });
            });
            w
        });
    }
    /// 自上次呼叫後是否有變動（變動平息後才會回傳 true 一次）
    pub fn changed(&mut self) -> bool {
        self.current.as_ref().is_some_and(|w| w.changed.swap(false, Ordering::AcqRel))
    }
}

fn watch_loop(dir: &Path, tx: &Sender<WatchMsg>, rx: &Receiver<WatchMsg>, report: impl Fn()) {
    let mut last: Option<Instant> = None;
    loop {
        let handler = {
            let (tx, dir) = (tx.clone(), dir.to_path_buf());
            move |e: notify::Result<notify::Event>| {
                let gone = e.is_ok_and(|e| e.kind.is_remove() && e.paths.contains(&dir));
                let _ = tx.send(if gone { WatchMsg::Gone } else { WatchMsg::Event });
            }
        };
        let watcher = notify::recommended_watcher(handler)
            .and_then(|mut w| w.watch(dir, notify::RecursiveMode::NonRecursive).map(|()| w));
        // 不支援監看的位置（部分網路共用）就放棄，使用者仍可手動重新整理
        if watcher.is_err() && dir.is_dir() {
            return;
        }
        while watcher.is_ok() {
            let mut gone = match rx.recv() {
                Ok(m @ (WatchMsg::Event | WatchMsg::Gone)) => matches!(m, WatchMsg::Gone),
                Ok(WatchMsg::Stop) | Err(_) => return,
            };
            // 等到安靜 250ms；一直安靜不下來就到期限為止，兩次回報至少間隔 1 秒
            let first = Instant::now();
            let earliest = last.map_or(first, |l| l + MIN_GAP);
            let deadline = earliest.max(first + MIN_GAP);
            let mut quiet = first + QUIET;
            // 佇列一直有事件時 recv_timeout 不會逾時，所以每圈都要檢查期限
            while Instant::now() < deadline {
                let until = quiet.max(earliest).min(deadline);
                match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(m @ (WatchMsg::Event | WatchMsg::Gone)) => {
                        gone |= matches!(m, WatchMsg::Gone);
                        quiet = Instant::now() + QUIET;
                    }
                    Ok(WatchMsg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => break,
                }
            }
            last = Some(Instant::now());
            report();
            if gone || !dir.is_dir() {
                break;
            }
        }
        drop(watcher);
        // 資料夾被刪除（或還不存在）：偶爾看看它有沒有回來
        loop {
            match rx.recv_timeout(Duration::from_secs(2)) {
                Ok(WatchMsg::Event | WatchMsg::Gone) => {}
                Ok(WatchMsg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if dir.is_dir() => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        last = Some(Instant::now());
        report();
    }
}

/// 路徑的磁碟機代號
pub(super) fn drive_letter(p: &Path) -> Option<char> {
    match p.components().next()? {
        Component::Prefix(x) => match x.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some(d.to_ascii_uppercase() as char),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::{StrCmpLogicalW, StrFormatByteSizeW};

    fn entry(name: &str, dir: bool, size: u64, modified: Option<SystemTime>) -> Entry {
        Entry {
            name: name.into(),
            path: Path::new(r"C:\t").join(name),
            kind: if dir { EntryKind::Folder } else { EntryKind::File },
            size: (!dir).then_some(size),
            modified,
            created: modified,
            type_name: if dir { "檔案資料夾".into() } else { "檔案".into() },
            hidden: name.starts_with("hid"),
            drive: None,
        }
    }

    fn run(v: &[Entry], sort: SortKey, ascending: bool, group_by: Option<SortKey>) -> (Vec<String>, Vec<Group>) {
        let (i, g) = arrange(v, &Arrange { sort, ascending, group_by, show_hidden: false, filter: &HashSet::new() });
        (i.into_iter().map(|i| v[i].name.clone()).collect(), g)
    }

    /// 測試用的暫存資料夾，建在 target 底下，離開時刪除。
    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("fs_tests").join(name);
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Temp(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(extended(&self.0));
        }
    }

    fn wait(l: Loader) -> (Vec<Entry>, Option<String>) {
        let (mut v, mut err) = (vec![], None);
        for m in l.rx.iter() {
            match m {
                LoadMsg::Batch(b) => v.extend(b),
                LoadMsg::Error(e) => err = Some(e),
                LoadMsg::Done => break,
            }
        }
        (v, err)
    }

    fn names(v: &[Entry]) -> Vec<String> {
        let mut n: Vec<_> = v.iter().map(|e| e.name.clone()).collect();
        n.sort();
        n
    }

    #[test]
    fn key_matches_strcmplogical() {
        let mut names: Vec<String> = [
            "a1", "a01", "a001", "a2", "a10", "A10", "b", "B", "_x", "-x", "x-y", "xy", "x y", "x_y", "x.y", "1", "01",
            "10", "2", "2a", "a", "a.txt", "a (2).txt", "a (10).txt", "a - copy.txt", "a'b", "ab", "co-op", "coop",
            "一", "二", "三", "丁", "下載", "文件", "圖片", "ａ", "Ａ1", "é", "e", "f", "ß", "ss", "~a", "!a", "#a", "@a",
            "[a]", "(a)", "{a}", "$a", "+a", "=a", ",a", ";a", ".a", "..a", "あ", "ア", "한", "٣", "file 9999999999999999999",
            "file 10000000000000000000", "IMG_20260101_1.jpg", "IMG_20260101_01.jpg", "v1.10", "v1.9", "v1.2.3",
        ]
        .map(String::from)
        .to_vec();
        let mut seed = 7u32;
        let alphabet: Vec<char> = "aAbB019-_. ()'圖文é".chars().collect();
        for _ in 0..200 {
            let mut s = String::new();
            for _ in 0..6 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                s.push(alphabet[(seed >> 16) as usize % alphabet.len()]);
            }
            names.push(s);
        }
        let (mut bad, mut total) = (vec![], 0);
        for a in &names {
            for b in &names {
                total += 1;
                let sys = unsafe { StrCmpLogicalW(&HSTRING::from(a), &HSTRING::from(b)) }.signum();
                let ours = natural_key(a).cmp(&natural_key(b)) as i32;
                if sys != ours {
                    bad.push(format!("{a:?} {b:?} 系統={sys} 我們={ours}"));
                }
            }
        }
        assert!(bad.is_empty(), "{}/{total}\n{}", bad.len(), bad[..bad.len().min(40)].join("\n"));
    }

    #[test]
    fn sort_order() {
        let v: Vec<Entry> = [("b10", false), ("b2", false), ("z", true), ("c", true), ("hid", false)]
            .map(|(n, d)| entry(n, d, n.len() as u64, None))
            .to_vec();
        assert_eq!(run(&v, SortKey::Name, true, None).0, ["c", "z", "b2", "b10"]);
        assert_eq!(run(&v, SortKey::Name, false, None).0, ["b10", "b2", "z", "c"]);
        assert_eq!(run(&v, SortKey::Size, false, None).0, ["b10", "b2", "c", "z"]);
    }

    #[test]
    fn filter_and_hidden() {
        let v = [entry("a.png", false, 1, None), entry("b.txt", false, 1, None), entry("hid.png", false, 1, None)];
        let f = HashSet::from([FileCategory::Image]);
        let a = |show_hidden| Arrange { sort: SortKey::Name, ascending: true, group_by: None, show_hidden, filter: &f };
        assert_eq!(arrange(&v, &a(false)).0, [0]);
        assert_eq!(arrange(&v, &a(true)).0, [0, 2]);
    }

    #[test]
    fn groups_cover_visible() {
        let now = SystemTime::now();
        let day = Duration::from_secs(86400);
        let v: Vec<Entry> = (0..60u32)
            .map(|i| {
                let c = ['5', 'b', 'k', 'z', '圖'][i as usize % 5];
                entry(&format!("{c}{i}"), i % 7 == 0, 1u64 << i.min(40), Some(now - day * i * 9))
            })
            .collect();
        for by in SortKey::ALL {
            for sort in SortKey::ALL {
                for asc in [true, false] {
                    let (names, g) = run(&v, sort, asc, Some(by));
                    assert_eq!(g.first().unwrap().start, 0);
                    assert_eq!(g.last().unwrap().end, names.len());
                    assert!(g.windows(2).all(|w| w[0].end == w[1].start));
                    assert!(g.iter().all(|g| g.start < g.end));
                    let labels: HashSet<_> = g.iter().map(|g| &g.label).collect();
                    assert_eq!(labels.len(), g.len(), "同一群組不可分成兩段");
                }
            }
        }
        assert_eq!(run(&v, SortKey::Name, true, Some(SortKey::Modified)).1[0].label, "今天");
        assert!(run(&[], SortKey::Name, true, Some(SortKey::Name)).1.is_empty());
    }

    #[test]
    fn date_bounds() {
        // 2026/12/25 是星期五
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        for d in [-800_000, -1, 0, 59, 60, 11_016, 20_812] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
        let b = DayBounds::now();
        assert_eq!(b.group(Some(SystemTime::now())), 1);
        assert_eq!(b.group(Some(SystemTime::now() + Duration::from_secs(90_000))), 0);
        assert_eq!(b.group(Some(UNIX_EPOCH)), 8);
        assert_eq!(b.group(None), 9);
        let l = to_local(local_midnight(days_from_civil(2026, 12, 25)).unwrap()).unwrap();
        assert_eq!((l.wYear, l.wMonth, l.wDay, l.wHour, l.wDayOfWeek), (2026, 12, 25, 0, 5));
    }

    #[test]
    fn formatting() {
        assert_eq!(format_size_kb(0), "0 KB");
        assert_eq!(format_size_kb(1), "1 KB");
        assert_eq!(format_size_kb(1_263_000), "1,234 KB");
        assert_eq!(format_size_kb(u64::MAX / 2), "9,007,199,254,740,992 KB");
        let at = |h: u64, m: u64| local_midnight(days_from_civil(2026, 3, 5)).unwrap() + Duration::from_secs(h * 3600 + m * 60);
        assert_eq!(format_date(at(19, 38)), "2026/3/5 下午 07:38");
        assert_eq!(format_date(at(0, 5)), "2026/3/5 上午 12:05");
        assert_eq!(format_date(at(12, 0)), "2026/3/5 下午 12:00");
        // 與系統的格式一致
        let mut seen = vec![0, 1, 512, 1023, 1024, 10_239, 10_240, 1_022_976, 1_023_999, 1_024_000, 1 << 20, 1 << 30, 1 << 40];
        seen.extend((0..50).map(|i| 1_234_567u64 << (i % 30)));
        for n in seen {
            // 不到 1 KB 時系統會寫出單位的名稱，語言不同就沒辦法比
            if n < 1024 && crate::i18n::differs() {
                continue;
            }
            let mut buf = [0u16; 64];
            unsafe { StrFormatByteSizeW(n as i64, &mut buf) };
            let sys = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap()]);
            assert_eq!(format_size(n), sys, "{n}");
        }
    }

    #[test]
    fn query_matching() {
        let m = |q: &str, n: &str| Query::parse(q).matches(n);
        assert!(m("rep 2026", "Report-2026.PDF") && !m("rep 2027", "Report-2026.PDF"));
        assert!(m("*.pdf", "Report.PDF") && !m("*.pdf", "a.pdf.txt"));
        assert!(m("a?c*", "abcdef") && !m("a?c", "abcd") && m("*.*", "noext"));
        assert!(m("\"a b\"", "xa by") && !m("\"a b\"", "a-b"));
        assert!(!m(&"*a".repeat(30), &"a".repeat(29)));
        assert!(Query::parse("  \"\" ").0.is_empty());
    }

    #[test]
    fn server_roots() {
        assert!(is_server_root(Path::new(r"\\nas")) && is_server_root(Path::new(r"\\nas\")));
        assert!(!is_server_root(Path::new(r"\\nas\share")) && !is_server_root(Path::new(r"\\?\C:\")));
        assert!(!is_server_root(Path::new(r"C:\")));
    }

    #[test]
    fn list_real_folders() {
        let t = Temp::new("list");
        let ctx = Context::default();
        std::fs::write(t.0.join("檔案.TXT"), b"hello").unwrap();
        std::fs::create_dir_all(t.0.join("子資料夾")).unwrap();
        // 超過 260 字元的路徑
        let deep = (0..12).fold(t.0.clone(), |p, _| p.join("很長很長很長很長很長很長很長很長很長很長的名稱"));
        std::fs::create_dir_all(extended(&deep)).unwrap();
        std::fs::write(PathBuf::from(extended(&deep)).join("deep.bin"), b"x").unwrap();

        let (v, err) = wait(list(&Location::Path(t.0.clone()), &ctx));
        assert_eq!((v.len(), err), (3, None));
        let f = v.iter().find(|e| e.name == "檔案.TXT").unwrap();
        assert_eq!((f.kind, f.size, f.hidden), (EntryKind::File, Some(5), false));
        assert!(f.modified.unwrap().elapsed().unwrap() < Duration::from_secs(60));
        assert!(!f.type_name.is_empty());
        let (v, _) = wait(list(&Location::Path(deep), &ctx));
        assert_eq!(names(&v), ["deep.bin"]);
        // 搜尋也要走得到長路徑
        let (v, _) = wait(search(&Location::Path(t.0.clone()), "deep *.bin", false, &ctx));
        assert_eq!(names(&v), ["deep.bin"]);

        let (v, _) = wait(list(&Location::Path(r"C:\".into()), &ctx));
        assert!(v.iter().any(|e| e.path == Path::new(r"C:\Windows") && e.is_dir()));
        assert!(v.iter().any(|e| e.hidden));
        let (v, err) = wait(list(&Location::Path(t.0.join("不存在")), &ctx));
        assert!(v.is_empty() && err.unwrap().starts_with("找不到"));
        let (_, err) = wait(list(&Location::Path(r"C:\System Volume Information".into()), &ctx));
        assert!(err.unwrap().contains("權限"));
        let (_, err) = wait(list(&Location::Path(t.0.join("檔案.TXT")), &ctx));
        assert!(err.is_some());
    }

    #[test]
    fn search_skips_junction_loops() {
        let t = Temp::new("junction");
        std::fs::create_dir_all(t.0.join("a").join("b")).unwrap();
        std::fs::write(t.0.join("a").join("needle.txt"), b"").unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([t.0.join("a").join("loop"), t.0.clone()])
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "無法建立 junction");
        let ctx = Context::default();
        let (v, _) = wait(search(&Location::Path(t.0.clone()), "NEEDLE", false, &ctx));
        assert_eq!(v.len(), 1);
        let (v, _) = wait(list(&Location::Path(t.0.join("a")), &ctx));
        assert!(v.iter().any(|e| e.name == "loop" && e.is_dir()));
        // 先移除連結本身，避免清理時走進去
        std::fs::remove_dir(t.0.join("a").join("loop")).unwrap();
    }

    #[test]
    fn search_finds_words_inside_text_files() {
        let t = Temp::new("content");
        let d = t.0.join("子資料夾");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(t.0.join("notes.txt"), "會議紀錄：Budget 2027 草案").unwrap();
        // UTF-16（記事本的「Unicode」）和 Big5 也要找得到
        let mut u16 = vec![0xff, 0xfe];
        u16.extend("預算 budget".encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(d.join("wide.md"), u16).unwrap();
        std::fs::write(d.join("big5.txt"), [0xb9, 0x77, 0xba, 0xe2, b' ', b'B', b'U', b'D', b'G', b'E', b'T']).unwrap();
        // 不是文字檔的副檔名不讀
        std::fs::write(t.0.join("data.bin"), "budget").unwrap();
        std::fs::write(t.0.join("other.txt"), "nothing here").unwrap();
        let ctx = Context::default();
        let names = |q: &str, content: bool| {
            let (v, _) = wait(search(&Location::Path(t.0.clone()), q, content, &ctx));
            let mut n: Vec<String> = v.into_iter().map(|e| e.name).collect();
            n.sort();
            n
        };
        assert_eq!(names("budget", true), ["big5.txt", "notes.txt", "wide.md"]);
        // 每個字都要有；不分大小寫
        assert_eq!(names("BUDGET 預算", true), ["big5.txt", "wide.md"]);
        // 檔名符合的照樣列出，不會重複
        assert_eq!(names("notes", true), ["notes.txt"]);
        // 插件關著就只比對檔名；萬用字元只比對檔名
        assert!(names("budget", false).is_empty());
        assert!(names("budg*", true).is_empty());
    }

    #[test]
    fn arrange_is_fast() {
        let v: Vec<Entry> = (0..10_000u32)
            .map(|i| entry(&format!("IMG_{:05} 測試 ({i}).jpg", i.wrapping_mul(7919) % 10_000), false, i.into(), None))
            .collect();
        // 取最好的一次：平行測試時機器很忙
        let took = (0..5)
            .map(|_| {
                let t = Instant::now();
                let (names, _) = run(&v, SortKey::Name, true, Some(SortKey::Modified));
                assert!(names[1].starts_with("IMG_00001"));
                t.elapsed()
            })
            .min()
            .unwrap();
        println!("一萬筆排序：{took:?}");
        assert!(took < Duration::from_millis(100), "{took:?}");
    }

    #[test]
    fn watcher_debounces() {
        let t = Temp::new("watch");
        let dir = t.0.join("d");
        std::fs::create_dir(&dir).unwrap();
        let mut w = Watcher::new(&Context::default());
        w.watch(Some(&dir));
        let until = |w: &mut Watcher, max: u64| {
            let s = Instant::now();
            while s.elapsed() < Duration::from_millis(max) {
                if w.changed() {
                    return Some(s.elapsed());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(!w.changed());
        std::fs::write(dir.join("a"), b"1").unwrap();
        let first = until(&mut w, 2000).expect("沒有偵測到變動");
        assert!(first >= Duration::from_millis(200), "{first:?}");
        assert_eq!(until(&mut w, 1300), None);

        // 持續寫入 3 秒：每秒最多回報一次，但不能完全沒回報
        let (s, mut n) = (Instant::now(), 0);
        while s.elapsed() < Duration::from_secs(3) {
            std::fs::write(dir.join("a"), b"22").unwrap();
            n += u32::from(w.changed());
            w.watch(Some(&dir));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!((2..=3).contains(&n), "{n}");
        until(&mut w, 1500);

        // 刪除被監看的資料夾要回報一次，重新建立後也要
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(until(&mut w, 2500).is_some());
        std::fs::create_dir(&dir).unwrap();
        assert!(until(&mut w, 5000).is_some());
        std::thread::sleep(Duration::from_millis(1200));
        w.changed();
        // 刪除後馬上重建也一樣
        std::fs::remove_dir_all(&dir).unwrap();
        while std::fs::create_dir(&dir).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(4500));
        w.changed();
        std::fs::write(dir.join("b"), b"").unwrap();
        assert!(until(&mut w, 2500).is_some());
        w.watch(Some(&t.0.join("沒有這個")));
        w.watch(None);
        assert!(!w.changed());
    }
}
