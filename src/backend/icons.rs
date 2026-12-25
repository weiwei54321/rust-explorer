//! 系統圖示與縮圖：背景執行緒產生，UI 執行緒上傳成材質並快取。
//!
//! 流程：`get()` 找不到就排入佇列 → 工作執行緒以 Shell 產生點陣圖並轉成預乘 RGBA
//! → `begin_frame()` 限量上傳成材質。UI 執行緒完全不碰磁碟。

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

use crate::model::{Entry, EntryKind, IconKey, IconTex};

/// 材質記憶體上限；超過就從最久沒用的開始淘汰到 `EVICT_TO`。
const BUDGET: usize = 256 << 20;
const EVICT_TO: usize = 208 << 20;
/// 每張材質在驅動程式裡的固定開銷（粗估），避免上萬張小圖示都不算數
const TEX_OVERHEAD: usize = 8 << 10;
/// 每個 frame 的上傳上限；`load_texture` 只是排隊，真正的 GL 上傳在繪製時，所以也要限制位元組
const UPLOAD_COUNT: usize = 24;
const UPLOAD_BYTES: usize = 6 << 20;
const UPLOAD_TIME: Duration = Duration::from_millis(4);
/// 超過幾個 frame 沒被 `get` 就視為已捲出畫面，不必再產生
const STALE_FRAMES: u64 = 4;
/// 系統圖示最大只有 256
const MAX_ICON: u32 = 256;
const MAX_THUMB: u32 = 1024;
/// 線上檔案之類「之後可能成功」的失敗，隔多久再試
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// 路徑相關的小型快取筆數上限
const MAX_NOTES: usize = 50_000;

// ───────────── 快取（UI 執行緒） ─────────────

/// 最後一次被需要的 frame 編號；UI 寫、工作執行緒讀，也用來辨識是哪一次請求。
type Wanted = Arc<AtomicU64>;

enum State {
    Pending(Wanted),
    Ready { tex: TextureHandle, bytes: usize, used: u64 },
    /// None = 不再重試
    Failed { retry: Option<Instant> },
}

/// 路徑的附註：資料夾是否有自訂圖示、檔案圖示對應的修改時間
struct Note {
    mtime: u64,
    custom: bool,
    probing: Option<Wanted>,
}

enum ExtThumb {
    Probing(Wanted),
    Known(bool),
}

pub struct IconCache {
    shared: Arc<Shared>,
    rx: Receiver<Done>,
    decoded: VecDeque<(Job, ColorImage)>,
    /// 每個 key 只有少數幾種尺寸，線性搜尋最快
    slots: HashMap<IconKey, Vec<(u32, State)>>,
    notes: HashMap<PathBuf, Note>,
    ext_thumb: HashMap<String, ExtThumb>,
    bytes: usize,
    frame: u64,
    seq: u64,
}

