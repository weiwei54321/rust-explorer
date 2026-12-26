//! 顏色（深色與淺色）、字型、圖示字元。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Vec2,
};

use crate::i18n::{self, Lang};
use crate::look::{Back, Look, Mode, Part};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// 一套完整的配色。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// 視窗最底層，永遠不透明；背景圖片畫在它上面
    pub base: Color32,
    /// 檔案清單與常用頁
    pub content: Color32,
    pub sidebar: Color32,
    pub titlebar: Color32,
    /// 作用中分頁與導覽列
    pub navbar: Color32,
    /// 網址列與搜尋框
    pub field: Color32,
    /// 指令列、詳細資料窗格
    pub bg: Color32,
    pub status: Color32,
    pub line: Color32,
    pub line_soft: Color32,
    /// 側邊欄選取
    pub nav_selected: Color32,
    pub nav_selected_edge: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    /// 檔案清單選取
    pub selected: Color32,
    pub selected_hover: Color32,
    /// 藥丸按鈕（未選）
    pub pill: Color32,
    pub pill_hover: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_disabled: Color32,
    pub scrollbar: Color32,
    pub menu: Color32,
    pub menu_line: Color32,
    pub menu_hover: Color32,
    pub menu_active: Color32,
    pub close_red: Color32,
    pub error: Color32,
    /// 分頁列與導覽列之間的陰影線
    pub tab_shadow: Color32,
    pub tab_top: Color32,
    pub separator: Color32,
    /// 編輯中文字框的底色
    pub edit: Color32,
    pub text_selection: Color32,
    pub drive_track: Color32,
    pub sidebar_pin: Color32,
    pub sidebar_rule: Color32,
    /// 側邊欄與內容交界的四條線，由左到右
    pub sidebar_edge: [Color32; 4],
    /// 指令列雙色圖示：(灰, 藍)、停用時的 (灰, 藍)
    pub icon: (Color32, Color32),
    pub icon_off: (Color32, Color32),
}

/// 從 Windows 11 深色模式截圖取樣
static DARK: Palette = DARK_PALETTE;
const DARK_PALETTE: Palette = Palette {
    base: rgb(0x19, 0x19, 0x19),
    content: rgb(0x19, 0x19, 0x19),
    sidebar: rgb(0x19, 0x19, 0x19),
    titlebar: rgb(0x20, 0x20, 0x20),
    navbar: rgb(0x2c, 0x2c, 0x2c),
    field: rgb(0x38, 0x38, 0x38),
    bg: rgb(0x19, 0x19, 0x19),
    status: rgb(0x1c, 0x1c, 0x1c),
    line: rgb(0x3a, 0x3a, 0x3a),
    line_soft: rgb(0x2b, 0x2b, 0x2b),
    nav_selected: rgb(0x33, 0x33, 0x33),
    nav_selected_edge: rgb(0x2a, 0x2a, 0x2a),
    hover: rgb(0x2d, 0x2d, 0x2d),
    pressed: rgb(0x28, 0x28, 0x28),
    selected: rgb(0x3d, 0x3d, 0x3d),
    selected_hover: rgb(0x46, 0x46, 0x46),
    pill: rgb(0x27, 0x27, 0x27),
    pill_hover: rgb(0x33, 0x33, 0x33),
    accent: rgb(0x07, 0x93, 0xff),
    on_accent: rgb(0x00, 0x00, 0x00),
    text: rgb(0xff, 0xff, 0xff),
    text_dim: rgb(0xcb, 0xcb, 0xcb),
    text_disabled: rgb(0x6d, 0x6d, 0x6d),
    scrollbar: rgb(0x96, 0x96, 0x96),
    menu: rgb(0x2c, 0x2c, 0x2c),
    menu_line: rgb(0x3d, 0x3d, 0x3d),
    menu_hover: rgb(0x3a, 0x3a, 0x3a),
    menu_active: rgb(0x34, 0x34, 0x34),
    close_red: rgb(0xc4, 0x2b, 0x1c),
    error: rgb(0xff, 0x99, 0xa4),
    tab_shadow: rgb(0x1d, 0x1d, 0x1d),
    tab_top: rgb(0x27, 0x27, 0x27),
    separator: rgb(0x2c, 0x2c, 0x2c),
    edit: rgb(0x1f, 0x1f, 0x1f),
    text_selection: rgb(0x00, 0x5a, 0x9e),
    drive_track: rgb(0x3a, 0x3a, 0x3a),
    sidebar_pin: rgb(0x95, 0xa0, 0xa6),
    sidebar_rule: rgb(0x38, 0x38, 0x38),
    sidebar_edge: [rgb(0x13, 0x13, 0x13), rgb(0x20, 0x20, 0x20), rgb(0x2b, 0x2b, 0x2b), rgb(0x20, 0x20, 0x20)],
    icon: (rgb(0xe0, 0xdf, 0xdf), rgb(0x4c, 0xc2, 0xff)),
    icon_off: (rgb(0x61, 0x60, 0x60), rgb(0x2b, 0x56, 0x6c)),
};

