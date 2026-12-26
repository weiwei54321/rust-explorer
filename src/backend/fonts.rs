//! 電腦上安裝的字型：清單只讀登錄檔，範例圖才讀字型檔，而且在背景產生。
//! 介面用的系統字型對應到記憶體，不整個讀進來。

use eframe::egui::{
    Color32, ColorImage, Context, FontData, FontDefinitions, FontFamily, FontId, Pos2, TextureHandle,
    epaint::text::{Fonts, LayoutJob, TextOptions},
};
use skrifa::MetadataProvider;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::*;
use windows::core::{PWSTR, w};

use crate::i18n::Lang;

/// (名稱, 檔案的完整路徑)，依名稱排序。
pub fn installed() -> Vec<(String, String)> {
    let mut v = vec![];
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        unsafe { read(root, &mut v) };
    }
    v.sort_by_key(|(n, _)| n.to_lowercase());
    v.dedup();
    v
}

unsafe fn read(root: HKEY, out: &mut Vec<(String, String)>) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts"), None, KEY_READ, &mut key) != ERROR_SUCCESS {
            return;
        }
        for i in 0.. {
            // 登錄檔的名稱最長 16383 字；字型用不到那麼長，放不下的略過
            let (mut name, mut data) = ([0u16; 512], [0u16; 1024]);
            let (mut n, mut size, mut kind) = (name.len() as u32, size_of_val(&data) as u32, 0);
            let (name_at, data_at) = (PWSTR(name.as_mut_ptr()), data.as_mut_ptr().cast());
            let r = RegEnumValueW(key, i, Some(name_at), &mut n, None, Some(&mut kind), Some(data_at), Some(&mut size));
            // 最多就這麼多；讀不到的那一項不影響後面的
            if r == windows::Win32::Foundation::ERROR_NO_MORE_ITEMS || i > 20_000 {
                break;
            }
            if r == ERROR_SUCCESS && kind == REG_SZ.0 {
                let file = String::from_utf16_lossy(&data[..(size as usize / 2).min(data.len())]);
                out.extend(entry(&String::from_utf16_lossy(&name[..n as usize]), file.trim_end_matches('\0')));
            }
        }
        let _ = RegCloseKey(key);
    }
}

/// 系統字型只寫檔名，自己裝的寫完整路徑。egui 讀不懂的格式（.fon）不收。
fn entry(name: &str, file: &str) -> Option<(String, String)> {
    let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
    if !["ttf", "otf", "ttc"].contains(&ext.as_str()) {
        return None;
    }
    let name = name.trim().trim_end_matches("(TrueType)").trim_end_matches("(OpenType)").trim();
    let path = if file.contains(['\\', '/']) { file.to_owned() } else { format!(r"C:\Windows\Fonts\{file}") };
    // 「@」開頭的是直排用的同一套字
    (!name.is_empty() && !name.starts_with('@')).then(|| (name.to_owned(), path))
}

// ───────────── 範例圖 ─────────────

/// 一張範例圖。任何一項不同就要重畫。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub file: String,
    /// 清單上的名稱；空的表示大張的預覽
    pub name: String,
    /// 最寬幾點
    pub width: u32,
    pub color: Color32,
    /// 每點幾個像素，乘 1000
    pub scale: u32,
    /// 範例用哪種語言寫
    pub lang: Lang,
}

struct Drawn {
    image: ColorImage,
    native: bool,
}

pub struct Sample {
    pub image: TextureHandle,
    /// 有 `Key::lang` 需要的文字
    pub native: bool,
}

#[derive(Default)]
struct Shared {
    /// 畫面上現在缺的圖。每個 frame 整份換掉，捲過去的就不會再畫。
    want: Vec<Key>,
    options: TextOptions,
    done: Vec<(Key, Option<Drawn>)>,
    closed: bool,
}

type Link = Arc<(Mutex<Shared>, Condvar)>;

