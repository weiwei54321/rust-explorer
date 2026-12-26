//! 當成背景播放的影片：背景執行緒用 Media Foundation 解碼成圖片，由 `ui::backdrop` 畫出來。沒有聲音，播完從頭開始。
//!
//! 一次只準備一格，介面拿走之後才解下一格。介面沒在畫（最小化、暫停）時，解碼自然就停了。

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use eframe::egui::{Color32, ColorImage, Context};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface, Result};

/// 背景不需要原始解析度
const MAX: f32 = 1280.0;
/// 模糊每一格都要做，再小一點才跟得上播放
const MAX_BLURRED: f32 = 960.0;
/// 每秒最多 30 格；留一點餘裕，免得時間戳記的誤差讓 30fps 的影片剛好少一半
const STEP: f64 = 1.0 / 30.0 - 0.003;
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub struct Frame {
    pub img: ColorImage,
    /// 考慮像素比例後的原始尺寸
    pub size: (f32, f32),
    /// 從開始播放算起的秒數，重播時繼續累加
    pub at: f64,
}

#[derive(Default)]
struct State {
    next: Option<Frame>,
    /// 早於這個時間的格不必做出來
    want: f64,
    blur: u8,
    stop: bool,
    failed: bool,
    /// 介面已經等到該換格的時間了，做好要通知它
    late: bool,
}

type Shared = (Mutex<State>, Condvar);

fn lock(s: &Shared) -> MutexGuard<'_, State> {
    s.0.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Video {
    shared: Arc<Shared>,
}

/// 介面問「現在該換哪一格」的結果
pub enum Next {
    /// 換成這一格
    Show(Frame),
    /// 還要等這麼多秒
    Wait(f64),
    /// 還沒解好，好了會通知重畫
    Busy,
    /// 打不開或沒有解碼器
    Failed,
}

impl Video {
    pub fn open(ctx: &Context, file: &Path, blur: u8) -> Self {
        let shared = Arc::new((Mutex::new(State { blur, ..State::default() }), Condvar::new()));
        let (s, ctx, file) = (shared.clone(), ctx.clone(), file.to_path_buf());
        let work = move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&s, &ctx, file)));
            if !matches!(r, Ok(Ok(()))) {
                lock(&s).failed = true;
                ctx.request_repaint();
            }
        };
        if std::thread::Builder::new().name("backdrop".into()).spawn(work).is_err() {
            lock(&shared).failed = true;
        }
        Video { shared }
    }

    /// `now` 是播放到第幾秒；`force` 時不管時間，有就換。
    pub fn next(&self, now: f64, force: bool) -> Next {
        let mut s = lock(&self.shared);
        match &s.next {
            Some(f) if !force && f.at > now => Next::Wait(f.at - now),
            None if s.failed => Next::Failed,
            None => {
                s.late = true;
                Next::Busy
            }
            Some(f) => {
                s.want = caught_up(now, f.at) + STEP;
                s.late = false;
                let f = s.next.take();
                self.shared.1.notify_all();
                f.map_or(Next::Busy, Next::Show)
            }
        }
    }

    /// 換了模糊程度：準備好的那一格已經過時了。
    pub fn set_blur(&self, blur: u8) {
        let mut s = lock(&self.shared);
        s.blur = blur;
        s.next = None;
        self.shared.1.notify_all();
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        // 不等執行緒結束：讀網路上的檔案可能卡很久
        lock(&self.shared).stop = true;
        self.shared.1.notify_all();
    }
}

/// 解碼跟不上時放慢播放，不要一直追趕；否則要跳過的會越來越多，畫面反而不動。
pub fn caught_up(now: f64, shown: f64) -> f64 {
    if now - shown > 0.25 { shown } else { now.max(shown) }
}

/// 模糊之後看不到細節，先縮小再處理又快又平滑。
pub fn blur_size(max: f32, blur: u8) -> usize {
    (max / (1.0 + f32::from(blur) * 0.12)) as usize
}

fn run(shared: &Shared, ctx: &Context, file: PathBuf) -> Result<()> {
    struct Session;
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        }
    }
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            CoUninitialize();
            return Err(e);
        }
        let _session = Session;
        play(shared, ctx, &file)
    }
}

