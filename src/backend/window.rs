//! 主視窗的 Win32 部分：樣式、貼齊版面、位置記憶、系統通知（主題、磁碟插拔）。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use eframe::egui::Context;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

use super::listing::lock;

/// 視窗最小的大小（100% 縮放時的像素）
pub const MIN_SIZE: (i32, i32) = (520, 360);

static CTX: OnceLock<Context> = OnceLock::new();
/// 最大化按鈕在工作區中的位置（像素）
static MAX_BUTTON: Mutex<Option<RECT>> = Mutex::new(None);
static MAX_STATE: AtomicU8 = AtomicU8::new(0);
static THEME_CHANGED: AtomicBool = AtomicBool::new(false);
static DRIVES_CHANGED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hot {
    None,
    Hover,
    Down,
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

fn repaint() {
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

// ───────────── 樣式 ─────────────

/// 安裝視窗程序。每個行程只有一個主視窗。
pub fn install(h: isize, ctx: &Context) {
    let _ = CTX.set(ctx.clone());
    if h != 0 {
        unsafe { _ = SetWindowSubclass(hwnd(h), Some(frame_proc), 1, 0) };
        set_icon(hwnd(h));
        super::power::register(h);
    }
}

/// 執行檔裡的圖示（build.rs 嵌入，編號 1）；工作列與 Alt+Tab 用大的，其他地方用小的。
fn set_icon(h: HWND) {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        for (kind, cx, cy) in [(ICON_BIG, SM_CXICON, SM_CYICON), (ICON_SMALL, SM_CXSMICON, SM_CYSMICON)] {
            let id = PCWSTR(1 as *const u16);
            let (w, h_px) = (GetSystemMetrics(cx), GetSystemMetrics(cy));
            if let Ok(icon) = LoadImageW(Some(module.into()), id, IMAGE_ICON, w, h_px, LR_SHARED) {
                SendMessageW(h, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

/// Win11 圓角、邊框與選單顏色；切換主題時重新呼叫。
pub fn style(h: isize, light: bool, caption: [u8; 3], border: [u8; 3]) {
    use windows::Win32::Graphics::Dwm::*;
    menu_theme(light);
    if h == 0 {
        return;
    }
    let bgr = |[r, g, b]: [u8; 3]| u32::from_le_bytes([r, g, b, 0]);
    // COLORREF 是 0x00BBGGRR；標題列顏色用在無邊框視窗頂端那 1px 的非工作區
    let attrs = [
        (DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32),
        (DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(!light)),
        (DWMWA_BORDER_COLOR, bgr(border)),
        (DWMWA_CAPTION_COLOR, bgr(caption)),
    ];
    for (a, v) in attrs {
        // Windows 10 不支援其中幾項，忽略即可
        unsafe { _ = DwmSetWindowAttribute(hwnd(h), a, &raw const v as *const c_void, 4) };
    }
}

/// 讓 Win32 選單跟著深色／淺色。這是未公開的 uxtheme 函式（只有序號），取不到就維持系統預設。
fn menu_theme(light: bool) {
    use windows::Win32::System::LibraryLoader::*;
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        let ordinal = |n: usize| GetProcAddress(ux, PCSTR(n as *const u8));
        let (Some(set_mode), Some(flush)) = (ordinal(135), ordinal(136)) else { return };
        const FORCE_DARK: i32 = 2;
        const FORCE_LIGHT: i32 = 3;
        let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
        let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
        set_mode(if light { FORCE_LIGHT } else { FORCE_DARK });
        flush();
    }
}

/// 使用者在「設定 → 個人化 → 色彩」選的應用程式模式
pub fn system_is_light() -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut v).cast()),
            Some(&mut n),
        )
    };
    // 沒有這個值時，Windows 的預設是淺色
    r != ERROR_SUCCESS || v != 0
}

pub fn take_theme_changed() -> bool {
    THEME_CHANGED.swap(false, Ordering::Relaxed)
}
pub fn take_drives_changed() -> bool {
    DRIVES_CHANGED.swap(false, Ordering::Relaxed)
}

// ───────────── 最大化按鈕（貼齊版面）─────────────