/// 沒有淺色截圖可取樣，依 Windows 11 的淺色設計色調配
static LIGHT: Palette = Palette {
    base: rgb(0xff, 0xff, 0xff),
    content: rgb(0xff, 0xff, 0xff),
    sidebar: rgb(0xff, 0xff, 0xff),
    titlebar: rgb(0xe6, 0xe9, 0xed),
    navbar: rgb(0xf5, 0xf6, 0xf8),
    field: rgb(0xff, 0xff, 0xff),
    bg: rgb(0xff, 0xff, 0xff),
    status: rgb(0xfb, 0xfb, 0xfb),
    line: rgb(0xe2, 0xe2, 0xe2),
    line_soft: rgb(0xeb, 0xeb, 0xeb),
    nav_selected: rgb(0xe8, 0xe8, 0xe8),
    nav_selected_edge: rgb(0xe0, 0xe0, 0xe0),
    hover: rgb(0xf0, 0xf0, 0xf0),
    pressed: rgb(0xe9, 0xe9, 0xe9),
    selected: rgb(0xcc, 0xe8, 0xff),
    selected_hover: rgb(0xb9, 0xde, 0xfb),
    pill: rgb(0xf0, 0xf0, 0xf0),
    pill_hover: rgb(0xe5, 0xe5, 0xe5),
    accent: rgb(0x00, 0x67, 0xc0),
    on_accent: rgb(0xff, 0xff, 0xff),
    text: rgb(0x1a, 0x1a, 0x1a),
    text_dim: rgb(0x5d, 0x5d, 0x5d),
    text_disabled: rgb(0xa0, 0xa0, 0xa0),
    scrollbar: rgb(0x8a, 0x8a, 0x8a),
    menu: rgb(0xf9, 0xf9, 0xf9),
    menu_line: rgb(0xdf, 0xdf, 0xdf),
    menu_hover: rgb(0xec, 0xec, 0xec),
    menu_active: rgb(0xe6, 0xe6, 0xe6),
    close_red: rgb(0xc4, 0x2b, 0x1c),
    error: rgb(0xc4, 0x2b, 0x1c),
    tab_shadow: rgb(0xd9, 0xdc, 0xe0),
    tab_top: rgb(0xfb, 0xfb, 0xfb),
    separator: rgb(0xe2, 0xe2, 0xe2),
    edit: rgb(0xff, 0xff, 0xff),
    text_selection: rgb(0x99, 0xc9, 0xef),
    drive_track: rgb(0xe3, 0xe3, 0xe3),
    sidebar_pin: rgb(0x6f, 0x7a, 0x81),
    sidebar_rule: rgb(0xe5, 0xe5, 0xe5),
    sidebar_edge: [rgb(0xff, 0xff, 0xff), rgb(0xf4, 0xf4, 0xf4), rgb(0xe5, 0xe5, 0xe5), rgb(0xf8, 0xf8, 0xf8)],
    icon: (rgb(0x42, 0x42, 0x42), rgb(0x00, 0x6c, 0xbe)),
    icon_off: (rgb(0xb4, 0xb4, 0xb4), rgb(0xa9, 0xcb, 0xe6)),
};

// ───────────── 自訂配色 ─────────────

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round().clamp(0.0, 255.0) as u8;
    rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// 看起來的亮度，0–1
pub fn luminance(c: Color32) -> f32 {
    (f32::from(c.r()) * 0.299 + f32::from(c.g()) * 0.587 + f32::from(c.b()) * 0.114) / 255.0
}

