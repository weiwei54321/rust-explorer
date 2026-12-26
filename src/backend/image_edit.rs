//! 自訂插件的圖片處理（WIC）：解碼、縮放、裁切、旋轉、存成 PNG／JPEG。在背景執行緒呼叫。

use eframe::egui::{Color32, ColorImage};
use windows::Win32::Foundation::{E_INVALIDARG, HGLOBAL, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STATFLAG_NONAME, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{Interface, PWSTR, Result, w};

use super::picture::{number, pixels, turned};

/// 一張圖最多這麼多像素
pub const MAX_PIXELS: u64 = 50_000_000;
pub const MAX_SIDE: u32 = 16_000;

pub fn fits(w: i64, h: i64) -> bool {
    let side = 1..=i64::from(MAX_SIDE);
    side.contains(&w) && side.contains(&h) && (w * h) as u64 <= MAX_PIXELS
}

unsafe fn factory() -> Result<IWICImagingFactory> {
    unsafe {
        let r = CoInitializeEx(None, COINIT_MULTITHREADED);
        if r.is_err() && r != RPC_E_CHANGED_MODE {
            return Err(r.into());
        }
        CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
    }
}

fn reader(wic: &IWICImagingFactory, b: &[u8]) -> Result<IWICBitmapFrameDecode> {
    unsafe {
        let s = wic.CreateStream()?;
        // `b` 活得比解碼器久
        s.InitializeFromMemory(b)?;
        wic.CreateDecoderFromStream(&s, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)
    }
}

/// 只看檔頭，先知道解開後有多大
pub fn size(b: &[u8]) -> Option<(u32, u32)> {
    unsafe {
        let (mut w, mut h) = (0, 0);
        reader(&factory().ok()?, b).ok()?.GetSize(&mut w, &mut h).ok()?;
        Some((w, h))
    }
}

/// 動畫只取第一格；依 EXIF 轉正。
pub fn decode(b: &[u8]) -> Option<ColorImage> {
    let read = || unsafe {
        let wic = factory()?;
        let f = reader(&wic, b)?;
        let (mut w, mut h) = (0, 0);
        f.GetSize(&mut w, &mut h)?;
        if !fits(w.into(), h.into()) {
            return Err(E_INVALIDARG.into());
        }
        let turn = f
            .GetMetadataQueryReader()
            .ok()
            .and_then(|r| number(&r, w!("/app1/ifd/{ushort=274}")).or_else(|| number(&r, w!("/ifd/{ushort=274}"))))
            .unwrap_or(1);
        Result::Ok(turned(pixels(&wic, &f.cast()?, MAX_SIDE)?, turn))
    };
    read().ok()
}

fn bytes(img: &ColorImage) -> Vec<u8> {
    img.pixels().iter().flat_map(Color32::to_array).collect()
}

unsafe fn bitmap(wic: &IWICImagingFactory, img: &ColorImage) -> Result<IWICBitmap> {
    let [w, h] = img.resolution().map(|n| n as u32);
    unsafe { wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPRGBA, w * 4, &bytes(img)) }
}

pub fn resize(img: &ColorImage, w: u32, h: u32) -> Option<ColorImage> {
    let run = || unsafe {
        let wic = factory()?;
        let s = wic.CreateBitmapScaler()?;
        s.Initialize(&bitmap(&wic, img)?, w, h, WICBitmapInterpolationModeFant)?;
        pixels(&wic, &s.cast()?, MAX_SIDE)
    };
    run().ok()
}

/// 範圍要整個在圖片裡面。
pub fn crop(img: &ColorImage, x: usize, y: usize, w: usize, h: usize) -> ColorImage {
    let row = img.resolution()[0];
    // 先要好剛好的大小，邊放邊加大會多佔一倍
    let mut px = Vec::with_capacity(w * h);
    (y..y + h).for_each(|j| px.extend_from_slice(&img.pixels()[j * row + x..j * row + x + w]));
    ColorImage::new([w, h], px)
}

