//! 快速存取、最近使用、我的最愛、磁碟、側邊欄樹狀子項目、在地化名稱。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Context;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::EnhancedStorage::{PKEY_DateAccessed, PKEY_Home_IsPinned, PKEY_Home_ItemFolderPathDisplay};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetFileAttributesW, GetLogicalDrives, GetLongPathNameW, GetVolumeInformationW,
    INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, FOLDERID_Desktop, FOLDERID_Documents,
    FOLDERID_Downloads, FOLDERID_Music, FOLDERID_NetworkFolder, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Recent,
    FOLDERID_Videos, IContextMenu, IEnumShellItems, IShellItem, IShellItem2, IShellLinkW, KF_FLAG_DEFAULT,
    KF_FLAG_DONT_VERIFY, SHCreateItemFromParsingName, SHGetKnownFolderItem, SHGetKnownFolderPath, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, SLGP_RAWPATH, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOWNORMAL,
};
use windows::core::{GUID, HSTRING, Interface, PCSTR, PWSTR};

use super::{netdrive, zipfs};
use super::listing::{self, lock};
use crate::model::{DriveInfo, Entry, EntryKind, Location};

#[derive(Clone, Debug)]
pub struct QuickItem {
    pub name: String,
    pub path: PathBuf,
    /// 「儲存在本機」或「文件\discord life\rel...」這類位置說明
    pub subtitle: String,
    pub pinned: bool,
}

#[derive(Clone, Debug)]
pub struct RecentItem {
    pub name: String,
    pub path: PathBuf,
    /// 所在位置的簡短說明，例如「下載」「下載\龍泡泡」
    pub location: String,
    pub accessed: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct TreeNode {
    pub name: String,
    pub location: Location,
    pub has_children: bool,
}

const QUICK_ACCESS: &str = "shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}";
fn on_this_pc() -> String {
    tr!("儲存在本機").to_owned()
}
const RECENT_LIMIT: usize = 50;
/// 背景工作超過這個時間視為卡住，允許重新開始
const STUCK: Duration = Duration::from_secs(30);

// ───────────── COM／Win32 小工具 ─────────────

/// 目前執行緒的 COM（STA）；離開時對稱釋放。
pub(super) struct Com(bool);
impl Com {
    pub(super) fn new() -> Self {
        // 沒有媒體的磁碟機不要跳出系統錯誤對話框（只影響這條執行緒）
        unsafe { SetThreadErrorMode(1, std::ptr::null_mut()) };
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok())
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

// windows crate 把它放在另一個很大的 feature（Diagnostics_Debug）裡，為一個函式不值得
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetThreadErrorMode(new: u32, old: *mut u32) -> i32;
}

/// 取走 Shell 配置的字串並釋放。
fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn item_text(item: &IShellItem, kind: SIGDN) -> Option<String> {
    take_pwstr(unsafe { item.GetDisplayName(kind) }.ok()?)
}

fn shell_item(parsing: &str) -> windows::core::Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing), None) }
}

/// 逐一列舉 Shell 資料夾的子項目；`f` 回傳 false 就停止。
fn each_item(folder: &IShellItem, mut f: impl FnMut(IShellItem) -> bool) -> windows::core::Result<()> {
    let en: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems)? };
    loop {
        let (mut one, mut n) = ([None], 0u32);
        // 列舉結束時回傳 S_FALSE（仍算成功），所以要看 n
        unsafe { en.Next(&mut one, Some(&mut n)) }?;
        match one[0].take() {
            Some(i) if n == 1 => {
                if !f(i) {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
    }
}

fn is_folder(item: &IShellItem) -> bool {
    // zip 也是 FOLDER，但帶有 STREAM
    unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) }.is_ok_and(|a| a.0 & (SFGAO_FOLDER | SFGAO_STREAM).0 == SFGAO_FOLDER.0)
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn exists_attr(p: &Path) -> bool {
    unsafe { GetFileAttributesW(&HSTRING::from(p.as_os_str())) != INVALID_FILE_ATTRIBUTES }
}

// ───────────── 已知資料夾 ─────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Known {
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
    Profile,
    Recent,
}

impl Known {
    /// 與檔案總管預設釘選的順序相同
    const LIBRARY: [Known; 6] =
        [Known::Desktop, Known::Downloads, Known::Documents, Known::Pictures, Known::Music, Known::Videos];
    fn guid(self) -> GUID {
        match self {
            Known::Desktop => FOLDERID_Desktop,
            Known::Downloads => FOLDERID_Downloads,
            Known::Documents => FOLDERID_Documents,
            Known::Pictures => FOLDERID_Pictures,
            Known::Music => FOLDERID_Music,
            Known::Videos => FOLDERID_Videos,
            Known::Profile => FOLDERID_Profile,
            Known::Recent => FOLDERID_Recent,
        }
    }
    /// Shell 還沒回答之前先用的名稱
    fn label(self) -> &'static str {
        match self {
            Known::Desktop => tr!("桌面"),
            Known::Downloads => tr!("下載"),
            Known::Documents => tr!("文件"),
            Known::Pictures => tr!("圖片"),
            Known::Music => tr!("音樂"),
            Known::Videos => tr!("影片"),
            Known::Profile | Known::Recent => "",
        }
    }
}

pub(super) fn known_folder(k: Known) -> Option<PathBuf> {
    static CACHE: LazyLock<Vec<Option<PathBuf>>> = LazyLock::new(|| {
        [
            Known::Desktop,
            Known::Downloads,
            Known::Documents,
            Known::Pictures,
            Known::Music,
            Known::Videos,
            Known::Profile,
            Known::Recent,
        ]
        .iter()
        .map(|k| {
            // DONT_VERIFY：資料夾可能被重新導向到網路，不能在 UI 執行緒上檢查存在
            let p = unsafe { SHGetKnownFolderPath(&k.guid(), KF_FLAG_DONT_VERIFY, None) }.ok()?;
            Some(PathBuf::from(take_pwstr(p)?))
        })
        .collect()
    });
    CACHE.get(k as usize).cloned().flatten()
}

/// 位置的簡短文字：已知資料夾底下用在地化名稱開頭，其他用完整路徑。
fn short_location(dir: &Path) -> String {
    let mut best: Option<(usize, String)> = None;
    for k in Known::LIBRARY {
        let Some(root) = known_folder(k) else { continue };
        let Ok(rest) = dir.strip_prefix(&root) else { continue };
        let depth = root.components().count();
        if best.as_ref().is_none_or(|(d, _)| depth > *d) {
            let name = display_name(&root);
            let text = if rest.as_os_str().is_empty() { name } else { format!("{name}\\{}", rest.display()) };
            best = Some((depth, text));
        }
    }
    best.map(|b| b.1).unwrap_or_else(|| dir.display().to_string())
}

// ───────────── 磁碟 ─────────────

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

fn drive_root(letter: char) -> PathBuf {
    PathBuf::from(format!("{letter}:\\"))
}

/// 只查登錄狀態，不會存取媒體或網路
fn drive_type(letter: char) -> u32 {
    unsafe { GetDriveTypeW(&HSTRING::from(format!("{letter}:\\"))) }
}