/// 放在 `c` 上看得清楚的文字顏色
pub fn text_on(c: Color32) -> Color32 {
    if contrast(c, Color32::BLACK) > contrast(c, Color32::WHITE) { Color32::BLACK } else { Color32::WHITE }
}

/// 對比度（WCAG），1–21；內文要 4.5 以上才好讀
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let lum = |c: Color32| {
        let f = |v: u8| {
            let v = f32::from(v) / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// 原本配色裡的灰階換成同樣深淺、介於 `bg` 與 `text` 之間的顏色；有色彩的保持不變。
fn remap(c: Color32, from: (f32, f32), bg: Color32, text: Color32) -> Color32 {
    let (lo, hi) = (c.r().min(c.g()).min(c.b()), c.r().max(c.g()).max(c.b()));
    if hi - lo > 24 {
        return c;
    }
    mix(bg, text, (luminance(c) - from.0) / (from.1 - from.0))
}

impl Palette {
    fn map(self, f: impl Fn(Color32) -> Color32) -> Palette {
        Palette {
            base: f(self.base),
            content: f(self.content),
            sidebar: f(self.sidebar),
            titlebar: f(self.titlebar),
            navbar: f(self.navbar),
            field: f(self.field),
            bg: f(self.bg),
            status: f(self.status),
            line: f(self.line),
            line_soft: f(self.line_soft),
            nav_selected: f(self.nav_selected),
            nav_selected_edge: f(self.nav_selected_edge),
            hover: f(self.hover),
            pressed: f(self.pressed),
            selected: f(self.selected),
            selected_hover: f(self.selected_hover),
            pill: f(self.pill),
            pill_hover: f(self.pill_hover),
            accent: self.accent,
            on_accent: self.on_accent,
            text: f(self.text),
            text_dim: f(self.text_dim),
            text_disabled: f(self.text_disabled),
            scrollbar: f(self.scrollbar),
            menu: f(self.menu),
            menu_line: f(self.menu_line),
            menu_hover: f(self.menu_hover),
            menu_active: f(self.menu_active),
            close_red: self.close_red,
            error: self.error,
            tab_shadow: f(self.tab_shadow),
            tab_top: f(self.tab_top),
            separator: f(self.separator),
            edit: f(self.edit),
            text_selection: self.text_selection,
            drive_track: f(self.drive_track),
            sidebar_pin: f(self.sidebar_pin),
            sidebar_rule: f(self.sidebar_rule),
            sidebar_edge: self.sidebar_edge.map(&f),
            icon: (f(self.icon.0), self.icon.1),
            icon_off: (f(self.icon_off.0), self.icon_off.1),
        }
    }

    fn set_accent(&mut self, a: Color32, light: bool) {
        self.accent = a;
        self.on_accent = text_on(a);
        self.icon.1 = a;
        self.icon_off.1 = mix(self.base, a, 0.45);
        self.text_selection = mix(self.base, a, 0.45);
        if light {
            self.selected = mix(self.base, a, 0.2);
            self.selected_hover = mix(self.base, a, 0.28);
        }
    }
}

/// 依使用者的設定算出配色。第二個值是「算不算淺色」，決定灰階與陰影的方向。
fn build(look: &Look, system_light: bool) -> Current {
    let scheme = look.scheme();
    let bg = look.color(Part::Content).or(scheme.map(|s| s.bg));
    let light = match (bg, look.mode) {
        // 底色是使用者選的，深淺就由底色決定，文字才看得見
        (Some(c), _) => luminance(c) > 0.5,
        (None, Mode::Auto) => system_light,
        (None, m) => m == Mode::Light,
    };
    let original = if light { &LIGHT } else { &DARK };
    let mut p = *original;
    let text = look.color(Part::Text).or(scheme.map(|s| s.text));
    let ink = if bg.is_some() || text.is_some() {
        let ink = (bg.unwrap_or(p.base), text.unwrap_or(p.text));
        let range = (luminance(p.base), luminance(p.text));
        p = p.map(|c| remap(c, range, ink.0, ink.1));
        Some(ink)
    } else {
        None
    };
    if let Some(a) = look.color(Part::Accent).or(scheme.map(|s| s.accent)) {
        p.set_accent(a, light);
    }
    if let Some(c) = look.color(Part::Sidebar) {
        p.sidebar = c;
    }
    if let Some(c) = look.color(Part::Titlebar) {
        p.titlebar = c;
        p.tab_shadow = mix(c, Color32::BLACK, 0.12);
    }
    if let Some(c) = look.color(Part::Navbar) {
        p.navbar = c;
        p.tab_top = c;
        p.field = mix(c, p.text, 0.08);
    }
    if let Some(c) = look.color(Part::Status) {
        p.status = c;
    }
    if let Some(c) = look.color(Part::Menu) {
        p.menu = c;
        p.menu_line = mix(c, p.text, 0.12);
        p.menu_hover = mix(c, p.text, 0.08);
        p.menu_active = mix(c, p.text, 0.05);
    }
    if let Some(c) = look.color(Part::Selected) {
        p.selected = c;
        p.selected_hover = mix(c, p.text, 0.08);
        p.nav_selected = c;
        p.nav_selected_edge = mix(c, p.text, 0.06);
    }
    let frame = (p.titlebar, if ink.is_some() { p.line } else if light { rgb(0xbd, 0xc0, 0xc4) } else { p.line });
    if look.back != Back::None {
        let k = f32::from(look.cover) / 100.0;
        // 底色蓋得越少，選取與滑過的底色也跟著透一點，但要一直看得出來
        let soft = 0.55 + 0.45 * k;
        p.content = p.content.gamma_multiply(k);
        for c in [&mut p.selected, &mut p.selected_hover, &mut p.hover, &mut p.pressed] {
            *c = c.gamma_multiply(soft);
        }
        if look.whole {
            for c in [&mut p.bg, &mut p.sidebar, &mut p.titlebar, &mut p.navbar, &mut p.status] {
                *c = c.gamma_multiply(k);
            }
            for c in [&mut p.field, &mut p.nav_selected, &mut p.nav_selected_edge, &mut p.line, &mut p.separator] {
                *c = c.gamma_multiply(soft);
            }
            p.tab_shadow = Color32::TRANSPARENT;
            p.sidebar_edge = [Color32::TRANSPARENT, p.line.gamma_multiply(0.5), p.line, Color32::TRANSPARENT];
        }
    }
    Current { palette: p, ink, frame }
}

#[derive(Clone, Copy)]
struct Current {
    palette: Palette,
    /// 自訂的 (底色, 文字)；`gray` 要跟著換
    ink: Option<(Color32, Color32)>,
    /// 視窗頂端 1px 與外框，由系統繪製
    frame: (Color32, Color32),
}

static CURRENT: RwLock<Current> = RwLock::new(Current { palette: DARK_PALETTE, ink: None, frame: (Color32::BLACK, Color32::BLACK) });
static IS_LIGHT: AtomicBool = AtomicBool::new(false);

fn state() -> Current {
    *CURRENT.read().unwrap_or_else(PoisonError::into_inner)
}

pub fn is_light() -> bool {
    IS_LIGHT.load(Ordering::Relaxed)
}

/// 目前的配色
pub fn c() -> Palette {
    CURRENT.read().unwrap_or_else(PoisonError::into_inner).palette
}

/// 系統標題列與外框的顏色
pub fn window_frame() -> (Color32, Color32) {
    state().frame
}

/// 介面上的灰階（圖示、線條）；`v` 是深色模式的亮度，淺色時反過來。
pub fn gray(v: u8) -> Color32 {
    let g = Color32::from_gray(if is_light() { 255 - v } else { v });
    match state().ink {
        Some((bg, text)) => {
            let p = if is_light() { &LIGHT } else { &DARK };
            remap(g, (luminance(p.base), luminance(p.text)), bg, text)
        }
        None => g,
    }
}

/// hover／按下時疊上去的半透明底色
pub fn overlay(alpha: u8) -> Color32 {
    if is_light() { Color32::from_black_alpha(alpha) } else { Color32::from_white_alpha(alpha) }
}

// 版面尺寸（點）
pub const TABBAR_H: f32 = 32.0;
/// 視窗沒有最大化時，原版在分頁上方多留的空間
pub const TAB_GAP: f32 = 7.0;
pub const NAVBAR_H: f32 = 48.0;
pub const CMDBAR_H: f32 = 48.0;
/// 最大化時的高度；一般視窗的邊框會蓋住最下面，要再多留
pub const STATUS_H: f32 = 24.0;
pub const STATUS_GAP: f32 = 2.0;

/// 一般文字
pub fn body() -> FontId {
    FontId::proportional(12.0)
}
/// 小字
pub fn small() -> FontId {
    FontId::proportional(11.0)
}
/// 區段標題、粗體
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("bold".into()))
}
/// Segoe Fluent Icons
pub fn glyph(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("icons".into()))
}

