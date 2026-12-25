//! 顏色（從 Windows 11 檔案總管深色模式截圖取樣）、字型、圖示字元。

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Vec2,
};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub const TITLEBAR: Color32 = rgb(0x20, 0x20, 0x20);
/// 作用中分頁與導覽列
pub const NAVBAR: Color32 = rgb(0x2c, 0x2c, 0x2c);
/// 網址列與搜尋框
pub const FIELD: Color32 = rgb(0x38, 0x38, 0x38);
/// 指令列、側邊欄、內容
pub const BG: Color32 = rgb(0x19, 0x19, 0x19);
pub const STATUS: Color32 = rgb(0x1c, 0x1c, 0x1c);
pub const LINE: Color32 = rgb(0x3a, 0x3a, 0x3a);
pub const LINE_SOFT: Color32 = rgb(0x2b, 0x2b, 0x2b);
/// 側邊欄選取
pub const NAV_SELECTED: Color32 = rgb(0x33, 0x33, 0x33);
pub const HOVER: Color32 = rgb(0x2d, 0x2d, 0x2d);
pub const PRESSED: Color32 = rgb(0x28, 0x28, 0x28);
/// 檔案清單選取
pub const SELECTED: Color32 = rgb(0x3d, 0x3d, 0x3d);
pub const SELECTED_HOVER: Color32 = rgb(0x46, 0x46, 0x46);
/// 藥丸按鈕（未選）
pub const PILL: Color32 = rgb(0x27, 0x27, 0x27);
pub const ACCENT: Color32 = rgb(0x07, 0x93, 0xff);
pub const ON_ACCENT: Color32 = rgb(0x00, 0x00, 0x00);
pub const TEXT: Color32 = rgb(0xff, 0xff, 0xff);
pub const TEXT_DIM: Color32 = rgb(0xcb, 0xcb, 0xcb);
pub const TEXT_DISABLED: Color32 = rgb(0x6d, 0x6d, 0x6d);
pub const SCROLLBAR: Color32 = rgb(0x96, 0x96, 0x96);
pub const MENU: Color32 = rgb(0x2c, 0x2c, 0x2c);
pub const MENU_LINE: Color32 = rgb(0x3d, 0x3d, 0x3d);
pub const CLOSE_RED: Color32 = rgb(0xc4, 0x2b, 0x1c);
pub const ERROR: Color32 = rgb(0xff, 0x99, 0xa4);

// 版面尺寸（點）
pub const TABBAR_H: f32 = 32.0;
pub const NAVBAR_H: f32 = 48.0;
pub const CMDBAR_H: f32 = 48.0;
pub const STATUS_H: f32 = 22.0;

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
    pub const NETWORK: &str = "\u{E968}";
    pub const PICTURE: &str = "\u{E91B}";
    pub const RADIO_DOT: &str = "\u{E915}";
}

pub fn install(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    install_fonts(ctx);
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
        *v = egui::Visuals::dark();
        v.override_text_color = Some(TEXT);
        v.panel_fill = BG;
        v.window_fill = MENU;
        v.window_stroke = Stroke::new(1.0, MENU_LINE);
        v.window_corner_radius = CornerRadius::same(8);
        v.menu_corner_radius = CornerRadius::same(8);
        v.extreme_bg_color = rgb(0x1f, 0x1f, 0x1f);
        v.faint_bg_color = HOVER;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = rgb(0x00, 0x5a, 0x9e);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        let r = CornerRadius::same(4);
        for (w, fill) in [
            (&mut v.widgets.noninteractive, MENU),
            (&mut v.widgets.inactive, Color32::TRANSPARENT),
            (&mut v.widgets.hovered, rgb(0x3a, 0x3a, 0x3a)),
            (&mut v.widgets.active, rgb(0x34, 0x34, 0x34)),
            (&mut v.widgets.open, rgb(0x3a, 0x3a, 0x3a)),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.0, TEXT);
            w.corner_radius = r;
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, MENU_LINE);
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