/// 磁碟根目錄、使用者資料夾與已知資料夾：從我們的介面不該被剪下、刪除或改名
pub fn is_protected(p: &Path) -> bool {
    use Known::*;
    let p = one_form(p);
    Path::new(&p).parent().is_none()
        || [Desktop, Downloads, Documents, Pictures, Music, Videos, Profile]
            .into_iter()
            .any(|k| known_folder(k).is_some_and(|d| one_form(&d) == p))
}

/// 同一個位置的不同寫法變成同一種：大小寫、`\\?\` 前綴、結尾的點與空白、短檔名。
fn one_form(p: &Path) -> String {
    sure_form(p).unwrap_or_else(|| tidy(p))
}

/// 同上，但有可能是短檔名而又查不出來時回傳 None。
pub(super) fn sure_form(p: &Path) -> Option<String> {
    let s = tidy(p);
    if !s.contains('~') {
        return Some(s);
    }
    // 短檔名要問磁碟才知道；網路上的不問，免得離線時卡住
    if is_remote(Path::new(&s)) {
        return None;
    }
    let (from, mut buf) = (HSTRING::from(s.as_str()), [0u16; 1024]);
    let n = unsafe { GetLongPathNameW(&from, Some(&mut buf)) } as usize;
    (n > 0 && n <= buf.len()).then(|| tidy(Path::new(&String::from_utf16_lossy(&buf[..n]))))
}

fn tidy(p: &Path) -> String {
    // Windows 會忽略每一段結尾的點和空白
    let s = super::ops::key(p).split('\\').map(|c| c.trim_end_matches([' ', '.'])).collect::<Vec<_>>().join("\\");
    if s.ends_with(':') { s + "\\" } else { s }
}

/// 網路磁碟機的代號；UNC 路徑與其他磁碟回傳 None
pub fn network_drive(p: &Path) -> Option<char> {
    listing::drive_letter(p).filter(|&c| drive_type(c) == DRIVE_REMOTE)
}

/// UNC 或網路磁碟機：可能很慢或離線，UI 執行緒不可碰
pub fn is_remote(p: &Path) -> bool {
    match listing::drive_letter(p) {
        Some(c) => drive_type(c) == DRIVE_REMOTE,
        None => p.to_string_lossy().starts_with(r"\\"),
    }
}

pub(super) fn fixed_drives() -> Vec<PathBuf> {
    drive_letters().into_iter().filter(|&c| matches!(drive_type(c), DRIVE_FIXED | DRIVE_RAMDISK)).map(drive_root).collect()
}

fn drive_letters() -> Vec<char> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask >> i & 1 != 0).map(|i| (b'A' + i) as char).collect()
}

/// `probe` = false 時不碰磁碟，只給名稱（離線的網路磁碟機用）。沒有媒體的讀卡機回傳 None。
fn drive_entry(letter: char, kind: u32, probe: bool) -> Option<Entry> {
    let root = drive_root(letter);
    let type_name = match kind {
        DRIVE_REMOVABLE => tr!("卸除式磁碟"),
        DRIVE_REMOTE => tr!("網路磁碟機"),
        DRIVE_CDROM => tr!("光碟機"),
        DRIVE_RAMDISK => tr!("RAM 磁碟"),
        _ => tr!("本機磁碟"),
    };
    let (mut label, mut info) = (String::new(), None);
    if probe {
        let h = HSTRING::from(root.as_os_str());
        let (mut vol, mut fs) = ([0u16; 261], [0u16; 64]);
        let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]);
        if unsafe { GetVolumeInformationW(&h, Some(&mut vol), None, None, None, Some(&mut fs)) }.is_ok() {
            label = text(&vol);
            let (mut total, mut free) = (0u64, 0u64);
            let _ = unsafe { GetDiskFreeSpaceExW(&h, Some(&mut free), Some(&mut total), None) };
            info = Some(DriveInfo { total, free, filesystem: text(&fs) });
        } else if kind == DRIVE_REMOVABLE {
            return None;
        }
    }
    if kind == DRIVE_REMOTE
        && let Some(share) = netdrive::label(letter)
    {
        label = share;
    }
    if label.is_empty() {
        label = type_name.to_owned();
    }
    let name = format!("{label} ({letter}:)");
    lock(&NAMES).insert(root.clone(), name.clone());
    Some(Entry {
        name,
        path: root,
        kind: EntryKind::Drive,
        size: None,
        modified: None,
        created: None,
        type_name: type_name.to_owned(),
        hidden: false,
        drive: info,
    })
}

fn load_drives(out: &Out) {
    let _com = Com::new();
    let kinds: Vec<(char, u32)> = drive_letters().into_iter().map(|c| (c, drive_type(c))).collect();
    let mut list: Vec<Entry> = kinds.iter().filter_map(|&(c, k)| drive_entry(c, k, k != DRIVE_REMOTE)).collect();
    out.send(Msg::Drives(list.clone()));
    // 離線的網路磁碟機可能要等很久，先顯示名稱，問到再補上容量
    let mut changed = false;
    for (c, _) in kinds.into_iter().filter(|x| x.1 == DRIVE_REMOTE) {
        if let Some(e) = drive_entry(c, DRIVE_REMOTE, true)
            && let Some(old) = list.iter_mut().find(|o| o.path == e.path)
        {
            *old = e;
            changed = true;
        }
    }
    if changed {
        out.send(Msg::Drives(list));
    }
    out.send(Msg::DrivesDone);
}

/// `\\wsl.localhost`、`\\wsl$`，而且這個使用者沒有安裝任何發行版。
/// 只要碰到這種路徑，Windows 就會跳出 WSL 安裝視窗，所以一律先擋下；這裡只查登錄檔。
pub fn wsl_missing(p: &Path) -> bool {
    let s = p.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\unc\").or_else(|| s.strip_prefix(r"\\")).unwrap_or("");
    let host = s.split('\\').next().unwrap_or("");
    matches!(host, "wsl.localhost" | "wsl$")
        && registry_string(r"Software\Microsoft\Windows\CurrentVersion\Lxss", "DefaultDistribution").is_none()
}

// ───────────── Shell 列舉（網路） ─────────────

pub(super) enum ShellRoot {
    Network,
    /// `\\server`：列出共用
    Server(PathBuf),
}