fn lock(link: &Link) -> MutexGuard<'_, Shared> {
    link.0.lock().unwrap_or_else(|e| e.into_inner())
}

/// 留著的圖最多幾張；一張清單列約 100 KB
const KEEP: usize = 160;

/// 範例圖的快取。`ask` 只登記，真正的讀檔與繪製都在背景執行緒。
#[derive(Default)]
pub struct Samples {
    link: Option<Link>,
    /// None 是畫不出來的字型；數字是最後用到的 frame
    have: HashMap<Key, (Option<Sample>, u64)>,
    want: Vec<Key>,
    frame: u64,
}

impl Samples {
    /// 外層 None 是還沒畫好，內層 None 是畫不出來。
    pub fn ask(&mut self, key: Key) -> Option<Option<&Sample>> {
        if !self.have.contains_key(&key) {
            self.want.push(key);
            return None;
        }
        self.have.get_mut(&key).map(|(s, used)| {
            *used = self.frame;
            s.as_ref()
        })
    }

    /// 每個 frame 問完以後呼叫：收下畫好的，換上還缺的。
    pub fn end_frame(&mut self, ctx: &Context) {
        self.frame += 1;
        if self.link.is_none() && self.want.is_empty() {
            return;
        }
        let link = self.link.get_or_insert_with(|| {
            let link = Link::default();
            let (theirs, ctx) = (link.clone(), ctx.clone());
            std::thread::spawn(move || work(&theirs, &ctx));
            link
        });
        let mut s = lock(link);
        let done = std::mem::take(&mut s.done);
        self.want.retain(|k| !done.iter().any(|d| d.0 == *k));
        s.want = std::mem::take(&mut self.want);
        s.options = ctx.global_style().visuals.text_options;
        if !s.want.is_empty() {
            link.1.notify_one();
        }
        drop(s);
        for (key, d) in done {
            let sample = d.map(|d| Sample { image: ctx.load_texture("font_sample", d.image, Default::default()), native: d.native });
            self.have.insert(key, (sample, self.frame));
            ctx.request_repaint();
        }
        while self.have.len() > KEEP {
            let Some(old) = self.have.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone()) else { break };
            self.have.remove(&old);
        }
    }
}

impl Drop for Samples {
    fn drop(&mut self) {
        if let Some(link) = &self.link {
            lock(link).closed = true;
            link.1.notify_one();
        }
    }
}

fn work(link: &Link, ctx: &Context) {
    loop {
        let (key, options) = {
            let mut s = lock(link);
            loop {
                if s.closed {
                    return;
                }
                // 畫好了但畫面還沒收下的不必重畫
                let Shared { want, done, .. } = &mut *s;
                want.retain(|k| !done.iter().any(|d| d.0 == *k));
                if !want.is_empty() {
                    break (want.remove(0), s.options);
                }
                s = link.1.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        // 壞掉的字型檔可能讓解析的套件 panic
        let drawn = std::panic::catch_unwind(|| draw(&std::fs::read(&key.file).ok()?, &key, options)).ok().flatten();
        lock(link).done.push((key, drawn));
        ctx.request_repaint();
    }
}

const PANGRAM: &str = "The quick brown fox jumps over the lazy dog. (A–Z, 50%)";

/// 大張預覽的每一行：字級與內容。字型沒有該語言的文字時改用英文那一組，免得只剩下標點。
pub fn lines(l: Lang) -> &'static [(f32, &'static str)] {
    match l {
        Lang::ZhTw => &[
            (24.0, "永遠的天空 Hello 0123456789"),
            (14.0, "檔案總管：今天整理了 128 個資料夾，「照片」都放到 D 槽了！"),
            (14.0, PANGRAM),
            (11.5, "較小的字：修改日期 2026/12/26、大小 1.5 MB？ & @ # * ;"),
        ],
        Lang::ZhCn => &[
            (24.0, "永远的天空 Hello 0123456789"),
            (14.0, "文件管理：今天整理了 128 个文件夹，“照片”都放到 D 盘了！"),
            (14.0, PANGRAM),
            (11.5, "较小的字：修改日期 2026/12/26、大小 1.5 MB？ & @ # * ;"),
        ],
        Lang::En => &[
            (24.0, "Hello 0123456789"),
            (14.0, PANGRAM),
            (11.5, "Modified 2026/12/26, size 1.5 MB? & @ # * ;"),
        ],
        Lang::Ja => &[
            (24.0, "あおい空 アイウ 0123456789"),
            (14.0, "今日は 128 個のフォルダーを整理して、「写真」を D ドライブに移しました。"),
            (14.0, PANGRAM),
            (11.5, "小さい文字：更新日時 2026/12/26、サイズ 1.5 MB？ & @ # * ;"),
        ],
        Lang::Ko => &[
            (24.0, "푸른 하늘 Hello 0123456789"),
            (14.0, "오늘은 폴더 128개를 정리하고 \"사진\"을 모두 D 드라이브로 옮겼습니다!"),
            (14.0, PANGRAM),
            (11.5, "작은 글자: 수정한 날짜 2026-12-26, 크기 1.5MB? & @ # * ;"),
        ],
    }
}

