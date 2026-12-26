//! 自動更新：來源固定是專案的 GitHub Releases。
//!
//! 下載的檔案全部驗證過才寫到程式旁邊。執行中的 exe 不能覆寫但可以改名，所以先把它改名再放上新的。

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Cursor, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::Context;
use serde_json::Value;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegGetValueW, RegSetKeyValueW};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

use super::hash::{self, Algorithm, Hasher};
use super::http;
use super::ops::io_message;
use crate::store;

const LATEST: &str = "https://api.github.com/repos/weiwei54321/rust-explorer/releases/latest";
pub const PAGE: &str = "https://github.com/weiwei54321/rust-explorer/releases/";
const FILES: &str = "https://github.com/weiwei54321/rust-explorer/releases/download/";
/// 與插件的連網規則無關，只給更新用
const HOSTS: [&str; 3] = ["api.github.com", "github.com", "*.githubusercontent.com"];
const MAX_FILE: u64 = 200 << 20;
const MAX_INFO: usize = 2 << 20;
const MAX_NOTES: usize = 8000;
const DAY: u64 = 24 * 60 * 60;

/// 自動檢查的方式
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    Off,
    #[default]
    Notify,
    /// 換好檔案，下次啟動就是新版
    Auto,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Off, Mode::Notify, Mode::Auto];
    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => tr!("關閉##更新"),
            Mode::Notify => tr!("有新版時通知"),
            Mode::Auto => tr!("自動更新"),
        }
    }
}

// ───────────── 版本 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 4]);

impl Version {
    pub fn running() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version([0; 4]))
    }

    /// 取標籤裡的數字：「releases-1.1.1」「v1.2」。沒有數字，或數字後面還有字（1.2.0-beta）就當成看不出版本。
    pub fn parse(tag: &str) -> Option<Self> {
        let digits = &tag[tag.find(|c: char| c.is_ascii_digit())?..];
        let mut v = [0; 4];
        for (i, p) in digits.split('.').enumerate() {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *v.get_mut(i)? = p.parse().ok()?;
        }
        Some(Version(v))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}")?;
        if d > 0 { write!(f, ".{d}") } else { Ok(()) }
    }
}

// ───────────── 發佈資料 ─────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: String,
    url: String,
    pub size: u64,
    /// GitHub 提供的 SHA-256；沒有就無法核對
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: Version,
    pub notes: String,
    /// None = 認不出哪個附件是程式，只能請使用者自己下載
    pub asset: Option<Asset>,
}

#[derive(Clone, Debug, PartialEq)]
enum Latest {
    Release(Release),
    /// 標籤看不出版本
    Unknown(String),
    /// 沒有正式發佈的版本
    Nothing,
}

fn plain(s: &str, max: usize) -> String {
    s.replace("\r\n", "\n").chars().filter(|c| (*c == '\n' || !c.is_control()) && !crate::addons::bidi(*c)).take(max).collect()
}

fn parse(body: &[u8]) -> Result<Latest, String> {
    let bad = || tr!("看不懂 GitHub 的回應").to_owned();
    let v: Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let tag = v["tag_name"].as_str().ok_or_else(bad)?;
    if v["draft"] == true || v["prerelease"] == true {
        return Ok(Latest::Nothing);
    }
    let Some(version) = Version::parse(tag) else { return Ok(Latest::Unknown(plain(tag, 60).replace('\n', " "))) };
    let assets = v["assets"].as_array().map_or(&[][..], Vec::as_slice).iter().filter_map(asset).collect();
    Ok(Latest::Release(Release { version, notes: plain(v["body"].as_str().unwrap_or_default().trim(), MAX_NOTES), asset: pick(assets) }))
}

fn asset(v: &Value) -> Option<Asset> {
    let url = v["browser_download_url"].as_str().filter(|u| u.starts_with(FILES))?;
    let sha = v["digest"].as_str().and_then(|d| d.strip_prefix("sha256:"));
    Some(Asset {
        name: v["name"].as_str()?.to_owned(),
        url: url.to_owned(),
        size: v["size"].as_u64().filter(|n| (1..=MAX_FILE).contains(n))?,
        sha256: sha.filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_ascii_lowercase),
    })
    .filter(|_| v["state"].as_str().is_none_or(|s| s == "uploaded"))
}

/// 優先 explorer.exe；否則要剛好只有一個像是程式的 exe，再來是剛好只有一個 zip。
fn pick(all: Vec<Asset>) -> Option<Asset> {
    let other = |n: &str| {
        let n = n.replace("x86_64", "x64").replace("x86-64", "x64");
        ["setup", "install", "arm", "x86", "i686", "win32", "source", "src", "debug"].iter().any(|w| n.contains(w))
    };
    let only = |ext: &str| {
        let mut it = all.iter().filter(|a| {
            let n = a.name.to_ascii_lowercase();
            n.ends_with(ext) && !other(&n)
        });
        it.next().filter(|_| it.next().is_none())
    };
    all.iter().find(|a| a.name.eq_ignore_ascii_case("explorer.exe")).or_else(|| only(".exe")).or_else(|| only(".zip")).cloned()
}

// ───────────── 取得資料 ─────────────

#[derive(Clone)]
enum Source {
    Web,
    /// 開發腳本不連網
    #[cfg(debug_assertions)]
    None,
    /// 測試用：資料夾裡的 latest.json 和附件
    #[cfg(any(test, debug_assertions))]
    Folder(PathBuf),
}

fn get(url: &str, max: usize, time: Duration, seen: Option<Arc<AtomicU64>>) -> Result<http::Reply, String> {
    let r = http::Request {
        url: url.into(),
        body: None,
        headers: vec![],
        hosts: HOSTS.map(str::to_owned).to_vec(),
        deadline: Instant::now() + time,
    };
    // 網域寫死，又會驗證憑證，所以不檢查位址：有些代理程式會把所有網域都指到 198.18.x.x
    http::download(r, http::Limits { max, agent: "explorer-updater", seen, any_address: true })
}

fn status(code: u32) -> Result<(), String> {
    match code {
        200 => Ok(()),
        403 | 429 => Err(tr!("GitHub 暫時限制了連線次數，請一小時後再試").into()),
        n => Err(trf!("GitHub 回應了錯誤 {}", n)),
    }
}

impl Source {
    /// None = 還沒有發佈過
    fn latest(&self) -> Result<Option<Vec<u8>>, String> {
        match self {
            Source::Web => {
                let r = get(LATEST, MAX_INFO, Duration::from_secs(20), None)?;
                if r.status == 404 {
                    return Ok(None);
                }
                status(r.status).map(|()| Some(r.body))
            }
            #[cfg(debug_assertions)]
            Source::None => Err("開發腳本不連網".into()),
            #[cfg(any(test, debug_assertions))]
            Source::Folder(d) => fs::read(d.join("latest.json")).map(Some).map_err(|e| io_message(&e)),
        }
    }