impl IconCache {
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::new());
        for lane in Lane::ALL {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            // 建立失敗（資源不足）時只是少一條執行緒，不影響 UI
            let _ = std::thread::Builder::new()
                .name(format!("icons-{lane:?}"))
                .spawn(move || worker::run(lane, &shared, &tx, &ctx));
        }
        IconCache {
            shared,
            rx,
            decoded: VecDeque::new(),
            slots: HashMap::new(),
            notes: HashMap::new(),
            ext_thumb: HashMap::new(),
            bytes: 0,
            frame: 1,
            seq: 0,
        }
    }

    /// 每個 frame 開頭呼叫一次：把背景完成的圖上傳成材質、淘汰太久沒用的。
    pub fn begin_frame(&mut self, ctx: &Context) {
        self.frame += 1;
        self.shared.frame.store(self.frame, Relaxed);
        while let Ok(d) = self.rx.try_recv() {
            self.accept(ctx, d);
        }
        self.upload(ctx);
        if self.bytes > BUDGET {
            self.evict();
        }
        if self.notes.len() > MAX_NOTES {
            self.notes.clear();
        }
        if self.slots.len() > MAX_NOTES {
            // 材質由 BUDGET 控管；這裡清的是大量失敗紀錄
            self.slots.retain(|_, v| !v.iter().all(|(_, s)| matches!(s, State::Failed { .. })));
        }
    }

    fn accept(&mut self, ctx: &Context, d: Done) {
        let Done { job, result } = d;
        match (&job.what, result) {
            (_, Outcome::Image(img)) => self.decoded.push_back((job, img)),
            (What::Image(key, px), Outcome::Failed { retry }) => {
                let retry = retry.then(|| Instant::now() + RETRY_AFTER);
                if let Some(s) = self.pending_slot(key, *px, &job.wanted) {
                    *s = State::Failed { retry };
                }
            }
            (What::CustomFolder(p), r) => {
                if let Some(n) = self.notes.get_mut(p)
                    && n.probing.as_ref().is_some_and(|w| Arc::ptr_eq(w, &job.wanted))
                {
                    n.probing = None;
                    match r {
                        Outcome::Answer(b) => n.custom = b,
                        // 沒問到，下次再問
                        _ => n.mtime = u64::MAX,
                    }
                }
                self.repaint_if_visible(ctx, &job);
            }
            (What::ExtHasThumb(e), r) => {
                match r {
                    Outcome::Answer(b) => self.ext_thumb.insert(e.clone(), ExtThumb::Known(b)),
                    _ => self.ext_thumb.remove(e),
                };
                self.repaint_if_visible(ctx, &job);
            }
            (What::Image(key, px), _) => {
                if self.pending_slot(key, *px, &job.wanted).is_some()
                    && let Some(v) = self.slots.get_mut(key)
                {
                    v.retain(|(p, _)| p != px);
                    if v.is_empty() {
                        self.slots.remove(key);
                    }
                }
                // 剛被略過就又捲回來：沒有新的 frame 就不會重新排入
                self.repaint_if_visible(ctx, &job);
            }
        }
    }

    fn repaint_if_visible(&self, ctx: &Context, job: &Job) {
        if job.wanted.load(Relaxed) + 2 >= self.frame {
            ctx.request_repaint();
        }
    }

    fn pending_slot(&mut self, key: &IconKey, px: u32, wanted: &Wanted) -> Option<&mut State> {
        let s = self.slots.get_mut(key)?.iter_mut().find(|(p, _)| *p == px).map(|(_, s)| s)?;
        matches!(s, State::Pending(w) if Arc::ptr_eq(w, wanted)).then_some(s)
    }

    fn upload(&mut self, ctx: &Context) {
        let start = Instant::now();
        let (mut count, mut bytes) = (0, 0);
        while count < UPLOAD_COUNT && bytes < UPLOAD_BYTES && start.elapsed() < UPLOAD_TIME {
            let Some((job, img)) = self.decoded.pop_front() else { return };
            let What::Image(key, px) = &job.what else { continue };
            let used = job.wanted.load(Relaxed);
            // 請求期間檔案已變更：這張是舊的，丟掉
            let Some(slot) = self.pending_slot(key, *px, &job.wanted) else { continue };
            let size = img.resolution()[0] * img.resolution()[1] * 4;
            // 各尺寸都是依實際像素產生，只有替代尺寸才會縮放，此時需要線性內插
            let tex = ctx.load_texture("icon", img, TextureOptions::LINEAR);
            *slot = State::Ready { tex, bytes: size + TEX_OVERHEAD, used };
            self.bytes += size + TEX_OVERHEAD;
            count += 1;
            bytes += size;
        }
        if !self.decoded.is_empty() {
            ctx.request_repaint();
        }
    }

    fn evict(&mut self) {
        let mut all: Vec<(u64, usize)> = self
            .slots
            .values()
            .flatten()
            .filter_map(|(_, s)| if let State::Ready { bytes, used, .. } = s { Some((*used, *bytes)) } else { None })
            .collect();
        let limit = evict_limit(&mut all, self.bytes, EVICT_TO, self.frame.saturating_sub(2));
        let mut freed = 0;
        self.slots.retain(|_, v| {
            v.retain(|(_, s)| match s {
                State::Ready { bytes, used, .. } if *used < limit => {
                    freed += *bytes;
                    false
                }
                _ => true,
            });
            !v.is_empty()
        });
        self.bytes -= freed;
    }

    /// 取得圖示；還沒好就回傳 None（或較低解析度的版本）並排入背景。`px` 是實體像素邊長。
    pub fn get(&mut self, key: &IconKey, px: u32) -> Option<IconTex> {
        let is_thumb = matches!(key, IconKey::Thumb(..));
        let px = px.clamp(8, if is_thumb { MAX_THUMB } else { MAX_ICON });
        let frame = self.frame;
        if !self.slots.contains_key(key) {
            self.slots.insert(key.clone(), Vec::with_capacity(1));
        }
        let sizes = self.slots.get_mut(key)?;

        let mut request = None;
        match sizes.iter_mut().find(|(p, _)| *p == px).map(|(_, s)| s) {
            Some(State::Ready { tex, used, .. }) => {
                *used = frame;
                return Some(IconTex { id: tex.id(), size: tex.resolution_vec2(), is_thumb });
            }
            Some(State::Pending(w)) => w.store(frame, Relaxed),
            Some(State::Failed { retry: None }) => {}
            Some(s @ State::Failed { .. }) => {
                if matches!(s, State::Failed { retry: Some(t) } if Instant::now() >= *t) {
                    let w = Wanted::new(AtomicU64::new(frame));
                    *s = State::Pending(w.clone());
                    request = Some(w);
                }
            }
            None => {
                let w = Wanted::new(AtomicU64::new(frame));
                sizes.push((px, State::Pending(w.clone())));
                request = Some(w);
            }
        }

        // 先拿其他尺寸頂著：最接近的較大者，沒有才用較小者
        let substitute = sizes
            .iter_mut()
            .filter(|(_, s)| matches!(s, State::Ready { .. }))
            .min_by_key(|(p, _)| if *p >= px { (0, *p) } else { (1, u32::MAX - *p) })
            .and_then(|(_, s)| match s {
                State::Ready { tex, used, .. } => {
                    *used = frame;
                    Some(IconTex { id: tex.id(), size: tex.resolution_vec2(), is_thumb })
                }
                _ => None,
            });
        if let Some(wanted) = request {
            self.submit(What::Image(key.clone(), px), wanted);
        }
        substitute
    }

    /// 依項目挑選最合適的圖：`thumbs` 為 true 時優先使用內容縮圖，還沒好之前先回傳類型圖示。
    pub fn for_entry(&mut self, e: &Entry, px: u32, thumbs: bool) -> Option<IconTex> {
        match e.kind {
            EntryKind::Drive => self.get(&IconKey::Path(e.path.clone()), px),
            EntryKind::Folder => self.for_path(&e.path, true, e.modified, px, thumbs),
            EntryKind::File => self.for_path(&e.path, false, e.modified, px, thumbs),
        }
    }

    /// 同 `for_entry`，給沒有 `Entry` 的地方（例如最近使用）。`modified` 不明可給 None。
    pub fn for_path(
        &mut self,
        path: &Path,
        is_dir: bool,
        modified: Option<SystemTime>,
        px: u32,
        thumbs: bool,
    ) -> Option<IconTex> {
        let mtime = modified.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        if is_dir {
            if super::zipfs::inside(path).is_none()
                && self.has_custom_icon(path, mtime)
                && let Some(t) = self.get(&IconKey::Path(path.to_path_buf()), px)
            {
                return Some(t);
            }
            return self.get(&IconKey::Folder, px);
        }

        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if super::zipfs::inside(path).is_some() {
            return self.get(&IconKey::Ext(ext), px);
        }
        if icon_is_per_file(&ext) {
            self.forget_if_changed(path, mtime);
            if let Some(t) = self.get(&IconKey::Path(path.to_path_buf()), px) {
                return Some(t);
            }
        } else if thumbs
            && self.may_have_thumb(&ext)
            && let Some(t) = self.get(&IconKey::Thumb(path.to_path_buf(), mtime), px)
        {
            return Some(t);
        }
        self.get(&IconKey::Ext(ext), px)
    }

    /// 資料夾是否有自己的圖示（desktop.ini）。第一次先回答 false，由背景查證。
    fn has_custom_icon(&mut self, path: &Path, mtime: u64) -> bool {
        let frame = self.frame;
        if let Some(n) = self.notes.get_mut(path) {
            if let Some(w) = &n.probing {
                w.store(frame, Relaxed);
                return n.custom;
            }
            if n.mtime == mtime {
                return n.custom;
            }
        }
        // 內容變動過就重新查證；查證期間沿用舊答案，避免圖示閃爍
        let wanted = Wanted::new(AtomicU64::new(frame));
        let custom = self.notes.get(path).is_some_and(|n| n.custom);
        self.notes.insert(path.to_path_buf(), Note { mtime, custom, probing: Some(wanted.clone()) });
        self.submit(What::CustomFolder(path.to_path_buf()), wanted);
        custom
    }

    /// exe 等被覆寫後，丟掉舊圖示。
    fn forget_if_changed(&mut self, path: &Path, mtime: u64) {
        match self.notes.get_mut(path) {
            Some(n) if n.mtime == mtime => {}
            Some(n) => {
                n.mtime = mtime;
                for (_, s) in self.slots.remove(&IconKey::Path(path.to_path_buf())).into_iter().flatten() {
                    if let State::Ready { bytes, .. } = s {
                        self.bytes -= bytes;
                    }
                }
            }
            None => {
                self.notes.insert(path.to_path_buf(), Note { mtime, custom: false, probing: None });
            }
        }
    }

    /// 這種副檔名有沒有縮圖：常見媒體直接認定，其他（Office、字型、.blend…）問系統有無縮圖處理常式。
    fn may_have_thumb(&mut self, ext: &str) -> bool {
        if ext.is_empty() {
            return false;
        }
        if is_media(ext) {
            return true;
        }
        match self.ext_thumb.get(ext) {
            Some(ExtThumb::Known(b)) => *b,
            Some(ExtThumb::Probing(w)) => {
                w.store(self.frame, Relaxed);
                false
            }
            None => {
                let wanted = Wanted::new(AtomicU64::new(self.frame));
                self.ext_thumb.insert(ext.to_owned(), ExtThumb::Probing(wanted.clone()));
                self.submit(What::ExtHasThumb(ext.to_owned()), wanted);
                false
            }
        }
    }

    fn submit(&mut self, what: What, wanted: Wanted) {
        self.seq += 1;
        self.shared.push(Job { what, wanted, asked: self.frame, seq: self.seq });
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        // 不等待執行緒結束：正在解碼的影片縮圖可能要好幾秒
        self.shared.stop.store(true, Relaxed);
        self.shared.wake(true);
        self.shared.wake(false);
    }
}