unsafe fn play(shared: &Shared, ctx: &Context, file: &Path) -> Result<()> {
    unsafe {
        let r = Reader::open(file)?;
        let mut kind = r.kind()?;
        // 這一輪的起點、最後一格的時間，以及每格大約多長
        let (mut base, mut last, mut gap) = (0.0, 0.0, 1.0 / 30.0);
        let mut count = 0;
        loop {
            let (want, blur) = {
                let mut s = lock(shared);
                while s.next.is_some() && !s.stop {
                    s = shared.1.wait(s).unwrap_or_else(|e| e.into_inner());
                }
                if s.stop {
                    return Ok(());
                }
                (s.want, s.blur)
            };
            let (mut flags, mut time, mut sample) = (0, 0, None);
            r.0.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
            let has = |f: MF_SOURCE_READER_FLAG| flags & f.0 as u32 != 0;
            if has(MF_SOURCE_READERF_ERROR) {
                return Err(E_FAIL.into());
            }
            if has(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED) {
                kind = r.kind()?;
            }
            if let Some(sample) = sample {
                let t = time as f64 / 1e7;
                if t > last && t - last < 1.0 {
                    gap = t - last;
                }
                (last, count) = (t.max(last), count + 1);
                // 第一格一定要給，其餘太早的跳過
                let first = base == 0.0 && count == 1;
                if first || base + t >= want {
                    let img = kind.picture(&sample, blur)?;
                    let mut s = lock(shared);
                    // 處理期間模糊程度又變了就不要這一格
                    if s.blur == blur {
                        s.next = Some(Frame { img, size: kind.shown(), at: base + t });
                    }
                    if std::mem::take(&mut s.late) || first {
                        ctx.request_repaint();
                    }
                }
            }
            if has(MF_SOURCE_READERF_ENDOFSTREAM) {
                if count == 0 {
                    return Err(E_FAIL.into());
                }
                if count == 1 {
                    // 只有一格的影片就是一張圖；模糊程度改變時才需要再解一次
                    let mut s = lock(shared);
                    while s.blur == blur && !s.stop {
                        s = shared.1.wait(s).unwrap_or_else(|e| e.into_inner());
                    }
                }
                base += last + gap;
                (last, count) = (0.0, 0);
                r.rewind()?;
            }
        }
    }
}

struct Reader(IMFSourceReader);

unsafe fn pair(t: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    unsafe { t.GetUINT64(key) }.ok().map(|v| ((v >> 32) as u32, v as u32)).filter(|(a, b)| *a > 0 && *b > 0)
}

