//! 使用者自訂的外觀：配色、背景。存在設定檔裡以 `look.` 開頭的項目，也能單獨匯出成主題檔。

use std::path::Path;

use eframe::egui::Color32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 跟著 Windows
    Auto,
    Dark,
    Light,
}

/// 可以個別改顏色的部位
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Accent,
    Text,
    Content,
    Sidebar,
    Titlebar,
    Navbar,
    Status,
    Menu,
    Selected,
}

impl Part {
    pub const ALL: [Part; 9] = [
        Part::Accent,
        Part::Text,
        Part::Content,
        Part::Sidebar,
        Part::Titlebar,
        Part::Navbar,
        Part::Status,
        Part::Menu,
        Part::Selected,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Part::Accent => "accent",
            Part::Text => "text",
            Part::Content => "content",
            Part::Sidebar => "sidebar",
            Part::Titlebar => "titlebar",
            Part::Navbar => "navbar",
            Part::Status => "status",
            Part::Menu => "menu",
            Part::Selected => "selected",
        }
    }
    pub fn name(self) -> &'static str {
        crate::i18n::tr(match self {
            Part::Accent => mark!("強調色"),
            Part::Text => mark!("文字"),
            Part::Content => mark!("內容區"),
            Part::Sidebar => mark!("側邊欄"),
            Part::Titlebar => mark!("分頁列"),
            Part::Navbar => mark!("網址列"),
            Part::Status => mark!("狀態列"),
            Part::Menu => mark!("選單與視窗"),
            Part::Selected => mark!("選取的項目"),
        })
    }
}

