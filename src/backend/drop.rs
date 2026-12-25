//! 接收從其他程式拖進來的檔案。winit 內建的版本不回報位置，所以自己註冊 IDropTarget。
//!
//! 拖曳期間把位置與按鍵存在這裡；app.rs 每個 frame 取出來轉成 egui 的滑鼠事件，
//! 之後就跟視窗內的拖放走同一條路。各面板用 `offer()` 回報放在這裡會怎樣。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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

#[cfg(debug_assertions)]
pub fn simulate(d: Option<Drag>) {
    *lock(&STATE) = d;
}

fn files(data: &IDataObject) -> Vec<PathBuf> {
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

/// 在 UI 執行緒呼叫一次。
pub fn register(hwnd: isize, ctx: &Context) {
    if hwnd == 0 {
        return;
    }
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