impl Reader {
    unsafe fn open(file: &Path) -> Result<Self> {
        unsafe {
            // 新的影像處理可以順便縮小，4K 影片差很多；直拍的影片要自己轉，所以不用它
            let r = Self::with(file, &MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING)?;
            let native = r.0.GetNativeMediaType(VIDEO, 0)?;
            let turned = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) != 0;
            if !turned
                && let Some((w, h)) = pair(&native, &MF_MT_FRAME_SIZE)
            {
                let k = (MAX / w.max(h) as f32).min(1.0);
                let even = |v: u32| (((v as f32 * k) as u32) & !1).max(2);
                if r.output(&MFVideoFormat_RGB32, Some((even(w), even(h)))).is_ok() || r.output(&MFVideoFormat_RGB32, None).is_ok() {
                    return Ok(r);
                }
            }
            let r = Self::with(file, &MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING)?;
            // 系統不肯轉成 RGB 時，直接拿解碼器的 NV12 自己換算
            r.output(&MFVideoFormat_RGB32, None).or_else(|_| r.output(&MFVideoFormat_NV12, None))?;
            Ok(r)
        }
    }

    unsafe fn with(file: &Path, processing: &GUID) -> Result<Self> {
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 1)?;
            let a = a.ok_or(E_FAIL)?;
            a.SetUINT32(processing, 1)?;
            let r = MFCreateSourceReaderFromURL(&HSTRING::from(file), &a)?;
            r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            r.SetStreamSelection(VIDEO, true)?;
            Ok(Reader(r))
        }
    }

    unsafe fn output(&self, format: &GUID, size: Option<(u32, u32)>) -> Result<()> {
        unsafe {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, format)?;
            if let Some((w, h)) = size {
                t.SetUINT64(&MF_MT_FRAME_SIZE, u64::from(w) << 32 | u64::from(h))?;
            }
            self.0.SetCurrentMediaType(VIDEO, None, &t)
        }
    }

    unsafe fn kind(&self) -> Result<Kind> {
        unsafe {
            let t = self.0.GetCurrentMediaType(VIDEO)?;
            let native = self.0.GetNativeMediaType(VIDEO, 0)?;
            let (w, h) = pair(&t, &MF_MT_FRAME_SIZE).ok_or(E_FAIL)?;
            let nv12 = t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12;
            let row = i64::from(w) * if nv12 { 1 } else { 4 };
            let format = if nv12 { MFVideoFormat_NV12 } else { MFVideoFormat_RGB32 }.data1;
            let stride = t
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|v| v as i32)
                .or_else(|_| MFGetStrideForBitmapInfoHeader(format, w))?;
            if w.max(h) > 16384 || i64::from(stride).abs() < row || nv12 && stride < 0 {
                return Err(E_FAIL.into());
            }
            // 編碼時補滿的邊（1080p 常存成 1088 高）不可以畫出來
            let mut area = MFVideoArea::default();
            let bytes = std::slice::from_raw_parts_mut((&raw mut area).cast::<u8>(), size_of::<MFVideoArea>());
            let crop = t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok().then(|| {
                [i32::from(area.OffsetX.value), i32::from(area.OffsetY.value), area.Area.cx, area.Area.cy]
            });
            Ok(Kind {
                nv12,
                stride: stride as isize,
                size: (w as usize, h as usize),
                crop: crop_in(crop, w as usize, h as usize),
                turn: native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 360,
                original: pair(&native, &MF_MT_FRAME_SIZE).unwrap_or((w, h)),
                pixel: pair(&native, &MF_MT_PIXEL_ASPECT_RATIO).unwrap_or((1, 1)),
            })
        }
    }

    unsafe fn rewind(&self) -> Result<()> {
        unsafe {
            let mut v = PROPVARIANT::default();
            let inner = &mut *v.Anonymous.Anonymous;
            inner.vt = VT_I8;
            inner.Anonymous.hVal = 0;
            self.0.SetCurrentPosition(&GUID::zeroed(), &v)
        }
    }
}

/// 要取用的範圍 (左, 上, 寬, 高)；影片自己宣稱的數字不合理時就用整張。
fn crop_in(c: Option<[i32; 4]>, w: usize, h: usize) -> (usize, usize, usize, usize) {
    c.and_then(|c| {
        let [x, y, cw, ch] = c.map(|v| usize::try_from(v).ok());
        let c = (x?, y?, cw?, ch?);
        (c.2 > 0 && c.3 > 0 && c.0 + c.2 <= w && c.1 + c.3 <= h).then_some(c)
    })
    .unwrap_or((0, 0, w, h))
}

/// 解出來的每一格長什麼樣子
struct Kind {
    /// 亮度一整面，後面接著寬高各半的色差；否則是每點 4 位元組的 RGB32
    nv12: bool,
    /// 負的表示由下往上存
    stride: isize,
    size: (usize, usize),
    crop: (usize, usize, usize, usize),
    /// 內容被逆時針轉了幾度，顯示時要順時針轉回來
    turn: u32,
    original: (u32, u32),
    pixel: (u32, u32),
}

impl Kind {
    fn shown(&self) -> (f32, f32) {
        // 裁掉的邊依比例換算回原始尺寸
        let w = self.original.0 as f32 * self.crop.2 as f32 / self.size.0 as f32 * self.pixel.0 as f32 / self.pixel.1 as f32;
        let h = self.original.1 as f32 * self.crop.3 as f32 / self.size.1 as f32;
        if self.turn % 180 == 90 { (h, w) } else { (w, h) }
    }

