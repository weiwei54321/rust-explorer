//! 接收從其他程式拖進來的檔案。winit 內建的版本不回報位置，所以自己註冊 IDropTarget。
//!
//! 拖曳期間把位置與按鍵存在這裡；app.rs 每個 frame 取出來轉成 egui 的滑鼠事件，
//! 之後就跟視窗內的拖放走同一條路。各面板用 `offer()` 回報放在這裡會怎樣。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::Context;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::*;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::UI::Shell::{CFSTR_SHELLIDLIST, CLSID_DragDropHelper, IDropTargetHelper};
use windows::core::{Ref, Result, implement};

use super::listing::lock;
use super::ops;

#[derive(Clone, Debug)]
pub struct Drag {
    pub paths: Vec<PathBuf>,
    /// 工作區像素
    pub pos: (i32, i32),
    pub ctrl: bool,
    pub shift: bool,
    /// 這一次是放開
    pub dropped: bool,
}

static STATE: Mutex<Option<Drag>> = Mutex::new(None);
static OFFER: AtomicU8 = AtomicU8::new(UNKNOWN);
/// 正在拖的是從我們視窗出去的檔案：此時畫面停住，沒有面板可以回報
static OWN: AtomicBool = AtomicBool::new(false);
/// 主視窗
static WINDOW: AtomicIsize = AtomicIsize::new(0);

const REFUSE: u8 = 0;
const COPY: u8 = 1;
const MOVE: u8 = 2;
const UNKNOWN: u8 = 3;

/// app.rs 每個 frame 開始時呼叫一次。
pub fn poll() -> Option<Drag> {
    let mut s = lock(&STATE);
    if s.as_ref().is_some_and(|d| d.dropped) { s.take() } else { s.clone() }
}

/// frame 開始時重設；之後由游標所在的面板回報。
pub fn reset_offer() {
    OFFER.store(REFUSE, Ordering::Relaxed);
}
/// 游標所在的位置可以放。
pub fn offer(copy: bool) {
    OFFER.store(if copy { COPY } else { MOVE }, Ordering::Relaxed);
}

/// 我們自己開始 OLE 拖曳的期間設為 true。
pub fn set_own(on: bool) {
    OWN.store(on, Ordering::Relaxed);
}

/// 從我們視窗拖檔案時，滑鼠現在的處境。
#[derive(Clone, Copy)]
struct Spot {
    /// 真正的滑鼠鍵還按著
    held: bool,
    /// 游標底下看得到的是我們的視窗
    over_us: bool,
    /// 使用中的仍是我們的視窗
    active: bool,
    /// 視窗佔滿螢幕，而且游標在螢幕邊緣停了一下
    edge: bool,
}

/// 是否該改由系統的拖放接手。滑鼠被我們的視窗捕捉，egui 的座標看不出上面疊著別的視窗，
/// 視窗最大化時座標更是永遠不會離開。
fn leaves(s: Spot) -> bool {
    s.held && (!s.over_us || !s.active || s.edge)
}

/// 從我們視窗拖檔案的期間，每個 frame 呼叫。切換視窗時滑鼠不一定有動，所以會定時重看。
pub fn leaving(ctx: &Context) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::*;
    /// 碰到邊緣的時間；經過邊緣去放側邊欄時不該打斷
    static EDGE: Mutex<Option<Instant>> = Mutex::new(None);

    ctx.request_repaint_after(Duration::from_millis(50));
    let us = HWND(WINDOW.load(Ordering::Relaxed) as *mut c_void);
    let mut p = POINT::default();
    if us.is_invalid() || unsafe { GetCursorPos(&mut p) }.is_err() {
        return false;
    }
    let (spot, edge) = unsafe {
        let under = GetAncestor(WindowFromPoint(p), GA_ROOT);
        let front = GetForegroundWindow();
        let spot = Spot {
            held: [VK_LBUTTON, VK_RBUTTON].iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0),
            over_us: under.is_invalid() || under == us,
            active: front.is_invalid() || process_of(front) == std::process::id(),
            edge: false,
        };
        (spot, at_screen_edge(us, p))
    };
    let mut since = lock(&EDGE);
    *since = edge.then(|| since.unwrap_or_else(Instant::now));
    let edge = since.is_some_and(|t| t.elapsed() > Duration::from_millis(300));
    let go = leaves(Spot { edge, ..spot });
    if go {
        *since = None;
    }
    go
}

