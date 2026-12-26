//! 自訂插件的視窗：載入前的檢查結果、啟用警告、詳細資料，以及執行前的確認。
//!
//! 作者自己寫的說明和程式碼實際會做的事分開顯示，使用者才看得出兩者有沒有出入。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, ColorImage, ComboBox, Context, DragValue, Event, Frame, Id, Key, Layout, Margin, Order, Rect,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, TextWrapMode, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};

use super::text_clipped;
use super::tools::{button, card, check, dim, field, icon_button, row, text_width};
use crate::addon_host::{Pending, Start, Target, Waiting};
use crate::addons::{Addon, Addons, Consent, Hotkey, Opt, Perm, Report, Risk, Spot, Status, inspect};
use crate::backend::listing::format_size;
use crate::backend::places;
use crate::model::*;
use crate::script::{Place, Plan, Question, Step, Value, Values, Widget};
use crate::theme::{self, g};

/// 一次最多開啟這麼多個網址或程式；再多使用者根本看不完
const MAX_OUTSIDE: usize = 20;

/// 看不見、像空白或會改變順序的字元
fn unseen(c: char) -> bool {
    c.is_control() && c != '\t'
        || matches!(c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}')
}

/// 看不見的字元改成代號，畫面上看到的才和實際內容一樣。
fn plain(s: &str) -> String {
    if !s.chars().any(unseen) {
        return s.to_owned();
    }
    s.chars().map(|c| if unseen(c) { format!("〔{:04X}〕", c as u32) } else { c.to_string() }).collect()
}

/// 同上，連續和頭尾的空白也標出來；不能用一大段空白把後面的內容推到看不見的地方。
fn exact(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if !c.is_whitespace() || unseen(c) {
            out += &plain(c.encode_utf8(&mut [0; 4]));
            continue;
        }
        let mut n = 1;
        while chars.next_if(|c| c.is_whitespace() && !unseen(*c)).is_some() {
            n += 1;
        }
        let edge = out.is_empty() || chars.peek().is_none();
        match n {
            1 if !edge => out.push(c),
            1..=8 => out.extend(std::iter::repeat_n('·', n)),
            _ => out += &trf!("〔{} 個空白〕", n),
        }
    }
    out
}

/// 剛跳出來時先不能按，插件就不能讓人連點上一個視窗時誤按到同意。
#[derive(Default)]
struct Settle(Option<f64>);
impl Settle {
    fn ready(&mut self, ctx: &Context) -> bool {
        const WAIT: f64 = 0.7;
        let now = ctx.input(|i| i.time);
        let left = *self.0.get_or_insert(now) + WAIT - now;
        if left > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        left <= 0.0
    }
}

/// 插件的顯示名稱；一律用檔頭的，不用腳本執行時給的
fn name_of(st: &AppState, id: &str) -> String {
    plain(st.addons.get(id).map_or(id, |a| a.manifest.name.as_str()))
}

pub(super) fn amber() -> Color32 {
    if theme::is_light() { Color32::from_rgb(0x9a, 0x5b, 0x00) } else { Color32::from_rgb(0xff, 0xc1, 0x4d) }
}

fn green() -> Color32 {
    if theme::is_light() { Color32::from_rgb(0x1b, 0x7a, 0x3d) } else { Color32::from_rgb(0x6f, 0xcf, 0x8e) }
}

fn risk_look(r: Risk) -> (&'static str, &'static str, Color32) {
    match r {
        Risk::Low => (g::SHIELD, tr!("低風險"), green()),
        Risk::Medium => (g::INFO, tr!("中風險：會更動檔案、連網或自動執行"), amber()),
        Risk::High => (g::WARNING, tr!("高風險：請確定你信任它的來源"), theme::c().error),
    }
}

fn heading(ui: &mut Ui, s: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(s).font(theme::bold(12.0)));
}

/// 圖示加上會換行的文字
fn point(ui: &mut Ui, glyph: &str, color: Color32, text: &str) {
    ui.horizontal_top(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(20.0, 17.0), Sense::hover());
        ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, theme::glyph(13.0), color);
        ui.add(egui::Label::new(RichText::new(text)).wrap());
    });
}

/// 有框線的提示區塊
fn banner(ui: &mut Ui, glyph: &str, color: Color32, text: &str) {
    Frame::NONE.fill(color.gamma_multiply(0.12)).stroke(Stroke::new(1.0, color.gamma_multiply(0.6))).corner_radius(6.0).inner_margin(Margin::same(10)).show(
        ui,
        |ui| {
            ui.set_width(ui.available_width());
            point(ui, glyph, color, text);
        },
    );
}

// ───────────── 檢查結果 ─────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Install,
    Enable,
    Info,
}

pub struct Review {
    id: String,
    src: String,
    report: Report,
    mode: Mode,
    /// 啟用的當下是不是已經看過這份內容
    known: bool,
    /// 同一個代號原本裝著的 (名稱, 版本)
    replaces: Option<(String, String)>,
    /// 原本裝著的那一份現在的雜湊值，和它是不是被使用者改過
    was: Option<String>,
    edited: bool,
    lines: Vec<String>,
    show_code: bool,
    trust: bool,
    /// 自動執行、讀取又連網要另外同意
    allow_auto: bool,
    allow_net: bool,
    use_key: bool,
    /// 正在改的快速鍵
    key: String,
    /// 按過一次「移除」
    removing: bool,
}

impl Review {
    fn new(src: String, id: String, mode: Mode, old: Option<&Addon>) -> Self {
        let lines = src.lines().map(|l| plain(&l.replace('\t', "    "))).collect();
        Review {
            report: inspect(&src),
            known: old.is_some_and(|a| a.status == Status::Ready),
            replaces: old.map(|a| (a.manifest.name.clone(), a.manifest.version.clone())),
            was: None,
            edited: false,
            id,
            src,
            mode,
            lines,
            show_code: false,
            trust: false,
            allow_auto: false,
            allow_net: false,
            use_key: true,
            key: old.map(|a| a.hotkey.clone()).unwrap_or_default(),
            removing: false,
        }
    }

    /// 使用者剛選了檔案；`src` 就是之後會存下來的內容。
    pub fn install(src: String, id: String, st: &AppState) -> Self {
        let same = Addons::source(&id).is_ok_and(|s| s == src);
        let (was, edited) = (Addons::installed_sha(&id), !same && Addons::edited(&id));
        let old = st.addons.get(&id);
        Review { was, edited, ..Review::new(src, id, Mode::Install, old) }
    }

    /// 看已經裝好的；`enabling` = 準備啟用。
    pub fn open(id: &str, st: &AppState, enabling: bool) -> Result<Self, String> {
        let src = Addons::source(id)?;
        Ok(Review::new(src, id.into(), if enabling { Mode::Enable } else { Mode::Info }, st.addons.get(id)))
    }

    pub fn show(&mut self, ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
        let (glyph, title) = match self.mode {
            Mode::Install => (g::ADD, tr!("新增自訂插件")),
            Mode::Enable => (g::WARNING, tr!("啟用自訂插件")),
            Mode::Info => (g::PUZZLE, tr!("自訂插件")),
        };
        card(ctx, glyph, title, vec2(660.0, 660.0), out, |ui, out| {
            let ok = self.report.blocked.is_empty();
            let high = ok && self.report.risk == Risk::High;
            let checks = if self.mode == Mode::Info { 0 } else { [high, self.asks_auto(), self.asks_net()].into_iter().filter(|x| *x).count() };
            let foot = 46.0 + 36.0 * checks as f32;
            let h = (ui.available_height() - foot).max(80.0);
            ScrollArea::vertical().id_salt("addon_review").max_height(h).min_scrolled_height(h).auto_shrink(false).show(ui, |ui| {
                ui.set_width(ui.available_width() - 10.0);
                self.body(ui, st, out);
            });
            ui.add_space(6.0);
            self.foot(ui, st, out);
        });
    }

    fn asks_auto(&self) -> bool {
        self.mode == Mode::Enable && self.report.blocked.is_empty() && self.report.manifest.perms.has(Perm::Auto)
    }

    fn asks_net(&self) -> bool {
        self.mode == Mode::Enable && self.report.blocked.is_empty() && self.report.manifest.can_leak()
    }

    /// 檔頭寫明的網域、時機、按鈕和快速鍵
    fn extras(&mut self, ui: &mut Ui, st: &AppState) {
        let m = &self.report.manifest;
        if !m.hosts.is_empty() {
            heading(ui, tr!("會連到這些網域"));
            for h in &m.hosts {
                point(ui, g::GLOBE, amber(), &plain(h));
            }
        }
        if !m.on.is_empty() {
            heading(ui, tr!("會在這些時候自動執行"));
            for o in &m.on {
                point(ui, g::CLOCK, amber(), &o.name());
            }
        }
        if !m.buttons.is_empty() {
            heading(ui, tr!("會加上這些按鈕"));
            for b in &m.buttons {
                let place = match b.place {
                    Spot::Toolbar => tr!("工具列"),
                    Spot::Status => tr!("狀態列"),
                    Spot::Menu => tr!("右鍵選單"),
                };
                point(ui, g::PUZZLE, theme::c().text, &trf!("{}：{}", place, plain(&b.label)));
            }
        }
        if self.mode != Mode::Info && !m.hotkey.is_empty() {
            heading(ui, tr!("建議的快速鍵"));
            match st.addons.key_problem(&m.hotkey, &self.id) {
                Some(why) => point(ui, g::INFO, theme::c().text_dim, &trf!("{}：{}", m.hotkey, why)),
                None if self.mode == Mode::Enable => check(ui, &mut self.use_key, &trf!("使用快速鍵 {}", m.hotkey)),
                None => point(ui, "", theme::c().text, &m.hotkey),
            }
        }
    }