/// Segoe Fluent Icons 字元
#[allow(dead_code)]
pub mod g {
    pub const BACK: &str = "\u{E72B}";
    pub const FORWARD: &str = "\u{E72A}";
    pub const UP: &str = "\u{E74A}";
    pub const REFRESH: &str = "\u{E72C}";
    pub const HOME: &str = "\u{E80F}";
    pub const CHEVRON_RIGHT: &str = "\u{E76C}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const CHEVRON_UP: &str = "\u{E70E}";
    pub const SEARCH: &str = "\u{E721}";
    pub const ADD: &str = "\u{E710}";
    pub const ADD_CIRCLE: &str = "\u{ECC8}";
    pub const CUT: &str = "\u{E8C6}";
    pub const COPY: &str = "\u{E8C8}";
    pub const PASTE: &str = "\u{E77F}";
    pub const RENAME: &str = "\u{E8AC}";
    pub const SHARE: &str = "\u{E72D}";
    pub const DELETE: &str = "\u{E74D}";
    pub const SORT: &str = "\u{E8CB}";
    pub const VIEW: &str = "\u{E8FD}";
    pub const GRID: &str = "\u{E80A}";
    pub const TILES: &str = "\u{ECA5}";
    pub const FILTER: &str = "\u{E71C}";
    pub const MORE: &str = "\u{E712}";
    pub const DETAILS_PANE: &str = "\u{E8A0}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const MINIMIZE: &str = "\u{E921}";
    pub const MAXIMIZE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const PIN: &str = "\u{E718}";
    pub const PIN_FILL: &str = "\u{E841}";
    pub const UNPIN: &str = "\u{E77A}";
    pub const STAR: &str = "\u{E734}";
    pub const STAR_FILL: &str = "\u{E735}";
    pub const CLOCK: &str = "\u{E823}";
    pub const PEOPLE: &str = "\u{E716}";
    pub const CHECK: &str = "\u{E73E}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const FOLDER_OPEN: &str = "\u{E838}";
    pub const NEW_FOLDER: &str = "\u{E8F4}";
    pub const FILE: &str = "\u{E8A5}";
    pub const ZIP: &str = "\u{F012}";
    pub const INFO: &str = "\u{E946}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
    pub const OPEN: &str = "\u{E8E5}";
    pub const OPEN_WITH: &str = "\u{E7AC}";
    pub const NEW_WINDOW: &str = "\u{E8A7}";
    pub const TERMINAL: &str = "\u{E756}";
    pub const LINK: &str = "\u{E71B}";
    pub const PROPERTIES: &str = "\u{E90F}";
    pub const SELECT_ALL: &str = "\u{E8B3}";
    pub const THIS_PC: &str = "\u{E977}";
    pub const DRIVE: &str = "\u{EDA2}";
    pub const MAP_DRIVE: &str = "\u{E8CE}";
    pub const UNMAP_DRIVE: &str = "\u{E8CD}";
    pub const NETWORK: &str = "\u{E968}";
    pub const PICTURE: &str = "\u{E91B}";
    pub const EYE: &str = "\u{E890}";
    pub const SHELF: &str = "\u{E7B8}";
    pub const TAG: &str = "\u{E8EC}";
    pub const SHIELD: &str = "\u{EA18}";
    pub const GEAR: &str = "\u{E713}";
    pub const PUZZLE: &str = "\u{EA86}";
    pub const PALETTE: &str = "\u{E790}";
    pub const GLOBE: &str = "\u{E774}";
    pub const LAYOUT: &str = "\u{E8A9}";
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUSIC: &str = "\u{E8D6}";
    pub const FULL: &str = "\u{E740}";
    pub const UNFULL: &str = "\u{E73F}";
    pub const RADIO_DOT: &str = "\u{E915}";
    pub const LEAF: &str = "\u{E8BE}";
}

