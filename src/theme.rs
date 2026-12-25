//! 顏色（深色與淺色）、字型、圖示字元。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Vec2,
};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

/// 一套完整的配色。
pub struct Palette {
    pub titlebar: Color32,
    /// 作用中分頁與導覽列
    pub navbar: Color32,
    /// 網址列與搜尋框
    pub field: Color32,
    /// 指令列、側邊欄、內容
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
static DARK: Palette = Palette {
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

static IS_LIGHT: AtomicBool = AtomicBool::new(false);

pub fn is_light() -> bool {
    IS_LIGHT.load(Ordering::Relaxed)
}

/// 目前的配色
pub fn c() -> &'static Palette {
    if is_light() { &LIGHT } else { &DARK }
}

/// 介面上的灰階（圖示、線條）；`v` 是深色模式的亮度，淺色時反過來。
pub fn gray(v: u8) -> Color32 {
    Color32::from_gray(if is_light() { 255 - v } else { v })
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
    pub const PLAY: &str = "\u{E768}";
    pub const PAUSE: &str = "\u{E769}";
    pub const VOLUME: &str = "\u{E767}";
    pub const MUSIC: &str = "\u{E8D6}";
    pub const FULL: &str = "\u{E740}";
    pub const UNFULL: &str = "\u{E73F}";
    pub const RADIO_DOT: &str = "\u{E915}";
}

pub fn install(ctx: &egui::Context, light: bool) {
    install_fonts(ctx);
    apply(ctx, light);
}

/// 切換深色／淺色並重設 egui 樣式。
pub fn apply(ctx: &egui::Context, light: bool) {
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
        s.animation_time = 0.1;
        s.spacing.item_spacing = Vec2::new(4.0, 2.0);
        s.spacing.button_padding = Vec2::new(8.0, 5.0);
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        s.spacing.scroll.bar_width = 6.0;
        s.spacing.scroll.floating_width = 2.0;

        let v = &mut s.visuals;
        *v = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
        v.override_text_color = Some(c.text);
        v.panel_fill = c.bg;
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

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut load = |name: &str, file: &str| -> bool {
        match std::fs::read(format!(r"C:\Windows\Fonts\{file}")) {
            Ok(bytes) => {
                fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            Err(_) => false,
        }
    };
    let candidates = [
        ("segoe", "segoeui.ttf"),
        ("segoe_bold", "segoeuib.ttf"),
        ("jhenghei", "msjh.ttc"),
        ("jhenghei_bold", "msjhbd.ttc"),
        ("yahei", "msyh.ttc"),
        ("malgun", "malgun.ttf"),
        ("symbol", "seguisym.ttf"),
        ("fluent", "SegoeIcons.ttf"),
        ("mdl2", "segmdl2.ttf"),
    ];
    let have: Vec<&str> = candidates.iter().filter(|(n, f)| load(n, f)).map(|(n, _)| *n).collect();
    let pick = |names: &[&str]| -> Vec<String> {
        names.iter().filter(|n| have.contains(n)).map(|n| n.to_string()).collect()
    };
    let defaults = fonts.families[&FontFamily::Proportional].clone();
    let with = |mut v: Vec<String>| {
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
    fonts.families.insert(FontFamily::Name("icons".into()), with(pick(&["fluent", "mdl2"])));
    fonts.families.get_mut(&FontFamily::Monospace).unwrap().extend(pick(&["jhenghei", "yahei"]));
    ctx.set_fonts(fonts);
}
