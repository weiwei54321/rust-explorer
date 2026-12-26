//! 取代 Windows 檔案總管：把「開啟資料夾」「開啟磁碟機」和 Win+E 指向這個程式。
//!
//! 只寫目前使用者的登錄，不動 explorer.exe、工作列和桌面。原值先備份在登錄裡，還原時照原樣放回；
//! 之後被別人改過的不碰。是否已經取代一律看登錄實際的內容，不另外記。

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use serde_json::{Value, json};
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Environment::GetCommandLineW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows::core::{HSTRING, PCWSTR};

use super::ops::io_message;
use super::startup::{self, Startup};
use super::places::{Known, is_remote, known_folder, sure_form};

/// 後面整段都是路徑，不再當成參數解讀
const OPEN: &str = "--shell-open";
const RESTORE: &str = "--restore-explorer";
/// 登入時由 Windows 啟動：最小化，不搶焦點
pub(super) const QUIET: &str = "--startup";

/// 要接手的一種開啟方式
struct Group {
    command: &'static str,
    /// 預設動作要改成 open 的位置；Win+E 沒有預設動作可改
    shell: Option<&'static str>,
    tail: &'static str,
}

/// 只接真正的資料夾和磁碟機。控制台、資源回收筒、手機屬於 Folder，不改它，才會照樣由 Windows 開啟。
const GROUPS: [Group; 3] = [
    Group { command: r"Directory\shell\open\command", shell: Some(r"Directory\shell"), tail: r#" --shell-open "%1""# },
    Group { command: r"Drive\shell\open\command", shell: Some(r"Drive\shell"), tail: r#" --shell-open "%1""# },
    Group {
        command: r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command",
        shell: None,
        tail: " --shell-new",
    },
];

/// 有這個值時 Windows 會不看命令列；寫成空的才能蓋過系統原本的
const DELEGATE: &str = "DelegateExecute";

struct Item {
    key: &'static str,
    name: &'static str,
    value: String,
}

impl Group {
    /// 照寫入的順序：預設動作最後才改，前面沒寫成就不會指向不存在的命令
    fn items(&self, exe: &str) -> Vec<Item> {
        let mut v = vec![
            Item { key: self.command, name: "", value: format!("\"{exe}\"{}", self.tail) },
            Item { key: self.command, name: DELEGATE, value: String::new() },
        ];
        v.extend(self.shell.map(|key| Item { key, name: "", value: "open".into() }));
        v
    }

    /// 這個命令是我們寫的話，指向哪個程式
    fn exe(&self, v: &Option<Raw>) -> Option<PathBuf> {
        let s = v.as_ref()?.text()?;
        let exe = s.strip_prefix('"')?.strip_suffix(self.tail)?.strip_suffix('"')?;
        (!exe.is_empty() && !exe.contains('"')).then(|| exe.into())
    }
}

// ───────────── 登錄 ─────────────

/// 原封不動的登錄值
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Raw {
    pub(super) kind: u32,
    pub(super) data: Vec<u8>,
}

impl Raw {
    pub(super) fn new(s: &str) -> Self {
        Raw { kind: REG_SZ.0, data: s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect() }
    }

    pub(super) fn text(&self) -> Option<String> {
        if self.kind != REG_SZ.0 && self.kind != REG_EXPAND_SZ.0 {
            return None;
        }
        let w: Vec<u16> = self.data.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        String::from_utf16(w.strip_suffix(&[0]).unwrap_or(&w)).ok()
    }

    fn save(&self) -> Value {
        json!({ "kind": self.kind, "data": self.data })
    }

    fn load(v: &Value) -> Option<Self> {
        let data = v["data"].as_array()?.iter().map(|b| u8::try_from(b.as_u64()?).ok()).collect::<Option<_>>()?;
        Some(Raw { kind: v["kind"].as_u64()?.try_into().ok()?, data })
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn check(e: WIN32_ERROR) -> io::Result<()> {
    if e == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(e.0 as i32)) }
}

pub(super) fn reg_error(e: io::Error) -> String {
    trf!("無法修改登錄：{}", io_message(&e))
}

/// 不存在不算錯誤
fn found<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// 目前使用者的登錄裡，我們會用到的位置；測試時換成別的位置
pub(super) struct Reg {
    classes: String,
    /// 放備份的機碼
    own: String,
    /// 登入時要執行的程式，和工作管理員的停用記錄
    pub(super) run: String,
    pub(super) approved: String,
    /// 測試用：再寫幾次之後失敗、是不是只失敗一次
    #[cfg(test)]
    pub(super) room: std::cell::Cell<Option<(u32, bool)>>,
}

const BACKUP: &str = "ExplorerBackup";

impl Reg {
    fn user() -> Self {
        Self::at(r"Software\Classes", r"Software\RustExplorer", r"Software\Microsoft\Windows\CurrentVersion")
    }

    fn at(classes: &str, own: &str, windows: &str) -> Self {
        Reg {
            classes: classes.into(),
            own: own.into(),
            run: format!(r"{windows}\Run"),
            approved: format!(r"{windows}\Explorer\StartupApproved\Run"),
            #[cfg(test)]
            room: Default::default(),
        }
    }

    fn path(&self, key: &str) -> String {
        format!(r"{}\{key}", self.classes)
    }

    fn open(path: &str, access: REG_SAM_FLAGS) -> io::Result<Key> {
        let mut h = HKEY::default();
        check(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, access, &mut h) })?;
        Ok(Key(h))
    }

    pub(super) fn get(path: &str, name: &str) -> io::Result<Option<Raw>> {
        let Some(k) = found(Self::open(path, KEY_QUERY_VALUE))? else { return Ok(None) };
        let name = HSTRING::from(name);
        let mut data = vec![0u8; 512];
        loop {
            let (mut kind, mut n) = (REG_VALUE_TYPE::default(), data.len() as u32);
            let e = unsafe { RegQueryValueExW(k.0, &name, None, Some(&mut kind), Some(data.as_mut_ptr()), Some(&mut n)) };
            if e == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if e != ERROR_MORE_DATA {
                check(e)?;
                data.truncate(n as usize);
                return Ok(Some(Raw { kind: kind.0, data }));
            }
            data.resize(n as usize + 64, 0);
        }
    }

    /// `v` 是 None 時刪除
    pub(super) fn put(&self, path: &str, name: &str, v: Option<&Raw>) -> io::Result<()> {
        #[cfg(test)]
        if let Some((n, once)) = self.room.get() {
            self.room.set(if n == 0 && once { None } else { Some((n.saturating_sub(1), once)) });
            if n == 0 {
                return Err(io::Error::from_raw_os_error(5));
            }
        }
        let name = HSTRING::from(name);
        let Some(v) = v else {
            let Some(k) = found(Self::open(path, KEY_SET_VALUE))? else { return Ok(()) };
            return found(check(unsafe { RegDeleteValueW(k.0, &name) })).map(drop);
        };
        let mut h = HKEY::default();
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut h,
                None,
            )
        })?;
        let k = Key(h);
        check(unsafe { RegSetValueExW(k.0, &name, None, REG_VALUE_TYPE(v.kind), Some(&v.data)) })
    }

    fn exists(path: &str) -> io::Result<bool> {
        Ok(found(Self::open(path, KEY_QUERY_VALUE))?.is_some())
    }

    /// 裡面沒有東西時才刪除機碼
    fn drop_empty(path: &str) -> io::Result<()> {
        let Some(k) = found(Self::open(path, KEY_READ))? else { return Ok(()) };
        let (mut keys, mut values) = (0, 0);
        check(unsafe {
            RegQueryInfoKeyW(k.0, None, None, None, Some(&mut keys), None, None, Some(&mut values), None, None, None, None)
        })?;
        drop(k);
        if keys + values > 0 {
            return Ok(());
        }
        found(check(unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(path)) })).map(drop)
    }

    // ───── 備份 ─────

    fn backup(&self) -> io::Result<Option<Backup>> {
        Ok(Self::get(&self.own, BACKUP)?.and_then(|r| Backup::parse(&r.text()?)))
    }

    /// 全部放在一個值裡，才不會只寫到一半
    fn keep(&self, b: Option<&Raw>) -> io::Result<()> {
        self.put(&self.own, BACKUP, b)?;
        if b.is_none() {
            Self::drop_empty(&self.own)?;
        }
        Ok(())
    }
}