/// 省電中，不做介面動畫
static CALM: AtomicBool = AtomicBool::new(false);

fn calm_style(s: &mut egui::Style, calm: bool) {
    s.animation_time = if calm { 0.0 } else { 0.1 };
    s.scroll_animation = if calm { egui::style::ScrollAnimation::none() } else { Default::default() };
}

/// 開關淡入淡出和平滑捲動；之後換配色時也會保持。
pub fn set_calm(ctx: &egui::Context, calm: bool) {
    CALM.store(calm, Ordering::Relaxed);
    ctx.all_styles_mut(|s| calm_style(s, calm));
}

/// 套用配色並重設 egui 樣式。
pub fn apply(ctx: &egui::Context, look: &Look, system_light: bool) {
    let new = build(look, system_light);
    let light = luminance(new.palette.base) > 0.5;
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = new;
    IS_LIGHT.store(light, Ordering::Relaxed);
    ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
    let c = c();
    ctx.all_styles_mut(|s| {
        s.text_styles = [
            (TextStyle::Body, body()),
            (TextStyle::Button, body()),
            (TextStyle::Small, small()),
            (TextStyle::Heading, bold(14.0)),
            (TextStyle::Monospace, FontId::monospace(12.0)),
        ]
        .into();
        s.interaction.selectable_labels = false;
        s.interaction.tooltip_delay = 0.5;
        calm_style(s, CALM.load(Ordering::Relaxed));
        s.spacing.item_spacing = Vec2::new(4.0, 2.0);
        s.spacing.button_padding = Vec2::new(8.0, 5.0);
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        s.spacing.scroll.bar_width = 6.0;
        s.spacing.scroll.floating_width = 2.0;

        let v = &mut s.visuals;
        *v = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
        v.override_text_color = Some(c.text);
        v.panel_fill = c.base;
        v.window_fill = c.menu;
        v.window_stroke = Stroke::new(1.0, c.menu_line);
        v.window_corner_radius = CornerRadius::same(8);
        v.menu_corner_radius = CornerRadius::same(8);
        v.extreme_bg_color = c.edit;
        v.faint_bg_color = c.hover;
        v.hyperlink_color = c.accent;
        v.selection.bg_fill = c.text_selection;
        v.selection.stroke = Stroke::new(1.0, c.text);
        let r = CornerRadius::same(4);
        for (w, fill) in [
            (&mut v.widgets.noninteractive, c.menu),
            (&mut v.widgets.inactive, Color32::TRANSPARENT),
            (&mut v.widgets.hovered, c.menu_hover),
            (&mut v.widgets.active, c.menu_active),
            (&mut v.widgets.open, c.menu_hover),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.0, c.text);
            w.corner_radius = r;
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, c.menu_line);
    });
}