/// 在獨立的 STA 執行緒列舉，因為網路探索可能卡住；呼叫端自行決定等多久。
pub(super) fn enum_shell(root: ShellRoot, cancel: Arc<AtomicBool>) -> Receiver<Result<Entry, String>> {
    let (tx, rx) = channel();
    if matches!(&root, ShellRoot::Server(p) if wsl_missing(p)) {
        return rx;
    }
    std::thread::spawn(move || {
        let _com = Com::new();
        let (folder, kind) = match &root {
            ShellRoot::Network => (unsafe { SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None) }, tr!("電腦")),
            ShellRoot::Server(p) => (shell_item(p.to_string_lossy().trim_end_matches('\\')), tr!("檔案共用")),
        };
        let r = folder.and_then(|folder: IShellItem| {
            each_item(&folder, |item| {
                // 網路資料夾也會列出印表機、媒體裝置等；只有 \\ 開頭的才能瀏覽
                let path = item_text(&item, SIGDN_DESKTOPABSOLUTEPARSING).filter(|p| p.starts_with(r"\\"));
                if let Some(path) = path
                    && is_folder(&item)
                {
                    let path = PathBuf::from(path);
                    let name = item_text(&item, SIGDN_NORMALDISPLAY).unwrap_or_else(|| file_label(&path));
                    let e = Entry {
                        name,
                        path,
                        kind: EntryKind::Folder,
                        size: None,
                        modified: None,
                        created: None,
                        type_name: kind.into(),
                        hidden: false,
                        drive: None,
                    };
                    if tx.send(Ok(e)).is_err() {
                        return false;
                    }
                }
                !cancel.load(Ordering::Relaxed)
            })
        });
        // 「網路」列舉失敗（沒開網路探索）當成空的即可；指定的伺服器連不上才是錯誤
        if let (Err(e), ShellRoot::Server(p)) = (r, &root) {
            let _ = tx.send(Err(listing::friendly_error(&e, p)));
        }
    });
    rx
}

// ───────────── 快速存取與最近使用 ─────────────

/// 列舉「快速存取」：資料夾是釘選／常用，檔案是最近使用。
fn load_quick_access() -> windows::core::Result<(Vec<QuickItem>, Vec<RecentItem>)> {
    let (mut quick, mut recent) = (Vec::new(), Vec::new());
    each_item(&shell_item(QUICK_ACCESS)?, |item| {
        // 沒有檔案系統路徑的虛擬項目（例如釘選的資源回收筒）我們無法瀏覽
        let Some(path) = item_text(&item, SIGDN_FILESYSPATH).map(PathBuf::from) else { return true };
        if wsl_missing(&path) {
            return true;
        }
        let Ok(i2) = item.cast::<IShellItem2>() else { return true };
        // 檔案總管自己顯示的位置文字，例如「儲存在本機」「下載\龍泡泡」
        let place = unsafe { i2.GetString(&PKEY_Home_ItemFolderPathDisplay) }.ok().and_then(take_pwstr);
        let place = place.filter(|s| !s.is_empty());
        if is_folder(&item) {
            let pinned = unsafe { i2.GetBool(&PKEY_Home_IsPinned) }.is_ok_and(|b| b.as_bool());
            let name = item_text(&item, SIGDN_NORMALDISPLAY).unwrap_or_else(|| file_label(&path));
            let mut q = quick_item(path, name, pinned);
            q.subtitle = place.unwrap_or(q.subtitle);
            quick.push(q);
        } else {
            let accessed = listing::system_time(unsafe { i2.GetFileTime(&PKEY_DateAccessed) }.unwrap_or_default());
            let mut r = recent_item(path, accessed);
            r.location = place.unwrap_or(r.location);
            recent.push(r);
        }
        true
    })?;
    // 穩定排序：保留使用者自訂的釘選順序
    quick.sort_by_key(|q: &QuickItem| !q.pinned);
    Ok((quick, recent))
}

/// 語言和 Windows 不同時，已知資料夾改用自己的翻譯
fn own_name(p: &Path) -> Option<String> {
    if !crate::i18n::differs() {
        return None;
    }
    let k = Known::LIBRARY.into_iter().find(|&k| known_folder(k).is_some_and(|f| same_path(&f, p)))?;
    Some(k.label().to_owned())
}

fn quick_item(path: PathBuf, name: String, pinned: bool) -> QuickItem {
    let name = own_name(&path).unwrap_or(name);
    let known = Known::LIBRARY.into_iter().any(|k| known_folder(k).is_some_and(|p| same_path(&p, &path)));
    let subtitle = if known {
        if onedrive_dir().is_some_and(|o| path.starts_with(o)) { "OneDrive".into() } else { on_this_pc() }
    } else {
        path.parent().map(short_location).unwrap_or_default()
    };
    if known {
        lock(&NAMES).insert(path.clone(), name.clone());
    }
    QuickItem { name, path, subtitle, pinned }
}

fn recent_item(path: PathBuf, accessed: Option<SystemTime>) -> RecentItem {
    RecentItem {
        name: file_label(&path),
        location: path.parent().map(short_location).unwrap_or_default(),
        path,
        accessed,
    }
}

fn default_quick() -> Vec<QuickItem> {
    Known::LIBRARY
        .into_iter()
        .filter_map(|k| {
            let path = known_folder(k)?;
            Some(QuickItem { name: k.label().into(), path, subtitle: on_this_pc(), pinned: true })
        })
        .collect()
}

/// 讀出 .lnk 的目標，不解析（Resolve 會去找檔案、碰網路）。
fn link_target(link: &IShellLinkW, file: &IPersistFile, lnk: &Path) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    unsafe {
        file.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
    }
    let s = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0)?]);
    (!s.is_empty()).then(|| PathBuf::from(expand_env(&s)))
}

/// 捷徑指向資料夾時，回傳那個資料夾。會讀檔案，請在背景執行緒呼叫。
pub fn link_folder(lnk: &Path) -> Option<PathBuf> {
    let _com = Com::new();
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let target = link_target(&link, &link.cast().ok()?, lnk)?;
    // 不存在或連不上時交給系統處理，它會顯示原因並協助尋找
    (!wsl_missing(&target) && std::fs::metadata(&target).is_ok_and(|m| m.is_dir())).then_some(target)
}

/// 「最近使用的項目」資料夾中的捷徑：(捷徑, 目標, 捷徑修改時間)，新的在前。
fn recent_links(mut f: impl FnMut(PathBuf, PathBuf, Option<SystemTime>) -> bool) -> Option<()> {
    let dir = known_folder(Known::Recent)?;
    let mut links = Vec::new();
    listing::each_file(&dir, |fd| {
        let name = listing::file_name(fd);
        if !listing::is_dir(fd) && name.to_string_lossy().to_ascii_lowercase().ends_with(".lnk") {
            links.push((dir.join(name), listing::system_time(fd.ftLastWriteTime)));
        }
        true
    })
    .ok()?;
    links.sort_by(|a, b| b.1.cmp(&a.1));
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let file: IPersistFile = link.cast().ok()?;
    for (lnk, time) in links {
        if let Some(target) = link_target(&link, &file, &lnk)
            && !f(lnk, target, time)
        {
            break;
        }
    }
    Some(())
}

/// `shell` 為 None 表示快速存取列舉失敗，改讀 .lnk。Shell 給空清單時不可補：使用者可能關閉了最近使用。
fn finish_recent(shell: Option<Vec<RecentItem>>) -> Vec<RecentItem> {
    let mut seen = HashSet::new();
    let mut keep = |p: &Path| {
        // 網路上的檔案不檢查是否存在，避免離線時卡住
        seen.insert(p.to_string_lossy().to_lowercase())
            && !wsl_missing(p)
            && (is_remote(p) || std::fs::metadata(p).is_ok_and(|m| m.is_file()))
    };
    let mut out = match shell {
        Some(mut v) => {
            v.retain(|r| keep(&r.path));
            v
        }
        None => {
            let mut v = Vec::new();
            recent_links(|_, target, time| {
                if keep(&target) {
                    v.push(recent_item(target, time));
                }
                v.len() < RECENT_LIMIT
            });
            v
        }
    };
    out.sort_by(|a, b| b.accessed.cmp(&a.accessed));
    out.truncate(RECENT_LIMIT);
    out
}