/// 清單上一列的範例
pub fn row_text(l: Lang, name: &str) -> String {
    let own = match l {
        Lang::ZhTw => "永 ",
        Lang::ZhCn => "这 ",
        Lang::En => "",
        Lang::Ja => "あ永 ",
        Lang::Ko => "한글 ",
    };
    format!("{own}Aa 123  {name}")
}

/// 這幾個字都有，才算有該語言需要的文字
fn needs(l: Lang) -> &'static str {
    match l {
        Lang::ZhTw => "永這",
        Lang::ZhCn => "永这",
        Lang::En => "Aa",
        Lang::Ja => "永あア",
        Lang::Ko => "한글",
    }
}

/// 能不能當介面的字型：預覽得出來，而且它說有的數字和字母都真的有字形。
/// 只有彩色點陣圖的表情字型也帶著空的數字，用了以後畫面上的數字會消失。
pub fn usable(bytes: &[u8]) -> bool {
    let key = Key { file: String::new(), name: String::new(), width: 600, color: Color32::WHITE, scale: 1000, lang: Lang::ZhTw };
    let check = || {
        draw(bytes, &key, TextOptions::default())?;
        let map = skrifa::FontRef::from_index(bytes, 0).ok()?.charmap();
        let has = |c: &char| map.map(*c).is_some_and(|g| g.to_u32() != 0);
        let text: String = ('0'..='9').chain('A'..='Z').chain('a'..='z').filter(has).collect();
        let mut defs = FontDefinitions::empty();
        defs.font_data.insert("sample".into(), Arc::new(FontData::from_owned(bytes.to_vec())));
        defs.families.insert(FontFamily::Proportional, vec!["sample".into()]);
        let mut fonts = Fonts::new(TextOptions::default(), defs);
        let job = LayoutJob::simple_singleline(text, FontId::proportional(14.0), Color32::WHITE);
        let galley = fonts.with_pixels_per_point(1.0).layout_job(job);
        Some(galley.rows.iter().flat_map(|r| &r.row.glyphs).all(|g| !g.uv_rect.is_nothing()))
    };
    // 壞掉的字型檔可能讓解析的套件 panic
    std::panic::catch_unwind(check).ok().flatten() == Some(true)
}