fn at_screen_edge(us: HWND, p: POINT) -> bool {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsZoomed};
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut w = RECT::default();
    unsafe {
        if !GetMonitorInfoW(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() || GetWindowRect(us, &mut w).is_err() {
            return false;
        }
        let r = m.rcMonitor;
        let fills = IsZoomed(us).as_bool() || (w.left <= r.left && w.top <= r.top && w.right >= r.right && w.bottom >= r.bottom);
        fills && (p.x <= r.left || p.y <= r.top || p.x >= r.right - 1 || p.y >= r.bottom - 1)
    }
}

fn process_of(w: HWND) -> u32 {
    let mut pid = 0;
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(w, Some(&mut pid)) };
    pid
}

/// 游標底下的程式和我們一個有系統管理員權限、一個沒有。Windows 會擋掉兩者之間的拖放，而且不會說。
pub fn blocked_by_admin() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};
    fn admin(pid: u32) -> Result<bool> {
        unsafe {
            let p = windows::core::Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
            let mut t = HANDLE::default();
            OpenProcessToken(*p, TOKEN_QUERY, &mut t)?;
            let t = windows::core::Owned::new(t);
            let (mut e, mut n) = (TOKEN_ELEVATION::default(), 0);
            GetTokenInformation(*t, TokenElevation, Some(&mut e as *mut _ as *mut c_void), size_of::<TOKEN_ELEVATION>() as u32, &mut n)?;
            Ok(e.TokenIsElevated != 0)
        }
    }
    let mut p = POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return false;
    }
    let w = unsafe { WindowFromPoint(p) };
    let Ok(us) = admin(std::process::id()) else { return false };
    // 對方權限比較高時，連查詢都會被拒絕
    !w.is_invalid() && admin(process_of(w)).unwrap_or(true) != us
}

#[cfg(debug_assertions)]
pub fn simulate(d: Option<Drag>) {
    *lock(&STATE) = d;
}

pub fn files(data: &IDataObject) -> Vec<PathBuf> {
    let want = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0 as u32,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut m) = data.GetData(&want) else { return vec![] };
        let mut v = vec![];
        if m.tymed == TYMED_HGLOBAL.0 as u32 {
            let h = m.u.hGlobal;
            let p = GlobalLock(h) as *const u8;
            if !p.is_null() {
                v = ops::parse_hdrop(std::slice::from_raw_parts(p, GlobalSize(h)));
                let _ = GlobalUnlock(h);
            }
        }
        ReleaseStgMedium(&mut m);
        v
    }
}

/// 解壓縮軟體給的是暫存檔，放開後就會刪掉，但我們要等一下才開始複製，所以先留一份。
/// 檔案總管拖出來的資料另外帶有項目清單，那是使用者真正的檔案，照原本的方式處理。
fn is_short_lived(data: &IDataObject, paths: &[PathBuf]) -> bool {
    let temp = std::env::temp_dir();
    if !paths.iter().all(|p| p.starts_with(&temp)) {
        return false;
    }
    let shell = FORMATETC {
        cfFormat: unsafe { RegisterClipboardFormatW(CFSTR_SHELLIDLIST) } as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0 as u32,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe { data.QueryGetData(&shell) }.is_err()
}

/// 用硬連結保留一份，不佔空間也不花時間；不支援時才真的複製。
fn keep(paths: &[PathBuf]) -> std::io::Result<Vec<PathBuf>> {
    fn one(from: &Path, to: &Path) -> std::io::Result<()> {
        let m = std::fs::symlink_metadata(from)?;
        if m.is_dir() {
            std::fs::create_dir(to)?;
            for e in std::fs::read_dir(from)? {
                let e = e?;
                one(&e.path(), &to.join(e.file_name()))?;
            }
        } else if m.is_file() && std::fs::hard_link(from, to).is_err() {
            std::fs::copy(from, to)?;
        }
        Ok(())
    }
    let dir = super::zipfs::new_temp()?;
    paths
        .iter()
        .filter_map(|p| p.file_name().map(|n| (p, dir.join(n))))
        .map(|(p, to)| one(p, &to).map(|()| to))
        .collect()
}

/// 依面板的回報與來源允許的方式決定效果。
fn choose(offer: u8, allowed: u32, ctrl: bool) -> DROPEFFECT {
    let can = |e: DROPEFFECT| allowed & e.0 as u32 != 0;
    match offer {
        MOVE if can(DROPEFFECT_MOVE) && !ctrl => DROPEFFECT_MOVE,
        COPY | MOVE | UNKNOWN if can(DROPEFFECT_COPY) => DROPEFFECT_COPY,
        _ => DROPEFFECT_NONE,
    }
}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
    ctx: Context,
}