// ───────────── Shell verb ─────────────

/// 對 Shell 項目執行右鍵選單命令，等同使用者在檔案總管按下該項。
fn invoke_verb(item: &IShellItem, verb: &str) -> windows::core::Result<()> {
    let verb = std::ffi::CString::new(verb).unwrap_or_default();
    unsafe {
        let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
        let h = CreatePopupMenu()?;
        let r = menu.QueryContextMenu(h, 0, 1, 0x7FFF, CMF_NORMAL).ok().and_then(|()| {
            menu.InvokeCommand(&CMINVOKECOMMANDINFO {
                cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                fMask: 0x400, // CMIC_MASK_FLAG_NO_UI
                hwnd: HWND::default(),
                lpVerb: PCSTR(verb.as_ptr().cast()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            })
        });
        let _ = DestroyMenu(h);
        r
    }
}

/// 在快速存取裡找到 `path` 對應的項目（unpin 之類的命令只存在於那裡）
fn quick_access_item(path: &Path, folder: bool) -> Option<IShellItem> {
    let mut found = None;
    each_item(&shell_item(QUICK_ACCESS).ok()?, |item| {
        if item_text(&item, SIGDN_FILESYSPATH).is_some_and(|p| same_path(Path::new(&p), path)) && is_folder(&item) == folder {
            found = Some(item);
        }
        found.is_none()
    })
    .ok()?;
    found
}

/// Shell 命令可能用本執行緒的訊息佇列非同步完成，離開前要給它機會。
fn pump_messages(time: Duration) {
    let end = Instant::now() + time;
    let mut msg = MSG::default();
    while Instant::now() < end {
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

// ───────────── OneDrive、我的最愛 ─────────────

fn registry_string(key: &str, value: &str) -> Option<String> {
    registry_string_at(HKEY_CURRENT_USER, key, value)
}

pub(super) fn registry_string_at(root: HKEY, key: &str, value: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(key),
            &HSTRING::from(value),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    r.ok().ok()?;
    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0)?])).filter(|s| !s.is_empty())
}

fn onedrive_dir() -> Option<PathBuf> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(registry_string(r"Software\Microsoft\OneDrive", "UserFolder").map(PathBuf::from))
        .chain(registry_string(r"Software\Microsoft\OneDrive\Accounts\Personal", "UserFolder").map(PathBuf::from))
        .find(|p| !p.as_os_str().is_empty() && !is_remote(p) && p.is_dir())
}

/// 檔案總管的我的最愛沒有公開 API，所以用自己的清單（每行一個路徑）
fn favorites_file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EXPLORER_CONFIG") {
        return Some(Path::new(&p).parent()?.join("favorites.txt"));
    }
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RustExplorer").join("favorites.txt"))
}

fn parse_favorites(text: &str) -> Vec<RecentItem> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| recent_item(PathBuf::from(l), None)).collect()
}

fn read_favorites() -> Vec<RecentItem> {
    parse_favorites(&favorites_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default())
}

/// 以檔案裡最新的為準來改，其他視窗加的不會不見；存不進去時只改這個視窗的。
fn edit_favorites(items: &mut Vec<RecentItem>, f: impl Fn(&mut Vec<RecentItem>)) {
    let saved = favorites_file().is_some_and(|file| {
        let new = |old: Option<&str>| {
            *items = parse_favorites(old.unwrap_or_default());
            f(items);
            // 空的也留一個換行，`store` 才分得出不是寫到一半
            if items.is_empty() { "\n".into() } else { items.iter().map(|i| format!("{}\n", i.path.display())).collect() }
        };
        crate::store::change(&file, new).is_ok()
    });
    if !saved {
        f(items);
    }
}

// ───────────── Places ─────────────

enum Msg {
    Quick(Vec<QuickItem>),
    Recent(Vec<RecentItem>),
    Favorites(Vec<RecentItem>),
    OneDrive(Option<PathBuf>),
    Drives(Vec<Entry>),
    Children(Location, Vec<TreeNode>),
    ShellDone,
    DrivesDone,
    /// verb 執行完，重新讀取
    Refresh,
}

#[derive(Clone)]
struct Out {
    tx: Sender<Msg>,
    ctx: Context,
}
impl Out {
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        self.ctx.request_repaint();
    }
}

/// 一種背景工作：同時最多一個，執行中又被要求時，結束後再跑一次。
#[derive(Default)]
struct Job {
    started: Option<Instant>,
    again: bool,
}
impl Job {
    fn begin(&mut self) -> bool {
        if self.started.is_some_and(|t| t.elapsed() < STUCK) {
            self.again = true;
            return false;
        }
        self.started = Some(Instant::now());
        self.again = false;
        true
    }
    /// 回傳是否需要再跑一次
    fn end(&mut self) -> bool {
        self.started = None;
        std::mem::take(&mut self.again)
    }
}

#[derive(Default)]
struct Children {
    nodes: Option<Vec<TreeNode>>,
    loading: bool,
    stale: bool,
}

pub struct Places {
    /// 快速存取：釘選在前，常用資料夾在後
    pub quick: Vec<QuickItem>,
    pub recent: Vec<RecentItem>,
    pub favorites: Vec<RecentItem>,
    /// 本機磁碟（kind = Drive）
    pub drives: Vec<Entry>,
    /// 有安裝 OneDrive 時的資料夾
    pub onedrive: Option<PathBuf>,

    out: Out,
    rx: Receiver<Msg>,
    shell_job: Job,
    drives_job: Job,
    drives_ready: bool,
    drive_mask: u32,
    drive_check: Instant,
    children: HashMap<Location, Children>,
}