    fn file(&self, a: &Asset, seen: &Arc<AtomicU64>) -> Result<Vec<u8>, String> {
        match self {
            Source::Web => {
                let r = get(&a.url, a.size as usize, Duration::from_secs(1800), Some(seen.clone()))?;
                status(r.status).map(|()| r.body)
            }
            #[cfg(debug_assertions)]
            Source::None => Err("開發腳本不連網".into()),
            #[cfg(any(test, debug_assertions))]
            Source::Folder(d) => fs::read(d.join(&a.name)).map_err(|e| io_message(&e)),
        }
    }
}

// ───────────── 驗證 ─────────────

fn sha256(b: &[u8]) -> Option<String> {
    let mut h = Hasher::new(Algorithm::Sha256)?;
    b.chunks(1 << 20).all(|c| h.update(c)).then(|| h.finish())?.map(|d| hash::hex(&d))
}

/// 下載的內容和 GitHub 說的一樣
fn check_download(a: &Asset, b: &[u8]) -> Result<(), String> {
    if b.len() as u64 != a.size {
        return Err(tr!("下載的檔案不完整，沒有更新").into());
    }
    match &a.sha256 {
        Some(want) if sha256(b).as_ref() != Some(want) => Err(tr!("下載的檔案和 GitHub 提供的 SHA-256 不同，已經丟棄").into()),
        _ => Ok(()),
    }
}

/// 從附件取出程式；ZIP 只看檔名是 explorer.exe 的那一個，裡面的路徑不拿來用。
fn program(name: &str, b: Vec<u8>) -> Result<Vec<u8>, String> {
    if !name.to_ascii_lowercase().ends_with(".zip") {
        return Ok(b);
    }
    let bad = |_| tr!("更新的壓縮檔打不開").to_owned();
    let mut z = zip::ZipArchive::new(Cursor::new(b)).map_err(|e| bad(e.to_string()))?;
    let is_program = |n: &str| n.rsplit(['/', '\\']).next().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"));
    let found: Vec<usize> = (0..z.len()).filter(|&i| z.name_for_index(i).is_some_and(|n| n.is_ok_and(|n| is_program(&n)))).collect();
    let [i] = found[..] else { return Err(tr!("更新的壓縮檔裡沒有 explorer.exe，或不只一個").into()) };
    let mut out = vec![];
    let f = z.by_index(i).map_err(|e| bad(e.to_string()))?;
    f.take(MAX_FILE + 1).read_to_end(&mut out).map_err(|e| bad(e.to_string()))?;
    if out.len() as u64 > MAX_FILE { Err(tr!("更新的檔案太大").into()) } else { Ok(out) }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// 這台電腦能執行的 64 位元 Windows 程式的資源區段；不是這種程式，或檔案被截斷，就是 None。
fn resources(b: &[u8]) -> Option<&[u8]> {
    let pe = u32_at(b, 0x3c).filter(|n| b.starts_with(b"MZ") && *n < 1 << 20)? as usize;
    let flags = u16_at(b, pe + 22)?;
    let ok = b.get(pe..pe + 4)? == b"PE\0\0"
        && u16_at(b, pe + 4)? == 0x8664
        && flags & 0x0002 != 0
        // 不是 DLL
        && flags & 0x2000 == 0
        && u16_at(b, pe + 24)? == 0x20b;
    if !ok {
        return None;
    }
    let table = pe + 24 + u16_at(b, pe + 20)? as usize;
    let count = u16_at(b, pe + 6).filter(|n| *n > 0)? as usize;
    let mut found = &b[..0];
    for s in (0..count).map(|i| table + i * 40) {
        let (size, at) = (u32_at(b, s + 16)? as usize, u32_at(b, s + 20)? as usize);
        let body = b.get(at..at + size)?;
        if b[s..s + 8] == *b".rsrc\0\0\0" {
            found = body;
        }
    }
    Some(found)
}

/// 程式檔裡寫的版本。直接找 VS_FIXEDFILEINFO：系統的函式可能改讀別的同名檔案或語言檔。
fn version_in(b: &[u8]) -> Option<Version> {
    // 識別碼和結構版本 1.0
    const MARK: [u8; 8] = [0xbd, 0x04, 0xef, 0xfe, 0, 0, 1, 0];
    let r = resources(b)?;
    let at = r.windows(8).position(|w| w == MARK)?;
    let n = |i: usize| u16_at(r, at + 8 + i * 2).map(u32::from);
    Some(Version([n(1)?, n(0)?, n(3)?, n(2)?]))
}

// ───────────── 換檔 ─────────────

fn beside(exe: &Path, tail: &str) -> PathBuf {
    let mut n = exe.file_name().unwrap_or_default().to_owned();
    n.push(tail);
    exe.with_file_name(n)
}

/// 同一時間只有一個視窗能更新；順便確認資料夾可以寫入。關閉時檔案自動消失。
fn lock(exe: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(beside(exe, ".updating"))
        .map_err(|e| match e.raw_os_error() {
            // 檔案正被別人開著
            Some(32) => tr!("另一個視窗正在更新").into(),
            _ if e.kind() == io::ErrorKind::PermissionDenied => {
                trf!("沒有權限寫入程式所在的資料夾「{}」，請到下載頁自己下載", folder(exe))
            }
            _ => io_message(&e),
        })
}

fn folder(exe: &Path) -> String {
    exe.parent().unwrap_or(exe).display().to_string()
}

/// 換下來的舊程式：explorer.old-0.exe。留著 .exe 才能直接執行，萬一換到一半斷電，點它就能救回。
fn old_name(exe: &Path, n: u32) -> PathBuf {
    exe.with_file_name(format!("{}.old-{n}.exe", exe.file_stem().unwrap_or_default().to_string_lossy()))
}

/// `p` 是換下來的舊程式的話，原本的程式檔在哪裡
fn original(p: &Path) -> Option<PathBuf> {
    let (stem, n) = p.file_name()?.to_str()?.strip_suffix(".exe")?.rsplit_once(".old-")?;
    let ok = !stem.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| p.with_file_name(format!("{stem}.exe")))
}

/// 平常執行的程式檔；現在跑的可能是換下來的舊程式
pub fn own_exe() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?;
    Some(original(&p).unwrap_or(p))
}

/// 上次換到一半就中斷，使用者改點舊程式：把原本的程式檔放回去
fn rescue(running: &Path, exe: &Path) {
    if exe.exists() {
        return;
    }
    // 先拿到鎖再看一次，別的視窗可能正好換到一半
    let Ok(_lock) = lock(exe) else { return };
    let new = beside(exe, ".new");
    if !exe.exists() && fs::read(running).and_then(|b| write(&new, &b)).is_ok() {
        let _ = fs::rename(&new, exe);
    }
}