    unsafe fn picture(&self, s: &IMFSample, blur: u8) -> Result<ColorImage> {
        unsafe {
            let b = s.ConvertToContiguousBuffer()?;
            let img = if let Ok(b) = b.cast::<IMF2DBuffer>() {
                let (mut top, mut pitch) = (std::ptr::null_mut(), 0);
                b.Lock2D(&mut top, &mut pitch)?;
                let ok = pitch.unsigned_abs() as usize >= self.size.0 * if self.nv12 { 1 } else { 4 } && !top.is_null() && !(self.nv12 && pitch < 0);
                let img = ok.then(|| self.shrink(top.cast(), pitch as isize, blur));
                let _ = b.Unlock2D();
                img
            } else {
                let (mut p, mut len) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut len))?;
                let ok = len as usize >= self.stride.unsigned_abs() * if self.nv12 { self.size.1 + self.size.1.div_ceil(2) } else { self.size.1 } && !p.is_null();
                let top = if self.stride < 0 { p.offset(-self.stride * (self.size.1 as isize - 1)) } else { p };
                let img = ok.then(|| self.shrink(top.cast(), self.stride, blur));
                let _ = b.Unlock();
                img
            };
            let mut img = turned(img.ok_or(E_FAIL)?, self.turn);
            if blur > 0 {
                img = blurred(img);
            }
            Ok(img)
        }
    }

    /// 裁切並縮小：每個點取對應範圍的平均。`top` 是最上面一列。
    unsafe fn shrink(&self, top: *const c_void, pitch: isize, blur: u8) -> ColorImage {
        let (x0, y0, cw, ch) = self.crop;
        let (w, h) = fit(cw, ch, if blur > 0 { blur_size(MAX_BLURRED, blur) } else { MAX as usize });
        let mut out = Vec::with_capacity(w * h);
        for y in 0..h {
            let (a, b) = (y0 + y * ch / h, y0 + ((y + 1) * ch / h).max(y * ch / h + 1));
            for x in 0..w {
                let (l, r) = (x0 + x * cw / w, x0 + ((x + 1) * cw / w).max(x * cw / w + 1));
                let n = ((b - a) * (r - l)) as u32;
                if self.nv12 {
                    let uv = pitch * self.size.1 as isize;
                    // 同上；色差只取中間那一點，本來就只有四分之一的解析度
                    let (luma, u, v) = unsafe {
                        let p = top.cast::<u8>();
                        let sum = (a..b).map(|sy| {
                            let row = std::slice::from_raw_parts(p.offset(sy as isize * pitch).add(l), r - l);
                            row.iter().map(|v| u32::from(*v)).sum::<u32>()
                        });
                        let c = p.offset(uv + (a.midpoint(b - 1) / 2) as isize * pitch).add(l.midpoint(r - 1) / 2 * 2);
                        (sum.sum::<u32>() as f32 / n as f32, *c, *c.add(1))
                    };
                    out.push(rgb(luma, u, v, self.original.1 > 576));
                    continue;
                }
                let mut sum = [0u32; 3];
                for sy in a..b {
                    // 呼叫端已確認每一列至少有 size.0 個像素、共 size.1 列
                    let row = unsafe {
                        std::slice::from_raw_parts(top.cast::<u8>().offset(sy as isize * pitch).add(l * 4), (r - l) * 4)
                    };
                    for p in row.as_chunks::<4>().0 {
                        for (s, v) in sum.iter_mut().zip(p) {
                            *s += u32::from(*v);
                        }
                    }
                }
                let [b, g, r] = sum.map(|s| ((s + n / 2) / n) as u8);
                out.push(Color32::from_rgb(r, g, b));
            }
        }
        ColorImage::new([w, h], out)
    }
}

/// 影片的亮度與色差換算成 RGB；高畫質影片用 BT.709，其餘用 BT.601。
fn rgb(y: f32, u: u8, v: u8, hd: bool) -> Color32 {
    let (y, u, v) = ((y - 16.0) * 1.1644, f32::from(u) - 128.0, f32::from(v) - 128.0);
    let (rv, gu, gv, bu) = if hd { (1.7927, 0.2132, 0.5329, 2.1124) } else { (1.596, 0.3918, 0.813, 2.0172) };
    let f = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(f(y + rv * v), f(y - gu * u - gv * v), f(y + bu * u))
}

/// 長邊縮到 `max` 以內。
fn fit(w: usize, h: usize, max: usize) -> (usize, usize) {
    let long = w.max(h);
    if long <= max { (w, h) } else { ((w * max / long).max(1), (h * max / long).max(1)) }
}