thread_local! {
    /// 顯示來源提供的半透明拖曳圖；COM 物件只屬於 UI 執行緒
    static HELPER: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }.ok();
}

fn with_helper(f: impl FnOnce(&IDropTargetHelper) -> Result<()>) {
    HELPER.with(|h| h.as_ref().map(f));
}

impl Target {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }

    fn update(&self, paths: Option<Vec<PathBuf>>, keys: u32, at: &POINTL, allowed: u32, dropped: bool) -> DROPEFFECT {
        let mut p = POINT { x: at.x, y: at.y };
        unsafe { _ = ScreenToClient(self.hwnd(), &mut p) };
        let mut s = lock(&STATE);
        let Some(paths) = paths.or_else(|| s.take().map(|d| d.paths)).filter(|p| !p.is_empty()) else {
            *s = None;
            return DROPEFFECT_NONE;
        };
        // 來源不允許搬走，或是用右鍵拖（原版會問要做什麼）：一律當成複製，來源不會消失
        let force = allowed & DROPEFFECT_MOVE.0 as u32 == 0 || keys & MK_RBUTTON.0 != 0;
        let ctrl = force || keys & MK_CONTROL.0 != 0;
        *s = Some(Drag { paths, pos: (p.x, p.y), ctrl, shift: !force && keys & MK_SHIFT.0 != 0, dropped });
        drop(s);
        self.ctx.request_repaint();
        let offer = if OWN.load(Ordering::Relaxed) { MOVE } else { OFFER.load(Ordering::Relaxed) };
        choose(offer, allowed, ctrl)
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        OFFER.store(UNKNOWN, Ordering::Relaxed);
        unsafe {
            let paths = data.as_ref().map(files).unwrap_or_default();
            *effect = self.update(Some(paths), keys.0, pt, (*effect).0 as u32, false);
            with_helper(|h| h.DragEnter(self.hwnd(), data.as_ref(), &POINT { x: pt.x, y: pt.y }, *effect));
        }
        Ok(())
    }
    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *effect = self.update(None, keys.0, pt, (*effect).0 as u32, false);
            with_helper(|h| h.DragOver(&POINT { x: pt.x, y: pt.y }, *effect));
        }
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        *lock(&STATE) = None;
        self.ctx.request_repaint();
        with_helper(|h| unsafe { h.DragLeave() });
        Ok(())
    }
    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            // 有些程式到放開的這一刻才真的準備好檔案，所以重新要一次
            let mut paths = data.as_ref().map(files).unwrap_or_default();
            let mut allowed = (*effect).0 as u32;
            let copy = DROPEFFECT_COPY.0 as u32;
            if OFFER.load(Ordering::Relaxed) != REFUSE
                && allowed & copy != 0
                && data.as_ref().is_some_and(|d| is_short_lived(d, &paths))
                && let Ok(kept) = keep(&paths)
            {
                // 留的那份和來源是同一個檔案，只能複製出去
                (paths, allowed) = (kept, copy);
            }
            let e = self.update(Some(paths), keys.0, pt, allowed, true);
            with_helper(|h| h.Drop(data.as_ref(), &POINT { x: pt.x, y: pt.y }, e));
            // 搬移由我們自己完成；回報「移動」的話，來源會再刪一次檔案
            *effect = if e == DROPEFFECT_MOVE { DROPEFFECT_NONE } else { e };
        }
        Ok(())
    }
}

// wine 沒有實作我們用的資料物件與 SHDoDragDrop；開發版改用這兩個，才測得到整個流程