    /// 已經啟用的插件可以調整的項目
    fn options(&mut self, ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
        let Some(a) = st.addons.get(&self.id).filter(|a| a.on) else { return };
        let uses = |p| self.report.manifest.perms.has(p);
        heading(ui, tr!("選項"));
        let mut opt = |ui: &mut Ui, on: bool, o: Opt, label: &str, about: &str| {
            let mut v = on;
            check(ui, &mut v, label);
            if !about.is_empty() {
                ui.horizontal_top(|ui| {
                    ui.add_space(24.0);
                    ui.add(egui::Label::new(RichText::new(about).font(theme::small()).color(theme::c().text_dim)).wrap());
                });
            }
            if v != on {
                out.push(Action::AddonSet(self.id.clone(), o, v));
            }
        };
        if uses(Perm::Write) || uses(Perm::Clipboard) {
            opt(ui, a.quick, Opt::Quick, tr!("只做可以復原的更動時直接執行"), "");
        }
        if uses(Perm::Auto) {
            opt(
                ui,
                a.auto,
                Opt::Auto,
                tr!("自動執行時，可以復原的更動直接做"),
                tr!("關閉時，自動執行想做的更動會先放進拼圖選單等你確認。刪除、取代和執行程式不論開關都會先問。"),
            );
        }
        if a.manifest.can_leak() {
            opt(ui, a.net, Opt::Net, tr!("連網前不用再問"), tr!("這個插件能讀取檔案又能連網，開啟後就不會再提醒你。"));
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.set_min_height(32.0);
            ui.label(tr!("快速鍵"));
            if key_box(ui, &mut self.key) && st.addons.key_problem(&self.key, &self.id).is_none() {
                out.push(Action::AddonHotkey(self.id.clone(), self.key.clone()));
            }
            if !a.hotkey.is_empty() && button(ui, tr!("移除快速鍵"), false, true) {
                self.key.clear();
                out.push(Action::AddonHotkey(self.id.clone(), String::new()));
            }
        });
        if self.key != a.hotkey
            && !self.key.is_empty()
            && let Some(why) = st.addons.key_problem(&self.key, &self.id)
        {
            point(ui, g::WARNING, theme::c().error, &trf!("{}：{}", self.key, why));
        }
        let look = st.host.look_by() == Some(self.id.as_str());
        let data = crate::addons::has_data(&self.id);
        if look || data {
            ui.horizontal(|ui| {
                if look && button(ui, tr!("還原外觀"), false, true) {
                    out.push(Action::AddonResetLook(self.id.clone()));
                }
                if data && button(ui, tr!("清除它記住的資料"), false, true) {
                    out.push(Action::AddonClearData(self.id.clone()));
                }
            });
        }
    }

    fn body(&mut self, ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
        let c = theme::c();
        let m = self.report.manifest.clone();
        let m = &m;
        let name = if m.name.is_empty() { self.id.as_str() } else { m.name.as_str() };
        match self.mode {
            Mode::Enable if self.known => {
                banner(ui, g::WARNING, amber(), &trf!("要啟用「{}」嗎？自訂插件不是由本程式提供的，啟用後它就能做下面列出的事。", name));
            }
            Mode::Enable => banner(ui, g::WARNING, c.error, tr!("這個插件還沒有檢查過，或檔案在你同意之後被改過。請重新看一次再決定要不要啟用。")),
            Mode::Info if !self.known => banner(ui, g::WARNING, amber(), tr!("這個插件還沒有檢查過，或檔案在你同意之後被改過，所以現在是關閉的。")),
            Mode::Install => {
                if let Some((old, version)) = &self.replaces {
                    let text = trf!("已經有同樣檔名的插件「{}」，新增後會取代它。", format!("{old} {version}").trim());
                    banner(ui, g::INFO, amber(), &text);
                }
                if self.edited {
                    let text = tr!("原本裝著的那一份被改過，和你同意時的內容不同。取代後，那些修改就不見了；要留著的話請先複製一份。");
                    banner(ui, g::WARNING, c.error, text);
                }
            }
            Mode::Info => {}
        }
        ui.add_space(4.0);
        ui.label(RichText::new(name).font(theme::bold(18.0)));
        let mut by = vec![];
        if !m.version.is_empty() {
            by.push(trf!("版本 {}", m.version));
        }
        by.push(if m.author.is_empty() { tr!("沒有註明作者").into() } else { trf!("作者 {}", m.author) });
        dim(ui, &by.join("　"));
        if self.mode == Mode::Info {
            self.options(ui, st, out);
        }

        heading(ui, tr!("作者說它的用途"));
        ui.label(if m.about.is_empty() { tr!("（沒有說明）") } else { m.about.as_str() });
        ui.label(RichText::new(tr!("這段是作者自己寫的，程式無法確認是不是真的。")).font(theme::small()).color(c.text_dim));

        heading(ui, tr!("程式碼實際會做的事"));
        // 讀不懂的程式碼本來就找不到用法，不必再說一次
        let whole = self.report.blocked.is_empty();
        let hidden: Vec<Perm> = Perm::ALL.into_iter().filter(|p| whole && m.perms.has(*p) && !self.report.uses.contains_key(p)).collect();
        if self.report.uses.is_empty() && hidden.is_empty() && whole {
            point(ui, g::CHECK, green(), tr!("只會計算文字和顯示訊息，不會讀取或更動任何檔案。"));
        }
        for (p, uses) in &self.report.uses {
            let danger = matches!(p, Perm::Run | Perm::Delete | Perm::Web | Perm::Overwrite | Perm::Network | Perm::Auto);
            point(ui, p.glyph(), if danger { amber() } else { c.text }, &trf!("{}：{}", p.name(), p.about()));
            let calls: Vec<String> = uses
                .iter()
                .map(|u| {
                    let mut lines = u.lines.clone();
                    lines.dedup();
                    let more = if lines.len() > 8 { "…" } else { "" };
                    trf!("{}（第 {} 行）", u.function, crate::i18n::list(lines.iter().take(8)) + more)
                })
                .collect();
            ui.horizontal_top(|ui| {
                ui.add_space(28.0);
                ui.add(egui::Label::new(RichText::new(calls.join("　")).font(theme::small()).color(c.text_dim)).wrap());
            });
        }

        // 檢查看不出來的用法也擋不住，所以宣告了就當作會用到
        for p in hidden {
            point(ui, p.glyph(), theme::c().error, &trf!("{}：{}", p.name(), p.about()));
            ui.horizontal_top(|ui| {
                ui.add_space(28.0);
                let why = tr!("作者要求了這項權限，但檢查時找不到用在哪裡，可能被藏起來了。");
                ui.add(egui::Label::new(RichText::new(why).font(theme::small()).color(c.error)).wrap());
            });
        }
        self.extras(ui, st);

        heading(ui, tr!("檢查結果"));
        if self.report.blocked.is_empty() {
            let (glyph, text, color) = risk_look(self.report.risk);
            point(ui, glyph, color, text);
        } else {
            let text = if self.mode == Mode::Install { tr!("沒有通過檢查，不能新增：") } else { tr!("沒有通過檢查，不能啟用：") };
            point(ui, g::WARNING, c.error, text);
            for b in &self.report.blocked {
                point(ui, "", c.error, &format!("• {}", plain(b)));
            }
        }
        if !self.report.blocked.is_empty() && !self.report.notes.is_empty() {
            point(ui, g::INFO, c.text_dim, tr!("其他要注意的事："));
        }
        for n in &self.report.notes {
            point(ui, "", c.text, &format!("• {}", plain(n)));
        }

        ui.add_space(8.0);
        let label = if self.show_code { tr!("隱藏原始碼") } else { tr!("查看原始碼") };
        if button(ui, label, false, true) {
            self.show_code = !self.show_code;
        }
        if self.show_code {
            self.code(ui);
        }
        ui.add_space(6.0);
        dim(ui, tr!("檢查只能找出看得到的行為，不能保證安全。只使用你信任的來源提供的插件。"));
    }

    fn code(&self, ui: &mut Ui) {
        let c = theme::c();
        let font = egui::FontId::monospace(12.0);
        Frame::NONE.fill(c.edit).stroke(Stroke::new(1.0, c.menu_line)).corner_radius(4.0).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(ui.available_width());
            let digits = self.lines.len().to_string().len();
            ScrollArea::both().id_salt("addon_code").max_height(260.0).auto_shrink([false, true]).show_rows(ui, 17.0, self.lines.len(), |ui, rows| {
                ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                for i in rows {
                    ui.horizontal(|ui| {
                        ui.set_height(17.0);
                        ui.label(RichText::new(format!("{:>digits$}", i + 1)).font(font.clone()).color(c.text_disabled));
                        ui.label(RichText::new(&self.lines[i]).font(font.clone()));
                    });
                }
            });
        });
    }

    fn foot(&mut self, ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
        if self.mode == Mode::Info {
            return self.info_foot(ui, st, out);
        }
        let ok = self.report.blocked.is_empty();
        let high = self.report.risk == Risk::High;
        if ok && high {
            check(ui, &mut self.trust, tr!("我看過上面的內容，也信任這個插件的來源"));
        }
        let (auto, net) = (self.asks_auto(), self.asks_net());
        if auto {
            check(ui, &mut self.allow_auto, tr!("我同意它不必我按就自動執行"));
        }
        if net {
            check(ui, &mut self.allow_net, tr!("我同意它讀取檔案，也連到上面列出的網域"));
        }
        let agreed = (!high || self.trust) && (!auto || self.allow_auto) && (!net || self.allow_net);
        let go = match self.mode {
            Mode::Enable => tr!("我了解風險，啟用"),
            _ if self.replaces.is_some() => tr!("取代"),
            _ => tr!("新增插件"),
        };
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, go, true, ok && agreed) {
                let enable = self.mode == Mode::Enable;
                let key = &self.report.manifest.hotkey;
                let hotkey = if enable && self.use_key && !key.is_empty() && st.addons.key_problem(key, &self.id).is_none() {
                    key.clone()
                } else {
                    String::new()
                };
                out.push(Action::CloseTool);
                out.push(Action::AddonAccept(Box::new(Consent { id: self.id.clone(), src: self.src.clone(), enable, hotkey, replaces: self.was.clone(), ..Consent::default() })));
            }
            if button(ui, tr!("取消"), false, true) {
                out.push(Action::CloseTool);
            }
            if self.mode == Mode::Install {
                dim(ui, tr!("新增後預設是關閉的"));
            }
        });
    }

    fn info_foot(&mut self, ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) {
        let Some(a) = st.addons.get(&self.id) else {
            out.push(Action::CloseTool);
            return;
        };
        ui.horizontal(|ui| {
            ui.set_min_height(32.0);
            if self.removing {
                ui.label(tr!("確定要移除這個插件嗎？"));
                if button(ui, tr!("移除"), true, true) {
                    out.push(Action::CloseTool);
                    out.push(Action::AddonRemove(self.id.clone()));
                }
                self.removing = !button(ui, tr!("取消"), false, true);
                return;
            }
            if button(ui, if a.on { tr!("停用") } else { tr!("啟用…") }, !a.on, true) {
                out.push(Action::AddonToggle(self.id.clone()));
            }
            if button(ui, tr!("執行"), a.on, a.on) {
                out.push(Action::CloseTool);
                out.push(Action::AddonRun(self.id.clone()));
            }
            self.removing = button(ui, tr!("移除"), false, true);
        });
    }
}