struct Saved {
    key: String,
    name: String,
    /// 原本的值；None 是原本沒有
    before: Option<Raw>,
    /// 我們寫過的值；和現在的不同，就是之後被別人改過
    ours: Vec<Raw>,
}

#[derive(Default)]
struct Backup {
    items: Vec<Saved>,
    /// 原本沒有、為了寫入才建立的機碼
    created: Vec<String>,
}

impl Backup {
    fn parse(s: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(s).ok()?;
        let text = |v: &Value| v.as_str().map(str::to_owned);
        let item = |v: &Value| {
            Some(Saved {
                key: text(&v["key"])?,
                name: text(&v["name"])?,
                before: if v["before"].is_null() { None } else { Some(Raw::load(&v["before"])?) },
                ours: v["ours"].as_array()?.iter().map(Raw::load).collect::<Option<_>>()?,
            })
        };
        Some(Backup {
            items: v["items"].as_array()?.iter().map(item).collect::<Option<_>>()?,
            created: v["created"].as_array()?.iter().map(text).collect::<Option<_>>()?,
        })
    }

    fn raw(&self) -> Raw {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|i| {
                let ours: Vec<Value> = i.ours.iter().map(Raw::save).collect();
                json!({ "key": i.key, "name": i.name, "before": i.before.as_ref().map(Raw::save), "ours": ours })
            })
            .collect();
        Raw::new(&json!({ "items": items, "created": self.created }).to_string())
    }

    fn find(&self, i: &Item) -> Option<&Saved> {
        self.items.iter().find(|s| s.key == i.key && s.name == i.name)
    }
}