/// 只用這個字型畫，沒有的字直接拿掉；一個字都畫不出來時回傳 None。
fn draw(bytes: &[u8], key: &Key, options: TextOptions) -> Option<Drawn> {
    if !crate::theme::font_ok(bytes) {
        return None;
    }
    let map = skrifa::FontRef::from_index(bytes, 0).ok()?.charmap();
    let has = |c: char| map.map(c).is_some_and(|g| g.to_u32() != 0);
    let native = needs(key.lang).chars().all(has);
    let big = key.name.is_empty();
    // 圖示字型沒有字母，改畫它自己有的前幾個圖
    let icons = !native && !has('A');
    let from = |start: char| -> String {
        let all = map.mappings().filter_map(|(c, _)| char::from_u32(c));
        all.filter(|c| *c >= start).take(if big { 40 } else { 12 }).collect()
    };
    // 先找箭頭以後的符號區，其他文字的字型則從它自己的字母開始
    let own = || Some(from('\u{2190}')).filter(|s| !s.is_empty()).unwrap_or_else(|| from('\u{a1}'));
    let lines: Vec<(f32, String)> = if icons {
        vec![(if big { 24.0 } else { 18.0 }, own())]
    } else if big {
        lines(if native { key.lang } else { Lang::En }).iter().map(|(size, s)| (*size, (*s).to_owned())).collect()
    } else {
        vec![(18.0, row_text(key.lang, &key.name))]
    };

    let mut defs = FontDefinitions::empty();
    defs.font_data.insert("sample".into(), Arc::new(FontData::from_owned(bytes.to_vec())));
    defs.families.insert(FontFamily::Proportional, vec!["sample".into()]);
    // 圖是整格像素拼的，用不到次像素位置
    let options = TextOptions { subpixel_binning: false, max_texture_side: 2048, ..options };
    let mut fonts = Fonts::new(options, defs);
    let ppp = key.scale as f32 / 1000.0;
    let width = key.width as f32;

    // 先排出每個字在圖上與字型貼圖上的位置（像素），再依實際的墨水範圍裁切
    struct Piece {
        x: i32,
        y: i32,
        from: [usize; 2],
        size: [usize; 2],
        colored: bool,
    }
    let mut pieces: Vec<Piece> = vec![];
    let mut top = 0.0;
    for (size, text) in lines {
        let text: String = text.chars().filter(|c| *c == ' ' || has(*c)).collect();
        let wrap = if big { width } else { f32::INFINITY };
        let job = LayoutJob::simple(text.trim().to_owned(), FontId::proportional(size), Color32::WHITE, wrap);
        let galley = fonts.with_pixels_per_point(ppp).layout_job(job);
        for row in &galley.rows {
            for g in &row.row.glyphs {
                let uv = g.uv_rect;
                let at: Pos2 = row.pos + g.pos.to_vec2() + uv.offset;
                if g.chr.is_whitespace() || uv.is_nothing() || at.x + uv.size.x > width {
                    continue;
                }
                pieces.push(Piece {
                    x: (at.x * ppp).round() as i32,
                    y: ((at.y + top) * ppp).round() as i32,
                    from: [uv.min[0].into(), uv.min[1].into()],
                    size: [usize::from(uv.max[0] - uv.min[0]), usize::from(uv.max[1] - uv.min[1])],
                    colored: g.is_color,
                });
            }
        }
        // 有些字型的行高大得離譜
        top += galley.size().y.min(size * 4.0 * galley.rows.len() as f32) + 5.0;
    }
    let atlas = fonts.image();
    let left = pieces.iter().map(|p| p.x).min()?;
    let up = pieces.iter().map(|p| p.y).min()?;
    let right = pieces.iter().map(|p| p.x + p.size[0] as i32).max()?;
    let down = pieces.iter().map(|p| p.y + p.size[1] as i32).max()?;
    let (w, h) = ((right - left) as usize, (down - up) as usize);
    if w > 4096 || h > 2048 {
        return None;
    }
    let mut image = ColorImage::filled([w, h], Color32::TRANSPARENT);
    for p in &pieces {
        let (x0, y0) = ((p.x - left) as usize, (p.y - up) as usize);
        for y in 0..p.size[1] {
            for x in 0..p.size[0] {
                let ink = atlas[(p.from[0] + x, p.from[1] + y)];
                if ink.a() > 0 {
                    let ink = if p.colored { ink } else { ink * key.color };
                    let under = image[(x0 + x, y0 + y)];
                    image[(x0 + x, y0 + y)] = under.blend(ink);
                }
            }
        }
    }
    // 有對應表卻沒有字形的字型，畫出來是空白
    image.pixels().iter().any(|p| p.a() > 0).then_some(Drawn { image, native })
}