impl Places {
    /// 立刻回傳；資料在背景載入。
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        let mut p = Places {
            // 先用預設的六個，避免第一個畫面是空的
            quick: default_quick(),
            recent: vec![],
            favorites: read_favorites(),
            drives: vec![],
            onedrive: None,
            out: Out { tx, ctx: ctx.clone() },
            rx,
            shell_job: Job::default(),
            drives_job: Job::default(),
            drives_ready: false,
            drive_mask: unsafe { GetLogicalDrives() },
            drive_check: Instant::now(),
            children: HashMap::new(),
        };
        p.refresh();
        p
    }

    /// 每個 frame 呼叫：收取背景結果。有更新時回傳 true。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::ShellDone => {
                    if self.shell_job.end() {
                        self.refresh_shell();
                    }
                    continue;
                }
                Msg::DrivesDone => {
                    if self.drives_job.end() {
                        self.refresh_drives();
                    }
                    continue;
                }
                Msg::Refresh => {
                    self.refresh_shell();
                    continue;
                }
                Msg::Quick(v) => self.quick = v,
                Msg::Recent(v) => self.recent = v,
                // 載入期間使用者可能增刪過，只更新仍在清單上的時間
                Msg::Favorites(v) => {
                    for new in v {
                        if let Some(old) = self.favorites.iter_mut().find(|f| f.path == new.path) {
                            *old = new;
                        }
                    }
                }
                Msg::OneDrive(v) => self.onedrive = v,
                Msg::Drives(v) => {
                    self.drives = v;
                    self.drives_ready = true;
                }
                Msg::Children(loc, nodes) => self.children_loaded(loc, nodes),
            }
            changed = true;
        }
        // 插拔隨身碟：這個查詢只讀核心的位元遮罩，很便宜
        if self.drive_check.elapsed() > Duration::from_secs(1) {
            self.drive_check = Instant::now();
            let mask = unsafe { GetLogicalDrives() };
            if mask != self.drive_mask {
                self.drive_mask = mask;
                self.refresh_drives();
            }
        }
        changed
    }

    /// 系統通知有磁碟插入或移除（包含讀卡機換卡，磁碟機代號不會變）。
    pub fn drives_plugged(&mut self) {
        self.drive_mask = unsafe { GetLogicalDrives() };
        self.refresh_drives();
    }

    /// 本機磁碟機代號還在不在；網路路徑一律當作在。
    pub fn drive_present(&self, p: &Path) -> bool {
        match listing::drive_letter(p) {
            Some(c) => self.drive_mask >> (c.to_ascii_uppercase() as u32 - 'A' as u32) & 1 != 0,
            None => true,
        }
    }

    /// 換了語言：先前記住的名稱全部重查。
    pub fn renamed(&mut self) {
        lock(&NAMES).clear();
        self.quick = default_quick();
        self.children.clear();
        self.refresh();
    }

    /// 重新在背景載入全部。
    pub fn refresh(&mut self) {
        self.refresh_shell();
        self.refresh_drives();
        self.children.values_mut().for_each(|c| c.stale = true);
    }

    fn refresh_shell(&mut self) {
        if !self.shell_job.begin() {
            return;
        }
        let out = self.out.clone();
        let favorites = self.favorites.clone();
        std::thread::spawn(move || {
            let _com = Com::new();
            let (quick, recent) = match load_quick_access() {
                Ok((q, r)) => (q, Some(r)),
                Err(_) => (vec![], None),
            };
            out.send(Msg::Quick(if quick.is_empty() { default_quick() } else { quick }));
            out.send(Msg::OneDrive(onedrive_dir()));
            out.send(Msg::Recent(finish_recent(recent)));
            let fav = favorites
                .into_iter()
                .map(|f| {
                    let time = if is_remote(&f.path) { None } else { std::fs::metadata(&f.path).ok() };
                    RecentItem { accessed: time.and_then(|m| m.modified().ok()), ..f }
                })
                .collect();
            out.send(Msg::Favorites(fav));
            out.send(Msg::ShellDone);
        });
    }

    fn refresh_drives(&mut self) {
        if self.drives_job.begin() {
            let out = self.out.clone();
            std::thread::spawn(move || load_drives(&out));
        }
    }

    /// 在 STA 背景執行緒執行 Shell 命令，完成後重新整理。
    fn run_verb(&self, work: impl FnOnce() + Send + 'static) {
        let out = self.out.clone();
        std::thread::spawn(move || {
            let _com = Com::new();
            work();
            pump_messages(Duration::from_millis(600));
            out.send(Msg::Refresh);
        });
    }

    pub fn pin(&mut self, p: &Path) {
        // 已釘選時再送 pintohome 在某些版本會變成取消釘選
        if self.is_pinned(p) {
            return;
        }
        self.quick.retain(|q| !same_path(&q.path, p));
        let at = self.quick.iter().take_while(|q| q.pinned).count();
        self.quick.insert(at, quick_item(p.to_path_buf(), display_name(p), true));
        let p = p.to_path_buf();
        self.run_verb(move || {
            if let Ok(item) = shell_item(&p.to_string_lossy()) {
                let _ = invoke_verb(&item, "pintohome");
            }
        });
    }

    pub fn unpin(&mut self, p: &Path) {
        self.quick.retain(|q| !same_path(&q.path, p));
        let p = p.to_path_buf();
        self.run_verb(move || {
            if let Some(item) = quick_access_item(&p, true) {
                let pinned = item
                    .cast::<IShellItem2>()
                    .and_then(|i| unsafe { i.GetBool(&PKEY_Home_IsPinned) })
                    .is_ok_and(|b| b.as_bool());
                // 沒釘選的常用資料夾，對應的命令是「從快速存取移除」
                let _ = invoke_verb(&item, if pinned { "unpinfromhome" } else { "removefromhome" });
            }
        });
    }

    pub fn is_pinned(&self, p: &Path) -> bool {
        self.quick.iter().any(|q| q.pinned && same_path(&q.path, p))
    }

    pub fn add_favorite(&mut self, p: &Path) {
        if !self.is_favorite(p) {
            edit_favorites(&mut self.favorites, |v| {
                if !v.iter().any(|f| same_path(&f.path, p)) {
                    v.push(recent_item(p.to_path_buf(), None));
                }
            });
            self.refresh_shell();
        }
    }
    pub fn remove_favorite(&mut self, p: &Path) {
        edit_favorites(&mut self.favorites, |v| v.retain(|f| !same_path(&f.path, p)));
    }
    pub fn is_favorite(&self, p: &Path) -> bool {
        self.favorites.iter().any(|q| same_path(&q.path, p))
    }

    /// 只移除「最近使用」的紀錄，不會動到檔案本身。
    pub fn remove_recent(&mut self, p: &Path) {
        self.recent.retain(|r| !same_path(&r.path, p));
        let p = p.to_path_buf();
        self.run_verb(move || {
            // 快速存取中檔案的 "remove" 是「從最近使用中移除」；刪除檔案是另一個命令 "delete"
            if let Some(item) = quick_access_item(&p, false) {
                let _ = invoke_verb(&item, "remove");
            }
            let mut links = Vec::new();
            recent_links(|lnk, target, _| {
                if same_path(&target, &p) {
                    links.push(lnk);
                }
                true
            });
            for l in links {
                let _ = std::fs::remove_file(l);
            }
        });
    }

    /// 側邊欄展開用的子資料夾。尚未載入完成時回傳 None，並在背景開始載入。
    pub fn children(&mut self, loc: &Location) -> Option<Vec<TreeNode>> {
        match loc {
            Location::ThisPc => {
                return self.drives_ready.then(|| {
                    self.drives
                        .iter()
                        .map(|d| TreeNode {
                            name: d.name.clone(),
                            location: Location::Path(d.path.clone()),
                            has_children: d.drive.is_some(),
                        })
                        .collect()
                });
            }
            Location::Home | Location::Gallery | Location::Zip { .. } => return Some(vec![]),
            Location::Network | Location::Path(_) => {}
        }
        let c = self.children.entry(loc.clone()).or_default();
        if !c.loading && (c.nodes.is_none() || c.stale) {
            c.loading = true;
            c.stale = false;
            let (out, loc) = (self.out.clone(), loc.clone());
            std::thread::spawn(move || {
                let _com = Com::new();
                let nodes = load_children(&loc);
                out.send(Msg::Children(loc, nodes));
            });
        }
        // 過期的內容先繼續顯示，避免樹狀閃爍
        c.nodes.clone()
    }

    fn children_loaded(&mut self, loc: Location, nodes: Vec<TreeNode>) {
        // 剛變空或剛出現第一個子資料夾時，上一層的展開箭頭要跟著變
        let has = !nodes.is_empty();
        if let Some(up) = loc.parent()
            && let Some(up) = self.children.get_mut(&up)
            && let Some(n) = up.nodes.iter_mut().flatten().find(|n| n.location == loc)
        {
            n.has_children = has;
        }
        let c = self.children.entry(loc).or_default();
        c.nodes = Some(nodes);
        c.loading = false;
    }

    /// 讓某個位置的子項目快取失效
    pub fn invalidate_children(&mut self, dir: &Path) {
        if let Some(c) = self.children.get_mut(&Location::Path(dir.to_path_buf())) {
            c.stale = true;
        }
    }
}