/// `a\b\c` → `a`、`a\b`、`a\b\c`
fn prefixes(key: &str) -> impl Iterator<Item = &str> {
    key.match_indices('\\').map(|(i, _)| &key[..i]).chain([key])
}

fn all_keys() -> Vec<String> {
    let mut v: Vec<String> = GROUPS.iter().flat_map(|g| prefixes(g.command)).map(str::to_owned).collect();
    v.dedup();
    v
}

// ───────────── 套用與還原 ─────────────

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    /// 沒有取代
    Off,
    On,
    /// 只剩一部分還指向這個程式
    Partial,
    /// 指向另一個位置的同一套程式
    Other(PathBuf),
}

pub(super) fn same(a: &Path, b: &Path) -> bool {
    let form = |p: &Path| sure_form(p).unwrap_or_else(|| p.to_string_lossy().to_lowercase());
    form(a) == form(b)
}

fn state(reg: &Reg, exe: &Path) -> io::Result<State> {
    let (mut whole, mut mine, mut other) = (true, false, None);
    for g in &GROUPS {
        match g.exe(&Reg::get(&reg.path(g.command), "")?) {
            Some(p) if same(&p, exe) => mine = true,
            Some(p) => other = Some(p),
            None => whole = false,
        }
        for i in g.items("").iter().skip(1) {
            whole &= Reg::get(&reg.path(i.key), i.name)?.and_then(|v| v.text()).as_deref() == Some(&i.value);
        }
    }
    Ok(match other {
        Some(p) => State::Other(p),
        None if mine && whole => State::On,
        None if mine => State::Partial,
        None => State::Off,
    })
}

/// 這個位置能不能寫進登錄
fn usable(exe: &Path) -> Result<&str, String> {
    let s = exe.to_str().ok_or(tr!("程式的路徑含有無法使用的字元，請先放到別的資料夾"))?;
    // Windows 會把 %1 這類文字換成別的東西
    if s.contains(['%', '"']) {
        return Err(tr!("程式的路徑含有無法使用的字元，請先放到別的資料夾").into());
    }
    if !exe.is_file() {
        return Err(trf!("找不到程式檔「{}」", s));
    }
    Ok(s)
}