/// 讀得懂的字型檔才能用，否則 egui 會直接結束程式。
pub fn font_ok(bytes: &[u8]) -> bool {
    use skrifa::MetadataProvider;
    skrifa::FontRef::from_index(bytes, 0).is_ok_and(|f| f.charmap().has_map() && f.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default()).units_per_em > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontError {
    /// 檔案現在讀不到；可能只是磁碟沒接上
    Missing,
    /// 不是字型，或畫不出字
    Unusable,
}

impl FontError {
    pub fn text(self) -> &'static str {
        match self {
            FontError::Missing => tr!("讀不到這個字型檔，改用原本的字型。"),
            FontError::Unusable => tr!("這個字型畫不出文字，改用原本的字型。"),
        }
    }
}

/// 讀進使用者選的字型；空白 = 沒有選。
fn custom_font(file: &str) -> Result<Option<Vec<u8>>, FontError> {
    if file.is_empty() {
        return Ok(None);
    }
    let b = std::fs::read(file).map_err(|_| FontError::Missing)?;
    if crate::backend::fonts::usable(&b) { Ok(Some(b)) } else { Err(FontError::Unusable) }
}

/// 正在背景讀取的字型。檔案可能在連不上的網路位置，讀取會卡住很久。
pub struct FontLoad {
    file: String,
    /// 讀取失敗時要退回的設定；None = 程式剛啟動
    before: Option<String>,
    result: Receiver<Result<Option<Font>, FontError>>,
}

/// 啟動時最多等這麼久；一般的字型讀得完，畫面就不會先閃一下系統字型
const FONT_WAIT: Duration = Duration::from_millis(250);