fn load_children(loc: &Location) -> Vec<TreeNode> {
    let shell = |root| {
        // 逐筆等待上限；網路探索沒有回應時就用目前收到的
        let cancel = Arc::new(AtomicBool::new(false));
        let rx = enum_shell(root, cancel.clone());
        let end = Instant::now() + Duration::from_secs(12);
        let mut v = Vec::new();
        while let Ok(r) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if let Ok(e) = r {
                v.push(TreeNode { name: e.name, location: Location::Path(e.path), has_children: true });
            }
        }
        cancel.store(true, Ordering::Relaxed);
        v
    };
    let mut nodes = match loc {
        Location::Network => shell(ShellRoot::Network),
        Location::Path(p) if listing::is_server_root(p) => shell(ShellRoot::Server(p.clone())),
        Location::Path(p) => {
            let remote = is_remote(p);
            // 檢查每個子資料夾要開一次目錄；大量或網路時就保守地當作有
            let budget = Instant::now() + Duration::from_millis(300);
            let mut v = Vec::new();
            let _ = listing::each_file(p, |fd| {
                if listing::is_dir(fd) && !listing::is_hidden(fd) {
                    let path = p.join(listing::file_name(fd));
                    let local = if !remote && listing::may_be_localized(fd) { localized_folder(&path) } else { None };
                    v.push(TreeNode {
                        name: local.unwrap_or_else(|| file_label(&path)),
                        has_children: true,
                        location: Location::Path(path),
                    });
                }
                true
            });
            for n in v.iter_mut().filter(|_| !remote) {
                if Instant::now() > budget {
                    break;
                }
                if let Location::Path(p) = &n.location {
                    n.has_children = has_subfolder(p);
                }
            }
            v
        }
        _ => vec![],
    };
    nodes.sort_by_cached_key(|n| listing::natural_key(&n.name));
    nodes
}

fn has_subfolder(dir: &Path) -> bool {
    let (mut found, mut left) = (false, 500);
    let r = listing::each_file(dir, |fd| {
        found = listing::is_dir(fd) && !listing::is_hidden(fd);
        left -= 1;
        // 檔案太多時不值得整個看完，保守地當作有
        found |= left == 0;
        !found
    });
    r.is_ok() && found
}

// ───────────── 顯示名稱 ─────────────

/// 在地化名稱的全域快取，由背景執行緒填入。
static NAMES: LazyLock<Mutex<HashMap<PathBuf, String>>> = LazyLock::new(Default::default);