fn apply(reg: &Reg, exe: &str) -> Result<(), String> {
    let old_raw = Reg::get(&reg.own, BACKUP).map_err(reg_error)?;
    let old = reg.backup().map_err(reg_error)?;
    let mut backup = Backup::default();
    // (機碼, 名稱, 新值, 現在的值)
    let mut todo = vec![];
    for g in &GROUPS {
        let lead = Reg::get(&reg.path(g.command), "").map_err(reg_error)?;
        for i in g.items(exe) {
            let (now, new) = (Reg::get(&reg.path(i.key), i.name).map_err(reg_error)?, Raw::new(&i.value));
            let saved = old.as_ref().and_then(|b| b.find(&i));
            let written = match (&now, saved) {
                (Some(v), Some(s)) => s.ours.contains(v),
                // 備份不見了，但看得出是我們寫的
                (Some(v), None) => g.exe(&lead).is_some() && (i.name.is_empty() && i.key == g.command || *v == new),
                (None, _) => false,
            };
            let mut ours = vec![new.clone()];
            let before = if written {
                // 寫到一半就中斷的話，舊的值也要認得
                ours.extend(now.clone().filter(|v| *v != new));
                saved.and_then(|s| s.before.clone())
            } else {
                now.clone()
            };
            backup.items.push(Saved { key: i.key.into(), name: i.name.into(), before, ours });
            todo.push((reg.path(i.key), i.name, new, now));
        }
    }
    let mut missing = vec![];
    for k in all_keys() {
        if !Reg::exists(&reg.path(&k)).map_err(reg_error)? {
            missing.push(k);
        } else if old.as_ref().is_some_and(|b| b.created.contains(&k)) {
            backup.created.push(k);
        }
    }
    backup.created.extend(missing.iter().cloned());

    reg.keep(Some(&backup.raw())).map_err(reg_error)?;
    let Some((at, e)) = todo.iter().enumerate().find_map(|(n, (key, name, new, _))| Some((n, reg.put(key, name, Some(new)).err()?)))
    else {
        return Ok(());
    };
    // 沒寫成的那一項可能已經建立了機碼，所以一起退回
    let mut ok = true;
    for (key, name, _, now) in todo[..=at].iter().rev() {
        ok &= reg.put(key, name, now.as_ref()).is_ok();
    }
    for k in missing.iter().rev() {
        ok &= Reg::drop_empty(&reg.path(k)).is_ok();
    }
    // 沒有全部退回時留著備份，之後還能還原
    ok = ok && reg.keep(old_raw.as_ref()).is_ok();
    let why = reg_error(e);
    Err(if ok { why } else { trf!("{}\n已經改的部分沒有全部退回，請到設定的「進階」按「還原」。", why) })
}

/// 回傳有幾項因為之後被別人改過而沒有動
fn restore(reg: &Reg) -> Result<usize, String> {
    let backup = reg.backup().map_err(reg_error)?;
    let mut kept = 0;
    for g in &GROUPS {
        let lead = Reg::get(&reg.path(g.command), "").map_err(reg_error)?;
        let items = g.items("");
        let known = backup.as_ref().and_then(|b| b.find(&items[0]));
        let ours = g.exe(&lead).is_some() || known.is_some_and(|s| lead.as_ref().is_some_and(|v| s.ours.contains(v)));
        let before = |i: &Item| backup.as_ref().and_then(|b| b.find(i)).and_then(|s| s.before.clone());
        if lead.is_some() && !ours {
            // 命令換成別人的了，同一組的其他值就是它在用的，不能抽掉
            kept += usize::from(lead != before(&items[0]));
            continue;
        }
        // 沒有備份又看不出是我們寫的，就不是我們的事
        if lead.is_none() && known.is_none() {
            continue;
        }
        for i in items.iter().rev() {
            let path = reg.path(i.key);
            let now = Reg::get(&path, i.name).map_err(reg_error)?;
            let (is_lead, before) = (i.key == g.command && i.name.is_empty(), before(i));
            let mine = match &now {
                None => false,
                Some(_) if is_lead => true,
                Some(v) => *v == Raw::new(&i.value),
            };
            if mine {
                reg.put(&path, i.name, before.as_ref()).map_err(reg_error)?;
            } else if now != before {
                kept += 1;
            }
        }
    }
    let created = backup.map_or_else(all_keys, |b| b.created);
    // 先刪裡面的
    let mut created: Vec<String> = created.into_iter().filter(|k| all_keys().contains(k)).collect();
    created.sort_by_key(|k| std::cmp::Reverse(k.len()));
    for k in created {
        Reg::drop_empty(&reg.path(&k)).map_err(reg_error)?;
    }
    reg.keep(None).map_err(reg_error)?;
    Ok(kept)
}

/// 兩個視窗同時按的時候排隊，不然會把對方剛寫的當成原值
fn alone<T>(f: impl FnOnce() -> T) -> T {
    let m: HANDLE = unsafe { CreateMutexW(None, false, windows::core::w!(r"Local\RustExplorer.Takeover")) }.unwrap_or_default();
    if !m.is_invalid() {
        unsafe { WaitForSingleObject(m, 10_000) };
    }
    let r = f();
    if !m.is_invalid() {
        unsafe {
            let _ = ReleaseMutex(m);
            let _ = CloseHandle(m);
        }
    }
    r
}