/// 找出「比這個 frame 還舊就淘汰」的界線；`keep_from` 之後用過的（正在畫面上）一律保留。
fn evict_limit(all: &mut [(u64, usize)], total: usize, target: usize, keep_from: u64) -> u64 {
    all.sort_unstable_by_key(|(used, _)| *used);
    let mut left = total;
    let mut limit = 0;
    for &(used, bytes) in all.iter() {
        if used >= keep_from || (left <= target && used >= limit) {
            break;
        }
        left = left.saturating_sub(bytes);
        limit = used + 1;
    }
    limit
}

/// 圖示存在檔案本身（或捷徑目標），同副檔名不能共用
fn icon_is_per_file(ext: &str) -> bool {
    matches!(
        ext,
        "exe" | "ico" | "lnk" | "url" | "msc" | "cur" | "ani" | "scr" | "cpl" | "appref-ms" | "website" | "library-ms"
    )
}

fn is_media(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "bmp" | "dib" | "webp" | "tif" | "tiff" | "heic" | "heif"
            | "avif" | "jxl" | "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "mpg" | "mpeg" | "3gp" | "pdf"
    )
}

// ───────────── 佇列 ─────────────

#[derive(Clone, Debug, PartialEq)]
enum What {
    Image(IconKey, u32),
    /// 資料夾是否有自訂圖示
    CustomFolder(PathBuf),
    /// 副檔名是否有註冊縮圖處理常式
    ExtHasThumb(String),
}