/// 順時針轉 `degrees` 度，把直拍的影片轉正。
fn turned(img: ColorImage, degrees: u32) -> ColorImage {
    let [w, h] = img.resolution();
    let (src, side) = (img.pixels(), degrees % 180 == 90);
    if !matches!(degrees, 90 | 180 | 270) {
        return img;
    }
    let (nw, nh) = if side { (h, w) } else { (w, h) };
    let at = |x: usize, y: usize| match degrees {
        90 => (y, h - 1 - x),
        180 => (w - 1 - x, h - 1 - y),
        _ => (w - 1 - y, x),
    };
    let px = (0..nh).flat_map(|y| (0..nw).map(move |x| (x, y))).map(|(x, y)| at(x, y)).map(|(x, y)| src[y * w + x]).collect();
    ColorImage::new([nw, nh], px)
}

/// 縮小一張圖，每個點取對應範圍的平均。
pub fn shrunk(img: &ColorImage, max: usize) -> ColorImage {
    let [w, h] = img.resolution();
    let (nw, nh) = fit(w, h, max);
    let mut out = Vec::with_capacity(nw * nh);
    for y in 0..nh {
        let ys = y * h / nh..((y + 1) * h / nh).max(y * h / nh + 1);
        for x in 0..nw {
            let xs = x * w / nw..((x + 1) * w / nw).max(x * w / nw + 1);
            let n = (ys.len() * xs.len()) as u32;
            let mut sum = [n / 2; 4];
            for row in ys.clone() {
                for p in &img.pixels()[row * w + xs.start..row * w + xs.end] {
                    sum.iter_mut().zip(p.to_array()).for_each(|(s, v)| *s += u32::from(v));
                }
            }
            let [r, g, b, a] = sum.map(|s| (s / n) as u8);
            out.push(Color32::from_rgba_premultiplied(r, g, b, a));
        }
    }
    ColorImage::new([nw, nh], out)
}

/// 做三次方框模糊就很接近高斯模糊。
pub fn blurred(img: ColorImage) -> ColorImage {
    let [w, h] = img.resolution();
    let mut px: Vec<[u8; 4]> = img.pixels().iter().map(|c| c.to_array()).collect();
    let mut tmp = px.clone();
    for _ in 0..3 {
        // 每次都轉置著寫，兩次之後方向就回來了，而且永遠是沿著列讀
        box_pass(&px, &mut tmp, w, h);
        box_pass(&tmp, &mut px, h, w);
    }
    let px = px.into_iter().map(|[r, g, b, a]| Color32::from_rgba_premultiplied(r, g, b, a)).collect();
    ColorImage::new([w, h], px)
}