// ───────────── 介面用的系統字型 ─────────────

/// 對應到記憶體的字型檔。只有實際用到的部分會讀進來，而且是和檔案共用的頁面，
/// 不算這個程式自己的記憶體；整個讀進來的話，中日韓字型光正黑體和雅黑就要 50 MB 以上。
struct Mapped {
    at: *const u8,
    len: usize,
}

// 唯讀，而且直到解除對應之前都有效
unsafe impl Send for Mapped {}
unsafe impl Sync for Mapped {}

impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        unsafe { _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at as *mut _ }) };
    }
}

/// 字型檔不會這麼大；超過就當作有問題，改用一般的讀法
const MAP_LIMIT: i64 = 256 << 20;

fn map(path: &str) -> Option<Mapped> {
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ};
    use windows::Win32::Storage::FileSystem::*;
    use windows::Win32::System::Memory::*;
    unsafe {
        // 不讓別人同時寫入：對應期間檔案被截短的話，讀到那裡會當掉。可以改名或刪除，舊內容會留到解除對應
        let file = CreateFileW(
            &windows::core::HSTRING::from(path),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        let mut size = 0i64;
        let ok = GetFileSizeEx(file, &mut size).is_ok() && size > 0 && size <= MAP_LIMIT;
        let section = if ok { CreateFileMappingW(file, None, PAGE_READONLY, 0, 0, None).ok() } else { None };
        _ = CloseHandle(file);
        let section = section?;
        // 對應好之後，檔案和對應物件都由系統留著，代碼可以先關
        let view = MapViewOfFile(section, FILE_MAP_READ, 0, 0, 0);
        _ = CloseHandle(section);
        (!view.Value.is_null()).then(|| Mapped { at: view.Value as *const u8, len: size as usize })
    }
}