impl What {
    fn is_shared(&self) -> bool {
        !matches!(self, What::Image(IconKey::Path(_) | IconKey::Thumb(..), _) | What::CustomFolder(_))
    }

    /// 可能很慢（解碼影片、連網路），不可與一般圖示搶同一條執行緒
    fn is_slow(&self) -> bool {
        match self {
            What::Image(IconKey::Thumb(..), _) => true,
            What::Image(IconKey::Path(p), _) | What::CustomFolder(p) => {
                p.as_os_str().as_encoded_bytes().starts_with(br"\\")
            }
            _ => false,
        }
    }
}

struct Job {
    what: What,
    wanted: Wanted,
    /// 排入時的 frame
    asked: u64,
    seq: u64,
}

enum Outcome {
    Image(ColorImage),
    Answer(bool),
    Failed { retry: bool },
    Skipped,
}

struct Done {
    job: Job,
    result: Outcome,
}

/// 三條執行緒的分工：圖示與縮圖各有專屬的一條，第三條先做圖示、有空再幫忙縮圖。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lane {
    Icons,
    Thumbs,
    Both,
}

impl Lane {
    const ALL: [Lane; 3] = [Lane::Icons, Lane::Thumbs, Lane::Both];
}

#[derive(Default)]
struct Queues {
    fast: Vec<Job>,
    slow: Vec<Job>,
}

/// 自動重設事件；工作執行緒是 STA，等待時還要能處理視窗訊息，所以不能用 Condvar。
struct WakeEvent(Option<HANDLE>);
// SAFETY: 核心事件的 handle 可在任何執行緒使用。
unsafe impl Send for WakeEvent {}
unsafe impl Sync for WakeEvent {}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: handle 由我們建立，且只在最後一個使用者離開時關閉一次。
            let _ = unsafe { CloseHandle(h) };
        }
    }
}

struct Shared {
    queues: Mutex<Queues>,
    /// 與 `Lane::ALL` 同順序
    events: [WakeEvent; 3],
    frame: AtomicU64,
    stop: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        // SAFETY: 無名稱、預設安全性的事件。
        let event = || WakeEvent(unsafe { CreateEventW(None, false, false, None) }.ok());
        Shared {
            queues: Mutex::default(),
            events: [event(), event(), event()],
            frame: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn event(&self, lane: Lane) -> Option<HANDLE> {
        self.events[lane as usize].0
    }

    fn push(&self, job: Job) {
        let slow = job.what.is_slow();
        let mut q = self.lock();
        if slow { q.slow.push(job) } else { q.fast.push(job) }
        drop(q);
        self.wake(slow);
    }

    fn wake(&self, slow: bool) {
        for lane in [if slow { Lane::Thumbs } else { Lane::Icons }, Lane::Both] {
            if let Some(h) = self.event(lane) {
                // SAFETY: handle 與 self 同壽命。
                let _ = unsafe { SetEvent(h) };
            }
        }
    }

    fn pop(&self, lane: Lane, skipped: &mut Vec<Job>) -> Option<Job> {
        let now = self.frame.load(Relaxed);
        let mut q = self.lock();
        let fast = if lane == Lane::Thumbs { None } else { pick(&mut q.fast, now, skipped) };
        fast.or_else(|| if lane == Lane::Icons { None } else { pick(&mut q.slow, now, skipped) })
    }
}

/// 取出最該先做的：目前在畫面上的 → 許多項目共用的 → 最近才要求的 → 同一 frame 內由上到下。
/// 共用的要優先，否則連續捲動時「dll」圖示會一直被新出現的 exe 插隊。
/// 已經捲出畫面的移到 `skipped`。
fn pick(queue: &mut Vec<Job>, now: u64, skipped: &mut Vec<Job>) -> Option<Job> {
    skipped.extend(queue.extract_if(.., |j| j.wanted.load(Relaxed) + STALE_FRAMES < now));
    let best = (0..queue.len()).max_by_key(|&i| {
        let j = &queue[i];
        (j.wanted.load(Relaxed), j.what.is_shared(), j.asked, Reverse(j.seq))
    })?;
    Some(queue.swap_remove(best))
}

// ───────────── 背景執行緒 ─────────────

mod worker {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
    use windows::Win32::System::Threading::{GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    };