// ───────────── 執行前確認 ─────────────

struct Line {
    glyph: &'static str,
    /// 做什麼
    what: String,
    detail: String,
    risky: bool,
    /// 特別標出來的字：取代、刪除、可執行
    tag: &'static str,
    /// 有內容可以看：`plan.steps` 的第幾個
    content: Option<usize>,
}

/// 要寫入或複製的內容
fn content(s: &Step) -> Option<&[u8]> {
    match s {
        Step::WriteText(_, t) | Step::CopyText(t) => Some(t.as_bytes()),
        Step::WriteBytes(_, b) | Step::Replace(_, b) => Some(b),
        _ => None,
    }
}

/// 展開來看的內容。太長的行折成好幾列，一次只畫看得到的。
struct Opened {
    /// 第幾個動作
    step: usize,
    title: String,
    rows: Vec<String>,
}

impl Opened {
    const MOST: usize = 1 << 20;
    /// 一列的寬度，以英文字母為 1
    const WIDE: usize = 74;

    fn new(step: usize, s: &Step, title: &str) -> Option<Self> {
        let b = content(s)?;
        let title = title.to_owned();
        let Ok(text) = std::str::from_utf8(b) else {
            return Some(Opened { step, title, rows: vec![tr!("這不是文字，無法顯示內容。").into()] });
        };
        let mut end = text.len().min(Self::MOST);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let mut rows = vec![];
        for l in text[..end].lines() {
            let (mut row, mut wide) = (String::new(), 0);
            for ch in plain(&l.replace('\t', "    ")).chars() {
                // 中文字比較寬，不能只算字數，否則每列的結尾會跑到畫面外
                let w = if ch.is_ascii() { 1 } else { 2 };
                if wide + w > Self::WIDE {
                    // 折行的地方標出來，看得出是同一行
                    rows.push(std::mem::replace(&mut row, "↪ ".into()));
                    wide = 0;
                }
                row.push(ch);
                wide += w;
            }
            rows.push(row);
        }
        if end < text.len() {
            rows.push(trf!("⋯⋯只顯示前面 {}，全部有 {}", format_size(end as u64), format_size(text.len() as u64)));
        }
        Some(Opened { step, title, rows })
    }

    fn show(&self, ui: &mut Ui) {
        let c = theme::c();
        ui.label(RichText::new(&self.title).font(theme::small()).color(c.text_dim));
        Frame::NONE.fill(c.edit).stroke(Stroke::new(1.0, c.menu_line)).corner_radius(4.0).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(ui.available_width());
            ScrollArea::both().id_salt(("plan_content", self.step)).max_height(136.0).auto_shrink([false, true]).show_rows(ui, 17.0, self.rows.len(), |ui, r| {
                ui.style_mut().wrap_mode = Some(TextWrapMode::Extend);
                for l in &self.rows[r] {
                    ui.label(RichText::new(l).font(egui::FontId::monospace(12.0)));
                }
            });
        });
    }
}

pub struct Confirm {
    plan: Plan,
    name: String,
    /// 網址和程式：內容一定要完整顯示
    outside: Vec<Line>,
    files: Vec<Line>,
    opened: Option<Opened>,
    quick: bool,
    settle: Settle,
}

fn base(p: &Path) -> String {
    exact(&p.file_name().unwrap_or(p.as_os_str()).to_string_lossy())
}

fn describe(step: usize, s: &Step) -> Line {
    let full = |p: &Path| exact(&p.display().to_string());
    let to = |p: &Path| exact(&places::display_name(p));
    let size = |b: &[u8]| format_size(b.len() as u64);
    let (glyph, what, detail) = match s {
        Step::Rename(p, n) => (g::RENAME, trf!("把「{}」改名為「{}」", base(p), exact(n)), full(p)),
        Step::CopyTo(p, d) => (g::COPY, trf!("複製「{}」到「{}」", base(p), to(d)), full(d)),
        Step::MoveTo(p, d) => (g::CUT, trf!("移動「{}」到「{}」", base(p), to(d)), full(d)),
        Step::NewFolder(p) => (g::NEW_FOLDER, trf!("新增資料夾「{}」", base(p)), full(p)),
        Step::WriteText(p, t) => (g::FILE, trf!("新增文字檔「{}」（{} 個字元）", base(p), t.chars().count()), full(p)),
        Step::WriteBytes(p, b) => (g::FILE, trf!("新增檔案「{}」（{}）", base(p), size(b)), full(p)),
        Step::Replace(p, b) => (g::REFRESH, trf!("取代「{}」，新內容是 {}", base(p), size(b)), full(p)),
        Step::Recycle(p) => (g::DELETE, trf!("把「{}」丟到資源回收筒", base(p)), full(p)),
        Step::CopyText(t) => {
            let n = t.chars().count();
            let head = exact(&t.chars().take(80).collect::<String>());
            let head = if n > 80 { trf!("{}⋯⋯（還有 {} 個字元，按一下看全部）", head, n - 80) } else { head };
            (g::PASTE, trf!("把 {} 個字元放進剪貼簿", n), head)
        }
        Step::OpenUrl(u) => (g::GLOBE, tr!("用瀏覽器開啟網址").into(), exact(u)),
        Step::Open(p) => (g::OPEN, trf!("開啟「{}」", base(p)), full(p)),
        Step::Run(p, a) => {
            // 一行一個，參數裡的引號就沒辦法假裝成兩個參數
            let one = |(i, a): (usize, &String)| {
                trf!("參數 {}：{}", i + 1, if a.is_empty() { tr!("（空白）").into() } else { exact(a) })
            };
            let args: Vec<String> = a.iter().enumerate().map(one).collect();
            let args = if args.is_empty() { tr!("沒有參數").into() } else { args.join("\n") };
            (g::TERMINAL, trf!("執行程式「{}」", exact(p)), args)
        }
    };
    let tag = match s {
        Step::Replace(..) => tr!("取代"),
        Step::Recycle(_) => tr!("刪除"),
        s if s.risky() && s.on_files() => tr!("可執行"),
        _ => "",
    };
    Line { glyph, what, detail, risky: s.risky(), tag, content: content(s).map(|_| step) }
}

/// 比 Windows 的命令列上限還長；畫面放不下，也不可能是正常的用法
const MAX_DETAIL: usize = 40_000;

impl Confirm {
    pub fn new(plan: Plan, st: &AppState) -> Self {
        let name = name_of(st, &plan.id);
        let far = |s: &Step| matches!(s, Step::OpenUrl(_) | Step::Open(_) | Step::Run(..));
        let lines = |want: bool| plan.steps.iter().enumerate().filter(move |s| far(s.1) == want).map(|(i, s)| describe(i, s));
        let outside = lines(true).collect();
        let mut files: Vec<Line> = lines(false).collect();
        // 會刪除或產生可執行檔的排前面，不會被埋在幾百行改名裡
        files.sort_by_key(|l| !l.risky);
        // 可執行檔的內容直接攤開
        let first = files.iter().find(|l| l.risky && l.content.is_some() && l.tag == tr!("可執行"));
        let opened = first.and_then(|l| Opened::new(l.content?, &plan.steps[l.content?], &l.what));
        Confirm { plan, name, outside, files, opened, quick: false, settle: Settle::default() }
    }