/// 讓 Windows 重新讀取，不必登出
fn notify() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

// ───────────── 命令列 ─────────────

pub enum Request {
    /// 由 Windows 要求開啟的資料夾
    Open(OsString),
    Restore,
    /// 登入時自動啟動
    Quiet,
}

pub fn request() -> Option<Request> {
    // 整個執行期間都有效
    let line = unsafe { GetCommandLineW() };
    parse(unsafe { line.as_wide() })
}

/// 直接讀原始的命令列：`"C:\"` 照一般規則會解成 `C:"`，而且路徑絕不能被當成其他參數。
fn parse(line: &[u16]) -> Option<Request> {
    let (space, quote) = (|c: &u16| *c == 32 || *c == 9, u16::from(b'"'));
    let after = |s: &[u16], end: &dyn Fn(&u16) -> bool| s.iter().position(end).unwrap_or(s.len());
    let rest = match line.strip_prefix(&[quote]) {
        Some(r) => &r[(after(r, &|c| *c == quote) + 1).min(r.len())..],
        None => &line[after(line, &space)..],
    };
    let rest = &rest[after(rest, &|c| !space(c))..];
    let (word, tail) = rest.split_at(after(rest, &space));
    match String::from_utf16(word).ok()?.as_str() {
        RESTORE => Some(Request::Restore),
        QUIET => Some(Request::Quiet),
        OPEN => {
            let tail = &tail[after(tail, &|c| !space(c))..];
            let tail = &tail[..tail.iter().rposition(|c| !space(c)).map_or(0, |i| i + 1)];
            let tail = tail.strip_prefix(&[quote]).unwrap_or(tail);
            Some(Request::Open(OsString::from_wide(tail.strip_suffix(&[quote]).unwrap_or(tail))))
        }
        _ => None,
    }
}

/// 給解除安裝程式和使用者用，自動啟動也一起移除，回傳結束代碼。指向另一個還在的程式時不歸我們管。
pub fn restore_now() -> i32 {
    let Some(exe) = super::update::own_exe() else { return 1 };
    let reg = Reg::user();
    let (r, auto) = alone(|| {
        let r = match state(&reg, &exe) {
            Ok(State::Other(p)) if p.exists() => Ok(false),
            Ok(_) => restore(&reg).map(|_| true),
            Err(e) => Err(io_message(&e)),
        };
        // 前面失敗也要做，能清多少算多少
        (r, startup::turn_off(&reg, &exe))
    });
    if r == Ok(true) {
        notify();
    }
    i32::from(r.is_err() || auto.is_err())
}

// ───────────── 給介面用 ─────────────

/// 要改什麼；None 是不動，true 是用這個程式
#[derive(Clone, Copy, Default, Debug)]
pub struct Job {
    pub folders: Option<bool>,
    pub startup: Option<bool>,
}

#[derive(Clone, Debug)]
pub enum Ask {
    /// 打開確認視窗
    Show,
    Run(Job),
}

/// 登錄指向、但已經不在了的程式
#[derive(Clone, Default, Debug)]
pub struct Broken {
    pub folders: Option<PathBuf>,
    pub startup: Option<PathBuf>,
}

pub enum Event {
    Broken(Broken),
    /// 成功時的說明可能是空的
    Done(Result<String, String>),
}

pub struct Takeover {
    exe: PathBuf,
    ctx: Context,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    seen: Option<(Instant, State, Startup)>,
    pub busy: bool,
}

impl Takeover {
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        let exe = super::update::own_exe().unwrap_or_default();
        let (t, c, me) = (tx.clone(), ctx.clone(), exe.clone());
        std::thread::spawn(move || {
            // 網路上的可能只是暫時連不到
            let gone = |p: &PathBuf| !is_remote(p) && !p.exists();
            let reg = Reg::user();
            let b = Broken {
                folders: if let Ok(State::Other(p)) = state(&reg, &me) { Some(p).filter(gone) } else { None },
                startup: if let Ok(Startup::Other(p)) = startup::state(&reg, &me) { Some(p).filter(gone) } else { None },
            };
            if (b.folders.is_some() || b.startup.is_some()) && usable(&me).is_ok() {
                let _ = t.send(Event::Broken(b));
                c.request_repaint();
            }
        });
        Takeover { exe, ctx: ctx.clone(), tx, rx, seen: None, busy: false }
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// 登錄現在的情況；其他程式也會改，所以每隔一下重讀
    pub fn state(&mut self) -> (State, Startup) {
        match &self.seen {
            Some((t, s, u)) if t.elapsed() < Duration::from_secs(1) => (s.clone(), u.clone()),
            _ => {
                let reg = Reg::user();
                let s = state(&reg, &self.exe).unwrap_or(State::Off);
                let u = startup::state(&reg, &self.exe).unwrap_or(Startup::Off);
                self.seen = Some((Instant::now(), s.clone(), u.clone()));
                (s, u)
            }
        }
    }