    pub fn run(lane: Lane, shared: &Shared, tx: &Sender<Done>, ctx: &Context) {
        // 許多 Shell 擴充只支援 STA
        // SAFETY: 與下方 CoUninitialize 成對，期間產生的 COM 物件都不會離開這條執行緒。
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        // 縮圖很吃 CPU，讓給 UI；一般圖示很快，不降級以免系統忙碌時一直出不來
        if lane != Lane::Icons {
            // SAFETY: 目前執行緒的虛擬 handle 永遠有效。
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
        let mut skipped = Vec::new();
        while !shared.stop.load(Relaxed) {
            let job = shared.pop(lane, &mut skipped);
            let mut sent = !skipped.is_empty();
            for job in skipped.drain(..) {
                let _ = tx.send(Done { job, result: Outcome::Skipped });
            }
            let idle = job.is_none();
            if let Some(job) = job {
                let result = perform(&job.what);
                if tx.send(Done { job, result }).is_err() {
                    break;
                }
                sent = true;
            }
            if sent {
                ctx.request_repaint();
            }
            pump();
            if idle {
                wait(shared.event(lane));
            }
        }
        if com {
            // SAFETY: 見上。
            unsafe { CoUninitialize() };
        }
    }

    fn wait(event: Option<HANDLE>) {
        // 沒有事件可等（建立失敗）時退回輪詢
        let (handles, ms) = match event {
            Some(h) => (vec![h], INFINITE),
            None => (vec![], 50),
        };
        // SAFETY: handle 由呼叫端的 Shared 保持有效。
        unsafe { MsgWaitForMultipleObjectsEx(Some(&handles), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
    }

    fn pump() {
        let mut msg = MSG::default();
        // SAFETY: msg 是有效的輸出緩衝區。
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }

    fn perform(what: &What) -> Outcome {
        match what {
            What::CustomFolder(p) => Outcome::Answer(shell::has_custom_icon(p)),
            What::ExtHasThumb(e) => Outcome::Answer(shell::ext_has_thumb(e)),
            What::Image(IconKey::Thumb(p, _), px) => match shell::thumbnail(p, *px) {
                Ok(img) => Outcome::Image(img),
                Err(retry) => Outcome::Failed { retry },
            },
            What::Image(key, px) => match shell::icon(key, *px) {
                Some(img) => Outcome::Image(img),
                None => Outcome::Failed { retry: true },
            },
        }
    }

    /// 以 NUL 結尾的 UTF-16；Shell 不接受 `/` 與 `\\?\` 前置詞。
    pub fn wide(p: &Path) -> Vec<u16> {
        let mut v: Vec<u16> = p.as_os_str().encode_wide().map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c }).collect();
        let starts = |v: &[u16], s: &str| v.len() > s.len() && s.encode_utf16().eq(v[..s.len()].iter().copied());
        if starts(&v, r"\\?\UNC\") {
            v.splice(..8, r"\\".encode_utf16());
        } else if starts(&v, r"\\?\") {
            v.drain(..4);
        }
        v.push(0);
        v
    }
}

// ───────────── Shell 呼叫（只在背景執行緒） ─────────────

mod shell {
    use super::*;

    use std::ffi::c_void;

    use windows::Win32::Foundation::{E_FAIL, E_NOINTERFACE, E_POINTER, ERROR_SHARING_VIOLATION, S_OK, SIZE};
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Com::{BIND_OPTS, CreateBindCtx, IBindCtx, STGM_CREATE};
    use windows::Win32::UI::Shell::*;
    use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, Result, w};

    /// windows crate 沒有收錄
    const E_PENDING: HRESULT = HRESULT(0x8000000A_u32 as i32);

    /// 告訴 Shell「就當作這個檔案存在」，剖析時不碰磁碟；如此才能替任意副檔名取得任意尺寸的圖示。
    ///
    /// `#[implement]` 產生的程式碼需要直接相依 windows-core，所以手寫這個最小的 COM 物件：
    /// 兩個實例都是 static，參考計數不必真的計算。
    #[repr(C)]
    struct Pretend {
        vtbl: &'static IFileSystemBindData_Vtbl,
        attributes: u32,
    }

    static VTBL: IFileSystemBindData_Vtbl = IFileSystemBindData_Vtbl {
        base__: IUnknown_Vtbl { QueryInterface: query, AddRef: add_ref, Release: release },
        SetFindData: set_find_data,
        GetFindData: get_find_data,
    };
    static PRETEND_FILE: Pretend = Pretend { vtbl: &VTBL, attributes: FILE_ATTRIBUTE_NORMAL.0 };
    static PRETEND_DIR: Pretend = Pretend { vtbl: &VTBL, attributes: FILE_ATTRIBUTE_DIRECTORY.0 };

