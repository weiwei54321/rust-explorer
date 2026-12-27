//! 用 WIC 解碼圖片供快速預覽使用：依 EXIF 轉正、支援 GIF 動畫。

use std::path::Path;

use eframe::egui::{Color32, ColorImage};
use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY, GENERIC_READ, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToUInt32WithDefault};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

pub struct Picture {
    /// 每一格與停留秒數；靜態圖只有一格
    pub frames: Vec<(ColorImage, f64)>,
    /// 原始尺寸
    pub size: (u32, u32),
}

/// GIF 全部解開後最多佔用的記憶體
const ANIMATION_LIMIT: usize = 256 << 20;
/// 原圖超過這麼多像素就不解；損毀的檔案常宣稱有 65535×65535
const PIXEL_LIMIT: u64 = 1 << 30;

/// 長邊超過 `max` 就縮小。在背景執行緒呼叫。
pub fn load(p: &Path, max: u32) -> Option<Picture> {
    load_until(p, max, &|| false)
}

/// 同 `load`，但 `stop` 回傳 true 時放棄（GIF 在格與格之間檢查）。
pub fn load_until(p: &Path, max: u32, stop: &dyn Fn() -> bool) -> Option<Picture> {
    unsafe {
        let r = CoInitializeEx(None, COINIT_MULTITHREADED);
        if r.is_err() && r != RPC_E_CHANGED_MODE || stop() {
            return None;
        }
        decode(p, max, stop).ok()
    }
}

pub(super) unsafe fn number(r: &IWICMetadataQueryReader, name: PCWSTR) -> Option<u32> {
    unsafe {
        let mut v = PROPVARIANT::default();
        r.GetMetadataByName(name, &mut v).ok()?;
        Some(PropVariantToUInt32WithDefault(&v, u32::MAX)).filter(|&n| n != u32::MAX)
    }
}

unsafe fn decode(p: &Path, max: u32, stop: &dyn Fn() -> bool) -> Result<Picture> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let dec = wic.CreateDecoderFromFilename(&HSTRING::from(p), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let n = dec.GetFrameCount()?;
        if n > 1 && dec.GetContainerFormat()? == GUID_ContainerFormatGif {
            return gif(&wic, &dec, n, max, stop);
        }
        let f = dec.GetFrame(0)?;
        let turn = f
            .GetMetadataQueryReader()
            .ok()
            .and_then(|r| number(&r, w!("/app1/ifd/{ushort=274}")).or_else(|| number(&r, w!("/ifd/{ushort=274}"))))
            .unwrap_or(1);
        let (mut w, mut h) = (0, 0);
        f.GetSize(&mut w, &mut h)?;
        let img = turned(pixels(&wic, &f.cast()?, max)?, turn);
        let size = if turn >= 5 { (h, w) } else { (w, h) };
        Ok(Picture { frames: vec![(img, 0.0)], size })
    }
}

pub(super) unsafe fn pixels(wic: &IWICImagingFactory, src: &IWICBitmapSource, max: u32) -> Result<ColorImage> {
    unsafe {
        let (mut w, mut h) = (0, 0);
        src.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > PIXEL_LIMIT {
            return Err(E_FAIL.into());
        }
        let mut src = src.clone();
        if w.max(h) > max {
            let k = max as f64 / w.max(h) as f64;
            (w, h) = (((w as f64 * k) as u32).max(1), ((h as f64 * k) as u32).max(1));
            let s = wic.CreateBitmapScaler()?;
            s.Initialize(&src, w, h, WICBitmapInterpolationModeFant)?;
            src = s.cast()?;
        }
        let c = wic.CreateFormatConverter()?;
        c.Initialize(&src, &GUID_WICPixelFormat32bppPRGBA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        // 記憶體不夠時回報失敗；直接用 vec! 會讓整個程式結束
        let n = w as usize * h as usize;
        let mut px = try_filled(n)?;
        // Color32 就是預乘過的 RGBA 四個位元組，與 32bppPRGBA 相同：直接解進去，不必再複製一份
        let bytes = std::slice::from_raw_parts_mut(px.as_mut_ptr().cast::<u8>(), n * 4);
        c.CopyPixels(std::ptr::null(), w * 4, bytes)?;
        Ok(ColorImage::new([w as usize, h as usize], px))
    }
}

/// 記憶體不夠時回報 E_OUTOFMEMORY，而不是讓整個程式結束。
fn try_filled(n: usize) -> Result<Vec<Color32>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| E_OUTOFMEMORY)?;
    v.resize(n, Color32::TRANSPARENT);
    Ok(v)
}