/// `C:\Windows\Fonts` 裡的字型檔；第一次要時才打開，之後一直共用同一份。
/// 對應不了（例如被別的程式鎖住寫入）就整個讀進來；讀不到是 None。
pub fn system(file: &str) -> Option<eframe::egui::epaint::text::Blob> {
    type Blob = eframe::egui::epaint::text::Blob;
    static OPEN: Mutex<Vec<(String, Option<Blob>)>> = Mutex::new(Vec::new());
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, b)) = open.iter().find(|(f, _)| f == file) {
        return b.clone();
    }
    let path = format!(r"C:\Windows\Fonts\{file}");
    let blob: Option<Blob> = match map(&path) {
        Some(m) => Some(Arc::new(m)),
        None => std::fs::read(&path).ok().map(|b| Arc::new(b) as Blob),
    };
    open.push((file.to_owned(), blob.clone()));
    blob
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key { file: String::new(), name: name.into(), width: 300, color: Color32::WHITE, scale: 1500, lang: Lang::ZhTw }
    }

    #[test]
    fn samples_only_use_the_font_itself() {
        // egui 內附的字型沒有中文
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        let bytes: &[u8] = (*latin).as_ref();
        let row = draw(bytes, &key("Ubuntu"), TextOptions::default()).unwrap();
        assert!(!row.native && row.image.resolution()[0] > 60 && row.image.resolution()[0] <= 451);
        assert!(draw(bytes, &key(""), TextOptions::default()).unwrap().image.resolution()[1] > row.image.resolution()[1] * 2);
    }

    #[test]
    fn native_text_depends_on_the_language() {
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        for lang in Lang::ALL {
            let d = draw((*latin).as_ref(), &Key { lang, ..key("") }, TextOptions::default()).unwrap();
            assert_eq!(d.native, lang == Lang::En, "{lang:?}");
            // 範例裡一定要有拿來判斷的那種文字
            let all = lines(lang).iter().map(|l| l.1).chain([&*row_text(lang, "")]).collect::<String>();
            assert!(needs(lang).chars().any(|c| all.contains(c)), "{lang:?}");
        }
    }

    #[test]
    fn broken_fonts_do_not_crash() {
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        let good: &[u8] = (*latin).as_ref();
        assert!(draw(b"", &key("x"), TextOptions::default()).is_none());
        for cut in (0..good.len()).step_by(good.len() / 40) {
            let mut bad = good.to_vec();
            bad[cut..].iter_mut().step_by(7).for_each(|b| *b ^= 0x5a);
            let _ = std::panic::catch_unwind(|| draw(&bad, &key("x"), TextOptions::default()));
            let _ = std::panic::catch_unwind(|| draw(&good[..cut], &key("x"), TextOptions::default()));
        }
    }

    /// 對應表還在、字形卻是空的字型。`only` = None 是整個字型都空。
    pub fn hollow(only: Option<char>) -> Vec<u8> {
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        let mut b: Vec<u8> = (*latin).as_ref().to_vec();
        let glyph = only.map(|c| skrifa::FontRef::new(&b).unwrap().charmap().map(c).unwrap().to_u32() as usize);
        let num = |b: &[u8], at: usize, n: usize| b[at..at + n].iter().fold(0, |v, x| v << 8 | usize::from(*x));
        let table = |b: &[u8], tag: &[u8]| {
            let at = (0..num(b, 4, 2)).map(|i| 12 + i * 16).find(|&i| &b[i..i + 4] == tag).unwrap();
            (num(b, at + 8, 4), num(b, at + 12, 4))
        };
        let wide = if num(&b, table(&b, b"head").0 + 50, 2) == 0 { 2 } else { 4 };
        let (loca, len) = table(&b, b"loca");
        // 一個字的開頭和結尾在同一個位置，就是沒有字形
        match glyph {
            Some(g) => b.copy_within(loca + (g + 1) * wide..loca + (g + 2) * wide, loca + g * wide),
            None => b[loca..loca + len].fill(0),
        }
        b
    }

    #[test]
    fn fonts_without_ink_are_not_usable() {
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        assert!(usable((*latin).as_ref()));
        for (b, shows) in [(hollow(None), false), (hollow(Some('7')), true)] {
            // 舊的檢查看不出問題
            assert!(crate::theme::font_ok(&b) && !usable(&b));
            assert_eq!(draw(&b, &key("x"), TextOptions::default()).is_some(), shows);
        }
        assert!(!usable(b"") && !usable(b"not a font"));
    }

    #[test]
    fn names_and_paths() {
        let e = |n, f| entry(n, f);
        assert_eq!(e("Arial (TrueType)", "arial.ttf"), Some(("Arial".into(), r"C:\Windows\Fonts\arial.ttf".into())));
        assert_eq!(e("A B (OpenType)", r"D:\字\a.OTF"), Some(("A B".into(), r"D:\字\a.OTF".into())));
        assert_eq!(e("Courier 10,12,15", "coure.fon"), None);
        assert_eq!(e("(TrueType)", "a.ttf"), None);
        assert_eq!(e("@Arial (TrueType)", "arial.ttf"), None);
    }

    /// 系統字型只開一次，內容和檔案一樣，而且畫得出字
    #[test]
    fn system_fonts_are_shared() {
        let a = system("segoeui.ttf").expect("Windows 都有 Segoe UI");
        let b = system("segoeui.ttf").unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let bytes: &[u8] = (*a).as_ref();
        assert_eq!(bytes, std::fs::read(r"C:\Windows\Fonts\segoeui.ttf").unwrap());
        assert!(usable(bytes));
        assert!(system("沒有這個字型.ttf").is_none());
    }
}
