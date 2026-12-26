//! 自訂背景：漸層、圖片、GIF 或影片，畫在所有面板底下。解碼和模糊都在背景執行緒。

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use eframe::egui::{
    Color32, ColorImage, Context, Mesh, Rect, Shape, TextureHandle, TextureOptions, Ui, Vec2, epaint::Vertex, pos2, vec2,
};

use crate::backend::picture;
use crate::backend::video::{self, Next, Video};
use crate::look::{Back, Fit, Look};
use crate::theme;

/// 圖片路徑與模糊程度；任一個變了就要重新載入
type Key = (String, u8);

/// 長邊最多解到這麼大，4K 螢幕上也看不出差別
const MAX: f32 = 2560.0;
/// GIF 所有格加起來最多佔用的記憶體
const MOVING_LIMIT: usize = 96 << 20;
/// 換格最快每秒約 30 次
const FASTEST: f64 = 1.0 / 30.0;

struct Loaded {
    /// (圖, 停留秒數)；靜態圖只有一格
    frames: Vec<(Arc<ColorImage>, f64)>,
    size: Vec2,
}

/// 播放到第幾秒；暫停期間不前進
#[derive(Default)]
struct Clock {
    at: f64,
    seen: Option<f64>,
}

impl Clock {
    fn tick(&mut self, now: f64, playing: bool) {
        if let Some(t) = self.seen.filter(|_| playing) {
            // 主執行緒卡住或剛從睡眠醒來時，不要一次跳過一大段
            self.at += (now - t).clamp(0.0, 0.25);
        }
        self.seen = playing.then_some(now);
    }
}

#[derive(Default)]
pub struct Backdrop {
    /// 畫面上的那一格與原始尺寸
    shown: Option<(TextureHandle, Vec2)>,
    clock: Clock,
    // 圖片
    /// `frames` 或 `failed` 對應的設定
    key: Option<Key>,
    waiting: Option<(Key, Receiver<Option<Loaded>>)>,
    /// 會動的圖才留著每一格
    frames: Vec<(Arc<ColorImage>, f64)>,
    frame: usize,
    // 影片
    video: Option<(Key, Video)>,
    /// 下一格不必等時間到
    hurry: bool,
    pub failed: bool,
}

impl Backdrop {
    fn put(&mut self, ctx: &Context, img: Arc<ColorImage>, size: Vec2) {
        match &mut self.shown {
            Some((t, s)) => {
                t.set(img, TextureOptions::LINEAR_REPEAT);
                *s = size;
            }
            None => self.shown = Some((ctx.load_texture("backdrop", img, TextureOptions::LINEAR_REPEAT), size)),
        }
    }

    /// 設定變了就在背景載入；載好之前先留著舊的，拖動滑桿時才不會閃爍。
    fn image(&mut self, ctx: &Context, look: &Look, playing: bool) {
        self.video = None;
        let want = (look.image.clone(), look.blur);
        // 換了圖就不等舊的，它可能卡在連不上的網路位置；只調模糊的話等這次做完
        self.waiting.take_if(|w| w.0.0 != want.0);
        if let Some((key, rx)) = &self.waiting
            && let Ok(r) = rx.try_recv()
        {
            // 只改了模糊程度的話，接著原本的地方播
            if self.key.as_ref().is_none_or(|k| k.0 != key.0) {
                self.clock = Clock::default();
            }
            self.key = Some(key.clone());
            self.waiting = None;
            self.failed = r.is_none();
            match r {
                Some(l) => {
                    self.frame = frame_at(&l.frames, if look.animate { self.clock.at } else { 0.0 }).0;
                    self.put(ctx, l.frames[self.frame].0.clone(), l.size);
                    self.frames = if l.frames.len() > 1 { l.frames } else { vec![] };
                }
                None => (self.shown, self.frames) = (None, vec![]),
            }
        }
        if look.image.is_empty() {
            *self = Backdrop::default();
        } else if self.waiting.is_none() && self.key.as_ref() != Some(&want) {
            let (tx, rx) = channel();
            let (ctx, (file, blur)) = (ctx.clone(), want.clone());
            std::thread::spawn(move || {
                let r = std::panic::catch_unwind(|| load(Path::new(&file), blur));
                let _ = tx.send(r.unwrap_or(None));
                ctx.request_repaint();
            });
            self.waiting = Some((want, rx));
        }
        if self.frames.is_empty() {
            return;
        }
        if !look.animate {
            self.clock = Clock::default();
        }
        self.clock.tick(ctx.input(|i| i.time), playing);
        let (i, left) = frame_at(&self.frames, self.clock.at);
        if i != self.frame
            && let Some((_, size)) = self.shown
        {
            self.frame = i;
            self.put(ctx, self.frames[i].0.clone(), size);
        }
        if playing {
            ctx.request_repaint_after(Duration::from_secs_f64(left.max(FASTEST)));
        }
    }