/// 告訴系統最大化按鈕在哪裡（工作區像素），Win11 才知道何時要顯示貼齊版面。None = 沒有按鈕。
pub fn set_max_button(r: Option<[i32; 4]>) {
    *lock(&MAX_BUTTON) = r.map(|[left, top, right, bottom]| RECT { left, top, right, bottom });
}

/// 按鈕區由系統處理滑鼠，egui 收不到，所以外觀要問這裡。
pub fn max_button_state() -> Hot {
    match MAX_STATE.load(Ordering::Relaxed) {
        0 => Hot::None,
        1 => Hot::Hover,
        _ => Hot::Down,
    }
}

fn set_hot(v: Hot) {
    if MAX_STATE.swap(v as u8, Ordering::Relaxed) != v as u8 {
        repaint();
    }
}

fn on_max_button(h: HWND, screen: POINT) -> bool {
    let Some(rc) = *lock(&MAX_BUTTON) else { return false };
    let mut p = screen;
    unsafe {
        _ = ScreenToClient(h, &mut p);
        // 最上緣幾個像素留給縮放視窗
        let edge = if IsZoomed(h).as_bool() { 0 } else { 5 };
        p.x >= rc.left && p.x < rc.right && p.y >= rc.top + edge && p.y < rc.bottom
    }
}

unsafe extern "system" fn frame_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize) -> LRESULT {
    const ON_MAX: usize = HTMAXBUTTON as usize;
    unsafe {
        match msg {
            WM_NCHITTEST => {
                let p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: (lp.0 >> 16 & 0xffff) as i16 as i32 };
                if on_max_button(h, p) {
                    return LRESULT(HTMAXBUTTON as isize);
                }
            }
            // 畫好第一個畫面後 eframe 會再顯示一次視窗，那次不可搶走焦點
            WM_WINDOWPOSCHANGING => {
                let p = &mut *(lp.0 as *mut WINDOWPOS);
                if QUIET.load(Ordering::Relaxed) {
                    p.flags |= SWP_NOACTIVATE | SWP_NOZORDER;
                }
                // winit 只在拖曳邊框時限制大小；貼齊或其他程式直接改的也要擋，不然會縮到不能用
                if !p.flags.contains(SWP_NOSIZE) && p.x > -30_000 && !IsIconic(h).as_bool() {
                    let min = |v: i32| v * GetDpiForWindow(h).max(96) as i32 / 96;
                    (p.cx, p.cy) = (p.cx.max(min(MIN_SIZE.0)), p.cy.max(min(MIN_SIZE.1)));
                }
            }
            WM_QUERYOPEN => QUIET.store(false, Ordering::Relaxed),
            WM_NCMOUSEMOVE if wp.0 == ON_MAX => {
                if max_button_state() == Hot::None {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    _ = TrackMouseEvent(&mut t);
                    set_hot(Hot::Hover);
                }
            }
            WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_MOUSEMOVE | WM_MOUSELEAVE => set_hot(Hot::None),
            // 交給系統的話會畫出舊式按鈕，所以自己處理按下與放開
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wp.0 == ON_MAX => {
                set_hot(Hot::Down);
                return LRESULT(0);
            }
            WM_NCLBUTTONUP if wp.0 == ON_MAX => {
                if max_button_state() == Hot::Down {
                    set_hot(Hot::None);
                    let cmd = if IsZoomed(h).as_bool() { SC_RESTORE } else { SC_MAXIMIZE };
                    _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
                }
                return LRESULT(0);
            }
            WM_SETTINGCHANGE if lp.0 != 0 => {
                let s = std::slice::from_raw_parts(lp.0 as *const u16, wide_len(lp.0 as *const u16));
                if String::from_utf16_lossy(s) == "ImmersiveColorSet" {
                    THEME_CHANGED.store(true, Ordering::Relaxed);
                    repaint();
                }
            }
            WM_DEVICECHANGE => {
                const ARRIVAL: usize = 0x8000;
                const REMOVED: usize = 0x8004;
                if matches!(wp.0, ARRIVAL | REMOVED) {
                    DRIVES_CHANGED.store(true, Ordering::Relaxed);
                    repaint();
                }
            }
            // 接上或拔掉電源、省電模式切換；暫停的動畫要靠這個才會在閒置時恢復
            WM_POWERBROADCAST => {
                let setting = match wp.0 as u32 {
                    PBT_APMPOWERSTATUSCHANGE => Some(std::ptr::null()),
                    PBT_POWERSETTINGCHANGE => Some(lp.0 as *const _),
                    _ => None,
                };
                if let Some(s) = setting
                    && super::power::notified(s)
                {
                    repaint();
                }
            }
            _ => {}
        }
        let r = DefSubclassProc(h, msg, wp, lp);
        match msg {
            // 要等真的還原了才能最大化；還在最小化時就做，系統會把最小化的 237×39 當成還原後的大小
            WM_WINDOWPOSCHANGED
                if !QUIET.load(Ordering::Relaxed)
                    && OPEN_MAX.load(Ordering::Relaxed)
                    && !IsIconic(h).as_bool()
                    && IsWindowVisible(h).as_bool() =>
            {
                OPEN_MAX.store(false, Ordering::Relaxed);
                _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MAXIMIZE as usize), LPARAM(0));
            }
            WM_NCCALCSIZE if wp.0 != 0 && IsZoomed(h).as_bool() => {
                let rc = &mut (*(lp.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
                leave_room_for_taskbar(rc);
            }
            WM_NCDESTROY => _ = RemoveWindowSubclass(h, Some(frame_proc), id),
            _ => {}
        }
        r
    }
}