/// 順時針轉幾個 90 度
pub fn rotate(img: ColorImage, quarters: i64) -> ColorImage {
    turned(img, [1, 6, 3, 8][quarters.rem_euclid(4) as usize])
}

/// `quality` 有值就存成 JPEG（1–100），否則 PNG。
pub fn encode(img: &ColorImage, quality: Option<u8>) -> Option<Vec<u8>> {
    let run = || unsafe {
        let wic = factory()?;
        let out = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let (format, mut pixel) = match quality {
            Some(_) => (GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR),
            None => (GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA),
        };
        let e = wic.CreateEncoder(&format, std::ptr::null())?;
        e.Initialize(&out, WICBitmapEncoderNoCache)?;
        let (mut f, mut bag): (Option<IWICBitmapFrameEncode>, Option<IPropertyBag2>) = (None, None);
        e.CreateNewFrame(&mut f, &mut bag)?;
        let f = f.ok_or(E_INVALIDARG)?;
        if let (Some(q), Some(bag)) = (quality, &bag) {
            let mut name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let p = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            bag.Write(1, &p, &VARIANT::from(f32::from(q.clamp(1, 100)) / 100.0))?;
        }
        f.Initialize(bag.as_ref())?;
        let [w, h] = img.resolution().map(|n| n as u32);
        f.SetSize(w, h)?;
        f.SetPixelFormat(&mut pixel)?;
        // 自己排成編碼器要的格式。JPEG 沒有透明，空白處用白色墊底
        let jpeg = quality.is_some();
        let px = img.pixels().iter();
        let data: Vec<u8> = if jpeg {
            let over = |c: &Color32| {
                let k = 255 - c.a();
                [c.b(), c.g(), c.r()].map(|v| v.saturating_add(k))
            };
            px.flat_map(over).collect()
        } else {
            px.flat_map(|c| {
                let [r, g, b, a] = c.to_srgba_unmultiplied();
                [b, g, r, a]
            })
            .collect()
        };
        let own = if jpeg { GUID_WICPixelFormat24bppBGR } else { GUID_WICPixelFormat32bppBGRA };
        let src = wic.CreateBitmapFromMemory(w, h, &own, w * if jpeg { 3 } else { 4 }, &data)?;
        if pixel == own {
            f.WriteSource(&src, std::ptr::null())?;
        } else {
            let c = wic.CreateFormatConverter()?;
            c.Initialize(&src, &pixel, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            f.WriteSource(&c, std::ptr::null())?;
        }
        f.Commit()?;
        e.Commit()?;
        let mut stat = Default::default();
        out.Stat(&mut stat, STATFLAG_NONAME)?;
        out.Seek(0, STREAM_SEEK_SET, None)?;
        let mut b = vec![0u8; stat.cbSize as usize];
        let mut n = 0;
        out.Read(b.as_mut_ptr().cast(), b.len() as u32, Some(&mut n)).ok()?;
        b.truncate(n as usize);
        Result::Ok(b)
    };
    run().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_and_save() {
        let px = (0..6).map(|i| Color32::from_rgb(i * 40, 0, 0)).collect();
        let img = ColorImage::new([3, 2], px);
        let png = encode(&img, None).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(size(&png), Some((3, 2)));
        assert_eq!(decode(&png).unwrap().pixels(), img.pixels());
        let r = rotate(img.clone(), 1);
        assert_eq!((r.resolution(), r.pixels()[0], r.pixels()[1]), ([2, 3], img.pixels()[3], img.pixels()[0]));
        assert_eq!(rotate(r, -1).pixels(), img.pixels());
        assert_eq!(crop(&img, 1, 1, 2, 1).pixels(), &img.pixels()[4..6]);
        assert_eq!(resize(&img, 30, 20).unwrap().resolution(), [30, 20]);
        assert!(encode(&img, Some(90)).unwrap().starts_with(b"\xff\xd8"));
        assert!(decode(b"not a picture").is_none());
        assert!(!fits(0, 5) && !fits(16_000, 16_000) && fits(4000, 3000));
    }
}