impl FontLoad {
    pub fn new(ctx: &egui::Context, file: &str, before: Option<String>) -> Self {
        Self::with(ctx, file, before, custom_font)
    }

    fn with(ctx: &egui::Context, file: &str, before: Option<String>, read: impl FnOnce(&str) -> Result<Option<Vec<u8>>, FontError> + Send + 'static) -> Self {
        let (tx, result) = channel();
        let (name, ctx) = (file.to_owned(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(read(&name).map(|b| b.map(|b| Arc::new(FontData::from_owned(b)))));
            ctx.request_repaint();
        });
        FontLoad { file: file.to_owned(), before, result }
    }

    /// 還沒好的時候是 None
    pub fn poll(&self) -> Option<Result<Option<Font>, FontError>> {
        self.done(self.result.try_recv().map_err(|e| e == TryRecvError::Disconnected))
    }

    pub fn wait(&self) -> Option<Result<Option<Font>, FontError>> {
        self.done(self.result.recv_timeout(FONT_WAIT).map_err(|e| e == RecvTimeoutError::Disconnected))
    }

    fn done(&self, r: Result<Result<Option<Font>, FontError>, bool>) -> Option<Result<Option<Font>, FontError>> {
        match r {
            Ok(r) => Some(r),
            // 解析時當掉的字型
            Err(true) => Some(Err(FontError::Unusable)),
            Err(false) => None,
        }
    }

    pub fn file(&self) -> &str {
        &self.file
    }
    pub fn before(self) -> Option<String> {
        self.before
    }
}

/// 讀好的字型
pub type Font = Arc<FontData>;