    // SAFETY（以下五個）: 只會由 COM 以上面兩個 static 為 this 呼叫，指標依 COM 契約有效。
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            let known = [IUnknown::IID, IFileSystemBindData::IID].contains(&*iid);
            *out = if known { this } else { std::ptr::null_mut() };
            if known { S_OK } else { E_NOINTERFACE }
        }
    }
    unsafe extern "system" fn add_ref(_: *mut c_void) -> u32 {
        2
    }
    unsafe extern "system" fn release(_: *mut c_void) -> u32 {
        1
    }
    unsafe extern "system" fn set_find_data(_: *mut c_void, _: *const WIN32_FIND_DATAW) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn get_find_data(this: *mut c_void, out: *mut WIN32_FIND_DATAW) -> HRESULT {
        unsafe {
            let attributes = (*this.cast::<Pretend>()).attributes;
            out.write(WIN32_FIND_DATAW { dwFileAttributes: attributes, ..Default::default() });
        }
        S_OK
    }

    fn pretend_item(name: &str, dir: bool) -> Result<IShellItemImageFactory> {
        let raw = (&raw const *if dir { &PRETEND_DIR } else { &PRETEND_FILE }).cast_mut().cast::<c_void>();
        // SAFETY: raw 指向版面符合 COM 的 static 物件，永遠有效；其他介面由 windows crate 管理參考計數。
        unsafe {
            let data = IUnknown::from_raw_borrowed(&raw).ok_or(E_POINTER)?;
            let ctx: IBindCtx = CreateBindCtx(0)?;
            let opts = BIND_OPTS {
                cbStruct: size_of::<BIND_OPTS>() as u32,
                grfMode: STGM_CREATE.0,
                ..Default::default()
            };
            ctx.SetBindOptions(&opts)?;
            ctx.RegisterObjectParam(STR_FILE_SYS_BIND_DATA, data)?;
            SHCreateItemFromParsingName(&HSTRING::from(format!(r"C:\{name}")), &ctx)
        }
    }

    fn real_item(name: &[u16]) -> Result<IShellItemImageFactory> {
        debug_assert_eq!(name.last(), Some(&0));
        // SAFETY: name 以 NUL 結尾。
        unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None) }
    }

    fn attributes(name: &[u16]) -> Option<FILE_FLAGS_AND_ATTRIBUTES> {
        // SAFETY: name 以 NUL 結尾。只讀屬性不會觸發雲端下載。
        let a = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
        (a != INVALID_FILE_ATTRIBUTES).then_some(FILE_FLAGS_AND_ATTRIBUTES(a))
    }

    /// 內容不在本機（OneDrive 僅線上等），讀取就會觸發下載
    fn is_remote(a: FILE_FLAGS_AND_ATTRIBUTES) -> bool {
        a.0 & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE).0 != 0
    }

    /// 一定要有圖可用：真正的圖示拿不到時，退回同類型的通用圖示。
    pub fn icon(key: &IconKey, px: u32) -> Option<ColorImage> {
        let render = |item: Result<IShellItemImageFactory>| item.ok().and_then(|i| icon_image(&i, px));
        match key {
            IconKey::Folder => render(pretend_item("folder", true)),
            IconKey::Ext(e) => {
                let named = if e.is_empty() { None } else { render(pretend_item(&format!("file.{e}"), false)) };
                named.or_else(|| render(pretend_item("file", false)))
            }
            IconKey::Shell(name) => {
                let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
                render(real_item(&name)).or_else(|| icon(&IconKey::Folder, px))
            }
            IconKey::Path(p) | IconKey::Thumb(p, _) if crate::backend::places::wsl_missing(p) => icon(&IconKey::Folder, px),
            IconKey::Path(p) | IconKey::Thumb(p, _) => {
                let name = worker::wide(p);
                let attr = attributes(&name);
                let is_dir = attr.is_some_and(|a| a.contains(FILE_ATTRIBUTE_DIRECTORY));
                let real = match attr {
                    // 從 exe 抽圖示要讀內容
                    Some(a) if is_remote(a) && !is_dir => None,
                    // 沒有媒體的磁碟機讀不到屬性，但仍有圖示
                    None if p.parent().is_some() => None,
                    _ => render(real_item(&name)),
                };
                real.or_else(|| {
                    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    icon(&if is_dir { IconKey::Folder } else { IconKey::Ext(ext) }, px)
                })
            }
        }
    }

    /// 沒有大圖示的檔案在大尺寸時，Shell 會自己加框並把小圖置中，與檔案總管一致，不另外處理。
    fn icon_image(item: &IShellItemImageFactory, px: u32) -> Option<ColorImage> {
        image(item, px, SIIGBF_ICONONLY).ok()
    }

    fn image(item: &IShellItemImageFactory, px: u32, flags: SIIGBF) -> Result<ColorImage> {
        let size = SIZE { cx: px as i32, cy: px as i32 };
        let mut tries = 0;
        loop {
            // SAFETY: 回傳的 HBITMAP 立刻交給 Bitmap 保管。
            match unsafe { item.GetImage(size, flags) } {
                Ok(b) => return bitmap::Bitmap(b).to_image().ok_or_else(|| E_FAIL.into()),
                // 另一條執行緒正在擷取同一個圖示，稍等就好
                Err(e) if e.code() == E_PENDING && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Err(true) = 之後可以再試
    pub fn thumbnail(path: &Path, px: u32) -> std::result::Result<ColorImage, bool> {
        if crate::backend::places::wsl_missing(path) {
            return Err(false);
        }
        let name = worker::wide(path);
        let remote = is_remote(attributes(&name).ok_or(true)?);
        // 線上檔案只取系統快取裡現成的，絕不觸發下載
        let flags = if remote { SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY } else { SIIGBF_THUMBNAILONLY };
        real_item(&name).and_then(|i| image(&i, px, flags)).map_err(|e| {
            // 線上檔案日後可能已下載；正在寫入的檔案也值得再試
            remote || e.code() == E_PENDING || e.code() == ERROR_SHARING_VIOLATION.to_hresult()
        })
    }

    pub fn has_custom_icon(dir: &Path) -> bool {
        if dir.parent().is_none() {
            return true;
        }
        if crate::backend::places::wsl_missing(dir) {
            return false;
        }
        // Shell 只在資料夾有唯讀或系統屬性時才理會 desktop.ini
        let custom = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM;
        if !attributes(&worker::wide(dir)).is_some_and(|a| a.0 & custom.0 != 0) {
            return false;
        }
        attributes(&worker::wide(&dir.join("desktop.ini"))).is_some_and(|a| !is_remote(a))
    }

    pub fn ext_has_thumb(ext: &str) -> bool {
        let ext = HSTRING::from(format!(".{ext}"));
        // IThumbnailProvider 與舊式的 IExtractImage
        [w!("{E357FCCD-A995-4576-B01F-234630154E96}"), w!("{BB2E617C-0920-11D1-9A0B-00C04FC2D6C1}")].into_iter().any(
            |handler| {
                let mut len = 0;
                // SAFETY: 只查詢所需長度，不寫入緩衝區。
                let hr = unsafe {
                    AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_SHELLEXTENSION, &ext, handler, None, &mut len)
                };
                hr.is_ok() && len > 1
            },
        )
    }
}

// ───────────── 點陣圖轉換 ─────────────

mod bitmap {
    use eframe::egui::{Color32, ColorImage};
    use windows::Win32::Graphics::Gdi::*;

    /// 離開範圍時釋放的 HBITMAP
    pub struct Bitmap(pub HBITMAP);

    impl Drop for Bitmap {
        fn drop(&mut self) {
            // SAFETY: 由 GetImage 交給我們、只在此釋放一次。
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }

    impl Bitmap {
        pub fn to_image(&self) -> Option<ColorImage> {
            let mut info = BITMAP::default();
            // SAFETY: 緩衝區大小與結構一致。
            let n = unsafe {
                GetObjectW(self.0.into(), size_of::<BITMAP>() as i32, Some((&raw mut info).cast()))
            };
            let (w, h) = (info.bmWidth, info.bmHeight.abs());
            if n == 0 || !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
                return None;
            }
            // 高度取負值：不論來源方向，一律要求由上而下
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bgra = vec![0u8; w as usize * h as usize * 4];
            // SAFETY: bgra 剛好容納 w*h 個 32 位元像素；DC 用完即刪。
            let lines = unsafe {
                let dc = CreateCompatibleDC(None);
                let n = GetDIBits(dc, self.0, 0, h as u32, Some(bgra.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
                let _ = DeleteDC(dc);
                n
            };
            (lines == h)
                .then(|| ColorImage::new([w as usize, h as usize], to_premultiplied(&bgra, info.bmBitsPixel == 32)))
        }
    }

    /// Shell 給的 32 位元圖有三種：預乘 alpha、直接 alpha、以及 alpha 全是 0 的不透明圖。
    pub fn to_premultiplied(bgra: &[u8], has_alpha: bool) -> Vec<Color32> {
        let px = bgra.as_chunks::<4>().0;
        let opaque = !has_alpha || (px.iter().all(|p| p[3] == 0) && px.iter().any(|p| p[..3] != [0; 3]));
        // 預乘的顏色不可能大於 alpha；留一點餘裕給捨入誤差
        let straight = !opaque && px.iter().any(|&[b, g, r, a]| b.max(g).max(r) > a.saturating_add(3));
        px.iter()
            .map(|&[b, g, r, a]| match (opaque, straight) {
                (true, _) => Color32::from_rgb(r, g, b),
                (_, true) => {
                    let m = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
                    Color32::from_rgba_premultiplied(m(r), m(g), m(b), a)
                }
                _ => Color32::from_rgba_premultiplied(r.min(a), g.min(a), b.min(a), a),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::Color32;

    fn job(name: &str, wanted: u64, asked: u64, seq: u64) -> Job {
        Job {
            what: What::Image(IconKey::Ext(name.into()), 16),
            wanted: Wanted::new(AtomicU64::new(wanted)),
            asked,
            seq,
        }
    }

    fn name(j: &Job) -> &str {
        match &j.what {
            What::Image(IconKey::Ext(e), _) => e,
            _ => unreachable!(),
        }
    }

    /// 重複「一個 frame」直到條件成立
    fn frames<T>(cache: &mut IconCache, ctx: &Context, mut f: impl FnMut(&mut IconCache) -> Option<T>) -> Option<T> {
        for _ in 0..1000 {
            cache.begin_frame(ctx);
            if let Some(t) = f(cache) {
                return Some(t);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("explorer_icons_test_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_png(path: &Path, w: u32, h: u32, rgb: [u8; 3]) {
        let mut e = png::Encoder::new(std::fs::File::create(path).unwrap(), w, h);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let data: Vec<u8> = (0..w * h).flat_map(|_| rgb).collect();
        e.write_header().unwrap().write_image_data(&data).unwrap();
    }

    #[test]
    fn visible_and_recent_jobs_go_first() {
        // a、b 仍可見但較早要求；c、d 是剛捲進來的；old 已捲出畫面
        let mut q = vec![job("old", 3, 3, 1), job("a", 20, 10, 2), job("b", 20, 10, 3), job("c", 20, 20, 4), job("d", 20, 20, 5)];
        let mut skipped = vec![];
        let order: Vec<String> =
            std::iter::from_fn(|| pick(&mut q, 20, &mut skipped)).map(|j| name(&j).to_owned()).collect();
        assert_eq!(order, ["c", "d", "a", "b"]);
        let mut q = vec![job("shared", 20, 10, 1)];
        q.push(Job { what: What::Image(IconKey::Path("x.exe".into()), 16), ..job("", 20, 20, 2) });
        assert_eq!(pick(&mut q, 20, &mut skipped).as_ref().map(name), Some("shared"));
        assert_eq!(skipped.iter().map(name).collect::<Vec<_>>(), ["old"]);
    }

    #[test]
    fn eviction_drops_oldest_but_keeps_visible() {
        let mut v = vec![(5, 10), (1, 10), (3, 10), (9, 10)];
        assert_eq!(evict_limit(&mut v, 40, 25, 9), 4);
        // 全部都在畫面上時，寧可超過預算也不淘汰
        assert_eq!(evict_limit(&mut [(9, 100), (9, 100)], 200, 50, 9), 0);
        assert_eq!(evict_limit(&mut [(1, 10)], 10, 50, 9), 0);
    }

    #[test]
    fn alpha_modes() {
        let conv = |px: &[[u8; 4]], alpha| bitmap::to_premultiplied(px.as_flattened(), alpha);
        // 預乘：原樣保留（BGRA → RGBA）
        assert_eq!(conv(&[[10, 20, 30, 128]], true), [Color32::from_rgba_premultiplied(30, 20, 10, 128)]);
        // 直接 alpha：要乘上去
        assert_eq!(conv(&[[0, 0, 255, 128]], true), [Color32::from_rgba_premultiplied(128, 0, 0, 128)]);
        // alpha 全 0 但有顏色、或來源不是 32 位元：視為不透明
        assert_eq!(conv(&[[1, 2, 3, 0], [0, 0, 0, 0]], true), [Color32::from_rgb(3, 2, 1), Color32::BLACK]);
        assert_eq!(conv(&[[1, 2, 3, 0]], false), [Color32::from_rgb(3, 2, 1)]);
        // 整張透明就是透明
        assert_eq!(conv(&[[0; 4]], true), [Color32::TRANSPARENT]);
    }

    #[test]
    fn shell_path_text() {
        let s = |p: &str| String::from_utf16(&worker::wide(Path::new(p))).unwrap();
        assert_eq!(s("C:/a/b"), "C:\\a\\b\0");
        assert_eq!(s(r"\\?\C:\a"), "C:\\a\0");
        assert_eq!(s(r"\\?\UNC\srv\x"), "\\\\srv\\x\0");
        assert_eq!(s(r"\\srv\x"), "\\\\srv\\x\0");
    }

    #[test]
    fn network_and_thumbs_use_slow_queue() {
        assert!(What::Image(IconKey::Thumb("C:\\a.png".into(), 0), 96).is_slow());
        assert!(What::Image(IconKey::Path(r"\\srv\a.exe".into()), 16).is_slow());
        assert!(!What::Image(IconKey::Path("C:\\a.exe".into()), 16).is_slow());
    }

    #[test]
    fn exact_sizes_and_fallbacks() {
        let ctx = Context::default();
        let mut c = IconCache::new(&ctx);
        for key in [
            IconKey::Folder,
            IconKey::Ext("txt".into()),
            IconKey::Ext("沒有人註冊 的副檔名".into()),
            IconKey::Shell("shell:::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            IconKey::Path("C:\\".into()),
            IconKey::Path("C:\\不存在\\x.exe".into()),
        ] {
            for px in [16, 20, 24, 32, 256] {
                let size = frames(&mut c, &ctx, |c| c.get(&key, px).filter(|t| t.size.x == px as f32)).map(|t| t.size);
                assert_eq!(size, Some(eframe::egui::Vec2::splat(px as f32)), "{key:?} {px}");
            }
        }
    }

    #[test]
    fn thumbnails_and_changes() {
        let (ctx, dir) = (Context::default(), scratch("thumb"));
        let mut c = IconCache::new(&ctx);
        let (good, bad) = (dir.join("a.png"), dir.join("bad.png"));
        write_png(&good, 400, 200, [200, 10, 10]);
        std::fs::write(&bad, b"x").unwrap();
        let t = |s| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(s));

        let a = frames(&mut c, &ctx, |c| c.for_path(&good, false, t(1), 96, true).filter(|t| t.is_thumb)).unwrap();
        assert_eq!((a.size.x, a.size.y), (96.0, 48.0));
        // 換尺寸時先拿舊尺寸頂著
        assert_eq!(c.for_path(&good, false, t(1), 200, true).unwrap().id, a.id);
        // 修改時間變了就重新產生
        write_png(&good, 200, 400, [10, 10, 200]);
        let b = frames(&mut c, &ctx, |c| c.for_path(&good, false, t(2), 96, true).filter(|t| t.is_thumb)).unwrap();
        assert_ne!(a.id, b.id);

        // 壞掉的圖：退回類型圖示，且不再重試
        let key = IconKey::Thumb(bad.clone(), 1);
        let failed = |c: &IconCache| {
            c.slots.get(&key).is_some_and(|v| matches!(v[..], [(96, State::Failed { retry: None })]))
        };
        let icon = frames(&mut c, &ctx, |c| c.for_path(&bad, false, t(1), 96, true).filter(|_| failed(c))).unwrap();
        assert!(!icon.is_thumb);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn plain_folder_has_no_custom_icon() {
        let dir = scratch("plain");
        assert!(!shell::has_custom_icon(&dir));
        assert!(shell::has_custom_icon(Path::new("C:\\")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_gdi_leak() {
        use windows::Win32::System::Threading::{GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources};
        // SAFETY: 目前行程的虛擬 handle 永遠有效；COM 初始化在測試執行緒結束時一併釋放。
        let count = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED)
        };
        let render = || assert!(shell::icon(&IconKey::Ext("txt".into()), 32).is_some());
        render();
        let before = count();
        (0..300).for_each(|_| render());
        // 其他測試同時在跑，留一點餘裕
        assert!(count() < before + 100, "{before} → {}", count());
    }
}