    pub fn run(&mut self, job: Job) {
        if std::mem::replace(&mut self.busy, true) {
            return;
        }
        let (tx, ctx, exe) = (self.tx.clone(), self.ctx.clone(), self.exe.clone());
        std::thread::spawn(move || {
            let reg = Reg::user();
            let r = alone(|| {
                match job.startup {
                    Some(true) => startup::turn_on(&reg, usable(&exe)?)?,
                    Some(false) => startup::turn_off(&reg, &exe)?,
                    None => {}
                }
                let text = match job.folders {
                    Some(true) => {
                        apply(&reg, usable(&exe)?)?;
                        tr!("已取代 Windows 檔案總管").to_owned()
                    }
                    Some(false) => match restore(&reg)? {
                        0 => tr!("已還原成 Windows 檔案總管").to_owned(),
                        n => trf!("已還原。有 {} 項之後被其他程式改過，所以沒有動", n),
                    },
                    // 開關自己就看得出結果
                    None => return Ok(String::new()),
                };
                notify();
                Ok(text)
            });
            let _ = tx.send(Event::Done(r));
            ctx.request_repaint();
        });
    }

    pub fn poll(&mut self) -> Option<Event> {
        let e = self.rx.try_recv().ok()?;
        if let Event::Done(_) = e {
            (self.busy, self.seen) = (false, None);
        }
        Some(e)
    }
}

/// 程式放在容易消失的地方時的提醒
pub fn risk(exe: &Path) -> Option<&'static str> {
    let me = sure_form(exe)?;
    let under = |d: PathBuf| sure_form(&d).is_some_and(|d| me.starts_with(&format!("{}\\", d.trim_end_matches('\\'))));
    if under(std::env::temp_dir()) {
        return Some(tr!("程式現在在暫存資料夾（可能是直接從壓縮檔裡執行的），隨時會被清掉。請先解壓縮並放到固定的位置，再從那裡執行。"));
    }
    if known_folder(Known::Downloads).is_some_and(under) {
        return Some(tr!("程式現在在「下載」資料夾，整理檔案時很容易一起刪掉。建議先移到固定的位置，再從那裡執行。"));
    }
    let removable = me.as_bytes().get(1) == Some(&b':') && unsafe { GetDriveTypeW(&HSTRING::from(format!("{}\\", &me[..2]))) } == 2;
    if removable || is_remote(exe) {
        return Some(tr!("程式現在在卸除式磁碟或網路位置，沒有連接時就打不開資料夾。建議先放到這台電腦的磁碟。"));
    }
    None
}

/// 登錄裡獨立的一塊，用完就刪
#[cfg(test)]
pub(super) struct Test(pub(super) Reg);

#[cfg(test)]
impl Test {
    pub(super) fn new(name: &str) -> Self {
        let base = format!(r"Software\RustExplorerTest-{}-{name}", std::process::id());
        Test(Reg::at(&format!(r"{base}\Classes"), &format!(r"{base}\Own"), &format!(r"{base}\Windows")))
    }
}