fn try_copy(src: &[Color32]) -> Result<Vec<Color32>> {
    let mut v = Vec::new();
    v.try_reserve_exact(src.len()).map_err(|_| E_OUTOFMEMORY)?;
    v.extend_from_slice(src);
    Ok(v)
}

/// 依 EXIF 方向轉正。
pub(super) fn turned(img: ColorImage, turn: u32) -> ColorImage {
    if !(2..=8).contains(&turn) {
        return img;
    }
    let [w, h] = img.resolution();
    let mut out = Vec::new();
    // 記憶體不夠時寧可不轉正，也不要讓程式結束
    if out.try_reserve_exact(w * h).is_err() {
        return img;
    }
    let src = img.pixels();
    let (nw, nh) = if turn >= 5 { (h, w) } else { (w, h) };
    for y in 0..nh {
        for x in 0..nw {
            let (sx, sy) = match turn {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                _ => (w - 1 - y, x),
            };
            out.push(src[sy * w + sx]);
        }
    }
    ColorImage::new([nw, nh], out)
}

/// GIF 的每一格只存變動的部分，要疊在前一格上。
unsafe fn gif(wic: &IWICImagingFactory, dec: &IWICBitmapDecoder, n: u32, max: u32, stop: &dyn Fn() -> bool) -> Result<Picture> {
    unsafe {
        let screen = dec.GetMetadataQueryReader()?;
        let first = dec.GetFrame(0)?;
        let (mut fw, mut fh) = (0, 0);
        first.GetSize(&mut fw, &mut fh)?;
        let w = number(&screen, w!("/logscrdesc/Width")).filter(|&v| v > 0).unwrap_or(fw) as usize;
        let h = number(&screen, w!("/logscrdesc/Height")).filter(|&v| v > 0).unwrap_or(fh) as usize;
        let size = (w as u32, h as u32);
        if w.max(h) > max as usize {
            // 大到顯示卡放不下的 GIF 很罕見，只顯示第一格
            return Ok(Picture { frames: vec![(pixels(wic, &first.cast()?, max)?, 0.0)], size });
        }
        let mut canvas = try_filled(w * h)?;
        let mut frames = vec![];
        for i in 0..n {
            if (i as usize + 1) * w * h * 4 > ANIMATION_LIMIT {
                break;
            }
            if stop() {
                return Err(E_FAIL.into());
            }
            let Ok(f) = dec.GetFrame(i) else { break };
            let q = f.GetMetadataQueryReader().ok();
            let get = |name| q.as_ref().and_then(|q| number(q, name)).unwrap_or(0) as usize;
            let (left, top) = (get(w!("/imgdesc/Left")), get(w!("/imgdesc/Top")));
            let (delay, disposal) = (get(w!("/grctlext/Delay")), get(w!("/grctlext/Disposal")));
            // 每一格自己宣稱的大小不可信，超過畫布上限就停在前一格
            let (mut iw, mut ih) = (0, 0);
            if f.GetSize(&mut iw, &mut ih).is_err() || iw.max(ih) > max {
                break;
            }
            let Ok(img) = pixels(wic, &f.cast()?, u32::MAX) else { break };
            let before = if disposal == 3 {
                let Ok(b) = try_copy(&canvas) else { break };
                Some(b)
            } else {
                None
            };
            let [iw, ih] = img.resolution();
            let area = |x: usize, y: usize| (left + x < w && top + y < h).then(|| (top + y) * w + left + x);
            for y in 0..ih {
                for x in 0..iw {
                    let c = img.pixels()[y * iw + x];
                    if c.a() > 0
                        && let Some(at) = area(x, y)
                    {
                        canvas[at] = c;
                    }
                }
            }
            // 瀏覽器把過短的停留時間當成 0.1 秒
            let secs = if delay < 2 { 0.1 } else { delay as f64 / 100.0 };
            let Ok(copy) = try_copy(&canvas) else { break };
            frames.push((ColorImage::new([w, h], copy), secs));
            match (disposal, before) {
                (2, _) => (0..ih).flat_map(|y| (0..iw).map(move |x| (x, y))).for_each(|(x, y)| {
                    if let Some(at) = area(x, y) {
                        canvas[at] = Color32::TRANSPARENT;
                    }
                }),
                (3, Some(b)) => canvas = b,
                _ => {}
            }
        }
        if frames.is_empty() {
            return Err(E_FAIL.into());
        }
        Ok(Picture { frames, size })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_turns() {
        // 2x1：左紅右藍
        let img = || ColorImage::new([2, 1], vec![Color32::RED, Color32::BLUE]);
        let t = |k| {
            let i = turned(img(), k);
            (i.resolution(), i.pixels().to_vec())
        };
        assert_eq!(t(1), ([2, 1], vec![Color32::RED, Color32::BLUE]));
        assert_eq!(t(3), ([2, 1], vec![Color32::BLUE, Color32::RED]));
        // 6 = 順時針轉 90 度：左邊的跑到上面
        assert_eq!(t(6), ([1, 2], vec![Color32::RED, Color32::BLUE]));
        assert_eq!(t(8), ([1, 2], vec![Color32::BLUE, Color32::RED]));
    }

    #[test]
    fn color32_is_premultiplied_rgba_bytes() {
        // `pixels` 直接把 32bppPRGBA 解進 Color32 陣列，靠的就是這個排列
        // 對齊是 4，比位元組嚴格，當成位元組陣列來寫沒有問題
        assert_eq!(size_of::<Color32>(), 4);
        let c = Color32::from_rgba_premultiplied(1, 2, 3, 4);
        assert_eq!(unsafe { std::mem::transmute::<Color32, [u8; 4]>(c) }, [1, 2, 3, 4]);
    }

    /// 宣稱有 65535×65535 的損毀檔案不能吃光記憶體。
    #[test]
    fn huge_claims() {
        let p = std::env::temp_dir().join(format!("explorer-picture-{}.gif", std::process::id()));
        let frame = |w: u16, h: u16| {
            let mut v = b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0".to_vec();
            v.extend(w.to_le_bytes());
            v.extend(h.to_le_bytes());
            v.extend([0, 2, 2, 0x04, 0x0a, 0]);
            v
        };
        let open = |frames: &[(u16, u16)]| {
            let mut b = b"GIF89a\x02\0\x01\0\x80\0\0\xff\0\0\0\0\xff".to_vec();
            frames.iter().for_each(|&(w, h)| b.extend(frame(w, h)));
            b.push(b';');
            std::fs::write(&p, b).unwrap();
            load(&p, 4096)
        };
        const BIG: (u16, u16) = (u16::MAX, u16::MAX);
        assert_eq!(open(&[(2, 1), (2, 1)]).unwrap().frames.len(), 2);
        assert_eq!(open(&[(2, 1), BIG]).unwrap().frames.len(), 1);
        assert!(open(&[BIG, (2, 1)]).is_none());
        assert!(open(&[BIG]).is_none());
        std::fs::remove_file(&p).unwrap();
    }
}