fn file_label(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// 有 desktop.ini 的資料夾向 Shell 詢問在地化名稱並記住。與檔名相同時回傳 None。只能在背景執行緒呼叫。
pub(super) fn localized_folder(p: &Path) -> Option<String> {
    if let Some(n) = own_name(p) {
        lock(&NAMES).insert(p.to_path_buf(), n.clone());
        return Some(n);
    }
    let name = if exists_attr(&p.join("desktop.ini")) {
        shell_item(&p.to_string_lossy()).ok().and_then(|i| item_text(&i, SIGDN_NORMALDISPLAY))
    } else {
        None
    };
    let name = name.filter(|n| !n.is_empty() && *n != file_label(p));
    let mut cache = lock(&NAMES);
    match &name {
        Some(n) => cache.insert(p.to_path_buf(), n.clone()),
        None => cache.remove(p),
    };
    name
}

/// 讓網址列各層的在地化名稱（例如「使用者」）就緒。只能在背景執行緒呼叫。
pub(super) fn prime_names(p: &Path) {
    if !is_remote(p) {
        for a in p.ancestors().filter(|a| a.file_name().is_some()) {
            localized_folder(a);
        }
    }
}

/// Shell 顯示名稱（在地化，如「下載」「本機磁碟 (C:)」），有快取。UI 執行緒可安全呼叫。
pub fn display_name(p: &Path) -> String {
    if let Some(n) = lock(&NAMES).get(p) {
        return n.clone();
    }
    if p.file_name().is_none() {
        // 磁碟根目錄：固定磁碟可以直接問，其他的等背景載入後才有完整名稱
        if let Some(c) = listing::drive_letter(p) {
            let kind = drive_type(c);
            return drive_entry(c, kind, kind == DRIVE_FIXED).map_or_else(|| format!("({c}:)"), |e| e.name);
        }
        // \\server\share → 「share (\\server)」
        let s = p.to_string_lossy();
        let s = s.trim_end_matches('\\');
        return match s.strip_prefix(r"\\").and_then(|r| r.split_once('\\')) {
            Some((server, share)) => format!(r"{share} (\\{server})"),
            None => s.to_owned(),
        };
    }
    for k in Known::LIBRARY {
        if known_folder(k).is_some_and(|f| f == p) {
            return k.label().to_owned();
        }
    }
    file_label(p)
}

// ───────────── 網址列文字 ─────────────

/// 展開 `%NAME%`；不存在的變數原樣保留。
pub(super) fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%').and_then(|j| Some((j, std::env::var(&after[..j]).ok()?))) {
            Some((j, v)) if j > 0 => {
                out.push_str(&v);
                rest = &after[j + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out + rest
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |k: usize| b.get(k).and_then(|c| (*c as char).to_digit(16));
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (hex(i + 1), hex(i + 2))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn named_location(name: &str) -> Option<Location> {
    let known = |k| known_folder(k).map(Location::Path);
    // 畫面上顯示的名稱，不論現在是哪種語言
    let page = [Location::Home, Location::Gallery, Location::ThisPc, Location::Network];
    if let Some(l) = page.into_iter().find(|l| l.title().eq_ignore_ascii_case(name)) {
        return Some(l);
    }
    if let Some(k) = Known::LIBRARY.into_iter().find(|k| k.label().eq_ignore_ascii_case(name)) {
        return known(k);
    }
    match name.to_lowercase().as_str() {
        "常用" | "首頁" | "快速存取" | "home" | "quick access" => Some(Location::Home),
        "圖庫" | "gallery" => Some(Location::Gallery),
        "本機" | "電腦" | "我的電腦" | "this pc" | "computer" | "my computer" => Some(Location::ThisPc),
        "網路" | "network" => Some(Location::Network),
        "桌面" | "desktop" => known(Known::Desktop),
        "下載" | "downloads" => known(Known::Downloads),
        "文件" | "documents" => known(Known::Documents),
        "圖片" | "pictures" => known(Known::Pictures),
        "音樂" | "music" => known(Known::Music),
        "影片" | "videos" => known(Known::Videos),
        "onedrive" => onedrive_dir().map(Location::Path),
        _ => None,
    }
}

/// `shell:Downloads`、`::{GUID}`：由 Shell 解析，再對應到我們認得的位置。
fn shell_location(text: &str) -> Option<Location> {
    let _com = Com::new();
    let item = shell_item(text).ok()?;
    if let Some(p) = item_text(&item, SIGDN_FILESYSPATH) {
        return Some(Location::Path(p.into()));
    }
    let id = item_text(&item, SIGDN_DESKTOPABSOLUTEPARSING)?.to_lowercase();
    let is = |guid: &str| id.ends_with(guid);
    if is("{20d04fe0-3aea-1069-a2d8-08002b30309d}") {
        Some(Location::ThisPc)
    } else if is("{f874310e-b6b7-47dc-bc84-b9e6b38f5903}") || is("{679f85cb-0220-4080-b29b-5540cc05aab6}") {
        Some(Location::Home)
    } else if is("{e88865ea-0e1c-4e20-9aa6-edcd0212c87c}") {
        Some(Location::Gallery)
    } else if is("{f02c1a0d-be21-4350-88b0-7367fc96ef3c}") {
        Some(Location::Network)
    } else {
        None
    }
}

/// 換成磁碟上真正的大小寫，標題與麵包屑才會好看，路徑比較也才一致。
pub(super) fn real_case(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::Prefix(_) => {
                out.push(c);
                if let Some(d) = listing::drive_letter(p) {
                    out = PathBuf::from(format!("{d}:"));
                }
            }
            std::path::Component::Normal(n) => {
                let name = listing::real_name(&out.join(n)).unwrap_or_else(|| n.to_owned());
                out.push(name);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Windows 傳來的資料夾路徑。名稱裡的 `%`、`~` 就是名稱，不能像網址列那樣展開。
pub fn resolve_folder(text: &std::ffi::OsStr) -> Option<Location> {
    let mut p = PathBuf::from(text);
    let s = text.to_string_lossy();
    if s.starts_with("::{") {
        return shell_location(&s);
    }
    if s.len() == 2 && s.ends_with(':') {
        p.push("\\");
    }
    if !p.is_absolute() && !listing::is_server_root(&p) {
        return None;
    }
    // 可能卡住，由背景載入回報錯誤
    if is_remote(&p) {
        return (!wsl_missing(&p)).then(|| resolve_remote(&p));
    }
    let ok = match p.try_exists() {
        Ok(found) => found,
        // 沒有權限或沒有媒體：位置存在，讓載入時顯示原因
        Err(e) => matches!(e.raw_os_error(), Some(5 | 21)),
    };
    ok.then(|| Location::Path(real_case(&std::path::absolute(&p).unwrap_or(p))))
}

/// 去掉結尾的反斜線，磁碟機根目錄除外
fn resolve_remote(p: &Path) -> Location {
    let s = p.to_string_lossy();
    let t = s.trim_end_matches('\\');
    if t.len() == s.len() || t.ends_with(':') { Location::Path(p.into()) } else { Location::Path(t.into()) }
}

/// 解析使用者在網址列輸入的文字：環境變數、`~`、引號、已知名稱（「下載」「本機」）、`shell:` 等。
pub fn resolve_text(text: &str) -> Option<Location> {
    let t = text.trim().trim_matches('"').trim();
    if t.is_empty() {
        return None;
    }
    if let Some(l) = named_location(t) {
        return Some(l);
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("shell:") || t.starts_with("::{") {
        return shell_location(t);
    }
    let mut s = if lower.starts_with("file:") {
        let rest = percent_decode(&t[5..]);
        match rest.strip_prefix("///").or_else(|| rest.strip_prefix("//localhost/")) {
            Some(local) => local.to_owned(),
            None => rest, // file://server/share → \\server\share
        }
    } else {
        expand_env(t)
    };
    if s.contains("://") {
        return None;
    }
    s = s.replace('/', "\\");
    if s == "~" || s.starts_with("~\\") {
        s = format!("{}{}", known_folder(Known::Profile)?.display(), &s[1..]);
    }
    // 「\Windows」指系統磁碟
    if s.starts_with('\\') && !s.starts_with(r"\\") {
        s = format!("{}{s}", std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()));
    }
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        s.push('\\');
    }
    // 相對路徑沒有意義：程式的工作目錄不是使用者看到的資料夾
    if !Path::new(&s).is_absolute() && !listing::is_server_root(Path::new(&s)) {
        return None;
    }
    if wsl_missing(Path::new(&s)) {
        return None;
    }
    // 網路路徑的檢查可能卡住，直接接受，由背景載入回報錯誤
    if is_remote(Path::new(&s)) {
        let trimmed = s.trim_end_matches('\\');
        let keep = if trimmed.ends_with(':') { s.as_str() } else { trimmed };
        return (!trimmed.is_empty()).then(|| Location::Path(keep.into()));
    }
    let p = std::path::absolute(&s).ok()?;
    let ok = match p.try_exists() {
        Ok(found) => found,
        // 沒有權限或沒有媒體：位置存在，讓載入時顯示原因
        Err(e) => matches!(e.raw_os_error(), Some(5 | 21)),
    };
    if !ok && let Some(file) = p.ancestors().skip(1).find(|a| zipfs::is_zip(a) && a.is_file()) {
        let inner = p.strip_prefix(file).ok()?.to_path_buf();
        return Some(Location::Zip { file: real_case(file), inner });
    }
    ok.then(|| Location::Path(real_case(&p)))
}

#[cfg(test)]
mod tests {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;

    use super::*;

    /// 只檢查字串與登錄檔，不會真的存取路徑
    #[test]
    fn wsl_paths_are_recognised() {
        assert!(!wsl_missing(Path::new(r"\\server\wsl$")));
        assert!(!wsl_missing(Path::new(r"C:\wsl.localhost")));
        let a = wsl_missing(Path::new(r"\\wsl.localhost"));
        for p in [r"\\WSL$\Ubuntu", r"\\?\UNC\wsl.localhost\x", "//wsl.localhost/x"] {
            assert_eq!(wsl_missing(Path::new(p)), a, "{p}");
        }
        assert_eq!(resolve_text(r"\\wsl.localhost").is_none(), a);
    }

    #[test]
    fn protected_in_any_spelling() {
        let d = known_folder(Known::Downloads).unwrap();
        let s = d.display().to_string();
        for p in [s.clone(), s.to_uppercase(), s.to_lowercase(), format!(r"\\?\{s}"), format!(r"{s}\"), format!("{s}. "), s.replace('\\', "/")] {
            assert!(is_protected(Path::new(&p)), "{p}");
        }
        for p in [r"C:\", "c:", r"\\?\C:\", r"\\server\share\"] {
            assert!(is_protected(Path::new(p)), "{p}");
        }
        for p in [format!("{s}2"), format!(r"{s}\a"), r"C:\a~1".into(), r"\\server\share\DOWNLO~1".into()] {
            assert!(!is_protected(Path::new(&p)), "{p}");
        }
    }

    /// 系統有替這個資料夾產生短檔名時才測得到
    #[test]
    fn short_names_are_resolved() {
        let long = std::env::temp_dir().join(format!("explorer long name {}", std::process::id()));
        std::fs::create_dir_all(&long).unwrap();
        let mut buf = [0u16; 1024];
        let n = unsafe { GetShortPathNameW(&HSTRING::from(long.as_os_str()), Some(&mut buf)) } as usize;
        let short = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
        assert_eq!(one_form(&short), one_form(&long));
        std::fs::remove_dir(&long).unwrap();
    }

    #[test]
    fn resolves_text() {
        let path = |s: &str| match resolve_text(s) {
            Some(Location::Path(p)) => p.display().to_string(),
            o => format!("{o:?}"),
        };
        let home = std::env::var("USERPROFILE").unwrap();
        assert_eq!(path("c:"), r"C:\");
        assert_eq!(path(r" 'x"), "None");
        assert_eq!(path(r#" "c:\windows\SYSTEM32\" "#), r"C:\Windows\System32");
        assert_eq!(path("C:/Windows/../Windows"), r"C:\Windows");
        assert_eq!(path(r"\windows"), r"C:\Windows");
        assert_eq!(path("%SystemRoot%"), r"C:\Windows");
        assert_eq!(path("file:///C:/Program%20Files"), r"C:\Program Files");
        assert_eq!(path("~"), home);
        assert_eq!(path("%USERPROFILE%"), home);
        assert_eq!(path("下載"), known_folder(Known::Downloads).unwrap().display().to_string());
        assert_eq!(path("shell:Downloads"), path("downloads"));
        assert_eq!(path(r"\\server\share\"), r"\\server\share");
        assert_eq!(path("file://server/share"), r"\\server\share");
        assert_eq!(resolve_text("本機"), Some(Location::ThisPc));
        assert_eq!(resolve_text("shell:MyComputerFolder"), Some(Location::ThisPc));
        assert_eq!(resolve_text("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}"), Some(Location::Network));
        for bad in ["", "  ", "https://example.com", r"C:\不存在的東西", "Windows", "a|b", r"C:\a*b", "%"] {
            assert_eq!(resolve_text(bad), None, "{bad}");
        }
    }

    #[test]
    fn folders_from_windows_are_literal() {
        let d = std::env::temp_dir().join(format!("explorer-folder-{}", std::process::id()));
        let names = ["%TEMP%", "~", "a & b 'c' #%20", "--restore-explorer", " 中文 空白", "下載"];
        for n in names {
            let p = d.join(n);
            std::fs::create_dir_all(&p).unwrap();
            for t in [p.display().to_string(), format!(r"{}\", p.display())] {
                let Some(Location::Path(got)) = resolve_folder(t.as_ref()) else { panic!("{t}") };
                assert_eq!((got.file_name().unwrap(), one_form(&got)), (n.as_ref(), one_form(&p)));
            }
        }
        std::fs::remove_dir_all(&d).unwrap();
        let path = |s: &str| resolve_folder(s.as_ref());
        for root in [r"C:\", "C:", "c:\\"] {
            assert_eq!(path(root), Some(Location::Path(r"C:\".into())), "{root}");
        }
        assert_eq!(path(r"\\nas\共用 區\"), Some(Location::Path(r"\\nas\共用 區".into())));
        for bad in ["", "下載", "a", r"..\a", r"C:\沒有這個", "%TEMP%", "--script"] {
            assert_eq!(path(bad), None, "{bad}");
        }
    }

    #[test]
    fn env_and_percent() {
        assert_eq!(expand_env("100% %nope_x% a%"), "100% %nope_x% a%");
        assert_eq!(percent_decode("%E4%B8%8B%20a%zz%"), "下 a%zz%");
    }

    #[test]
    fn names() {
        assert_eq!(display_name(Path::new(r"\\nas\資料")), r"資料 (\\nas)");
        assert_eq!(display_name(Path::new(r"\\nas")), "nas");
        assert!(display_name(Path::new(r"C:\")).ends_with("(C:)"));
        assert_eq!(display_name(Path::new(r"C:\Windows")), "Windows");
        let d = known_folder(Known::Downloads).unwrap();
        assert_eq!(display_name(&d), "下載");
        assert_eq!(short_location(&d.join("a").join("b")), r"下載\a\b");
        assert_eq!(short_location(Path::new(r"C:\Windows")), r"C:\Windows");
    }

    /// 只在指定了測試用設定檔時執行，以免寫到使用者的清單。
    #[test]
    fn favorites_round_trip() {
        if std::env::var_os("EXPLORER_CONFIG").is_none() {
            return;
        }
        let mut p = Places::new(&Context::default());
        let f = Path::new(r"C:\Windows\測試 檔案.txt");
        p.add_favorite(f);
        p.add_favorite(f);
        assert!(p.is_favorite(Path::new(r"c:\windows\測試 檔案.TXT")));
        assert_eq!(read_favorites().iter().filter(|i| i.path == f).count(), 1);
        p.remove_favorite(f);
        assert!(read_favorites().iter().all(|i| i.path != f));
    }

    /// 唯讀列舉真實資料；只印數量，不印個人檔名。
    #[test]
    fn enumerates_places() {
        let mut p = Places::new(&Context::default());
        let s = Instant::now();
        while (p.shell_job.started.is_some() || p.drives_job.started.is_some()) && s.elapsed() < STUCK {
            p.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        println!(
            "{:?}：快速存取 {}（釘選 {}）、最近 {}、磁碟 {:?}、OneDrive {}",
            s.elapsed(), p.quick.len(), p.quick.iter().filter(|q| q.pinned).count(), p.recent.len(),
            p.drives.iter().map(|d| (&d.name, &d.drive)).collect::<Vec<_>>(), p.onedrive.is_some()
        );
        // GitHub 的測試主機是全新的帳號，不一定有快速存取
        assert!(!p.quick.is_empty() || std::env::var_os("CI").is_some());
        assert!(!p.drives.is_empty());
        assert!(p.recent.is_sorted_by(|a, b| a.accessed >= b.accessed));
        assert!(p.recent.iter().all(|r| !r.path.is_dir()));
        assert_eq!(p.children(&Location::ThisPc).unwrap().len(), p.drives.len());

        let users = Location::Path(r"C:\".into());
        let nodes = loop {
            p.poll();
            if let Some(n) = p.children(&users) {
                break n;
            }
            assert!(s.elapsed() < STUCK);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(nodes.iter().any(|n| n.name == "Windows" && n.has_children));
        assert!(!nodes.iter().any(|n| n.name == "$Recycle.Bin"));
        // 這個名稱是 Windows 給的
        if !crate::i18n::differs() {
            assert_eq!(display_name(Path::new(r"C:\Users")), "使用者");
        }
    }
}