#[cfg(test)]
impl Drop for Test {
    fn drop(&mut self) {
        let base = self.0.classes.strip_suffix(r"\Classes").unwrap();
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(base)) };
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &HSTRING::from(base)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = r"C:\Apps\檔案 總管\explorer.exe";

    impl Test {
        fn get(&self, key: &str, name: &str) -> Option<Raw> {
            Reg::get(&self.0.path(key), name).unwrap()
        }
        fn text(&self, key: &str, name: &str) -> Option<String> {
            self.get(key, name)?.text()
        }
        fn set(&self, key: &str, name: &str, v: &Raw) {
            self.0.put(&self.0.path(key), name, Some(v)).unwrap();
        }
        fn state(&self) -> State {
            state(&self.0, Path::new(ME)).unwrap()
        }
        /// 我們會碰的所有東西現在的樣子
        fn look(&self) -> (Vec<Option<Raw>>, Vec<bool>, Option<Raw>) {
            let v = GROUPS.iter().flat_map(|g| g.items("")).map(|i| self.get(i.key, i.name)).collect();
            let k = all_keys().iter().map(|k| Reg::exists(&self.0.path(k)).unwrap()).collect();
            (v, k, Reg::get(&self.0.own, BACKUP).unwrap())
        }
    }

    #[test]
    fn on_and_off_again() {
        let t = Test::new("plain");
        let before = t.look();
        assert_eq!(t.state(), State::Off);
        apply(&t.0, ME).unwrap();
        assert_eq!(t.state(), State::On);
        assert_eq!(t.text(r"Directory\shell\open\command", "").unwrap(), format!(r#""{ME}" --shell-open "%1""#));
        assert_eq!(t.text(GROUPS[2].command, "").unwrap(), format!(r#""{ME}" --shell-new"#));
        assert_eq!(t.text(GROUPS[2].command, DELEGATE).unwrap(), "");
        assert_eq!(t.text(r"Drive\shell", "").unwrap(), "open");
        // 再按一次不可把自己寫的當成原值
        apply(&t.0, ME).unwrap();
        assert_eq!(restore(&t.0), Ok(0));
        assert_eq!(t.look(), before);
        assert_eq!(restore(&t.0), Ok(0));
    }

    #[test]
    fn old_values_come_back_exactly() {
        let t = Test::new("exact");
        let odd = Raw { kind: REG_EXPAND_SZ.0, data: Raw::new(r"%SystemRoot%\x.exe %1").data };
        t.set(r"Directory\shell\open\command", "", &odd);
        t.set(r"Directory\shell\open\command", DELEGATE, &Raw { kind: REG_BINARY.0, data: vec![1, 2, 255] });
        t.set(r"Directory\shell", "", &Raw { kind: REG_SZ.0, data: vec![110, 0] });
        t.set(r"Directory\shell\cmd", "", &Raw::new("別人的"));
        // 空的機碼也要留著；裡面有別的值的不能刪
        t.set(r"Drive\shell", "x", &Raw::new(""));
        t.0.put(&t.0.path(r"Drive\shell"), "x", None).unwrap();
        let before = t.look();
        apply(&t.0, ME).unwrap();
        assert_eq!(t.state(), State::On);
        assert_eq!(restore(&t.0), Ok(0));
        assert_eq!(t.look(), before);
        assert_eq!(t.text(r"Directory\shell\cmd", "").unwrap(), "別人的");
    }

    #[test]
    fn every_failure_rolls_back() {
        let t = Test::new("fail");
        t.set(r"Directory\shell", "", &Raw::new("none"));
        for again in [false, true] {
            if again {
                apply(&t.0, r"C:\old\explorer.exe").unwrap();
            }
            let before = t.look();
            let total = 1 + GROUPS.iter().map(|g| g.items("").len()).sum::<usize>();
            for n in 0..total as u32 {
                t.0.room.set(Some((n, true)));
                assert!(apply(&t.0, ME).is_err(), "{n}");
                assert_eq!(t.look(), before, "{again} {n}");
            }
            apply(&t.0, ME).unwrap();
            assert_eq!(restore(&t.0), Ok(0));
            assert_eq!(t.text(r"Directory\shell", "").unwrap(), "none");
        }
    }

    #[test]
    fn a_failed_roll_back_keeps_the_backup() {
        let t = Test::new("stuck");
        t.0.room.set(Some((4, false)));
        assert!(apply(&t.0, ME).unwrap_err().contains('\n'));
        t.0.room.set(None);
        assert_eq!(t.state(), State::Partial);
        assert_eq!(restore(&t.0), Ok(0));
        assert_eq!(t.state(), State::Off);
        assert!(all_keys().iter().all(|k| !Reg::exists(&t.0.path(k)).unwrap()));
    }

    #[test]
    fn later_changes_by_others_stay() {
        let t = Test::new("others");
        apply(&t.0, ME).unwrap();
        let other = Raw::new(r#""C:\Files\f.exe" "%1""#);
        t.set(GROUPS[2].command, "", &other);
        t.set(r"Drive\shell", "", &Raw::new("none"));
        assert_eq!(t.state(), State::Partial);
        assert_eq!(restore(&t.0), Ok(2));
        // 換了命令的那一組整組留著，抽掉空的 DelegateExecute 會害它失效
        assert_eq!((t.get(GROUPS[2].command, ""), t.text(GROUPS[2].command, DELEGATE)), (Some(other.clone()), Some("".into())));
        assert_eq!(t.text(r"Drive\shell", "").unwrap(), "none");
        assert_eq!(t.get(r"Drive\shell\open\command", ""), None);
        assert_eq!(t.get(r"Directory\shell", ""), None);
        // 之後再取代，別人的就是原值
        apply(&t.0, ME).unwrap();
        assert_eq!(restore(&t.0), Ok(0));
        assert_eq!(t.get(GROUPS[2].command, ""), Some(other));
    }

    #[test]
    fn moved_program_and_lost_backup() {
        let t = Test::new("moved");
        t.set(r"Directory\shell", "", &Raw::new("none"));
        apply(&t.0, r"D:\舊\a b.exe").unwrap();
        assert_eq!(t.state(), State::Other(r"D:\舊\a b.exe".into()));
        apply(&t.0, ME).unwrap();
        assert_eq!(t.state(), State::On);
        assert_eq!(restore(&t.0), Ok(0));
        assert_eq!(t.text(r"Directory\shell", "").unwrap(), "none");
        assert_eq!(t.state(), State::Off);

        for bad in [None, Some(Raw::new("{壞掉"))] {
            apply(&t.0, ME).unwrap();
            t.0.put(&t.0.own, BACKUP, bad.as_ref()).unwrap();
            assert_eq!(restore(&t.0), Ok(0));
            assert!(all_keys().iter().all(|k| !Reg::exists(&t.0.path(k)).unwrap()));
        }
    }

    #[test]
    fn command_lines() {
        let open = |s: &str| match parse(&s.encode_utf16().collect::<Vec<_>>()) {
            Some(Request::Open(p)) => p.into_string().unwrap(),
            Some(Request::Restore) => "還原".into(),
            Some(Request::Quiet) => "登入".into(),
            None => "一般".into(),
        };
        for p in [
            r"C:\", r"C:\a b\", r"\\nas\共用 區", r"C:\中文 資料夾", "C:\\a & b^%TEMP%';$(x)", r"C:\--restore-explorer", r"--script", "--startup", r"C:\a --after=1", r"C:\尾 ",
        ] {
            assert_eq!(open(&format!(r#""C:\x y\explorer.exe" --shell-open "{p}""#)), p);
            assert_eq!(open(&format!(r#"explorer.exe  --shell-open  "{p}" "#)), p);
        }
        assert_eq!(open(r"explorer.exe --shell-open C:\a b"), r"C:\a b");
        assert_eq!(open("explorer.exe --shell-open"), "");
        assert_eq!(open(r#""x" --restore-explorer"#), "還原");
        assert_eq!(open(r#""x" --startup"#), "登入");
        assert_eq!(open(r#""x" --startup "C:\a" --restore-explorer"#), "登入");
        // 只認第一個參數，資料夾名稱湊不出來
        for s in [r#""x" "C:\" --restore-explorer"#, r#""x" "--restore-explorer""#, "x", "", "\"", "x --shell-new", "x --shell-opener", r#""x" "C:\a" --startup"#, "x --startup=1"] {
            assert_eq!(open(s), "一般", "{s}");
        }
    }

    #[test]
    fn names_that_cannot_be_registered() {
        assert!(usable(Path::new(r"C:\100%1\explorer.exe")).is_err());
        assert!(usable(Path::new(r"C:\沒有\explorer.exe")).is_err());
        assert!(usable(&std::env::current_exe().unwrap()).is_ok());
        // 暫存資料夾可能是短檔名（GitHub 的主機就是），而不存在的檔案查不出長檔名，所以先換好
        let temp = PathBuf::from(sure_form(&std::env::temp_dir()).unwrap());
        assert!(risk(&temp.join(r"Temp1_a.zip\explorer.exe")).is_some());
        assert!(risk(&known_folder(Known::Downloads).unwrap().join("explorer.exe")).is_some());
        assert!(risk(Path::new(r"\\nas\a\explorer.exe")).is_some());
        assert_eq!(risk(Path::new(r"C:\Windows\explorer.exe")), None);
    }
}