/// 兩次改名之間沒有程式檔。ReplaceFileW 內部也是這樣做，還會多複製權限與屬性，沒有比較安全；
/// 所以把費時的事都在這之前做完，並讓舊檔可以直接執行。
fn swap(exe: &Path, new: &Path) -> Result<(), String> {
    // 舊的可能還有其他視窗在用而刪不掉，所以每次用不同名字
    let old = (0..1000).map(|i| old_name(exe, i)).find(|p| !p.exists()).ok_or(tr!("無法更新程式檔"))?;
    fs::rename(exe, &old).map_err(|e| io_message(&e))?;
    let Err(e) = fs::rename(new, exe) else { return Ok(()) };
    match fs::rename(&old, exe) {
        Ok(()) => Err(trf!("無法更新程式檔：{}。已經還原成原本的版本", io_message(&e))),
        Err(_) => Err(trf!("無法更新程式檔。原本的程式現在是「{}」，請把它改名回「{}」", old.display(), exe.display())),
    }
}

/// 刪掉以前更新留下的檔案；還有視窗在用的會留到下次
fn clean(exe: &Path) {
    let Ok(_lock) = lock(exe) else { return };
    let new = beside(exe, ".new");
    for f in exe.parent().and_then(|d| fs::read_dir(d).ok()).into_iter().flatten().flatten().map(|f| f.path()) {
        // 程式檔不在時，舊檔是唯一能救回的
        if f == new || exe.exists() && original(&f).as_deref() == Some(exe) {
            let _ = fs::remove_file(f);
        }
    }
}

/// 安裝檔（installer/RustExplorer.nsi）留下的解除安裝紀錄
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RustExplorer";

/// 用安裝檔裝的程式自己更新後，「設定 → 應用程式」裡的版本也要跟著改。
/// 沒有紀錄，或紀錄是另一個資料夾的那一份時，什麼都不做。
fn record_version(key: &str, exe: &Path, version: Version) {
    let key = HSTRING::from(key);
    let read = |name: &str| {
        let mut buf = [0u16; 1024];
        let mut size = size_of_val(&buf) as u32;
        let out = Some(buf.as_mut_ptr().cast());
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, &key, &HSTRING::from(name), RRF_RT_REG_SZ, None, out, Some(&mut size)) };
        r.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0)?]))
    };
    let here = read("InstallLocation").is_some_and(|d| d.trim_end_matches('\\').to_lowercase() == folder(exe).to_lowercase());
    let now = version.to_string();
    if !here || read("DisplayVersion").as_deref() == Some(&now) {
        return;
    }
    let text: Vec<u16> = now.encode_utf16().chain([0]).collect();
    let name = HSTRING::from("DisplayVersion");
    let _ = unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, &key, PCWSTR(name.as_ptr()), REG_SZ.0, Some(text.as_ptr().cast()), (text.len() * 2) as u32)
    };
}

struct Install<'a> {
    source: &'a Source,
    exe: &'a Path,
    running: Version,
    /// 使用者看過的那一版
    want: Version,
    /// 使用者沒有親自確認，條件要更嚴
    auto: bool,
    seen: &'a Arc<AtomicU64>,
}

enum Fail {
    /// 使用者看完說明後又發佈了更新的版本
    Changed(Box<Release>),
    Because(String),
}

impl From<String> for Fail {
    fn from(s: String) -> Self {
        Fail::Because(s)
    }
}

impl Install<'_> {
    /// 成功後程式檔就是新版；回傳它的版本
    fn run(&self) -> Result<Version, Fail> {
        let _lock = lock(self.exe)?;
        // 別的視窗可能已經換好了
        if let Some(v) = fs::read(self.exe).ok().and_then(|b| version_in(&b)).filter(|v| *v >= self.want && *v > self.running) {
            return Ok(v);
        }
        let latest = match self.source.latest()?.as_deref().map(parse).transpose()? {
            Some(Latest::Release(r)) if r.version >= self.want => r,
            _ => return Err(tr!("這一版已經從 GitHub 撤下").to_owned().into()),
        };
        if latest.version != self.want {
            return Err(Fail::Changed(Box::new(latest)));
        }
        if latest.version <= self.running {
            return Err(tr!("這不是比較新的版本").to_owned().into());
        }
        let a = latest.asset.ok_or(tr!("這一版沒有可以自動安裝的檔案").to_owned())?;
        if self.auto && a.sha256.is_none() {
            return Err(tr!("GitHub 沒有提供 SHA-256，無法核對，所以沒有自動更新").to_owned().into());
        }
        let b = self.source.file(&a, self.seen)?;
        check_download(&a, &b)?;
        let b = program(&a.name, b)?;
        if resources(&b).is_none() {
            return Err(tr!("下載的檔案不是 64 位元的 Windows 程式，或已經損壞").to_owned().into());
        }
        // 標籤和程式檔的版本不同時，換了之後會一直以為有新版
        match version_in(&b) {
            Some(v) if v != self.want => {
                return Err(trf!("這一版標示為 {}，但程式檔裡寫的是 {}，所以沒有更新", self.want, v).into());
            }
            None if self.auto => return Err(tr!("程式檔裡沒有版本資訊，所以沒有自動更新").to_owned().into()),
            _ => {}
        }
        let new = beside(self.exe, ".new");
        let done = write(&new, &b).map_err(|e| io_message(&e)).and_then(|()| swap(self.exe, &new));
        if done.is_err() {
            let _ = fs::remove_file(&new);
        }
        done?;
        Ok(self.want)
    }
}

/// 寫完再讀回來比對，避免磁碟問題或防毒軟體改掉內容
fn write(p: &Path, b: &[u8]) -> io::Result<()> {
    // 位置上可能有上次中斷留下的檔案，或別人放的連結；刪掉再新建才不會寫到別處
    match fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = OpenOptions::new().write(true).create_new(true).open(p)?;
    f.write_all(b)?;
    f.sync_all()?;
    drop(f);
    if fs::read(p)? == b { Ok(()) } else { Err(io::ErrorKind::InvalidData.into()) }
}

// ───────────── 記錄 ─────────────

/// 所有視窗共用：上次檢查的時間、略過的版本
#[derive(Clone, Debug, Default, PartialEq)]
struct Memo {
    last: u64,
    skip: Option<Version>,
    /// 上次自動下載的時間與檔案。失敗的話隔天才再試，不會每小時重新下載
    tried: Option<(u64, String)>,
}