/// 系統訊息附的字串；設上限，避免遇到沒有結尾的壞資料時一路讀下去。
unsafe fn wide_len(p: *const u16) -> usize {
    (0..64).take_while(|&i| unsafe { *p.add(i) } != 0).count()
}

/// winit 已把最大化的工作區限制在工作列以外；但工作列「自動隱藏」時工作區等於整個螢幕，
/// 視窗蓋滿會讓工作列叫不出來，所以在那一側留 2px。
fn leave_room_for_taskbar(rc: &mut RECT) {
    unsafe {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = MonitorFromRect(rc, MONITOR_DEFAULTTONEAREST);
        // 工作區小於螢幕 = 工作列一直顯示，不需要處理
        if !GetMonitorInfoW(mon, &mut mi).as_bool() || *rc != mi.rcMonitor {
            return;
        }
        for edge in [ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM] {
            let mut d =
                APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, uEdge: edge, rc: mi.rcMonitor, ..Default::default() };
            if SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut d) != 0 {
                match edge {
                    ABE_LEFT => rc.left += 2,
                    ABE_TOP => rc.top += 2,
                    ABE_RIGHT => rc.right -= 2,
                    _ => rc.bottom -= 2,
                }
            }
        }
    }
}

// ───────────── 位置與大小 ─────────────

/// 還原狀態時的外框（螢幕像素）與是否最大化
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub maximized: bool,
}

impl Placement {
    pub fn parse(s: &str) -> Option<Self> {
        let v: Vec<i32> = s.split(',').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
        let [x, y, w, h, max] = v[..] else { return None };
        Some(Placement { x, y, w, h, maximized: max != 0 }).filter(Placement::sane)
    }
    /// 視窗最小是 520×360；更小的，或位置在 -32000 的，是最小化時的外框，不能拿來用
    fn sane(&self) -> bool {
        (400..20_000).contains(&self.w)
            && (300..20_000).contains(&self.h)
            && (-30_000..30_000).contains(&self.x)
            && (-30_000..30_000).contains(&self.y)
    }
    pub fn to_text(self) -> String {
        format!("{},{},{},{},{}", self.x, self.y, self.w, self.h, i32::from(self.maximized))
    }

    /// 標題列要有一部分看得到、抓得到；螢幕拔掉之後就不算數。
    /// 換了螢幕或解析度之後，整個視窗仍要留在工作區內，標題列的按鈕才按得到。
    pub fn fitted(mut self) -> Self {
        let rc = RECT { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
            self.fit(mi.rcWork);
        }
        self
    }

    fn fit(&mut self, work: RECT) {
        // 視窗左右與下方有看不見的邊框，貼齊邊緣時座標本來就會超出一點
        const EDGE: i32 = 8;
        self.w = self.w.min(work.right - work.left + 2 * EDGE);
        self.h = self.h.min(work.bottom - work.top + EDGE);
        self.x = self.x.min(work.right + EDGE - self.w).max(work.left - EDGE);
        self.y = self.y.min(work.bottom + EDGE - self.h).max(work.top);
    }

