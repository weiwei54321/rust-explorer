//! 快速預覽中交給 Windows 顯示的部分：影音（Media Foundation）與文件（檔案總管的預覽處理常式，例如 PDF、Office）。
//!
//! 兩者都需要真正的視窗，而且可能要等好幾秒，所以整個放在自己的執行緒：主視窗裡放一個子視窗，由它負責畫。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use eframe::egui::Context;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToInt64WithDefault};
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, GUID, HSTRING, Interface, Result, implement, w};

use super::listing::lock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Media,
    Document,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Loading,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Status {
    pub phase: Phase,
    /// 有畫面（音樂沒有）
    pub video: bool,
    pub playing: bool,
    /// 秒
    pub at: f64,
    pub length: f64,
}

enum Cmd {
    /// 位置以主視窗工作區的像素計；None = 先藏起來
    Place(Option<[i32; 4]>),
    Play(bool),
    Seek(f64),
    Volume(f32),
    Quit,
}

/// 一個檔案的預覽；丟掉就停止並關閉。
pub struct Viewer {
    tx: Sender<Cmd>,
    status: Arc<Mutex<Status>>,
    /// 子視窗，用來叫醒那條執行緒
    host: Arc<Mutex<isize>>,
    placed: Option<Option<[i32; 4]>>,
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

impl Viewer {
    pub fn open(main: isize, ctx: &Context, path: &Path, kind: Kind, volume: f32) -> Self {
        let (tx, rx) = channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let host = Arc::new(Mutex::new(0));
        let (st, h, ctx, path) = (status.clone(), host.clone(), ctx.clone(), path.to_path_buf());
        std::thread::spawn(move || {
            let shared = Shared { status: st, ctx };
            unsafe {
                let ok = OleInitialize(None).is_ok();
                if run(main, &shared, &h, &path, kind, volume, &rx).is_err() {
                    shared.set(|s| s.phase = Phase::Failed);
                }
                *lock(&h) = 0;
                if ok {
                    OleUninitialize();
                }
            }
        });
        Viewer { tx, status, host, placed: None }
    }

    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
        let h = *lock(&self.host);
        if h != 0 {
            unsafe { _ = PostMessageW(Some(hwnd(h)), WM_APP, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn status(&self) -> Status {
        *lock(&self.status)
    }
    /// 每個 frame 呼叫；沒變就不送。
    pub fn place(&mut self, r: Option<[i32; 4]>) {
        if self.placed != Some(r) {
            self.placed = Some(r);
            self.send(Cmd::Place(r));
        }
    }
    pub fn play(&self, on: bool) {
        lock(&self.status).playing = on;
        self.send(Cmd::Play(on));
    }
    pub fn seek(&self, secs: f64) {
        lock(&self.status).at = secs;
        self.send(Cmd::Seek(secs));
    }
    pub fn volume(&self, v: f32) {
        self.send(Cmd::Volume(v));
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

/// 點過預覽內容後，鍵盤會留在裡面；使用者點回主視窗時拿回來。
pub fn take_focus_back(main: isize) {
    unsafe {
        let f = GetFocus();
        if main != 0 && f != hwnd(main) && IsChild(hwnd(main), f).as_bool() {
            let _ = SetFocus(Some(hwnd(main)));
        }
    }
}

/// 這個副檔名有沒有登錄預覽處理常式。
pub fn document_handler(ext: &str) -> Option<GUID> {
    if ext.is_empty() {
        return None;
    }
    let mut buf = [0u16; 64];
    let mut n = buf.len() as u32;
    unsafe {
        AssocQueryStringW(
            ASSOCF_NOTRUNCATE,
            ASSOCSTR_SHELLEXTENSION,
            &HSTRING::from(format!(".{ext}")),
            // IPreviewHandler
            w!("{8895b1c6-b41f-4c1c-a562-0d564250836f}"),
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut n,
        )
        .ok()
        .ok()?;
        CLSIDFromString(windows::core::PCWSTR(buf.as_ptr())).ok()
    }
}

/// 檔案帶有「來自網際網路」的標記。與檔案總管一樣，這種文件不自動預覽。
pub fn from_internet(p: &Path) -> bool {
    let mut s = p.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    std::fs::read_to_string(s).is_ok_and(|t| {
        t.lines().filter_map(|l| l.trim().strip_prefix("ZoneId=")).any(|z| z.trim().parse::<u32>().is_ok_and(|z| z >= 3))
    })
}

#[derive(Clone)]
struct Shared {
    status: Arc<Mutex<Status>>,
    ctx: Context,
}

impl Shared {
    fn set(&self, f: impl FnOnce(&mut Status)) {
        let mut s = lock(&self.status);
        let old = *s;
        f(&mut s);
        if *s != old {
            drop(s);
            self.ctx.request_repaint();
        }
    }
}

#[implement(IMFPMediaPlayerCallback)]
struct Events {
    shared: Shared,
}

impl IMFPMediaPlayerCallback_Impl for Events_Impl {
    fn OnMediaPlayerEvent(&self, h: *const MFP_EVENT_HEADER) {
        let Some(h) = (unsafe { h.as_ref() }) else { return };
        if h.hrEvent.is_err() {
            // 開啟之後的個別操作失敗（例如串流不能跳轉）不影響播放
            let fatal = h.eEventType == MFP_EVENT_TYPE_ERROR;
            self.shared.set(|s| {
                if fatal || s.phase == Phase::Loading {
                    s.phase = Phase::Failed;
                }
            });
        } else if h.eEventType == MFP_EVENT_TYPE_MEDIAITEM_SET {
            let mut v = BOOL::default();
            if let Some(p) = &*h.pMediaPlayer
                && let Ok(i) = unsafe { p.GetMediaItem() }
            {
                unsafe { _ = i.HasVideo(Some(&mut v), None) };
            }
            self.shared.set(|s| (s.phase, s.video) = (Phase::Ready, v.as_bool()));
        } else if h.eEventType == MFP_EVENT_TYPE_PLAYBACK_ENDED {
            self.shared.set(|s| (s.playing, s.at) = (false, 0.0));
        }
    }
}

enum Show {
    Media(Shutdown),
    Document(Unload),
}

/// 不論從哪裡離開都會停止播放
struct Shutdown(IMFPMediaPlayer);
impl Drop for Shutdown {
    fn drop(&mut self) {
        unsafe { _ = self.0.Shutdown() };
    }
}

/// 不論從哪裡離開都會放開文件
struct Unload(IPreviewHandler);
impl Drop for Unload {
    fn drop(&mut self) {
        unsafe { _ = self.0.Unload() };
    }
}

/// 長度與位置的單位是 100 奈秒
const TICK: f64 = 1e7;

unsafe fn run(
    main: isize,
    shared: &Shared,
    host: &Mutex<isize>,
    path: &PathBuf,
    kind: Kind,
    volume: f32,
    rx: &Receiver<Cmd>,
) -> Result<()> {
    unsafe {
        // 讀檔可能很慢，要在建立子視窗之前做完：有子視窗時，主視窗關閉會等這條執行緒
        let document = match kind {
            Kind::Media => None,
            Kind::Document => {
                let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                let id = document_handler(&ext).ok_or(E_FAIL)?;
                // 只在另一個行程（prevhost）裡執行，處理常式當掉也不會拖垮我們
                let h: IPreviewHandler = CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER)?;
                initialize(&h, path)?;
                Some(Unload(h))
            }
        };

        let class = w!("RustExplorerPreview");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            lpszClassName: class,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        // 第二次之後會因為已經註冊過而失敗，沒關係
        RegisterClassW(&wc);
        let style = WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
        let win =
            CreateWindowExW(WINDOW_EX_STYLE(0), class, None, style, 0, 0, 10, 10, Some(hwnd(main)), None, None, None)?;
        let win = Win(win);
        *lock(host) = win.0.0 as isize;

        let show = match document {
            Some(d) => Show::Document(d),
            None => {
                let events: IMFPMediaPlayerCallback = Events { shared: shared.clone() }.into();
                let mut p = None;
                MFPCreateMediaPlayer(&HSTRING::from(path.as_path()), true, MFP_OPTION_NONE, &events, Some(win.0), Some(&mut p))?;
                let p = Shutdown(p.ok_or(E_FAIL)?);
                let _ = p.0.SetVolume(volume);
                shared.set(|s| s.playing = true);
                Show::Media(p)
            }
        };
        // 更新播放位置；也保證定時醒來檢查命令，因為處理常式自己的訊息迴圈可能吃掉 WM_APP
        SetTimer(Some(win.0), 1, 200, None);

        let mut started = false;
        let mut m = MSG::default();
        loop {
            while let Ok(c) = rx.try_recv() {
                if matches!(c, Cmd::Quit) {
                    return Ok(());
                }
                apply(&show, win.0, c, &mut started, shared);
            }
            // 主視窗關閉時子視窗會一起消失，host_proc 會送出 WM_QUIT
            if GetMessageW(&mut m, None, 0, 0).0 <= 0 {
                return Ok(());
            }
            if m.hwnd == win.0 && m.message == WM_TIMER {
                if let Show::Media(p) = &show {
                    tick(&p.0, shared);
                }
            } else {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
    }
}

struct Win(HWND);
impl Drop for Win {
    fn drop(&mut self) {
        unsafe { _ = DestroyWindow(self.0) };
    }
}

unsafe extern "system" fn host_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if m == WM_DESTROY {
            PostQuitMessage(0);
        }
        DefWindowProcW(h, m, w, l)
    }
}

unsafe fn initialize(h: &IPreviewHandler, p: &Path) -> Result<()> {
    unsafe {
        let name = HSTRING::from(p);
        if let Ok(i) = h.cast::<IInitializeWithStream>() {
            let s = SHCreateStreamOnFileEx(&name, (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None)?;
            return i.Initialize(&s, STGM_READ.0);
        }
        if let Ok(i) = h.cast::<IInitializeWithItem>() {
            let item: IShellItem = SHCreateItemFromParsingName(&name, None)?;
            return i.Initialize(&item, STGM_READ.0);
        }
        h.cast::<IInitializeWithFile>()?.Initialize(&name, STGM_READ.0)
    }
}

unsafe fn apply(show: &Show, win: HWND, c: Cmd, started: &mut bool, shared: &Shared) {
    unsafe {
        match (c, show) {
            (Cmd::Place(None), _) => _ = ShowWindow(win, SW_HIDE),
            (Cmd::Place(Some([x, y, w, h])), _) => {
                // 文件準備好之前先不顯示，免得一塊黑色蓋住「正在載入」
                let ready = *started || matches!(show, Show::Media(_));
                let flags = if ready { SWP_NOACTIVATE | SWP_SHOWWINDOW } else { SWP_NOACTIVATE };
                let _ = SetWindowPos(win, Some(HWND_TOP), x, y, w, h, flags);
                match show {
                    Show::Media(p) => _ = p.0.UpdateVideo(),
                    Show::Document(d) => {
                        let r = RECT { left: 0, top: 0, right: w, bottom: h };
                        if *started {
                            let _ = d.0.SetRect(&r);
                        } else {
                            *started = true;
                            let ok = d.0.SetWindow(win, &r).and_then(|_| d.0.DoPreview()).is_ok();
                            shared.set(|s| s.phase = if ok { Phase::Ready } else { Phase::Failed });
                            if ok {
                                let _ = ShowWindow(win, SW_SHOWNA);
                            }
                        }
                    }
                }
            }
            (Cmd::Play(on), Show::Media(p)) => _ = if on { p.0.Play() } else { p.0.Pause() },
            (Cmd::Seek(s), Show::Media(p)) => {
                let _ = p.0.SetPosition(&MFP_POSITIONTYPE_100NS, &PROPVARIANT::from((s * TICK) as i64));
            }
            (Cmd::Volume(v), Show::Media(p)) => _ = p.0.SetVolume(v),
            _ => {}
        }
    }
}

unsafe fn tick(p: &IMFPMediaPlayer, shared: &Shared) {
    unsafe {
        let secs = |v: Result<PROPVARIANT>| v.map_or(0.0, |v| PropVariantToInt64WithDefault(&v, 0) as f64 / TICK);
        let (at, length) = (secs(p.GetPosition(&MFP_POSITIONTYPE_100NS)), secs(p.GetDuration(&MFP_POSITIONTYPE_100NS)));
        let playing = p.GetState().is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_PLAYING);
        shared.set(|s| {
            if s.phase == Phase::Ready {
                (s.at, s.length, s.playing) = (at, length, playing);
            }
        });
    }
}