/// 內建的配色。只需要底色、文字和強調色，其餘由 `theme::build` 推算。
pub struct Scheme {
    pub id: &'static str,
    pub name: &'static str,
    pub bg: Color32,
    pub text: Color32,
    pub accent: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub static SCHEMES: [Scheme; 12] = [
    Scheme { id: "black", name: mark!("純黑"), bg: hex(0x000000), text: hex(0xf2f2f2), accent: hex(0x4cc2ff) },
    Scheme { id: "midnight", name: mark!("午夜藍"), bg: hex(0x0f1626), text: hex(0xe6ecf8), accent: hex(0x6ea8ff) },
    Scheme { id: "nord", name: mark!("北歐"), bg: hex(0x2e3440), text: hex(0xeceff4), accent: hex(0x88c0d0) },
    Scheme { id: "grape", name: mark!("葡萄"), bg: hex(0x282a36), text: hex(0xf8f8f2), accent: hex(0xbd93f9) },
    Scheme { id: "forest", name: mark!("森林"), bg: hex(0x16211b), text: hex(0xe3efe6), accent: hex(0x6fcf8e) },
    Scheme { id: "coffee", name: mark!("咖啡"), bg: hex(0x241d19), text: hex(0xf1e6dc), accent: hex(0xe0a368) },
    Scheme { id: "wine", name: mark!("酒紅"), bg: hex(0x24151b), text: hex(0xf6e6ea), accent: hex(0xf07a96) },
    Scheme { id: "solar", name: mark!("深海"), bg: hex(0x002b36), text: hex(0xe4ecec), accent: hex(0x2aa198) },
    Scheme { id: "paper", name: mark!("米紙"), bg: hex(0xfbf4e6), text: hex(0x3d3326), accent: hex(0xa35f12) },
    Scheme { id: "sakura", name: mark!("櫻花"), bg: hex(0xfff3f6), text: hex(0x43262e), accent: hex(0xc23c66) },
    Scheme { id: "mint", name: mark!("薄荷"), bg: hex(0xf0faf5), text: hex(0x1f352b), accent: hex(0x147a52) },
    Scheme { id: "sky", name: mark!("晴空"), bg: hex(0xf0f6fd), text: hex(0x1d2b3d), accent: hex(0x1263b5) },
];

pub const ACCENTS: [Color32; 10] = [
    hex(0x0793ff),
    hex(0x00b7c3),
    hex(0x10a37f),
    hex(0x5aa02c),
    hex(0xe0a100),
    hex(0xf07020),
    hex(0xe04848),
    hex(0xe0559a),
    hex(0x9a62e8),
    hex(0x7a8594),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    None,
    Gradient,
    /// 靜態圖片或 GIF 動畫
    Image,
    Video,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// 填滿，超出的裁掉
    Cover,
    /// 完整顯示，可能留邊
    Contain,
    Stretch,
    Tile,
    Center,
}

impl Fit {
    pub const ALL: [Fit; 5] = [Fit::Cover, Fit::Contain, Fit::Stretch, Fit::Tile, Fit::Center];
    pub fn name(self) -> &'static str {
        crate::i18n::tr(match self {
            Fit::Cover => mark!("填滿"),
            Fit::Contain => mark!("完整顯示"),
            Fit::Stretch => mark!("延展"),
            Fit::Tile => mark!("並排"),
            Fit::Center => mark!("置中"),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub mode: Mode,
    /// `SCHEMES` 的 id；空白 = 依 `mode` 用原本的配色
    pub scheme: String,
    pub colors: [Option<Color32>; Part::ALL.len()],
    pub back: Back,
    pub image: String,
    pub video: String,
    /// 播放 GIF 與影片；關掉就停在第一格
    pub animate: bool,
    /// 視窗沒有焦點時暫停播放
    pub rest: bool,
    pub fit: Fit,
    /// 0–100
    pub blur: u8,
    /// 介面底色蓋住背景的程度，0–100
    pub cover: u8,
    /// true = 整個視窗，false = 只有內容區
    pub whole: bool,
    pub from: Color32,
    pub to: Color32,
    /// 漸層方向，度；0 = 由左到右
    pub angle: u16,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            mode: Mode::Auto,
            scheme: String::new(),
            colors: [None; Part::ALL.len()],
            back: Back::None,
            image: String::new(),
            video: String::new(),
            animate: true,
            rest: true,
            fit: Fit::Cover,
            blur: 0,
            cover: 70,
            whole: true,
            from: hex(0x3a6df0),
            to: hex(0xb04ad8),
            angle: 45,
        }
    }
}

pub fn color_text(c: Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

pub fn parse_color(s: &str) -> Option<Color32> {
    let s = s.trim().trim_start_matches('#');
    (s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex(u32::from_str_radix(s, 16).unwrap_or(0)))
}

/// 主題檔的第一行，用來認出檔案
const HEADER: &str = "# RustExplorer theme";

impl Look {
    pub fn color(&self, p: Part) -> Option<Color32> {
        self.colors[p as usize]
    }
    pub fn scheme(&self) -> Option<&'static Scheme> {
        SCHEMES.iter().find(|s| s.id == self.scheme)
    }

    /// 處理一個設定項目（不含 `look.`）；不認得或不合理的值不理它。
    pub fn set(&mut self, k: &str, v: &str) {
        let percent = |old: u8| v.parse().ok().filter(|n| *n <= 100).unwrap_or(old);
        match k {
            "mode" => {
                self.mode = match v {
                    "dark" => Mode::Dark,
                    "light" => Mode::Light,
                    _ => Mode::Auto,
                }
            }
            "scheme" => self.scheme = if SCHEMES.iter().any(|s| s.id == v) { v.into() } else { String::new() },
            "back" => {
                self.back = match v {
                    "gradient" => Back::Gradient,
                    "image" => Back::Image,
                    "video" => Back::Video,
                    _ => Back::None,
                }
            }
            "image" => self.image = v.into(),
            "video" => self.video = v.into(),
            "animate" => self.animate = v == "true",
            "rest" => self.rest = v == "true",
            "fit" => self.fit = Fit::ALL.into_iter().find(|f| format!("{f:?}") == v).unwrap_or(self.fit),
            "blur" => self.blur = percent(self.blur),
            "cover" => self.cover = percent(self.cover),
            "whole" => self.whole = v == "true",
            "from" => self.from = parse_color(v).unwrap_or(self.from),
            "to" => self.to = parse_color(v).unwrap_or(self.to),
            "angle" => self.angle = v.parse().ok().filter(|a| *a < 360).unwrap_or(self.angle),
            _ => {
                if let Some(p) = k.strip_prefix("color.").and_then(|id| Part::ALL.into_iter().find(|p| p.id() == id)) {
                    self.colors[p as usize] = parse_color(v);
                }
            }
        }
    }

    /// 每行一個 `look.名稱=值`。沒設定的顏色也要寫出來，合併時才知道是「改回預設」。
    pub fn to_text(&self) -> String {
        let mode = match self.mode {
            Mode::Auto => "auto",
            Mode::Dark => "dark",
            Mode::Light => "light",
        };
        let back = match self.back {
            Back::None => "none",
            Back::Gradient => "gradient",
            Back::Image => "image",
            Back::Video => "video",
        };
        let mut t = format!(
            "look.mode={mode}\nlook.scheme={}\nlook.back={back}\nlook.image={}\nlook.video={}\nlook.animate={}\nlook.rest={}\nlook.fit={:?}\nlook.blur={}\nlook.cover={}\nlook.whole={}\nlook.from={}\nlook.to={}\nlook.angle={}\n",
            self.scheme,
            self.image,
            self.video,
            self.animate,
            self.rest,
            self.fit,
            self.blur,
            self.cover,
            self.whole,
            color_text(self.from),
            color_text(self.to),
            self.angle,
        );
        for p in Part::ALL {
            t += &format!("look.color.{}={}\n", p.id(), self.color(p).map(color_text).unwrap_or_default());
        }
        t
    }

    pub fn export(&self) -> String {
        format!("{HEADER}\n{}", self.to_text())
    }

    /// 讀主題檔；不是主題檔時回傳 None。
    pub fn import(text: &str) -> Option<Look> {
        let text = text.trim_start_matches('\u{feff}');
        let mut lines = text.lines();
        if lines.next()?.trim() != HEADER {
            return None;
        }
        let mut l = Look::default();
        for (k, v) in lines.filter_map(|l| l.strip_prefix("look.")?.split_once('=')) {
            l.set(k.trim(), v.trim());
        }
        // 別人給的主題檔不可以讓程式去連網路位置，Windows 會把登入資訊送過去
        for file in [&mut l.image, &mut l.video] {
            let drive = matches!(file.as_bytes(), [c, b':', b'\\' | b'/', ..] if c.is_ascii_alphabetic());
            if !drive || crate::backend::places::is_remote(Path::new(file.as_str())) {
                file.clear();
            }
        }
        Some(l)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_import() {
        let mut l = Look {
            mode: Mode::Light,
            scheme: "nord".into(),
            back: Back::Image,
            image: r"C:\圖=1\a.png".into(),
            video: r"D:/片.mp4".into(),
            animate: false,
            rest: false,
            fit: Fit::Tile,
            blur: 30,
            cover: 55,
            whole: false,
            angle: 90,
            ..Look::default()
        };
        l.colors[Part::Menu as usize] = Some(hex(0x123456));
        assert_eq!(Look::import(&l.export()), Some(l));
        assert_eq!(Look::import("look.mode=dark"), None);
    }

    #[test]
    fn imported_theme_cannot_reach_the_network() {
        for p in [r"\\evil\share\a.png", "//evil/share/a.png", r"\\?\UNC\evil\share\a.png", r"..\a.png"] {
            let l = Look { back: Back::Video, image: p.into(), video: p.into(), ..Look::default() };
            let got = Look::import(&l.export()).unwrap();
            assert_eq!((got.image.as_str(), got.video.as_str()), ("", ""), "{p}");
        }
    }

    #[test]
    fn bad_values_are_ignored() {
        let mut l = Look::default();
        for (k, v) in [("blur", "300"), ("angle", "999"), ("from", "#12"), ("scheme", "x"), ("fit", "?"), ("color.text", "red")] {
            l.set(k, v);
        }
        assert_eq!(l, Look::default());
    }
}