#[cfg(debug_assertions)]
pub fn plain_data(paths: &[PathBuf]) -> Result<IDataObject> {
    use windows::Win32::UI::Shell::{IShellFolder, SHBindToParent, SHParseDisplayName};
    unsafe {
        let mut items = vec![];
        for p in paths {
            let mut id = std::ptr::null_mut();
            SHParseDisplayName(&windows::core::HSTRING::from(p.as_path()), None, &mut id, 0, None)?;
            items.push(id as *const _);
        }
        let mut last = vec![std::ptr::null_mut(); items.len()];
        let mut dir: Option<IShellFolder> = None;
        for (id, l) in items.iter().zip(&mut last) {
            dir = Some(SHBindToParent(*id, Some(l))?);
        }
        let last: Vec<_> = last.into_iter().map(|p| p as *const _).collect();
        dir.ok_or(E_INVALIDARG)?.GetUIObjectOf(HWND::default(), &last, None)
    }
}

#[cfg(debug_assertions)]
pub fn plain_drag(data: &IDataObject, allowed: DROPEFFECT) -> Result<DROPEFFECT> {
    use windows::Win32::System::SystemServices::MK_LBUTTON;
    use windows::core::{BOOL, HRESULT};
    #[implement(IDropSource)]
    struct Source;
    impl IDropSource_Impl for Source_Impl {
        fn QueryContinueDrag(&self, esc: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
            if esc.as_bool() {
                DRAGDROP_S_CANCEL
            } else if keys.0 & (MK_LBUTTON.0 | MK_RBUTTON.0) == 0 {
                DRAGDROP_S_DROP
            } else {
                S_OK
            }
        }
        fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }
    let (src, mut e): (IDropSource, _) = (Source.into(), DROPEFFECT_NONE);
    unsafe { DoDragDrop(data, &src, allowed, &mut e) }.ok()?;
    Ok(e)
}

/// 在 UI 執行緒呼叫一次。
pub fn register(hwnd: isize, ctx: &Context) {
    if hwnd == 0 {
        return;
    }
    WINDOW.store(hwnd, Ordering::Relaxed);
    unsafe {
        // 拖放與剪貼簿需要 OLE；重複初始化無害
        let _ = OleInitialize(None);
        let t: IDropTarget = Target { hwnd, ctx: ctx.clone() }.into();
        let _ = RegisterDragDrop(HWND(hwnd as *mut c_void), &t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_files_survive_the_source() {
        let d = std::env::temp_dir().join(format!("explorer-drop-{}", std::process::id()));
        std::fs::create_dir_all(d.join("夾/內")).unwrap();
        std::fs::write(d.join("夾/內/a.txt"), "1").unwrap();
        std::fs::write(d.join("b.txt"), "2").unwrap();
        let kept = keep(&[d.join("夾"), d.join("b.txt")]).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(std::fs::read_to_string(kept[0].join("內/a.txt")).unwrap(), "1");
        assert_eq!(std::fs::read_to_string(&kept[1]).unwrap(), "2");
        std::fs::remove_dir_all(kept[1].parent().unwrap()).unwrap();
    }

    /// 最大化或上層有別的視窗時，游標不會離開視窗範圍，也要能拖出去
    #[test]
    fn hands_the_drag_over() {
        let inside = Spot { held: true, over_us: true, active: true, edge: false };
        assert!(!leaves(inside));
        assert!(leaves(Spot { over_us: false, ..inside }));
        assert!(leaves(Spot { active: false, ..inside }));
        assert!(leaves(Spot { edge: true, ..inside }));
        // 已經放開的不能交出去，系統會立刻把檔案丟給游標底下的程式
        assert!(!leaves(Spot { held: false, over_us: false, active: false, edge: true }));
    }

    #[test]
    fn effects() {
        let (c, m) = (DROPEFFECT_COPY.0 as u32, DROPEFFECT_MOVE.0 as u32);
        assert_eq!(choose(MOVE, c | m, false), DROPEFFECT_MOVE);
        assert_eq!(choose(MOVE, c | m, true), DROPEFFECT_COPY);
        assert_eq!(choose(MOVE, c, false), DROPEFFECT_COPY);
        assert_eq!(choose(COPY, c | m, false), DROPEFFECT_COPY);
        assert_eq!(choose(COPY, m, false), DROPEFFECT_NONE);
        assert_eq!(choose(REFUSE, c | m, false), DROPEFFECT_NONE);
    }
}