    fn video(&mut self, ctx: &Context, look: &Look, playing: bool) {
        if self.video.is_none() {
            // 從別種背景換過來
            *self = Backdrop::default();
        }
        if look.video.is_empty() {
            return;
        }
        let want = (look.video.clone(), look.blur);
        match &mut self.video {
            Some((k, _)) if *k == want => {}
            Some((k, v)) if k.0 == want.0 => {
                v.set_blur(want.1);
                *k = want;
                self.hurry = true;
            }
            _ => {
                let v = Video::open(ctx, Path::new(&want.0), want.1);
                self.video = Some((want, v));
                (self.clock, self.hurry, self.failed) = (Clock::default(), true, false);
            }
        }
        self.clock.tick(ctx.input(|i| i.time), playing);
        // 停住時已經有畫面就不必再拿；影片執行緒做好一格之後會自己停下來等
        if !playing && !self.hurry {
            return;
        }
        let Some((_, v)) = &self.video else { return };
        match v.next(self.clock.at, self.hurry) {
            Next::Show(f) => {
                self.clock.at = video::caught_up(self.clock.at, f.at);
                (self.hurry, self.failed) = (false, false);
                self.put(ctx, Arc::new(f.img), vec2(f.size.0, f.size.1));
                if playing {
                    ctx.request_repaint_after(Duration::from_secs_f64(FASTEST));
                }
            }
            Next::Wait(t) => ctx.request_repaint_after(Duration::from_secs_f64(t)),
            Next::Busy => {}
            Next::Failed => (self.failed, self.shown, self.hurry) = (true, None, false),
        }
    }

    /// 每個 frame 都要呼叫，不再需要的圖片與影片才會釋放。`hold` 是省電中，停在目前這一格。
    pub fn paint(&mut self, ui: &Ui, rect: Rect, look: &Look, hold: bool) {
        let ctx = ui.ctx();
        let seen = ctx.input(|i| !i.viewport().minimized.unwrap_or(false) && (i.focused || !look.rest));
        let playing = look.animate && seen && !hold;
        match look.back {
            Back::None => return *self = Backdrop::default(),
            Back::Gradient => {
                *self = Backdrop::default();
                ui.painter().with_clip_rect(rect).add(gradient(rect, look.from, look.to, look.angle));
                return;
            }
            Back::Image => self.image(ctx, look, playing),
            Back::Video => self.video(ctx, look, playing),
        }
        ui.painter().rect_filled(rect, 0.0, theme::c().base);
        if let Some((tex, size)) = &self.shown {
            let (at, uv) = place(rect, *size / ctx.pixels_per_point(), look.fit);
            ui.painter().with_clip_rect(rect).image(tex.id(), at, uv, Color32::WHITE);
        }
    }
}

/// 循環播放到第 `at` 秒時是哪一格，以及離下一格還有幾秒。
fn frame_at<T>(frames: &[(T, f64)], at: f64) -> (usize, f64) {
    let total: f64 = frames.iter().map(|f| f.1).sum();
    if total <= 0.0 {
        return (0, f64::from(u32::MAX));
    }
    let mut t = at % total;
    for (i, (_, secs)) in frames.iter().enumerate() {
        if t < *secs {
            return (i, secs - t);
        }
        t -= secs;
    }
    (frames.len() - 1, 0.0)
}

/// 圖片畫在哪裡，以及取用圖片的哪個範圍（0–1，並排時會超過 1）
fn place(rect: Rect, size: Vec2, fit: Fit) -> (Rect, Rect) {
    let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let k = rect.size() / size;
    let scaled = |k: f32| Rect::from_center_size(rect.center(), size * k);
    match fit {
        Fit::Cover => (scaled(k.x.max(k.y)), all),
        Fit::Contain => (scaled(k.x.min(k.y)), all),
        Fit::Stretch => (rect, all),
        Fit::Center => (scaled(1.0), all),
        Fit::Tile => (rect, Rect::from_min_size(pos2(0.0, 0.0), k)),
    }
}

/// 四個角各取一個顏色，中間由 GPU 補間；線性漸層這樣就很準確。
pub fn gradient(rect: Rect, from: Color32, to: Color32, angle: u16) -> Shape {
    let a = f32::from(angle).to_radians();
    let dir = vec2(a.cos(), a.sin());
    let half = rect.size() / 2.0;
    let reach = (half.x * dir.x.abs() + half.y * dir.y.abs()).max(1.0);
    let mut m = Mesh::default();
    for p in [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()] {
        let t = (p - rect.center()).dot(dir) / reach / 2.0 + 0.5;
        m.vertices.push(Vertex { pos: p, uv: eframe::egui::epaint::WHITE_UV, color: from.lerp_to_gamma(to, t) });
    }
    m.indices = vec![0, 1, 2, 0, 2, 3];
    Shape::mesh(m)
}