    pub fn show(&mut self, ctx: &Context, _st: &mut AppState, out: &mut Vec<Action>) {
        const ROW: f32 = 42.0;
        let many = self.outside.len() > MAX_OUTSIDE;
        let long = self.outside.iter().any(|l| l.what.len() + l.detail.len() > MAX_DETAIL);
        let risky = self.outside.iter().chain(&self.files).any(|l| l.risky);
        let ready = self.settle.ready(ctx);
        card(ctx, g::PUZZLE, tr!("插件要做這些事"), vec2(620.0, 0.0), out, |ui, out| {
            let c = theme::c();
            ui.label(trf!("「{}」要做下面 {} 件事，確認之後才會開始。", self.name, self.plan.steps.len()));
            if risky {
                let count = |f: fn(&Step) -> bool| self.plan.steps.iter().filter(|s| f(s)).count();
                let deletes = count(|s| matches!(s, Step::Recycle(_)));
                let replaces = count(|s| matches!(s, Step::Replace(..)));
                let mut text = vec![];
                if replaces > 0 {
                    text.push(trf!("有 {} 個現有的檔案會被取代，舊的會放進資源回收筒。", replaces));
                }
                if deletes > 0 {
                    text.push(trf!("其中會刪除 {} 個項目。請仔細看過再繼續。", deletes));
                }
                if text.is_empty() {
                    text.push(tr!("有些動作要特別留意。請仔細看過再繼續。").into());
                }
                banner(ui, g::WARNING, amber(), &text.join("\n"));
            }
            let mut toggle = None;
            let room = ui.ctx().content_rect().height() - if self.opened.is_some() { 510.0 } else { 330.0 };
            if !self.outside.is_empty() {
                ScrollArea::vertical().id_salt("plan_outside").max_height((room * 0.5).clamp(90.0, 240.0)).auto_shrink([false, true]).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 10.0);
                    for l in self.outside.iter().take(if long { 0 } else { MAX_OUTSIDE }) {
                        point(ui, l.glyph, amber(), &l.what);
                        ui.horizontal_top(|ui| {
                            ui.add_space(28.0);
                            ui.add(egui::Label::new(RichText::new(&l.detail).font(egui::FontId::monospace(12.0))).wrap());
                        });
                        ui.add_space(4.0);
                    }
                });
            }
            if !self.files.is_empty() {
                let h = if self.outside.is_empty() { room } else { room * 0.5 }.clamp(ROW * 2.0, 380.0);
                ScrollArea::vertical().id_salt("plan_files").max_height(h).auto_shrink([false, true]).show_rows(ui, ROW, self.files.len(), |ui, rows| {
                    for l in &self.files[rows] {
                        let sense = if l.content.is_some() { Sense::click() } else { Sense::hover() };
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, ROW), sense);
                        let open = l.content.is_some() && self.opened.as_ref().map(|o| o.step) == l.content;
                        if open || resp.hovered() && l.content.is_some() {
                            ui.painter().rect_filled(r, 4.0, theme::overlay(if open { 20 } else { 10 }));
                        }
                        let color = if l.risky { amber() } else { c.text };
                        let mut right = r.right() - 6.0;
                        if l.content.is_some() {
                            let glyph = if open { g::CHEVRON_UP } else { g::CHEVRON_DOWN };
                            ui.painter().text(pos2(right - 8.0, r.center().y), Align2::CENTER_CENTER, glyph, theme::glyph(9.0), c.text_dim);
                            right -= 24.0;
                        }
                        if !l.tag.is_empty() {
                            right = tag(ui, right, r.center().y, l.tag) - 8.0;
                        }
                        if resp.clicked() {
                            toggle = l.content.map(|i| (i, l.what.clone()));
                        }
                        let at = |dy: f32| Rect::from_min_max(pos2(r.left() + 34.0, r.center().y + dy - 9.0), pos2(right, r.center().y + dy + 9.0));
                        ui.painter().text(pos2(r.left() + 14.0, r.center().y), Align2::CENTER_CENTER, l.glyph, theme::glyph(15.0), color);
                        text_clipped(ui, at(-9.0), Align2::LEFT_CENTER, &l.what, theme::body(), color);
                        text_clipped(ui, at(9.0), Align2::LEFT_CENTER, &l.detail, theme::small(), c.text_dim);
                        resp.on_hover_ui(|ui| {
                            ui.set_max_width(520.0);
                            ui.label(format!("{}\n{}", l.what, l.detail));
                            if l.content.is_some() {
                                dim(ui, tr!("按一下看內容"));
                            }
                        });
                    }
                });
            }
            if let Some((i, title)) = toggle {
                let same = self.opened.as_ref().is_some_and(|o| o.step == i);
                self.opened = if same { None } else { Opened::new(i, &self.plan.steps[i], &title) };
            }
            if let Some(o) = &self.opened {
                o.show(ui);
            }
            ui.add_space(4.0);
            if long {
                point(ui, g::WARNING, c.error, tr!("網址或參數太長，沒辦法完整顯示給你看，所以不能執行。"));
            } else if many {
                point(ui, g::WARNING, c.error, &trf!("一次最多開啟 {} 個網址或程式，這次有 {} 個，所以不能執行。", MAX_OUTSIDE, self.outside.len()));
            } else if !risky {
                check(ui, &mut self.quick, tr!("以後只做可以復原的更動時，不用再問"));
            } else {
                dim(ui, if self.outside.is_empty() { tr!("檔案的更動可以用 Ctrl+Z 復原。") } else { tr!("開啟網址和執行程式沒有辦法復原。") });
            }
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, tr!("執行"), true, !many && !long && ready) {
                        out.push(Action::CloseTool);
                        if self.quick && !risky {
                            out.push(Action::AddonSet(self.plan.id.clone(), Opt::Quick, true));
                        }
                        out.push(Action::AddonDo(Box::new(std::mem::take(&mut self.plan))));
                    }
                    if button(ui, tr!("取消"), false, true) {
                        out.push(Action::CloseTool);
                    }
                });
            });
        });
    }
}

// ───────────── 插件的元件 ─────────────

enum Did {
    /// 按了按鈕或清單：(函式, 值)
    Press(String, Value),
    /// 要替這一格選資料夾
    Pick(String),
    /// 在輸入框按了 Enter
    Enter,
}

/// 下一個畫到的輸入框要取得焦點
fn focus_next() -> Id {
    Id::unique("addon_focus_next")
}

/// 由主程式畫插件描述的元件；腳本決定不了位置和大小，所以蓋不到別的地方。
fn draw(ui: &mut Ui, scope: Id, list: &[Widget], values: &mut Values, event: &mut Option<Did>) {
    for (i, w) in list.iter().enumerate() {
        let id = scope.with(i);
        match w {
            Widget::Row(v) => {
                ui.horizontal_wrapped(|ui| {
                    ui.set_min_height(32.0);
                    draw(ui, id, v, values, event);
                });
            }
            w => one(ui, id, w, values, event),
        }
    }
}

fn value_text(v: &Values, id: &str) -> String {
    v.get(id).map(Value::text).unwrap_or_default()
}

fn one(ui: &mut Ui, id: Id, w: &Widget, values: &mut Values, event: &mut Option<Did>) {
    let c = theme::c();
    // 橫排裡的輸入框不能佔滿整列
    let inline = ui.layout().main_dir().is_horizontal();
    let wide = if inline { 160.0 } else { ui.available_width() };
    let title = |ui: &mut Ui, s: &str| {
        if !s.is_empty() {
            ui.add(egui::Label::new(s).wrap());
        }
    };
    match w {
        Widget::Heading(s) => heading(ui, &plain(s)),
        Widget::Label(s) => _ = ui.add(egui::Label::new(s.as_str()).wrap().selectable(true)),
        Widget::Line => _ = ui.separator(),
        Widget::Progress { value, label } => {
            title(ui, label);
            let (r, _) = ui.allocate_exact_size(vec2(wide, 6.0), Sense::hover());
            ui.painter().rect_filled(r, 3.0, c.pill);
            ui.painter().rect_filled(r.with_max_x(r.left() + r.width() * value.clamp(0.0, 1.0)), 3.0, c.accent);
        }
        Widget::Button { label, function, value, primary } => {
            if button(ui, &plain(label), *primary, !function.is_empty()) {
                *event = Some(Did::Press(function.clone(), value.clone()));
            }
        }
        Widget::Input { id: key, label, .. } => {
            title(ui, label);
            let mut s = value_text(values, key);
            let resp = field(ui, &format!("{id:?}"), &mut s, wide, 32.0, "");
            if ui.data_mut(|d| d.remove_temp::<bool>(focus_next())).is_some() {
                resp.request_focus();
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                *event = Some(Did::Enter);
            }
            if resp.changed() {
                values.insert(key.clone(), Value::Text(s));
            }
        }
        Widget::Number { id: key, label, value, min, max } => {
            title(ui, label);
            let mut n = match values.get(key) {
                Some(Value::Float(n)) => *n,
                Some(Value::Int(n)) => *n as f64,
                _ => *value,
            };
            let speed = ((max - min) / 300.0).clamp(0.01, 1.0);
            ui.scope(|ui| {
                boxed(ui);
                let d = DragValue::new(&mut n).range(*min..=*max).speed(speed).max_decimals(3);
                // 整數不要顯示成 1.0
                let d = d.custom_formatter(|n, _| ((n * 1000.0).round() / 1000.0).to_string());
                if ui.add_sized(vec2(120.0, 30.0), d).changed() {
                    values.insert(key.clone(), Value::Float(n));
                }
            });
        }
        Widget::Check { id: key, label, value } => {
            let old = if let Some(Value::Bool(b)) = values.get(key) { *b } else { *value };
            let mut on = old;
            check(ui, &mut on, &plain(label));
            if on != old {
                values.insert(key.clone(), Value::Bool(on));
            }
        }
        Widget::Choice { id: key, label, options, .. } => {
            title(ui, label);
            let now = value_text(values, key);
            ui.scope(|ui| {
                boxed(ui);
                ui.spacing_mut().interact_size.y = 32.0;
                ComboBox::from_id_salt(id).selected_text(&now).width(wide.min(300.0)).height(280.0).truncate().show_ui(ui, |ui| {
                    ui.spacing_mut().interact_size.y = 28.0;
                    for o in options {
                        if ui.selectable_label(*o == now, o).clicked() {
                            values.insert(key.clone(), Value::Text(o.clone()));
                        }
                    }
                });
            });
        }
        Widget::Folder { id: key, label, .. } => {
            title(ui, label);
            let now = value_text(values, key);
            let w = (wide - text_width(ui, tr!("選擇…")) - 36.0).max(60.0);
            let mut show = |ui: &mut Ui| {
                let (r, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::hover());
                ui.painter().rect_filled(r, 4.0, c.edit);
                ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, c.menu_line), StrokeKind::Inside);
                let (text, color) = if now.is_empty() { (tr!("尚未選擇"), c.text_dim) } else { (now.as_str(), c.text) };
                text_clipped(ui, r.shrink2(vec2(10.0, 0.0)), Align2::LEFT_CENTER, text, theme::body(), color);
                if !now.is_empty() {
                    resp.on_hover_text(&now);
                }
                if button(ui, tr!("選擇…"), false, true) {
                    *event = Some(Did::Pick(key.clone()));
                }
            };
            if inline { show(ui) } else { _ = ui.horizontal(show) }
        }
        Widget::List { items, function } => {
            const H: f32 = 30.0;
            let live = !function.is_empty();
            rows(ui, id, H, items.len(), |ui, i| {
                let (label, value) = &items[i];
                let r = if live {
                    let (r, resp) = row(ui, H, false);
                    if resp.clicked() {
                        *event = Some(Did::Press(function.clone(), value.clone()));
                    }
                    r
                } else {
                    ui.allocate_exact_size(vec2(ui.available_width(), H), Sense::hover()).0
                };
                text_clipped(ui, r.shrink2(vec2(8.0, 0.0)), Align2::LEFT_CENTER, &plain(label), theme::body(), c.text);
            });
        }
        Widget::Table { columns, rows: data, function } => {
            const H: f32 = 28.0;
            let n = columns.len().max(data.iter().map(Vec::len).max().unwrap_or(0)).max(1);
            let cells = |ui: &Ui, r: Rect, v: &[String], head: bool| {
                let w = r.width() / n as f32;
                for (i, s) in v.iter().enumerate() {
                    let r = Rect::from_min_size(pos2(r.left() + w * i as f32, r.top()), vec2(w, r.height())).shrink2(vec2(6.0, 0.0));
                    let font = if head { theme::bold(12.0) } else { theme::body() };
                    text_clipped(ui, r, Align2::LEFT_CENTER, &plain(s), font, c.text);
                }
            };
            let (r, _) = ui.allocate_exact_size(vec2(wide - 10.0, H), Sense::hover());
            cells(ui, r, columns, true);
            ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0, c.menu_line));
            rows(ui, id, H, data.len(), |ui, i| {
                let r = if function.is_empty() {
                    ui.allocate_exact_size(vec2(ui.available_width(), H), Sense::hover()).0
                } else {
                    let (r, resp) = row(ui, H, false);
                    if resp.clicked() {
                        *event = Some(Did::Press(function.clone(), Value::Int(i as i64)));
                    }
                    r
                };
                cells(ui, r, &data[i], false);
            });
        }
        Widget::Picture { image } => picture(ui, id, image, wide),
        Widget::Row(_) => {}
    }
}