/// `custom` 是使用者選的字型，排在最前面；缺字時仍由系統的字型補上。
/// 每個 frame 只能呼叫一次：egui 會忽略和畫面上相同的字型，先換掉再換回來會沒有作用。
pub fn install_fonts(ctx: &egui::Context, custom: Option<Font>) {
    let mut fonts = FontDefinitions::default();
    let own: Vec<String> = custom
        .map(|b| {
            fonts.font_data.insert("custom".into(), b);
            "custom".to_owned()
        })
        .into_iter()
        .collect();
    // 換語言或字型時會再呼叫一次，系統字型共用同一份，不必重讀
    let mut load = |name: &str, file: &str| -> bool {
        match crate::backend::fonts::system(file) {
            Some(b) => {
                fonts.font_data.insert(name.into(), Arc::new(FontData::from_blob(b, 0)));
                true
            }
            None => false,
        }
    };
    let candidates = [
        ("segoe", "segoeui.ttf"),
        ("segoe_bold", "segoeuib.ttf"),
        ("jhenghei", "msjh.ttc"),
        ("jhenghei_bold", "msjhbd.ttc"),
        ("yahei", "msyh.ttc"),
        ("malgun", "malgun.ttf"),
        ("yugothic", "YuGothR.ttc"),
        ("meiryo", "meiryo.ttc"),
        ("symbol", "seguisym.ttf"),
        ("fluent", "SegoeIcons.ttf"),
        ("mdl2", "segmdl2.ttf"),
    ];
    // 漢字在各語言的寫法不同，目前語言的字型排在前面；日文字型只有日文時才值得載入
    let lang = i18n::current();
    let want = |n: &str| lang == Lang::Ja || !matches!(n, "yugothic" | "meiryo");
    let local: &[&str] = match lang {
        Lang::ZhCn => &["yahei"],
        Lang::Ja => &["yugothic", "meiryo"],
        Lang::Ko => &["malgun"],
        _ => &[],
    };
    let have: Vec<&str> = candidates.iter().filter(|(n, f)| want(n) && load(n, f)).map(|(n, _)| *n).collect();
    let pick = |names: &[&str]| -> Vec<String> {
        let mut v: Vec<&str> = vec![];
        for n in names {
            // 插在中文字型前面，但排在 Segoe 後面
            if n.starts_with("jhenghei") {
                v.extend(local);
            }
            v.push(n);
        }
        let mut out: Vec<String> = vec![];
        for n in v.into_iter().filter(|n| have.contains(n)) {
            if !out.iter().any(|x| x == n) {
                out.push(n.to_owned());
            }
        }
        out
    };
    let defaults = fonts.families[&FontFamily::Proportional].clone();
    let with = |names: Vec<String>| {
        let mut v = own.clone();
        v.extend(names);
        v.extend(defaults.iter().cloned());
        v
    };
    fonts.families.insert(
        FontFamily::Proportional,
        with(pick(&["segoe", "jhenghei", "yahei", "malgun", "symbol"])),
    );
    fonts.families.insert(
        FontFamily::Name("bold".into()),
        with(pick(&["segoe_bold", "jhenghei_bold", "segoe", "jhenghei", "yahei", "malgun", "symbol"])),
    );
    let mut icons = pick(&["fluent", "mdl2"]);
    icons.extend(defaults.iter().cloned());
    fonts.families.insert(FontFamily::Name("icons".into()), icons);
    fonts.families.get_mut(&FontFamily::Monospace).unwrap().extend(pick(&["jhenghei", "yahei"]));
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::SCHEMES;

    #[test]
    fn default_look_is_untouched() {
        for (light, p) in [(false, DARK), (true, LIGHT)] {
            assert_eq!(build(&Look::default(), light).palette, p);
        }
    }

    /// 對比（WCAG）：每一種內建配色，文字放在各種底色上都要看得清楚
    #[test]
    fn schemes_are_readable() {
        for s in &SCHEMES {
            let p = build(&Look { scheme: s.id.into(), ..Look::default() }, false).palette;
            for bg in [p.content, p.sidebar, p.titlebar, p.navbar, p.field, p.menu, p.selected, p.selected_hover, p.hover] {
                assert!(contrast(p.text, bg) > 4.5, "{} 文字 {}", s.id, contrast(p.text, bg));
            }
            assert!(contrast(p.text_dim, p.content) > 4.5, "{} 次要文字 {}", s.id, contrast(p.text_dim, p.content));
            assert!(contrast(p.accent, p.content) > 3.0, "{} 強調色 {}", s.id, contrast(p.accent, p.content));
            assert!(contrast(p.on_accent, p.accent) > 4.5, "{} 按鈕文字 {}", s.id, contrast(p.on_accent, p.accent));
        }
    }

    #[test]
    fn content_color_decides_light_or_dark() {
        let mut l = Look { mode: Mode::Dark, ..Look::default() };
        l.colors[Part::Content as usize] = Some(rgb(0xff, 0xf0, 0xe0));
        let p = build(&l, false).palette;
        assert!(luminance(p.base) > 0.5 && luminance(p.text) < 0.3);
    }

    #[test]
    fn broken_fonts_are_refused() {
        assert!(!font_ok(b""));
        assert!(!font_ok(b"not a font at all"));
        assert!(!font_ok(&[0, 1, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn unusable_fonts_fall_back() {
        let file = std::env::temp_dir().join(format!("explorer-font-{}.ttf", std::process::id()));
        let name = file.to_str().unwrap();
        let _ = std::fs::remove_file(&file); // 上次中途失敗留下的
        assert_eq!(custom_font(""), Ok(None));
        assert_eq!(custom_font(name), Err(FontError::Missing));
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        let good: &[u8] = (*latin).as_ref();
        std::fs::write(&file, good).unwrap();
        assert_eq!(custom_font(name), Ok(Some(good.to_vec())));
        std::fs::write(&file, crate::backend::fonts::tests::hollow(None)).unwrap();
        assert_eq!(custom_font(name), Err(FontError::Unusable));
        std::fs::remove_file(&file).unwrap();
    }

    /// 字型在連不上的網路位置時，視窗不能等它
    #[test]
    fn slow_fonts_do_not_block() {
        let ctx = egui::Context::default();
        let (go, gate) = channel::<()>();
        let latin = FontDefinitions::default().font_data["Ubuntu-Light"].font.clone();
        let start = std::time::Instant::now();
        let load = FontLoad::with(&ctx, r"\\nas\a.ttf", None, move |_| {
            let _ = gate.recv();
            Ok(Some((*latin).as_ref().to_vec()))
        });
        assert!(load.wait().is_none() && load.poll().is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
        go.send(()).unwrap();
        let font = loop {
            match load.poll() {
                Some(r) => break r.unwrap(),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        install_fonts(&ctx, font);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        assert!(ctx.fonts(|f| f.definitions().font_data.contains_key("custom")));
    }
}