impl Memo {
    fn parse(t: &str) -> Self {
        let get = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
        Memo {
            last: get("last").and_then(|v| v.parse().ok()).unwrap_or(0),
            skip: get("skip").and_then(Version::parse),
            tried: get("tried").and_then(|v| v.split_once(' ')).and_then(|(t, k)| Some((t.parse().ok()?, k.to_owned()))),
        }
    }
    fn load(dir: &Path) -> Self {
        store::read(&dir.join("update.txt")).ok().flatten().map(|t| Self::parse(&t)).unwrap_or_default()
    }
    /// 讀取、修改、寫回，期間其他視窗會等著。回傳改完的樣子；沒寫成功就是錯誤。
    fn change(dir: &Path, f: impl FnOnce(&mut Memo)) -> io::Result<Memo> {
        let mut m = Memo::default();
        store::change(&dir.join("update.txt"), |old| {
            m = Self::parse(old.unwrap_or_default());
            f(&mut m);
            m.text()
        })?;
        Ok(m)
    }
    fn text(&self) -> String {
        let skip = self.skip.map(|v| v.to_string()).unwrap_or_default();
        let tried = self.tried.as_ref().map(|(t, k)| format!("tried={t} {k}\n")).unwrap_or_default();
        format!("last={}\nskip={skip}\n{tried}", self.last)
    }
    /// 今天檢查過了
    fn fresh(&self, now: u64) -> bool {
        within_day(self.last, now)
    }
    /// 今天自動下載過這個檔案了
    fn tried(&self, key: &str, now: u64) -> bool {
        self.tried.as_ref().is_some_and(|(t, k)| k == key && within_day(*t, now))
    }
}

/// 時鐘被往回調時不要一直等下去
fn within_day(then: u64, now: u64) -> bool {
    then <= now && now - then < DAY
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

// ───────────── 給介面用 ─────────────

#[derive(Clone, Debug)]
pub enum Ask {
    Check,
    /// 打開更新視窗
    Show,
    Install,
    Skip,
    Page,
    /// 由 app.rs 執行：要先存好分頁
    Restart,
}

pub enum Phase {
    Idle,
    Checking,
    /// 已下載, 全部
    Installing(Arc<AtomicU64>, u64),
    /// 程式檔已經換好，重新啟動就生效
    Ready(Version),
}

enum Msg {
    Checked(Result<Latest, String>),
    Installed(Result<Version, Fail>),
}

pub struct Updater {
    source: Source,
    exe: PathBuf,
    /// None = 不留記錄
    dir: Option<PathBuf>,
    ctx: Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    /// 下次考慮自動檢查的時間；None = 這個程式不自動檢查
    next: Option<Instant>,
    memo: Memo,
    pub phase: Phase,
    /// 比目前新、使用者沒有略過的版本
    pub found: Option<Release>,
    /// 上次檢查的結果，或更新失敗的原因
    pub result: Option<Result<String, String>>,
    /// 這次是自動做的，失敗時不打擾
    auto: bool,
}

impl Updater {
    /// `script` = 開發腳本正在控制
    pub fn new(ctx: &Context, script: bool) -> Self {
        #[cfg(debug_assertions)]
        let source = match std::env::var_os("EXPLORER_UPDATE_FROM") {
            Some(d) => Source::Folder(d.into()),
            None if script => Source::None,
            None => Source::Web,
        };
        #[cfg(not(debug_assertions))]
        let source = Source::Web;
        let running = std::env::current_exe().unwrap_or_default();
        let exe = original(&running).unwrap_or_else(|| running.clone());
        let real = !script || !matches!(source, Source::Web) && std::env::var_os("EXPLORER_CONFIG").is_some();
        let dir = crate::settings::file().filter(|_| real).and_then(|f| Some(f.parent()?.to_path_buf()));
        // 開發版只有指定了測試資料夾才自動檢查
        let auto = !cfg!(debug_assertions) || std::env::var_os("EXPLORER_UPDATE_FROM").is_some();
        if auto {
            let exe = exe.clone();
            std::thread::spawn(move || {
                rescue(&running, &exe);
                // 執行換下來的舊檔時，版本不是安裝的那一版
                if running == exe {
                    record_version(UNINSTALL, &exe, Version::running());
                }
                // 等新版真的跑起來了才刪掉舊版
                std::thread::sleep(Duration::from_secs(10));
                clean(&exe);
            });
        }
        let mut u = Self::with(source, exe, dir, ctx);
        if auto {
            u.later(Duration::from_secs(8));
        }
        u
    }

    fn with(source: Source, exe: PathBuf, dir: Option<PathBuf>, ctx: &Context) -> Self {
        let (tx, rx) = channel();
        let memo = dir.as_deref().map(Memo::load).unwrap_or_default();
        let mut u = Updater {
            source,
            exe,
            ctx: ctx.clone(),
            tx,
            rx,
            next: None,
            memo,
            phase: Phase::Idle,
            found: None,
            result: None,
            auto: false,
            dir,
        };
        // 今天查過的結果還有效，新視窗也要看得到
        if let Some(Ok(Latest::Release(r))) = u.dir.as_deref().and_then(|d| fs::read(d.join("update.json")).ok()).map(|b| parse(&b)) {
            u.offer(r);
        }
        u
    }

    fn later(&mut self, d: Duration) {
        self.next = Some(Instant::now() + d);
        self.ctx.request_repaint_after(d);
    }

    /// 回傳有沒有記住
    fn change(&mut self, f: impl Fn(&mut Memo)) -> bool {
        let saved = self.dir.as_deref().map(|d| Memo::change(d, &f));
        let ok = !matches!(saved, Some(Err(_)));
        match saved {
            Some(Ok(m)) => self.memo = m,
            _ => f(&mut self.memo),
        }
        ok
    }

    fn offer(&mut self, r: Release) {
        self.found = (r.version > Version::running() && self.memo.skip != Some(r.version)).then_some(r);
    }

    pub fn last_check(&self) -> Option<SystemTime> {
        (self.memo.last > 0).then(|| UNIX_EPOCH + Duration::from_secs(self.memo.last))
    }

    pub fn busy(&self) -> bool {
        matches!(self.phase, Phase::Checking | Phase::Installing(..))
    }

    /// 每個 frame 呼叫一次
    pub fn poll(&mut self, mode: Mode) {
        while let Ok(m) = self.rx.try_recv() {
            self.phase = Phase::Idle;
            match m {
                Msg::Checked(r) => self.checked(r, mode),
                Msg::Installed(Ok(v)) => {
                    self.phase = Phase::Ready(v);
                    self.result = None;
                }
                Msg::Installed(Err(Fail::Changed(r))) => {
                    self.offer(*r);
                    self.result = Some(Err(tr!("剛剛又發佈了更新的版本，請看過說明再更新").into()));
                }
                Msg::Installed(Err(Fail::Because(e))) => self.result = Some(Err(e)),
            }
        }
        if self.next.is_some_and(|t| Instant::now() >= t) {
            self.later(Duration::from_secs(3600));
            if let Some(d) = &self.dir {
                self.memo = Memo::load(d);
            }
            if mode != Mode::Off && !matches!(self.phase, Phase::Ready(_)) && !self.busy() {
                if !self.memo.fresh(now()) {
                    self.check(true);
                } else if mode == Mode::Auto && self.found.is_some() {
                    self.install(true);
                }
            }
        }
    }

    fn checked(&mut self, r: Result<Latest, String>, mode: Mode) {
        // 沒有網路不算查過，之後再試
        if r.is_ok() {
            self.change(|m| m.last = now());
        }
        self.result = Some(match r {
            Err(e) => Err(e),
            Ok(Latest::Nothing) => Ok(tr!("還沒有正式發佈的版本").into()),
            Ok(Latest::Unknown(tag)) => Err(trf!("最新的發佈「{}」看不出版本", tag)),
            Ok(Latest::Release(r)) => {
                let v = r.version;
                if !self.auto && self.memo.skip == Some(v) {
                    // 自己按了檢查，就是想知道
                    self.change(|m| m.skip = None);
                }
                self.offer(r);
                match &self.found {
                    Some(_) => Ok(trf!("有新版 {}", v)),
                    None if v > Version::running() => Ok(trf!("已經略過 {}", v)),
                    None => Ok(tr!("已經是最新版").into()),
                }
            }
        });
        if self.auto && mode == Mode::Auto && self.found.is_some() {
            self.install(true);
        }
    }

    pub fn check(&mut self, auto: bool) {
        if self.busy() || matches!(self.phase, Phase::Ready(_)) {
            return;
        }
        (self.phase, self.auto, self.result) = (Phase::Checking, auto, None);
        let (source, tx, ctx, dir) = (self.source.clone(), self.tx.clone(), self.ctx.clone(), self.dir.clone());
        std::thread::spawn(move || {
            let r = source.latest().and_then(|b| match b {
                None => Ok(Latest::Nothing),
                Some(b) => {
                    let r = parse(&b)?;
                    if let Some(d) = dir {
                        let _ = store::write(&d.join("update.json"), &b);
                    }
                    Ok(r)
                }
            });
            let _ = tx.send(Msg::Checked(r));
            ctx.request_repaint();
        });
    }

    pub fn install(&mut self, auto: bool) {
        let Some(r) = self.found.as_ref().filter(|_| !self.busy()) else { return };
        let Some(a) = &r.asset else { return };
        if auto {
            let key = format!("{} {}", r.version, a.sha256.as_deref().unwrap_or("-"));
            // 開始前就記下，中途當掉也算一次；查看和記下是同一步，兩個視窗不會同時開始。
            // 記不下來就不自動下載，否則失敗時會一直重試
            let mine = Cell::new(false);
            let saved = self.change(|m| {
                mine.set(!m.tried(&key, now()));
                if mine.get() {
                    m.tried = Some((now(), key.clone()));
                }
            });
            if !saved || !mine.get() {
                return;
            }
        }
        let Some((r, a)) = self.found.as_ref().and_then(|r| Some((r, r.asset.as_ref()?))) else { return };
        let seen = Arc::new(AtomicU64::new(0));
        let (want, size) = (r.version, a.size);
        (self.phase, self.auto, self.result) = (Phase::Installing(seen.clone(), size), auto, None);
        let (source, exe, tx, ctx) = (self.source.clone(), self.exe.clone(), self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = Install { source: &source, exe: &exe, running: Version::running(), want, auto, seen: &seen }.run();
            let _ = tx.send(Msg::Installed(r));
            ctx.request_repaint();
        });
    }

    pub fn skip(&mut self) {
        if let Some(r) = self.found.take() {
            self.change(|m| m.skip = Some(r.version));
            self.result = Some(Ok(trf!("已經略過 {}", r.version)));
        }
    }

    /// 開啟新版；它會等這個程式結束才顯示視窗
    pub fn relaunch(&self) -> Result<(), String> {
        std::process::Command::new(&self.exe)
            .arg(format!("{AFTER}{}", std::process::id()))
            .spawn()
            .map(drop)
            .map_err(|e| trf!("無法重新啟動：{}", io_message(&e)))
    }
}