/// 只畫看得到的列，項目再多也不會變慢
fn rows(ui: &mut Ui, id: Id, h: f32, n: usize, mut each: impl FnMut(&mut Ui, usize)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.set_max_width(ui.available_width().max(80.0));
        ScrollArea::vertical().id_salt(id).max_height(300.0).auto_shrink([false, true]).show_rows(ui, h, n, |ui, r| {
            ui.set_width(ui.available_width() - 10.0);
            for i in r {
                each(ui, i);
            }
        });
    });
}

/// 數字與下拉選單的底色
fn boxed(ui: &mut Ui) {
    let c = theme::c();
    let v = &mut ui.visuals_mut().widgets;
    for (w, fill) in [(&mut v.inactive, c.pill), (&mut v.hovered, c.pill_hover), (&mut v.active, c.pill_hover), (&mut v.open, c.pill_hover)] {
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.bg_stroke = Stroke::new(1.0, c.menu_line);
    }
}

fn picture(ui: &mut Ui, id: Id, image: &Arc<ColorImage>, wide: f32) {
    let [w, h] = image.resolution();
    let most = ui.input(|i| i.max_texture_side);
    if w == 0 || h == 0 || w > most || h > most {
        dim(ui, tr!("圖片太大，無法顯示"));
        return;
    }
    type Kept = (Arc<ColorImage>, TextureHandle);
    let id = id.with("picture");
    // 同一格換了圖片時，舊的材質跟著放掉
    let kept = ui.data(|d| d.get_temp::<Kept>(id)).filter(|k| Arc::ptr_eq(&k.0, image));
    let (_, tex) = kept.unwrap_or_else(|| {
        let k = (image.clone(), ui.ctx().load_texture("addon_picture", image.clone(), TextureOptions::LINEAR));
        ui.data_mut(|d| d.insert_temp(id, k.clone()));
        k
    });
    let scale = (wide / w as f32).min(360.0 / h as f32).min(1.0);
    ui.image((tex.id(), vec2(w as f32, h as f32) * scale));
}

/// 按一下再按組合鍵來設定；內容變了就回傳 true。
fn key_box(ui: &mut Ui, key: &mut String) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(170.0, 32.0), Sense::click());
    let c = theme::c();
    if resp.clicked() {
        resp.request_focus();
    }
    let on = resp.has_focus();
    ui.painter().rect_filled(r, 4.0, c.edit);
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, if on { c.accent } else { c.menu_line }), StrokeKind::Inside);
    let (text, color) = match (on, key.is_empty()) {
        (true, _) => (tr!("請按下組合鍵…"), c.text_dim),
        (_, true) => (tr!("按這裡設定"), c.text_dim),
        _ => (key.as_str(), c.text),
    };
    text_clipped(ui, r.shrink2(vec2(10.0, 0.0)), Align2::LEFT_CENTER, text, theme::body(), color);
    if !on {
        return false;
    }
    // 不讓 Tab 和方向鍵把焦點移走
    let keep = egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
    ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, keep));
    let mut pressed = None;
    ui.input_mut(|i| {
        i.events.retain(|e| {
            if let Event::Key { key, pressed: true, modifiers: m, .. } = e {
                pressed = Some(Hotkey { ctrl: m.ctrl || m.command, shift: m.shift, alt: m.alt, key: *key });
                return false;
            }
            true
        })
    });
    let Some(k) = pressed else { return false };
    if k.key != Key::Escape {
        *key = k.text();
    }
    resp.surrender_focus();
    k.key != Key::Escape
}

// ───────────── 插件的提問 ─────────────

pub struct Ask {
    name: String,
    fresh: bool,
    /// 回答時整個交出去
    q: Option<Question>,
}

impl Ask {
    pub fn new(q: Question, st: &AppState) -> Self {
        Ask { name: name_of(st, &q.id), fresh: true, q: Some(q) }
    }

    pub fn show(&mut self, ctx: &Context, st: &mut AppState, out: &mut Vec<Action>) {
        let Some(q) = &mut self.q else {
            out.push(Action::CloseTool);
            return;
        };
        while let Some((key, p)) = st.host.take_pick() {
            q.grant(key, p);
        }
        let title = trf!("插件「{}」想問你", self.name);
        let (mut event, mut done) = (None, false);
        if std::mem::take(&mut self.fresh) {
            ctx.data_mut(|d| d.insert_temp(focus_next(), true));
        }
        card(ctx, g::PUZZLE, &title, vec2(480.0, 0.0), out, |ui, out| {
            if !q.title.is_empty() {
                ui.add(egui::Label::new(RichText::new(plain(&q.title)).font(theme::bold(14.0))).wrap());
            }
            let h = (ui.ctx().content_rect().height() - 260.0).clamp(80.0, 460.0);
            ScrollArea::vertical().id_salt("addon_ask").max_height(h).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_width(ui.available_width() - 10.0);
                draw(ui, Id::unique("addon_ask"), &q.fields, &mut q.values, &mut event);
            });
            ui.add_space(6.0);
            point(ui, g::SHIELD, theme::c().text_dim, tr!("插件看得到你填的內容，請不要輸入密碼。"));
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    done = button(ui, tr!("確定"), true, true);
                    if button(ui, tr!("取消"), false, true) {
                        out.push(Action::CloseTool);
                    }
                });
            });
        });
        // 沒有輸入框時別留給之後的面板
        ctx.data_mut(|d| d.remove_temp::<bool>(focus_next()));
        match event {
            Some(Did::Pick(key)) => out.push(st.host.pick(Target::Ask(key))),
            Some(Did::Enter) => done = true,
            _ => {}
        }
        if done && let Some(q) = self.q.take() {
            q.answer();
            out.push(Action::CloseTool);
        }
    }
}

// ───────────── 連網前確認 ─────────────

/// 能讀檔案又能連網的插件，執行前先問
pub struct Gate {
    start: Option<Box<Start>>,
    id: String,
    name: String,
    hosts: Vec<String>,
    always: bool,
    settle: Settle,
}

impl Gate {
    pub fn new(s: Start, st: &AppState) -> Self {
        let id = s.id.clone();
        let hosts = st.addons.get(&id).map(|a| a.manifest.hosts.clone()).unwrap_or_default();
        Gate { name: name_of(st, &id), start: Some(Box::new(s)), id, hosts, always: false, settle: Settle::default() }
    }

    pub fn show(&mut self, ctx: &Context, _st: &mut AppState, out: &mut Vec<Action>) {
        let ready = self.settle.ready(ctx);
        card(ctx, g::PUZZLE, tr!("插件要連上網路"), vec2(520.0, 0.0), out, |ui, out| {
            let text = trf!("「{}」能讀取檔案，又能連上網路，所以有機會把檔案內容傳出去。要讓它執行嗎？", self.name);
            banner(ui, g::WARNING, amber(), &text);
            heading(ui, tr!("只能連到這些網域"));
            for h in &self.hosts {
                point(ui, g::GLOBE, amber(), &plain(h));
            }
            ui.add_space(4.0);
            check(ui, &mut self.always, tr!("這個插件以後不用再問"));
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, tr!("執行"), true, ready)
                        && let Some(s) = self.start.take()
                    {
                        out.push(Action::CloseTool);
                        if self.always {
                            out.push(Action::AddonSet(self.id.clone(), Opt::Net, true));
                        }
                        out.push(Action::AddonStart(s));
                    }
                    if button(ui, tr!("取消"), false, true) {
                        out.push(Action::CloseTool);
                    }
                });
            });
        });
    }
}