    pub fn visible(&self) -> bool {
        let bar = RECT { left: self.x + 40, top: self.y, right: self.x + self.w - 40, bottom: self.y + 30 };
        unsafe { !MonitorFromRect(&bar, MONITOR_DEFAULTTONULL).is_invalid() }
    }
}

/// None = 問不到，或問到的不是正常的大小；呼叫端保留上次記住的
pub fn placement(h: isize) -> Option<Placement> {
    unsafe {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(hwnd(h), &mut p).ok()?;
        let mut rc = p.rcNormalPosition;
        // 這裡的座標以工作區為原點，工作列在上方或左側時要換算
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
            _ = OffsetRect(&mut rc, dx, dy);
        }
        // 還沒打開過就關閉時，也要記得原本是最大化
        let max = OPEN_MAX.load(Ordering::Relaxed)
            || p.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || (p.showCmd == SW_SHOWMINIMIZED.0 as u32 && (p.flags & WPF_RESTORETOMAXIMIZED).0 != 0);
        let p = Placement { x: rc.left, y: rc.top, w: rc.right - rc.left, h: rc.bottom - rc.top, maximized: max };
        Some(p).filter(Placement::sane)
    }
}

/// 登入時自動啟動的視窗還沒被使用者打開過
static QUIET: AtomicBool = AtomicBool::new(false);
/// 第一次打開時要最大化。系統的「還原成最大化」旗標只能配合會搶焦點的顯示方式，所以自己記
static OPEN_MAX: AtomicBool = AtomicBool::new(false);

/// 最小化在工作列，不搶焦點。`max`：打開時要最大化。要在視窗第一次顯示之前呼叫。
pub fn start_minimized(h: isize, max: bool) {
    unsafe {
        let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if GetWindowPlacement(hwnd(h), &mut p).is_ok() {
            QUIET.store(true, Ordering::Relaxed);
            p.showCmd = SW_SHOWMINNOACTIVE.0 as u32;
            OPEN_MAX.store(max, Ordering::Relaxed);
            _ = SetWindowPlacement(hwnd(h), &p);
        }
    }
}

/// 只搬動，不改變顯示狀態（最大化由呼叫端處理）。
pub fn place(h: isize, p: Placement) {
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    unsafe {
        _ = SetWindowPos(hwnd(h), None, p.x, p.y, p.w, p.h, flags);
        // 搬到縮放比例不同的螢幕時，系統會順便改大小，再設一次
        _ = SetWindowPos(hwnd(h), None, p.x, p.y, p.w, p.h, flags);
    }
}

/// 測試用：問視窗某個工作區座標屬於哪個部位。
#[cfg(debug_assertions)]
pub fn hit_test(h: isize, x: i32, y: i32) -> isize {
    unsafe {
        let mut p = POINT { x, y };
        _ = ClientToScreen(hwnd(h), &mut p);
        let lp = (p.y as u16 as isize) << 16 | p.x as u16 as isize;
        SendMessageW(hwnd(h), WM_NCHITTEST, None, Some(LPARAM(lp))).0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_smaller_screen() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let mut p = Placement { x: 100, y: 100, w: 3000, h: 1800, maximized: false };
        p.fit(work);
        assert_eq!((p.x, p.y, p.w, p.h), (-8, 0, 1936, 1048));
        let mut p = Placement { x: 1500, y: 900, w: 900, h: 700, maximized: false };
        p.fit(work);
        assert_eq!((p.x, p.y, p.w, p.h), (1028, 348, 900, 700));
        // 貼齊左半邊的視窗不該被移動
        let mut p = Placement { x: -7, y: 0, w: 974, h: 1047, maximized: false };
        let same = p;
        p.fit(work);
        assert_eq!(p, same);
    }

    #[test]
    fn placement_text() {
        let p = Placement { x: -1920, y: 10, w: 1280, h: 800, maximized: true };
        assert_eq!(Placement::parse(&p.to_text()), Some(p));
        for bad in ["", "1,2,3", "0,0,5,5,0", "0,0,1280,800,x", "9999999,0,1280,800,0", "1492,0,158,540,0", "-32000,-32000,237,39,1"] {
            assert_eq!(Placement::parse(bad), None, "{bad}");
        }
        assert!(!Placement { x: -60_000, y: 0, w: 800, h: 600, maximized: false }.visible());
    }
}