fn load(p: &Path, blur: u8) -> Option<Loaded> {
    let pic = picture::load(p, MAX as u32)?;
    let moving = pic.frames.len() > 1;
    let mut max = video::blur_size(MAX, blur);
    if moving {
        // 格數多就縮小，全部加起來才不會吃光記憶體
        let [w, h] = pic.frames[0].0.resolution();
        let room = (MOVING_LIMIT / 4 / pic.frames.len()) as f64;
        max = max.min((w.max(h) as f64 * (room / (w * h).max(1) as f64).sqrt().min(1.0)) as usize).max(16);
    }
    let one = |(img, secs): (ColorImage, f64)| {
        let small = img.resolution().into_iter().max().unwrap_or(0) <= max;
        let img = if small { img } else { video::shrunk(&img, max) };
        (Arc::new(if blur > 0 { video::blurred(img) } else { img }), secs)
    };
    let frames: Vec<_> = pic.frames.into_iter().map(one).collect();
    (!frames.is_empty()).then_some(Loaded { frames, size: vec2(pic.size.0 as f32, pic.size.1 as f32) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits() {
        let r = Rect::from_min_size(pos2(10.0, 0.0), vec2(200.0, 100.0));
        let s = vec2(50.0, 50.0);
        assert_eq!(place(r, s, Fit::Cover).0.size(), vec2(200.0, 200.0));
        assert_eq!(place(r, s, Fit::Contain).0.size(), vec2(100.0, 100.0));
        assert_eq!(place(r, s, Fit::Center).0, Rect::from_center_size(r.center(), s));
        assert_eq!(place(r, s, Fit::Tile).1.size(), vec2(4.0, 2.0));
    }

    #[test]
    fn animation_loops() {
        let f = [((), 0.5), ((), 0.25), ((), 0.25)];
        let at = |t| frame_at(&f, t);
        assert_eq!(at(0.0), (0, 0.5));
        assert_eq!(at(0.5), (1, 0.25));
        assert_eq!(at(0.875), (2, 0.125));
        assert_eq!(at(10.25), (0, 0.25));
        assert_eq!(frame_at::<()>(&[((), 0.0)], 3.0).0, 0);
    }

    /// 失焦、最小化、關掉動畫或省電時停在原地，而且不再要求重畫。
    #[test]
    fn pauses_with_the_window() {
        use eframe::egui::{RawInput, ViewportId};
        let look = Look { back: Back::Image, image: "x".into(), ..Look::default() };
        let play = |look: &Look, focused: bool, minimized: bool, hold: bool| {
            let ctx = Context::default();
            let img = Arc::new(ColorImage::filled([2, 2], Color32::RED));
            let mut b = Backdrop { key: Some(("x".into(), 0)), frames: vec![(img.clone(), 0.1), (img, 0.1)], ..Backdrop::default() };
            let mut delay = Duration::ZERO;
            for i in 0..20 {
                let mut raw = RawInput { focused, time: Some(f64::from(i) * 0.02), ..RawInput::default() };
                raw.viewports.entry(ViewportId::ROOT).or_default().minimized = Some(minimized);
                let mut out = ctx.run_ui(raw, |ui| b.paint(ui, ui.max_rect(), look, hold));
                out.textures_delta.clear();
                delay = out.viewport_output[&ViewportId::ROOT].repaint_delay;
            }
            (b.clock.at > 0.1, delay < Duration::from_secs(1))
        };
        let run = |look: &Look, focused: bool, minimized: bool| play(look, focused, minimized, false);
        assert_eq!(run(&look, true, false), (true, true));
        assert_eq!(run(&look, false, false), (false, false));
        assert_eq!(run(&look, true, true), (false, false));
        assert_eq!(run(&Look { rest: false, ..look.clone() }, false, false), (true, true));
        assert_eq!(run(&Look { rest: false, ..look.clone() }, false, true), (false, false));
        assert_eq!(run(&Look { animate: false, ..look.clone() }, true, false), (false, false));
        assert_eq!(play(&look, true, false, true), (false, false));
    }

    /// 原本的圖卡在讀取時，改選的圖要能馬上載入
    #[test]
    fn a_stuck_image_does_not_hold_up_the_next() {
        let file = std::env::temp_dir().join(format!("explorer-back-{}.bmp", std::process::id()));
        // 1×1 的 BMP
        let mut b = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0".to_vec();
        b.resize(58, 0);
        std::fs::write(&file, b).unwrap();
        let (_never, rx) = channel();
        let mut b = Backdrop { waiting: Some(((r"\\nas\a.png".into(), 0), rx)), ..Backdrop::default() };
        let look = Look { back: Back::Image, image: file.to_str().unwrap().into(), ..Look::default() };
        let ctx = Context::default();
        for _ in 0..500 {
            ctx.run_ui(Default::default(), |_| b.image(&ctx, &look, false)).textures_delta.clear();
            if b.key.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(&file).unwrap();
        assert_eq!(b.key, Some((look.image.clone(), look.blur)));
    }

    #[test]
    fn clock_stops_while_paused() {
        let mut c = Clock::default();
        c.tick(10.0, true);
        c.tick(10.125, true);
        assert_eq!(c.at, 0.125);
        c.tick(10.25, false);
        c.tick(90.0, true);
        assert_eq!(c.at, 0.125);
        // 睡眠醒來也不跳過一大段
        c.tick(900.0, true);
        assert_eq!(c.at, 0.375);
    }
}