// ───────────── 面板與小視窗 ─────────────

/// 面板標題列上按了什麼
#[derive(PartialEq)]
enum Head {
    Close,
    /// 在「固定在右邊」和「小視窗」之間切換
    Move,
    /// 正在把固定的面板往外拖；滑鼠離標題列左上角多遠
    Pull(Vec2),
}

/// 固定由主程式畫的標題：拼圖、插件名稱、執行中、拉出來或放回去、關閉。
/// `docked`：固定在右邊的面板是 `Some(true)`，拉出來的是 `Some(false)`，本來就是小視窗的是 `None`。
fn head(ui: &mut Ui, name: &str, busy: bool, key: &str, docked: Option<bool>) -> Option<Head> {
    let c = theme::c();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let mut did = None;
    // 小視窗整個都能拖，由 `windows` 處理；固定的面板要自己接。按鈕在後面才放，才按得到。
    if docked == Some(true) {
        let title = ui.interact(r, Id::unique("addon_title").with(key), Sense::drag());
        if title.dragged()
            && title.total_drag_delta().is_some_and(|d| d.length() > 6.0)
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
        {
            did = Some(Head::Pull(from - r.min));
        }
    }
    let cy = r.center().y;
    ui.painter().text(pos2(r.left() + 8.0, cy), Align2::CENTER_CENTER, g::PUZZLE, theme::glyph(14.0), c.accent);
    let x = Rect::from_center_size(pos2(r.right() - 13.0, cy), vec2(26.0, 26.0));
    let mut right = x.left() - 4.0;
    if let Some(docked) = docked {
        let b = x.translate(vec2(-28.0, 0.0));
        let (glyph, tip) = if docked { (g::NEW_WINDOW, tr!("變成可以拖動的小視窗")) } else { (g::PIN, tr!("固定在右邊")) };
        if icon_button(ui, b, &format!("{key}/move"), glyph, 12.0, true).on_hover_text(tip).clicked() {
            did = Some(Head::Move);
        }
        right = b.left() - 4.0;
    }
    if busy {
        let at = Rect::from_center_size(pos2(right - 10.0, cy), vec2(14.0, 14.0));
        ui.put(at, egui::Spinner::new().size(14.0).color(c.accent));
        right -= 24.0;
    }
    let text = trf!("插件：{}", name);
    text_clipped(ui, Rect::from_min_max(pos2(r.left() + 22.0, r.top()), pos2(right, r.bottom())), Align2::LEFT_CENTER, &text, theme::bold(12.0), c.text);
    if icon_button(ui, x, key, g::CLOSE, 9.0, true).on_hover_text(tr!("關閉")).clicked() {
        did = Some(Head::Close);
    }
    did
}

/// 固定在右邊的面板；使用者拉出來的不算。
fn docked(st: &AppState, i: usize) -> bool {
    let p = &st.host.panels[i];
    p.view.place == Place::Side && !st.host.floating.contains(&p.id)
}

/// 小視窗四周的留白
const PAD: f32 = 12.0;

/// 畫一個面板的內容，把按下的東西變成動作。
fn panel(ui: &mut Ui, st: &mut AppState, i: usize, out: &mut Vec<Action>) {
    let (id, place) = (st.host.panels[i].id.clone(), st.host.panels[i].view.place);
    let fixed = docked(st, i);
    let key = format!("panel/{id}/{place:?}/{fixed}");
    match head(ui, &name_of(st, &id), st.host.busy(&id), &key, (place == Place::Side).then_some(fixed)) {
        Some(Head::Close) => out.push(Action::AddonClosePanel(id.clone(), place)),
        Some(Head::Move) if fixed => _ = st.host.floating.insert(id.clone()),
        Some(Head::Move) => _ = st.host.floating.remove(&id),
        Some(Head::Pull(at)) => {
            st.host.floating.insert(id.clone());
            st.host.pulling = Some((id.clone(), at + Vec2::splat(PAD)));
        }
        None => {}
    }
    let mut event = None;
    let p = &mut st.host.panels[i];
    // 小視窗不能為了內容撐出檔案區
    let least = if fixed { 120.0 } else { 0.0 };
    let scroll = ScrollArea::vertical().id_salt(&key).auto_shrink([false, !fixed]).min_scrolled_height(least);
    scroll.max_height(ui.available_height().max(least)).show(ui, |ui| {
        ui.set_width(ui.available_width() - 10.0);
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        if !p.view.title.is_empty() {
            ui.add(egui::Label::new(RichText::new(plain(&p.view.title)).font(theme::bold(16.0))).wrap());
        }
        draw(ui, Id::unique(&key), &p.view.widgets, &mut p.values, &mut event);
        ui.add_space(8.0);
    });
    match event {
        Some(Did::Press(function, value)) => out.push(Action::AddonWidget(id, place, function, value)),
        Some(Did::Pick(field)) => out.push(st.host.pick(Target::Panel(id, place, field))),
        Some(Did::Enter) | None => {}
    }
}

/// 內容區右邊的面板；好幾個插件都有時用分頁切換。
pub fn side(ui: &mut Ui, st: &mut AppState, out: &mut Vec<Action>) {
    let all: Vec<usize> = (0..st.host.panels.len()).filter(|i| docked(st, *i)).collect();
    let Some(first) = all.first() else { return };
    let tab = Id::unique("addon_side_tab");
    let now: Option<String> = ui.data(|d| d.get_temp(tab));
    let at = all.iter().find(|i| Some(&st.host.panels[**i].id) == now.as_ref()).unwrap_or(first);
    let max = (ui.available_width() - 220.0).clamp(200.0, 700.0);
    egui::Panel::right("addon_side")
        .default_size(300.0_f32.min(max))
        .size_range(200.0..=max)
        .resizable(true)
        .frame(Frame::NONE.fill(theme::c().bg).inner_margin(Margin { left: 12, right: 6, top: 8, bottom: 8 }))
        .show(ui, |ui| {
            if all.len() > 1 {
                ui.horizontal_wrapped(|ui| {
                    for i in &all {
                        let id = st.host.panels[*i].id.clone();
                        if ui.selectable_label(i == at, name_of(st, &id)).clicked() {
                            ui.data_mut(|d| d.insert_temp(tab, id));
                        }
                    }
                });
            }
            panel(ui, st, *at, out);
        });
}

/// 可以拖動的小視窗，只能留在檔案區 `files` 裡；永遠在確認視窗下面。
pub fn windows(ctx: &Context, files: Rect, st: &mut AppState, out: &mut Vec<Action>) {
    let free = st.tool.is_none();
    if !ctx.input(|i| i.pointer.primary_down()) {
        st.host.pulling = None;
    }
    for i in 0..st.host.panels.len() {
        if docked(st, i) {
            continue;
        }
        let p = &st.host.panels[i];
        let id = Id::unique("addon_window").with((&p.id, format!("{:?}", p.view.place)));
        let pull = st.host.pulling.as_ref().filter(|x| x.0 == p.id && p.view.place == Place::Side).map(|x| x.1);
        window(ctx, id, files, i, pull).interactable(free).show(ctx, |ui| {
            if !free {
                ui.disable();
            }
            panel(ui, st, i, out);
        });
    }
}

/// 第 `nth` 個小視窗。`pull`：剛從右邊拉出來還沒放開，要跟著滑鼠走；值是滑鼠離左上角多遠。
fn window(ctx: &Context, id: Id, files: Rect, nth: usize, pull: Option<Vec2>) -> egui::Window<'static> {
    let area = files.shrink(4.0);
    let step = 24.0 * nth as f32;
    let w = egui::Window::new("")
        .id(id)
        .title_bar(false)
        .resizable(true)
        .order(Order::Middle)
        .constrain_to(area)
        .default_pos(area.center_top() + vec2(step - 180.0, step + 48.0))
        .default_size(vec2(360.0, 320.0))
        .min_size(vec2(220.0, 150.0).min(area.size()))
        .max_size(area.size())
        .frame(super::tools::frame(ctx).inner_margin(Margin::same(PAD as i8)));
    match pull.zip(ctx.input(|i| i.pointer.latest_pos())) {
        Some((at, mouse)) => {
            let width = ctx.memory(|m| m.area_rect(id)).map_or(360.0, |r| r.width());
            w.current_pos(mouse - vec2(at.x.min(width - 80.0), at.y))
        }
        None => w,
    }
}

/// 拼圖選單最上面：自動執行後等使用者決定的事。
pub(super) fn pending(ui: &mut Ui, st: &AppState, out: &mut Vec<Action>) -> bool {
    let c = theme::c();
    let mut close = false;
    for Pending { serial, id, what } in &st.host.pending {
        let text = match what {
            Waiting::Plan(p) => trf!("想做 {} 件事，等你確認", p.steps.len()),
            Waiting::Start(_) => tr!("想連上網路，等你確認").to_owned(),
        };
        let (r, resp) = row(ui, 46.0, true);
        let cy = r.center().y;
        ui.painter().text(pos2(r.left() + 22.0, cy), Align2::CENTER_CENTER, g::CLOCK, theme::glyph(16.0), amber());
        let x = Rect::from_center_size(pos2(r.right() - 22.0, cy), vec2(28.0, 28.0));
        let line = |dy: f32| Rect::from_min_max(pos2(r.left() + 46.0, cy + dy - 9.0), pos2(x.left() - 6.0, cy + dy + 9.0));
        text_clipped(ui, line(-9.0), Align2::LEFT_CENTER, &name_of(st, id), theme::bold(12.0), c.text);
        text_clipped(ui, line(9.0), Align2::LEFT_CENTER, &text, theme::small(), c.text_dim);
        if icon_button(ui, x, &format!("pending/{serial}"), g::CLOSE, 9.0, true).on_hover_text(tr!("不要執行")).clicked() {
            out.push(Action::AddonPending(*serial, false));
        } else if resp.clicked() {
            out.push(Action::AddonPending(*serial, true));
            close = true;
        }
    }
    close
}