fn box_pass(src: &[[u8; 4]], dst: &mut [[u8; 4]], w: usize, h: usize) {
    const R: usize = 2;
    const N: u32 = 2 * R as u32 + 1;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        // 超出邊緣時重複最外圍的像素
        let at = |i: usize| row[i.saturating_sub(R).min(w - 1)].map(u32::from);
        let mut sum = [0u32; 4];
        for k in 0..2 * R {
            sum.iter_mut().zip(at(k)).for_each(|(s, v)| *s += v);
        }
        for x in 0..w {
            sum.iter_mut().zip(at(x + 2 * R)).for_each(|(s, v)| *s += v);
            dst[x * h + y] = sum.map(|s| ((s + N / 2) / N) as u8);
            sum.iter_mut().zip(at(x)).for_each(|(s, v)| *s -= v);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_decoding_slows_down_instead_of_skipping() {
        assert_eq!(caught_up(1.1, 1.0), 1.1);
        assert_eq!(caught_up(9.0, 1.0), 1.0);
        // 模糊程度改變而提早換格時，時鐘要跟上
        assert_eq!(caught_up(1.0, 1.03), 1.03);
    }

    #[test]
    fn crops_and_flips() {
        // 3x2、每列多 4 位元組、由下往上存；最右一欄是補滿的邊
        let px = |v: u8| [v, v + 1, v + 2, 0];
        let rows = [[px(30), px(40), px(99), [7; 4]], [px(10), px(20), px(99), [7; 4]]];
        let k = Kind { nv12: false, stride: -16, size: (3, 2), crop: (0, 0, 2, 2), turn: 0, original: (3, 2), pixel: (1, 1) };
        let img = unsafe { k.shrink(rows[1].as_ptr().cast(), k.stride, 0) };
        let got: Vec<u8> = img.pixels().iter().map(|c| c.b()).collect();
        assert_eq!((img.resolution(), got), ([2, 2], vec![10, 20, 30, 40]));
        assert_eq!(img.pixels()[0].r(), 12);
        assert_eq!(k.shown(), (2.0, 2.0));
        assert_eq!(crop_in(Some([0, 0, 1920, 1080]), 1920, 1088), (0, 0, 1920, 1080));
        assert_eq!(crop_in(Some([-1, 0, 5, 5]), 8, 8), (0, 0, 8, 8));
        assert_eq!(crop_in(Some([4, 0, 5, 5]), 8, 8), (0, 0, 8, 8));
    }

    #[test]
    fn reads_nv12() {
        // 2x2、每列 4 位元組：上白下黑、沒有顏色；換成紅色的色差後變紅
        let mut b = vec![235, 235, 9, 9, 16, 16, 9, 9, 128, 128, 9, 9];
        let k = Kind { nv12: true, stride: 4, size: (2, 2), crop: (0, 0, 2, 2), turn: 0, original: (2, 2), pixel: (1, 1) };
        let px = |b: &[u8]| unsafe { k.shrink(b.as_ptr().cast(), 4, 0) }.pixels().to_vec();
        assert_eq!(px(&b), [Color32::WHITE, Color32::WHITE, Color32::BLACK, Color32::BLACK]);
        (b[0], b[8], b[9]) = (81, 90, 240);
        let c = px(&b)[0];
        assert!(c.r() > 250 && c.g() < 5 && c.b() < 5, "{c:?}");
    }

    #[test]
    fn turns() {
        let img = || ColorImage::new([2, 1], vec![Color32::RED, Color32::BLUE]);
        let t = |d| (turned(img(), d).resolution(), turned(img(), d).pixels()[0]);
        assert_eq!(t(0), ([2, 1], Color32::RED));
        assert_eq!(t(180), ([2, 1], Color32::BLUE));
        // 順時針轉 90 度：左邊的跑到上面
        assert_eq!(t(90), ([1, 2], Color32::RED));
        assert_eq!(t(270), ([1, 2], Color32::BLUE));
    }

    #[test]
    fn sizes() {
        let img = ColorImage::filled([400, 100], Color32::from_rgb(10, 200, 30));
        let s = shrunk(&img, 40);
        assert_eq!(s.resolution(), [40, 10]);
        assert!(s.pixels().iter().all(|c| *c == Color32::from_rgb(10, 200, 30)));
        assert_eq!(shrunk(&img, 1000).resolution(), [400, 100]);
        assert!(blur_size(2560.0, 100) < 200 && blur_size(2560.0, 0) == 2560);
    }

    #[test]
    fn blur_keeps_flat_color_and_spreads_a_dot() {
        let flat = ColorImage::filled([9, 4], Color32::from_rgb(10, 200, 30));
        assert_eq!(blurred(flat.clone()).pixels(), flat.pixels());
        let mut px = vec![Color32::BLACK; 13 * 15];
        px[7 * 13 + 6] = Color32::WHITE;
        let b = blurred(ColorImage::new([13, 15], px));
        let at = |x: usize, y: usize| b.pixels()[y * 13 + x].r();
        assert!(at(6, 7) > 0 && at(6, 7) < 30 && at(6, 7) >= at(3, 7) && at(0, 0) == 0);
        assert_eq!((at(4, 7), at(6, 5)), (at(8, 7), at(6, 9)));
        assert_eq!(at(4, 7), at(6, 5));
    }

    /// 不是影片的檔案只會回報失敗，不會當掉。
    #[test]
    fn broken_files_fail() {
        let p = std::env::temp_dir().join(format!("explorer-video-{}.mp4", std::process::id()));
        std::fs::write(&p, b"not a video").unwrap();
        let v = Video::open(&Context::default(), &p, 0);
        let begin = std::time::Instant::now();
        while !matches!(v.next(0.0, false), Next::Failed) {
            assert!(begin.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        drop(v);
        std::fs::remove_file(&p).unwrap();
    }
}