pub fn progress(seen: &AtomicU64, size: u64) -> f32 {
    (seen.load(Ordering::Relaxed) as f32 / size.max(1) as f32).min(1.0)
}

const AFTER: &str = "--after=";

/// 更新後重新啟動時，等舊的程式存好設定並結束。回傳是不是這種情況。
pub fn wait_for_old(args: &[String]) -> bool {
    let Some(pid) = args.iter().find_map(|a| a.strip_prefix(AFTER)?.parse().ok()) else { return false };
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 15_000);
            let _ = CloseHandle(h);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn versions_from_tags() {
        assert_eq!(v("releases-1.1.1"), v("v1.1.1"));
        assert_eq!(v("1.2"), v("1.2.0"));
        assert!(v("releases-1.10.0") > v("releases-1.9.9") && v("1.1.1") < v("1.2.0") && v("1.2.0.1") > v("1.2.0"));
        for t in ["releases", "", "1.2.0-beta", "1.2.0 rc1", "1..2", "1.2.3.4.5", "99999999999.0", "版本"] {
            assert_eq!(Version::parse(t), None, "{t}");
        }
        assert_eq!((v("2").to_string(), v("1.2.3.4").to_string()), ("2.0.0".into(), "1.2.3.4".into()));
        assert!(Version::running() > v("releases-1.1.1"));
    }

    fn json(tag: &str, files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let list: Vec<Value> = files
            .iter()
            .map(|(n, b, digest)| {
                let d = digest.then(|| format!("sha256:{}", sha256(b).unwrap()));
                serde_json::json!({"name": n, "size": b.len(), "state": "uploaded", "digest": d,
                    "browser_download_url": format!("{FILES}{tag}/{n}")})
            })
            .collect();
        serde_json::json!({"tag_name": tag, "draft": false, "prerelease": false, "body": "a\r\nb\u{202e}\u{7}", "assets": list})
            .to_string()
            .into_bytes()
    }

    fn release(b: &[u8]) -> Release {
        match parse(b).unwrap() {
            Latest::Release(r) => r,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reads_a_release() {
        let r = release(&json("releases-1.3.0", &[("explorer.exe", b"x", true)]));
        assert_eq!((r.version, r.notes.as_str()), (v("1.3.0"), "a\nb"));
        assert_eq!(r.asset.unwrap().sha256.unwrap().len(), 64);
        assert_eq!(parse(&json("releases", &[])).unwrap(), Latest::Unknown("releases".into()));
        for k in ["draft", "prerelease"] {
            let mut j: Value = serde_json::from_slice(&json("9.0.0", &[])).unwrap();
            j[k] = true.into();
            assert_eq!(parse(j.to_string().as_bytes()).unwrap(), Latest::Nothing);
        }
        assert!(parse(b"<html>").is_err() && parse(b"{}").is_err() && parse(b"[]").is_err());
    }

    #[test]
    fn picks_the_program() {
        let got = |names: &[&str]| {
            let files: Vec<_> = names.iter().map(|n| (*n, b"x".as_slice(), true)).collect();
            release(&json("1.0.0", &files)).asset.map(|a| a.name)
        };
        assert_eq!(got(&["a.zip", "other.exe", "Explorer.exe"]).as_deref(), Some("Explorer.exe"));
        assert_eq!(got(&["RustExplorer.exe", "RustExplorer-setup.exe", "a.zip"]).as_deref(), Some("RustExplorer.exe"));
        assert_eq!(got(&["RustExplorer-x86_64.zip", "RustExplorer-arm64.zip", "notes.txt"]).as_deref(), Some("RustExplorer-x86_64.zip"));
        // 安裝檔不能拿來換掉程式
        assert_eq!(got(&["RustExplorer-1.2.0-setup.exe", "explorer.exe"]).as_deref(), Some("explorer.exe"));
        assert_eq!(got(&["RustExplorer-1.2.0-setup.exe"]), None);
        assert_eq!(got(&["RustExplorer-Installer.exe", "Install.zip"]), None);
        assert_eq!(got(&["a.exe", "b.exe"]), None);
        assert_eq!(got(&["notes.txt"]), None);
    }

    #[test]
    fn records_the_version_of_this_copy() {
        use windows::Win32::System::Registry::RegDeleteTreeW;
        let key = format!(r"Software\RustExplorerTest-{}", std::process::id());
        let (k, n) = (HSTRING::from(&key), 64);
        let set = |name: &str, v: &str| {
            let t: Vec<u16> = v.encode_utf16().chain([0]).collect();
            let r = unsafe {
                RegSetKeyValueW(HKEY_CURRENT_USER, &k, &HSTRING::from(name), REG_SZ.0, Some(t.as_ptr().cast()), (t.len() * 2) as u32)
            };
            r.ok().unwrap();
        };
        let get = || {
            let mut b = [0u16; 64];
            let mut size = n * 2;
            let name = HSTRING::from("DisplayVersion");
            unsafe { RegGetValueW(HKEY_CURRENT_USER, &k, &name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr().cast()), Some(&mut size)) }.ok().ok()?;
            Some(String::from_utf16_lossy(&b[..size as usize / 2 - 1]))
        };
        record_version(&key, Path::new(r"C:\中文 App\explorer.exe"), v("1.3.0"));
        assert_eq!(get(), None);
        set("InstallLocation", r"c:\中文 app");
        set("DisplayVersion", "1.2.0");
        record_version(&key, Path::new(r"C:\other\explorer.exe"), v("1.3.0"));
        assert_eq!(get().as_deref(), Some("1.2.0"));
        record_version(&key, Path::new(r"C:\中文 App\explorer.exe"), v("1.3.0"));
        assert_eq!(get().as_deref(), Some("1.3.0"));
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &k) };
    }

    /// 附件的網址必須在這個專案底下，大小要合理
    #[test]
    fn refuses_foreign_assets() {
        let with = |k: &str, val: Value| {
            let mut j: Value = serde_json::from_slice(&json("1.0.0", &[("explorer.exe", b"x", true)])).unwrap();
            j["assets"][0][k] = val;
            release(j.to_string().as_bytes()).asset
        };
        for u in [
            "https://evil.com/explorer.exe",
            "http://github.com/weiwei54321/rust-explorer/releases/download/1/explorer.exe",
            "https://github.com/evil/rust-explorer/releases/download/1/explorer.exe",
            "https://github.com.evil.com/weiwei54321/rust-explorer/releases/download/1/explorer.exe",
        ] {
            assert_eq!(with("browser_download_url", u.into()), None, "{u}");
        }
        assert_eq!(with("size", (MAX_FILE + 1).into()), None);
        assert_eq!(with("size", 0.into()), None);
        assert_eq!(with("state", "starter".into()), None);
        assert_eq!(with("digest", "sha256:zz".into()).unwrap().sha256, None);
    }

    /// 轉址到別的網站時不會跟過去
    #[test]
    fn redirect_hosts() {
        let l = HOSTS.map(str::to_owned);
        for h in ["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"] {
            assert!(http::allowed(h, &l), "{h}");
        }
        for h in ["evil.com", "gist.github.com", "github.com.evil.com", "githubusercontent.com", "xgithubusercontent.com", "127.0.0.1"] {
            assert!(!http::allowed(h, &l), "{h}");
        }
        assert!(get("https://example.com/", 10, Duration::from_secs(5), None).is_err());
        assert!(get("http://github.com/", 10, Duration::from_secs(5), None).is_err());
    }

    /// 版本是 `ver` 的檔案：看起來像程式，只有一個資源區段
    fn exe(ver: Option<[u16; 4]>) -> Vec<u8> {
        let mut b = vec![0u8; 0x400];
        let put = |b: &mut Vec<u8>, at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(&mut b, 0, b"MZ");
        put(&mut b, 0x3c, &0x80u32.to_le_bytes());
        put(&mut b, 0x80, b"PE\0\0");
        for (at, n) in [(0x84, 0x8664u16), (0x86, 1), (0x94, 240), (0x96, 0x22), (0x98, 0x20b)] {
            put(&mut b, at, &n.to_le_bytes());
        }
        let s = 0x98 + 240;
        put(&mut b, s, b".rsrc\0\0\0");
        for (i, n) in [0x200u32, 0x1000, 0x200, 0x200].into_iter().enumerate() {
            put(&mut b, s + 8 + i * 4, &n.to_le_bytes());
        }
        let Some([v1, v2, v3, v4]) = ver else { return b };
        put(&mut b, 0x288, &0xFEEF_04BDu32.to_le_bytes());
        put(&mut b, 0x28c, &0x10000u32.to_le_bytes());
        for (at, n) in [(0x290, v2), (0x292, v1), (0x294, v4), (0x296, v3)] {
            put(&mut b, at, &n.to_le_bytes());
        }
        b
    }

    #[test]
    fn only_whole_64_bit_programs() {
        let good = exe(Some([1, 3, 0, 0]));
        assert_eq!(version_in(&good), Some(v("1.3.0")));
        assert_eq!(version_in(&exe(None)), None);
        let with = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            b
        };
        for (why, b) in [
            ("空的", vec![]),
            ("網頁", b"<!DOCTYPE html><html>".repeat(100)),
            ("被截斷", good[..0x300].to_vec()),
            ("只有開頭", good[..0x90].to_vec()),
            ("32 位元", with(0x84, &0x14cu16.to_le_bytes())),
            ("ARM", with(0x84, &0xaa64u16.to_le_bytes())),
            ("DLL", with(0x96, &0x2022u16.to_le_bytes())),
            ("PE 位置亂寫", with(0x3c, &u32::MAX.to_le_bytes())),
        ] {
            assert!(resources(&b).is_none(), "{why}");
        }
    }

    fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
        for (n, b) in files {
            z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn zip_paths_are_ignored() {
        let z = |f: &[(&str, &[u8])]| program("a.zip", zipped(f));
        assert_eq!(z(&[("docs/a.txt", b"t"), ("RustExplorer/explorer.exe", b"new")]).unwrap(), b"new");
        // 只拿內容，寫到哪裡由我們決定
        assert_eq!(z(&[("../../Windows/explorer.exe", b"new")]).unwrap(), b"new");
        assert!(z(&[("a.exe", b"x")]).is_err());
        assert!(z(&[("a/explorer.exe", b"x"), ("b/explorer.exe", b"y")]).is_err());
        assert!(program("a.zip", b"not a zip".to_vec()).is_err());
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("explorer-update-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(d.join("web")).unwrap();
            fs::write(d.join("explorer.exe"), exe(Some([1, 2, 0, 0]))).unwrap();
            Dir(d)
        }
        fn publish(&self, tag: &str, name: &str, b: &[u8], digest: bool) {
            fs::write(self.0.join("web").join(name), b).unwrap();
            fs::write(self.0.join("web/latest.json"), json(tag, &[(name, b, digest)])).unwrap();
        }
        fn exe(&self) -> PathBuf {
            self.0.join("explorer.exe")
        }
        fn install(&self, want: &str, auto: bool) -> Result<Version, String> {
            let source = Source::Folder(self.0.join("web"));
            let (exe, seen) = (self.exe(), Arc::default());
            let r = Install { source: &source, exe: &exe, running: v("1.2.0"), want: v(want), auto, seen: &seen }.run();
            r.map_err(|f| match f {
                Fail::Changed(r) => format!("changed {}", r.version),
                Fail::Because(s) => s,
            })
        }
        /// 程式還是原本的，也沒有留下暫存檔
        fn untouched(&self) {
            assert_eq!(fs::read(self.exe()).unwrap(), exe(Some([1, 2, 0, 0])));
            let mut n: Vec<_> = fs::read_dir(&self.0).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
            n.sort();
            assert_eq!(n, ["explorer.exe", "web"]);
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn installs_and_cleans_up() {
        let d = Dir::new("ok");
        let new = exe(Some([1, 3, 0, 0]));
        d.publish("releases-1.3.0", "RustExplorer.zip", &zipped(&[("x/explorer.exe", &new)]), true);
        assert_eq!(d.install("1.3.0", true), Ok(v("1.3.0")));
        assert_eq!(fs::read(d.exe()).unwrap(), new);
        assert_eq!(fs::read(d.0.join("explorer.old-0.exe")).unwrap(), exe(Some([1, 2, 0, 0])));
        // 另一個還在執行舊版的視窗也按了更新：不會再下載，也不會換回舊的
        fs::remove_dir_all(d.0.join("web")).unwrap();
        assert_eq!(d.install("1.3.0", false), Ok(v("1.3.0")));
        fs::write(d.0.join("explorer.old-mine.exe"), "x").unwrap();
        clean(&d.exe());
        assert!(!d.0.join("explorer.old-0.exe").exists() && d.0.join("explorer.old-mine.exe").exists());
        assert!(!d.0.join("explorer.exe.updating").exists());
    }

    #[test]
    fn refuses_bad_updates() {
        let d = Dir::new("bad");
        let new = exe(Some([1, 3, 0, 0]));
        // 雜湊不符
        d.publish("1.3.0", "explorer.exe", &new, true);
        let mut other = new.clone();
        other[0x3f0] = 1;
        fs::write(d.0.join("web/explorer.exe"), &other).unwrap();
        assert!(d.install("1.3.0", false).unwrap_err().contains("SHA-256"));
        d.untouched();
        // 長度不符
        fs::write(d.0.join("web/explorer.exe"), &new[..500]).unwrap();
        assert!(d.install("1.3.0", false).is_err());
        d.untouched();
        // 不是程式
        d.publish("1.3.0", "explorer.exe", b"<html>", true);
        assert!(d.install("1.3.0", false).is_err());
        d.untouched();
        // 標籤和程式檔的版本不同，包含比較舊的
        for n in [[1, 1, 0, 0], [1, 2, 0, 0], [1, 4, 0, 0]] {
            d.publish("1.3.0", "explorer.exe", &exe(Some(n)), true);
            assert!(d.install("1.3.0", false).is_err());
            d.untouched();
        }
        // 發佈的版本比使用者看到的舊、更新、或不比目前新
        d.publish("1.1.0", "explorer.exe", &new, true);
        assert!(d.install("1.3.0", false).is_err());
        assert!(d.install("1.1.0", false).is_err());
        d.publish("1.4.0", "explorer.exe", &new, true);
        assert_eq!(d.install("1.3.0", false).unwrap_err(), "changed 1.4.0");
        d.untouched();
    }

    #[test]
    fn automatic_updates_need_a_digest() {
        let d = Dir::new("digest");
        d.publish("1.3.0", "explorer.exe", &exe(Some([1, 3, 0, 0])), false);
        assert!(d.install("1.3.0", true).is_err());
        d.untouched();
        assert_eq!(d.install("1.3.0", false), Ok(v("1.3.0")));
        let d = Dir::new("noversion");
        d.publish("1.3.0", "explorer.exe", &exe(None), true);
        assert!(d.install("1.3.0", true).is_err());
        d.untouched();
    }

    #[test]
    fn a_failed_swap_is_undone() {
        let d = Dir::new("undo");
        assert!(swap(&d.exe(), &d.0.join("missing.new")).is_err());
        d.untouched();
    }

    /// 兩次改名之間斷電：點留下的舊程式就會放回原位
    #[test]
    fn interrupted_swap_can_be_rescued() {
        let d = Dir::new("rescue");
        let old = d.0.join("explorer.old-0.exe");
        assert_eq!(original(&old), Some(d.exe()));
        for n in ["explorer.exe", "explorer.old-.exe", "explorer.old-x.exe", ".old-1.exe", "explorer.old-1"] {
            assert_eq!(original(&d.0.join(n)), None, "{n}");
        }
        fs::rename(d.exe(), &old).unwrap();
        // 只剩舊檔時不可以把它清掉
        clean(&d.exe());
        assert!(old.exists());
        rescue(&old, &d.exe());
        assert_eq!(fs::read(d.exe()).unwrap(), exe(Some([1, 2, 0, 0])));
        // 程式檔在的時候不動它
        fs::write(&old, "x").unwrap();
        rescue(&old, &d.exe());
        clean(&d.exe());
        d.untouched();
    }

    #[test]
    fn failed_automatic_updates_wait_a_day() {
        let d = Dir::new("retry");
        let publish = |b: &[u8]| {
            d.publish("99.0.0", "explorer.exe", b, true);
            fs::write(d.0.join("web/explorer.exe"), "broken").unwrap();
        };
        publish(b"first");
        let ctx = Context::default();
        let open = || Updater::with(Source::Folder(d.0.join("web")), d.exe(), Some(d.0.join("cfg")), &ctx);
        let wait = |u: &mut Updater, mode| {
            while u.busy() {
                std::thread::sleep(Duration::from_millis(5));
                u.poll(mode);
            }
        };
        let mut a = open();
        a.check(true);
        wait(&mut a, Mode::Auto);
        assert!(matches!(a.result, Some(Err(_))) && a.found.is_some());
        // 同一個檔案今天不再自動下載，新視窗也一樣；自己按就不受限
        let mut b = open();
        for u in [&mut a, &mut b] {
            u.install(true);
            assert!(!u.busy());
        }
        b.install(false);
        assert!(b.busy());
        wait(&mut b, Mode::Auto);
        // 隔天可以再試一次
        Memo::change(&d.0.join("cfg"), |m| m.tried.as_mut().unwrap().0 -= DAY).unwrap();
        a.install(true);
        assert!(a.busy());
        wait(&mut a, Mode::Auto);
        // 重新上傳了不同的檔案，不用等
        publish(b"second");
        b.check(false);
        wait(&mut b, Mode::Notify);
        b.install(true);
        assert!(b.busy());
        wait(&mut b, Mode::Auto);
    }

    /// 好幾個視窗同時改記錄：不互相蓋掉，同一個檔案也只有一個會開始自動下載
    #[test]
    fn windows_share_the_record() {
        let d = Dir::new("share");
        let cfg = d.0.join("cfg");
        let started: usize = std::thread::scope(|s| {
            let all: Vec<_> = (0..8u64)
                .map(|i| {
                    let cfg = &cfg;
                    s.spawn(move || {
                        let mut mine = 0;
                        for _ in 0..10 {
                            Memo::change(cfg, |m| m.last += 1).unwrap();
                        }
                        if i == 0 {
                            Memo::change(cfg, |m| m.skip = Some(v("1.3.0"))).unwrap();
                        }
                        Memo::change(cfg, |m| {
                            if !m.tried("1.4.0 ab", 1000) {
                                (m.tried, mine) = (Some((1000, "1.4.0 ab".into())), 1);
                            }
                        })
                        .unwrap();
                        mine
                    })
                })
                .collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(started, 1);
        assert_eq!(Memo::load(&cfg), Memo { last: 80, skip: Some(v("1.3.0")), tried: Some((1000, "1.4.0 ab".into())) });
    }

    /// 記不下來就不自動下載；自己按還是可以
    #[test]
    fn no_automatic_download_without_a_record() {
        let d = Dir::new("norecord");
        d.publish("99.0.0", "explorer.exe", b"x", true);
        // 資料夾的位置上是一個檔案，所以寫不進去
        fs::write(d.0.join("cfg"), "x").unwrap();
        let ctx = Context::default();
        let mut u = Updater::with(Source::Folder(d.0.join("web")), d.exe(), Some(d.0.join("cfg")), &ctx);
        u.offer(release(&fs::read(d.0.join("web/latest.json")).unwrap()));
        u.install(true);
        assert!(!u.busy());
        u.install(false);
        assert!(u.busy());
        while u.busy() {
            std::thread::sleep(Duration::from_millis(5));
            u.poll(Mode::Notify);
        }
    }

    #[test]
    fn one_window_at_a_time() {
        let d = Dir::new("lock");
        d.publish("1.3.0", "explorer.exe", &exe(Some([1, 3, 0, 0])), true);
        let l = lock(&d.exe()).unwrap();
        assert!(d.install("1.3.0", false).is_err());
        drop(l);
        d.untouched();
        assert!(d.install("1.3.0", false).is_ok());
    }

    #[test]
    fn remembers_across_windows() {
        let d = Dir::new("memo");
        d.publish("99.0.0", "explorer.exe", &exe(None), true);
        let ctx = Context::default();
        let open = || Updater::with(Source::Folder(d.0.join("web")), d.exe(), Some(d.0.join("cfg")), &ctx);
        let wait = |u: &mut Updater| {
            while u.busy() {
                std::thread::sleep(Duration::from_millis(5));
                u.poll(Mode::Notify);
            }
        };
        let mut a = open();
        assert!(a.found.is_none() && a.last_check().is_none());
        a.check(true);
        wait(&mut a);
        assert!(a.found.is_some() && a.memo.fresh(now()));
        // 新視窗不必再查就知道
        let mut b = open();
        assert!(b.found.is_some() && b.last_check().is_some());
        b.skip();
        assert!(b.found.is_none() && open().found.is_none());
        // 自動檢查不再提起；自己按檢查會
        b.check(true);
        wait(&mut b);
        assert!(b.found.is_none());
        b.check(false);
        wait(&mut b);
        assert!(b.found.is_some());
        // 連不到時不算查過
        fs::remove_file(d.0.join("web/latest.json")).unwrap();
        let last = b.memo.last;
        b.check(true);
        wait(&mut b);
        assert!(matches!(b.result, Some(Err(_))) && b.memo.last == last && b.found.is_some());
    }

    #[test]
    fn once_a_day() {
        let m = Memo::parse("last=1000\nskip=1.3.0\n?");
        assert_eq!(m, Memo { last: 1000, skip: Some(v("1.3.0")), tried: None });
        assert!(m.fresh(1000) && m.fresh(1000 + DAY - 1) && !m.fresh(1000 + DAY) && !m.fresh(999));
        assert_eq!(Memo::parse(""), Memo::default());
        let m = Memo::parse("tried=1000 1.3.0 ab");
        assert!(m.tried("1.3.0 ab", 1001) && !m.tried("1.3.0 ab", 1000 + DAY) && !m.tried("1.3.0 cd", 1001) && !m.tried("1.4.0 ab", 1001));
    }

    #[test]
    fn restart_argument() {
        let a = |s: &str| wait_for_old(&[s.to_owned()]);
        assert!(a("--after=4294967295") && !a("--after=x") && !a(r"C:\") && !a("--cascade"));
    }
}