// ───────────── 訊息 ─────────────

/// 訊息最多顯示幾個字
const MAX_MESSAGE: usize = 200_000;

/// 插件顯示的較長內容。先切成一行一行，只排版看得見的部分：整份一起排版會卡住畫面。
pub struct Message {
    title: String,
    text: String,
    rows: Vec<String>,
    /// 切行時的寬度與縮放
    fit: (f32, f32),
}

impl Message {
    pub fn new(title: String, text: String) -> Self {
        let mut shown: String = text.chars().take(MAX_MESSAGE).collect();
        let cut = shown.len() < text.len();
        shown = shown.lines().map(plain).collect::<Vec<_>>().join("\n");
        if cut {
            shown += "\n";
            shown += tr!("（內容太長，後面的沒有顯示）");
        }
        Message { title: plain(&title), text: shown, rows: vec![], fit: (0.0, 0.0) }
    }

    pub fn show(&mut self, ctx: &Context, _st: &mut AppState, out: &mut Vec<Action>) {
        let title = trf!("來自插件「{}」的訊息", self.title);
        card(ctx, g::PUZZLE, &title, vec2(560.0, 0.0), out, |ui, out| {
            let h = (ui.ctx().content_rect().height() - 260.0).clamp(80.0, 420.0);
            let font = theme::body();
            let fit = (ui.available_width() - 14.0, ui.ctx().pixels_per_point());
            if fit != self.fit {
                self.fit = fit;
                self.rows = ui.fonts_mut(|f| wrap(&self.text, fit.0, |c| f.glyph_width(&font, c)));
            }
            let row = ui.fonts_mut(|f| f.row_height(&font)).ceil() + 3.0;
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::vertical().id_salt("addon_message").max_height(h).auto_shrink([false, true]).show_rows(ui, row, self.rows.len(), |ui, r| {
                for t in &self.rows[r] {
                    let text = egui::RichText::new(t).font(font.clone());
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), row), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_height(row);
                        ui.add(egui::Label::new(text).extend().selectable(true));
                    });
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if button(ui, tr!("關閉"), true, true) {
                        out.push(Action::CloseTool);
                    }
                    if button(ui, tr!("複製"), false, true) {
                        out.push(Action::CopyText(self.text.clone()));
                    }
                });
            });
        });
    }
}

/// 依寬度切成一行一行；英文盡量在空白處換行。
fn wrap(text: &str, width: f32, mut measure: impl FnMut(char) -> f32) -> Vec<String> {
    let mut rows = vec![];
    for line in text.split('\n') {
        // 目前這行的開頭、最後一個可以斷開的地方，和到那裡為止的寬度
        let (mut start, mut gap, mut used, mut at_gap) = (0, 0, 0.0, 0.0);
        for (i, c) in line.char_indices() {
            let w = measure(c);
            while used + w > width && i > start {
                let cut = if gap > start { gap } else { i };
                used = if gap > start { used - at_gap } else { 0.0 };
                rows.push(line[start..cut].to_owned());
                start = cut;
            }
            used += w;
            if c == ' ' || !c.is_ascii() {
                (gap, at_gap) = (i + c.len_utf8(), used);
            }
        }
        rows.push(line[start..].to_owned());
    }
    rows
}

/// 選單裡小小的狀態標籤，回傳左緣
pub(super) fn tag(ui: &Ui, right: f32, y: f32, text: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), theme::small(), amber());
    let r = Rect::from_min_max(pos2(right - galley.size().x - 12.0, y - 9.0), pos2(right, y + 9.0));
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, amber().gamma_multiply(0.6)), StrokeKind::Inside);
    ui.painter().galley(pos2(r.left() + 6.0, y - galley.size().y / 2.0), galley, amber());
    r.left()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Call;

    #[test]
    fn long_text_is_cut_into_rows() {
        let w = |s: &str, n: f32| wrap(s, n, |c| if c.is_ascii() { 1.0 } else { 2.0 });
        assert_eq!(w("ab cd ef", 6.0), ["ab cd ", "ef"]);
        assert_eq!(w("abcdefgh", 3.0), ["abc", "def", "gh"]);
        assert_eq!(w("一二三\n\nx", 4.0), ["一二", "三", "", "x"]);
        assert_eq!(w("", 4.0), [""]);
        // 一個字就比整行寬也要能結束
        assert_eq!(w("一二", 1.0), ["一", "二"]);
        for n in 1..12 {
            let t = "ab 一二 cde fghijk三 l";
            let v = w(t, n as f32);
            assert_eq!(v.concat(), t);
            assert!(v.iter().all(|r| r.chars().count() == 1 || r.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum::<i32>() <= n), "{n} {v:?}");
        }
    }

    /// 小視窗拖得動，但不管怎麼拖、檔案區怎麼變，都不會超出檔案區
    #[test]
    fn windows_stay_in_the_file_area() {
        let ctx = Context::default();
        theme::install_fonts(&ctx, None);
        theme::apply(&ctx, &Default::default(), false);
        let id = Id::unique("test_window");
        let mut time = 0.0;
        let mut frame = |events: Vec<Event>, files: Rect, pull: Option<Vec2>| {
            time += 0.1;
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0));
            let input = egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                window(ui.ctx(), id, files, 0, pull).show(ui.ctx(), |ui| {
                    ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                    ScrollArea::vertical().auto_shrink([false, true]).min_scrolled_height(0.0).show(ui, |ui| (0..40).for_each(|i| _ = ui.button(i.to_string())));
                });
            });
            out.textures_delta.clear();
            ctx.memory(|m| m.area_rect(id)).unwrap()
        };
        let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let files = Rect::from_min_max(pos2(260.0, 130.0), pos2(1100.0, 770.0));
        let inside = |r: Rect, files: Rect| assert!(files.contains_rect(r), "{r:?} {files:?}");
        for _ in 0..3 {
            inside(frame(vec![], files, None), files);
        }
        let mut drag = |by: Vec2| {
            let old = frame(vec![], files, None);
            let from = old.min + vec2(60.0, 24.0);
            frame(vec![Event::PointerMoved(from)], files, None);
            frame(vec![button(from, true)], files, None);
            for t in [0.3, 0.7, 1.0] {
                inside(frame(vec![Event::PointerMoved(from + by * t)], files, None), files);
            }
            frame(vec![button(from + by, false)], files, None);
            let new = frame(vec![], files, None);
            inside(new, files);
            new.min - old.min
        };
        // 先到左上角，之後拖多少就動多少
        drag(vec2(-3000.0, -3000.0));
        assert!((drag(vec2(70.0, 40.0)) - vec2(70.0, 40.0)).length() < 1.0);
        for by in [vec2(3000.0, 0.0), vec2(0.0, 3000.0), vec2(-3000.0, 0.0), vec2(3000.0, 3000.0)] {
            drag(by);
        }
        // 檔案區變小時跟著退回來、縮小
        for small in [vec2(500.0, 400.0), vec2(230.0, 180.0), vec2(150.0, 90.0)] {
            let files = Rect::from_min_size(files.min, small);
            (0..3).for_each(|_| _ = frame(vec![], files, None));
            inside(frame(vec![], files, None), files);
        }
        // 從右邊拉出來：抓著的地方留在滑鼠下面，拉過頭也不會出去
        let at = vec2(100.0, 26.0);
        for _ in 0..3 {
            frame(vec![Event::PointerMoved(pos2(600.0, 200.0))], files, Some(at));
        }
        assert!((frame(vec![], files, Some(at)).min - pos2(500.0, 174.0)).length() < 1.0);
        for to in [pos2(5.0, 5.0), pos2(1190.0, 790.0)] {
            inside(frame(vec![Event::PointerMoved(to)], files, Some(at)), files);
        }
    }

    /// 插件給再長的訊息都不能卡住畫面
    #[test]
    fn huge_messages_stay_quick() {
        for text in ["長".repeat(3_000_000), "a\n".repeat(1_500_000), "word ".repeat(600_000)] {
            let start = std::time::Instant::now();
            let mut m = Message::new("x".into(), text);
            assert!(m.text.chars().count() < MAX_MESSAGE + 100);
            m.rows = wrap(&m.text, 500.0, |_| 7.0);
            assert_eq!(m.rows.iter().map(|r| r.chars().count()).sum::<usize>(), m.text.chars().filter(|c| *c != '\n').count());
            assert!(start.elapsed().as_secs_f32() < 2.0);
        }
    }

    #[test]
    fn hidden_characters_become_visible() {
        assert_eq!(plain("a b"), "a b");
        assert_eq!(plain("a\u{202e}b\n"), "a〔202E〕b〔000A〕");
        for c in ['\u{ad}', '\u{34f}', '\u{115f}', '\u{1160}', '\u{2800}', '\u{3164}', '\u{ffa0}', '\u{fe0f}', '\u{e0041}'] {
            assert_eq!(plain(&format!("a{c}")), format!("a〔{:04X}〕", c as u32));
        }
    }

    #[test]
    fn spaces_cannot_push_text_away() {
        assert_eq!(exact("a b　c"), "a b　c");
        assert_eq!(exact(" a   b "), "·a···b·");
        assert_eq!(exact(&format!("a{}.bat", " ".repeat(500))), "a〔500 個空白〕.bat");
    }

    #[test]
    fn dangerous_steps_are_shown_in_full() {
        let l = describe(0, &Step::Run("notepad".into(), vec!["a」 「b".into(), String::new(), format!("x{}y", " ".repeat(3000))]));
        assert!(l.risky);
        assert_eq!(l.detail.lines().collect::<Vec<_>>(), ["參數 1：a」 「b", "參數 2：（空白）", "參數 3：x〔3000 個空白〕y"]);
        let url = format!("https://example.com/{}", "x".repeat(500));
        assert_eq!(describe(0, &Step::OpenUrl(url.clone())).detail, url);
    }

    #[test]
    fn long_content_says_it_is_cut() {
        let long = Step::CopyText("字".repeat(300));
        let l = describe(0, &long);
        assert!(l.detail.contains("還有 220 個字元") && l.content == Some(0));
        let o = Opened::new(0, &long, "").unwrap();
        assert_eq!(o.rows.iter().map(|r| r.chars().filter(|c| *c == '字').count()).sum::<usize>(), 300);
        let o = Opened::new(0, &Step::CopyText("x".repeat(3 << 20)), "").unwrap();
        assert!(o.rows.last().unwrap().contains("只顯示前面"));
        // 產生可執行檔時，內容一定看得到
        let bat = Step::WriteText("a.bat".into(), "echo 1\necho 2".into());
        assert_eq!(describe(3, &bat).tag, "可執行");
        assert_eq!(Opened::new(3, &bat, "").unwrap().rows, ["echo 1", "echo 2"]);
        assert_eq!(Opened::new(0, &Step::WriteBytes("a.exe".into(), Arc::new(vec![0xff, 0])), "").unwrap().rows.len(), 1);
    }

    fn root() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// 入門和查詢表接在一起
    fn guide() -> String {
        ["PLUGINS.md", "PLUGINS-REFERENCE.md"].map(|f| std::fs::read_to_string(root().join("docs").join(f)).unwrap().replace("\r\n", "\n")).join("\n")
    }

    /// 文件裡的 `rhai` 區塊；有檔頭的是可以直接新增的插件，其他是語法片段。
    fn blocks(guide: &str) -> Vec<&str> {
        guide.split("```rhai").skip(1).map(|b| b.split("```").next().unwrap().trim_start()).collect()
    }

    /// 2x2 的圖片
    const PNG: &str = "89504e470d0a1a0a0000000d4948445200000002000000020802000000fdd49a730000001049444154789c633811a001440c100a00258e0501a93371c80000000049454e44ae426082";

    /// 一次執行留下的痕跡
    #[derive(Default)]
    struct Ran {
        plan: Plan,
        views: Vec<crate::script::View>,
        looks: usize,
    }

    /// 在暫存資料夾裡真的跑一次，確認函式和參數都對。輸入框會自動填好。
    fn try_run(n: &str, src: &str, perms: crate::addons::Perms, call: Call, values: Values) -> Result<Ran, String> {
        use crate::script::Say;
        let d = std::env::temp_dir().join(format!("explorer_guide_{n}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["a.txt", "old.tmp", "sub/a.txt"] {
            std::fs::write(d.join(f), "內容  \n").unwrap();
        }
        let png: Vec<u8> = (0..PNG.len()).step_by(2).map(|i| u8::from_str_radix(&PNG[i..i + 2], 16).unwrap()).collect();
        std::fs::write(d.join("photo.png"), png).unwrap();
        let id = format!("guide-test-{}", n.replace('.', "-"));
        let job = crate::script::Job {
            id: id.clone(),
            perms,
            folder: Some(d.clone()),
            selected: vec![d.join("a.txt"), d.join("photo.png")],
            call,
            answer: crate::script::Answer { values, granted: vec![] },
            ..Default::default()
        };
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Ran::default()));
        let out = seen.clone();
        let r = crate::script::run(src, job, move |s| match s {
            Say::Ask(mut q) => {
                for v in q.values.values_mut().filter(|v| **v == Value::Text(String::new())) {
                    *v = Value::Text("x".into());
                }
                q.answer();
            }
            Say::Show(v) => out.borrow_mut().views.push(v),
            Say::Look(_) => out.borrow_mut().looks += 1,
            Say::Close(_) => {}
        });
        let _ = std::fs::remove_dir_all(&d);
        crate::addons::clear_data(&id);
        let mut ran = seen.take();
        ran.plan = r?;
        Ok(ran)
    }

    /// 畫面上可以按的東西：(函式, 值)
    fn presses(w: &[Widget], out: &mut Vec<(String, Value)>) {
        for w in w {
            match w {
                Widget::Button { function, value, .. } => out.push((function.clone(), value.clone())),
                Widget::List { items, function } if !function.is_empty() => {
                    out.push((function.clone(), items.first().map(|i| i.1.clone()).unwrap_or_default()));
                }
                Widget::Table { function, .. } if !function.is_empty() => out.push((function.clone(), Value::Int(0))),
                Widget::Row(v) => presses(v, out),
                _ => {}
            }
        }
    }

    /// 文件和附的範例都要能新增、能執行，而且說的和做的一致
    #[test]
    fn examples_pass() {
        let mut all: Vec<(String, String)> = std::fs::read_dir(root().join("examples").join("plugins"))
            .unwrap()
            .flatten()
            .map(|f| (f.file_name().to_string_lossy().into_owned(), std::fs::read_to_string(f.path()).unwrap()))
            .collect();
        assert!(all.len() >= 18);
        let guide = guide();
        let whole = blocks(&guide).into_iter().filter(|b| b.starts_with("// @"));
        let whole: Vec<_> = whole.enumerate().map(|(i, b)| (format!("guide{i}"), b.to_owned())).collect();
        assert!(whole.len() >= 16);
        all.extend(whole);
        let mut used = std::collections::BTreeSet::new();
        for (n, src) in all {
            let r = inspect(&src);
            assert!(r.blocked.is_empty(), "{n} {:?}", r.blocked);
            assert!(!r.notes.iter().any(|t| t.contains("沒有用到") || t.contains("看不出在哪裡用到")), "{n} {:?}", r.notes);
            used.extend(r.uses.keys().copied());
            let m = r.manifest;
            let run = |call, values| match try_run(&n, &src, m.perms, call, values) {
                Ok(r) => (r, false),
                // 測試不連網：網域清單是空的，走到連線那一步就會被擋下
                Err(e) if m.perms.has(Perm::Network) && e.contains("不在允許連線的網站裡") => (Ran::default(), true),
                Err(e) => panic!("{n} {e}"),
            };
            let file = Value::List(vec![Value::Text("photo.png".into())]);
            let mut calls = vec![(Call::Main, Values::default())];
            calls.extend(m.buttons.iter().map(|b| (Call::Function(b.function.clone(), Value::Unit), Values::default())));
            calls.extend(m.on.iter().map(|o| (Call::Function(o.function().into(), file.clone()), Values::default())));
            let mut did = false;
            for (call, values) in calls {
                let (ran, net) = run(call, values);
                did |= net || !ran.plan.steps.is_empty() || !ran.plan.messages.is_empty() || ran.looks > 0 || !ran.views.is_empty();
                for v in ran.views {
                    let (mut values, mut press) = (Values::default(), vec![]);
                    crate::widget::defaults(&v.widgets, &mut values);
                    presses(&v.widgets, &mut press);
                    for (f, x) in press {
                        run(Call::Function(f, x), values.clone());
                    }
                }
            }
            assert!(did, "{n} 什麼都沒做");
        }
        assert_eq!(used.len(), Perm::ALL.len(), "每一種權限都要有範例：{used:?}");
    }

    #[test]
    fn guide_snippets_run() {
        for (i, b) in blocks(&guide()).into_iter().filter(|b| !b.starts_with("// @")).enumerate() {
            let r = try_run(&format!("snippet{i}"), b, Default::default(), Call::Main, Values::default());
            r.map(|_| ()).unwrap_or_else(|e| panic!("{e}\n{b}"));
        }
    }

    /// 函式表要和引擎一模一樣：不多、不少、權限正確，而且每行的例子都能執行
    #[test]
    fn guide_lists_every_function() {
        use crate::addons::Perms;
        let guide = guide();
        let table = guide.split("\n## 函式\n").nth(1).unwrap().split("\n### 更動是").next().unwrap();
        let mut section = None;
        let mut found = vec![];
        for l in table.lines() {
            if let Some(h) = l.strip_prefix("### ") {
                section = Perm::ALL.into_iter().find(|p| h == format!("`{}`", p.id()));
            }
            let Some(line) = l.strip_prefix("| `") else { continue };
            let name = line.split('(').next().unwrap().to_owned();
            let cells: Vec<&str> = l.trim_matches('|').split(" | ").map(str::trim).collect();
            let own = Perm::ALL.into_iter().find(|p| cells[1] == format!("`{}`", p.id()));
            let perm = own.or(section);
            let example = cells[3].trim_matches('`');
            assert!(example.contains(&format!("{name}(")), "{l}");
            let mut perms = Perms::default();
            perm.iter().for_each(|p| perms.add(*p));
            // 圖片的例子要先讀檔
            if example.contains("photo.png") {
                perms.add(Perm::Read);
            }
            match try_run(&name, &format!("{example};"), perms, Call::Main, Values::default()) {
                Err(e) if perm == Some(Perm::Network) && e.contains("不在允許連線的網站裡") => {}
                r => _ = r.unwrap_or_else(|e| panic!("{name}: {e}")),
            }
            found.push((name, perm));
        }
        let mut real: Vec<(String, Option<Perm>)> = crate::script::FUNCTIONS.iter().map(|f| (f.0.to_owned(), f.1)).collect();
        real.extend(crate::widget::BUILDERS.iter().map(|b| (b.0.to_owned(), None)));
        found.sort();
        real.sort();
        real.dedup();
        assert_eq!(found, real, "docs/PLUGINS-REFERENCE.md 的函式表要跟著 script::FUNCTIONS 更新");
        // 給 AI 的規格也不能漏
        let spec = guide.split("```text").nth(1).unwrap();
        for (f, _) in real {
            assert!(spec.contains(&format!("{f}(")), "給 AI 的規格少了 {f}");
        }
    }

    /// 檔頭欄位、限制這些表格裡的權限也要齊全
    #[test]
    fn guide_explains_every_permission() {
        let guide = guide();
        for p in Perm::ALL {
            assert!(guide.contains(&format!("\n| `{}` |", p.id())), "權限表少了 {}", p.id());
        }
    }
}
