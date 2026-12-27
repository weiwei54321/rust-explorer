//! 使用者設定，存成 key=value 純文字檔。

use std::path::{Path, PathBuf};

use crate::backend::update::Mode;
use crate::backend::window::Placement;
use crate::i18n::Lang;
use crate::look::Look;
use crate::model::ViewMode;
use crate::plugins::{Plugin, Plugins};
use crate::store;

/// 清單每一列的高度
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Density {
    Compact,
    Standard,
    Relaxed,
}

impl Density {
    pub const ALL: [Density; 3] = [Density::Compact, Density::Standard, Density::Relaxed];
    pub fn name(self) -> &'static str {
        match self {
            Density::Compact => tr!("緊密"),
            Density::Standard => tr!("標準"),
            Density::Relaxed => tr!("寬鬆"),
        }
    }
    /// 比標準高多少
    pub fn extra(self) -> f32 {
        match self {
            Density::Compact => -4.0,
            Density::Standard => 0.0,
            Density::Relaxed => 8.0,
        }
    }
}

pub const ZOOMS: [u16; 9] = [80, 90, 100, 110, 125, 140, 150, 175, 200];

/// 什麼時候省電
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaverMode {
    Off,
    /// 使用電池，或 Windows 的省電模式開著
    Battery,
    Always,
}

impl SaverMode {
    pub const ALL: [SaverMode; 3] = [SaverMode::Off, SaverMode::Battery, SaverMode::Always];
    pub fn name(self) -> &'static str {
        match self {
            SaverMode::Off => tr!("關閉##省電"),
            SaverMode::Battery => tr!("使用電池時"),
            SaverMode::Always => tr!("一律開啟"),
        }
    }
}

/// 省電模式：什麼時候開，開了以後少做哪些事
#[derive(Clone, Debug, PartialEq)]
pub struct Saver {
    pub mode: SaverMode,
    /// GIF 和影片背景停在目前這一格
    pub still: bool,
    /// 不做淡入淡出和平滑捲動
    pub calm: bool,
    /// 每秒最多畫 30 次
    pub cap: bool,
    /// 插件的定時執行先停下
    pub timers: bool,
    /// 不重新計算資料夾大小
    pub sizes: bool,
}

impl Default for Saver {
    fn default() -> Self {
        Saver { mode: SaverMode::Battery, still: true, calm: true, cap: true, timers: true, sizes: true }
    }
}

impl Saver {
    pub fn active(&self, p: crate::backend::power::Status) -> bool {
        match self.mode {
            SaverMode::Off => false,
            SaverMode::Battery => p.battery || p.saver,
            SaverMode::Always => true,
        }
    }

    fn set(&mut self, k: &str, v: &str) {
        let on = v == "true";
        match k {
            "still" => self.still = on,
            "calm" => self.calm = on,
            "cap" => self.cap = on,
            "timers" => self.timers = on,
            "sizes" => self.sizes = on,
            _ => {}
        }
    }

    fn to_text(&self) -> String {
        format!(
            "saver={:?}\nsaver.still={}\nsaver.calm={}\nsaver.cap={}\nsaver.timers={}\nsaver.sizes={}\n",
            self.mode, self.still, self.calm, self.cap, self.timers, self.sizes
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub show_hidden: bool,
    pub show_extensions: bool,
    pub details_pane: bool,
    pub checkboxes: bool,
    pub sidebar_width: f32,
    pub details_width: f32,
    /// 上次關閉時的視窗位置
    pub window: Option<Placement>,
    pub plugins: Plugins,
    /// 上次關閉時開著的分頁，以及作用中的是第幾個
    pub tabs: Vec<String>,
    pub active_tab: usize,
    /// 快速預覽的音量（0–1）
    pub volume: f32,
    /// None = 跟著 Windows
    pub lang: Option<Lang>,
    pub look: Look,
    /// 字型檔的路徑；空白 = 系統的介面字型
    pub font: String,
    /// 介面大小，百分比
    pub zoom: u16,
    pub density: Density,
    pub sidebar: bool,
    pub toolbar: bool,
    /// 按一下就開啟
    pub single_click: bool,
    /// 啟動與新分頁顯示的位置，寫法同 `tabs`；空白 = 常用
    pub start: String,
    /// 沒有個別調整過的資料夾用哪種檢視
    pub folder_view: ViewMode,
    /// 日期寫成 2026-12-25 19:38
    pub iso_date: bool,
    /// 自動檢查更新
    pub update: crate::backend::update::Mode,
    pub saver: Saver,
    /// 資料夾大小最多存幾個資料夾，見 `SIZE_KEEPS`
    pub size_keep: usize,
}

/// 「最多記住幾個資料夾的大小」可以選的
pub const SIZE_KEEPS: [usize; 3] = [1_000, crate::backend::scan::KEEP_SIZES, 50_000];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_hidden: false,
            show_extensions: true,
            details_pane: false,
            checkboxes: false,
            sidebar_width: 158.0,
            details_width: 300.0,
            window: None,
            plugins: Plugins::default(),
            tabs: vec![],
            active_tab: 0,
            volume: 0.5,
            lang: None,
            look: Look::default(),
            font: String::new(),
            zoom: 100,
            density: Density::Standard,
            sidebar: true,
            toolbar: true,
            single_click: false,
            start: String::new(),
            folder_view: ViewMode::Details,
            iso_date: false,
            update: Default::default(),
            saver: Saver::default(),
            size_keep: crate::backend::scan::KEEP_SIZES,
        }
    }
}

pub fn file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("EXPLORER_CONFIG") {
        return Some(PathBuf::from(p));
    }
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join("RustExplorer").join("settings.txt"))
}

impl Settings {
    pub fn load() -> Self {
        file().and_then(|f| store::read(&f).ok().flatten()).map(|t| Self::parse(&t)).unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let width = |old: f32| v.parse::<f32>().ok().filter(|w| (100.0..=900.0).contains(w)).unwrap_or(old);
            match k {
                "show_hidden" => s.show_hidden = v == "true",
                "show_extensions" => s.show_extensions = v == "true",
                "details_pane" => s.details_pane = v == "true",
                "checkboxes" => s.checkboxes = v == "true",
                "sidebar_width" => s.sidebar_width = width(s.sidebar_width),
                "details_width" => s.details_width = width(s.details_width),
                "window" => s.window = Placement::parse(v),
                "tabs" => s.tabs = v.split('|').filter(|t| !t.is_empty()).map(str::to_owned).collect(),
                "active_tab" => s.active_tab = v.parse().unwrap_or(0),
                "volume" => s.volume = v.parse().ok().filter(|v| (0.0..=1.0).contains(v)).unwrap_or(s.volume),
                "lang" => s.lang = Lang::from_id(v),
                "font" => s.font = v.into(),
                "zoom" => s.zoom = v.parse().ok().filter(|z| (50..=300).contains(z)).unwrap_or(s.zoom),
                "density" => s.density = Density::ALL.into_iter().find(|d| format!("{d:?}") == v).unwrap_or(s.density),
                "sidebar" => s.sidebar = v == "true",
                "toolbar" => s.toolbar = v == "true",
                "single_click" => s.single_click = v == "true",
                "start" => s.start = v.into(),
                "folder_view" => {
                    s.folder_view = ViewMode::ALL.into_iter().find(|m| format!("{m:?}") == v).unwrap_or(s.folder_view)
                }
                "iso_date" => s.iso_date = v == "true",
                "size_keep" => s.size_keep = v.parse().ok().filter(|n| SIZE_KEEPS.contains(n)).unwrap_or(s.size_keep),
                "update" => s.update = Mode::ALL.into_iter().find(|m| format!("{m:?}") == v).unwrap_or(s.update),
                "saver" => s.saver.mode = SaverMode::ALL.into_iter().find(|m| format!("{m:?}") == v).unwrap_or(s.saver.mode),
                _ if k.starts_with("saver.") => s.saver.set(&k[6..], v),
                _ if k.starts_with("look.") => s.look.set(&k[5..], v),
                _ => {
                    if let Some(p) = k.strip_prefix("plugin.").and_then(|id| Plugin::ALL.into_iter().find(|p| p.id() == id)) {
                        s.plugins.set(p, v == "true");
                    }
                }
            }
        }
        s
    }

    fn to_text(&self) -> String {
        let mut t = format!(
            "show_hidden={}\nshow_extensions={}\ndetails_pane={}\ncheckboxes={}\nsidebar_width={}\ndetails_width={}\n",
            self.show_hidden, self.show_extensions, self.details_pane, self.checkboxes, self.sidebar_width, self.details_width
        );
        if let Some(w) = self.window {
            t += &format!("window={}\n", w.to_text());
        }
        for p in Plugin::ALL {
            t += &format!("plugin.{}={}\n", p.id(), self.plugins.on(p));
        }
        t += &format!("volume={}\nsize_keep={}\n", self.volume, self.size_keep);
        t += &format!(
            "lang={}\nfont={}\nzoom={}\ndensity={:?}\nsidebar={}\ntoolbar={}\nsingle_click={}\nstart={}\nfolder_view={:?}\niso_date={}\nupdate={:?}\n",
            self.lang.map_or("auto", Lang::id),
            self.font,
            self.zoom,
            self.density,
            self.sidebar,
            self.toolbar,
            self.single_click,
            self.start,
            self.folder_view,
            self.iso_date,
            self.update
        );
        t += &self.saver.to_text();
        t += &self.look.to_text();
        if !self.tabs.is_empty() {
            // 路徑裡不可能有「|」
            t += &format!("tabs={}\nactive_tab={}\n", self.tabs.join("|"), self.active_tab);
        }
        t
    }

    /// 只寫入和 `base`（上次讀取或儲存時的樣子）不同的項目，不蓋掉其他視窗剛改的設定。
    /// false = 沒有存成，要再試一次。
    pub fn save_changes(&self, base: &Settings) -> bool {
        file().is_none_or(|f| self.save_to(&f, base).is_ok())
    }

    fn save_to(&self, f: &Path, base: &Settings) -> std::io::Result<()> {
        store::change(f, |latest| self.merge(base, latest.unwrap_or_default()))
    }

    fn merge(&self, base: &Settings, latest: &str) -> String {
        let (own, base) = (self.to_text(), base.to_text());
        let key = |l: &str| l.split_once('=').map(|(k, _)| k.trim().to_owned());
        let changed: Vec<&str> = own.lines().filter(|l| !base.lines().any(|b| b == *l)).collect();
        let keys: Vec<String> = changed.iter().filter_map(|l| key(l)).collect();
        // 其餘的照抄，不認得的可能是比較新的版本寫的
        let kept: Vec<&str> =
            latest.lines().filter(|l| !l.trim().is_empty() && !l.contains('\0') && key(l).is_none_or(|k| !keys.contains(&k))).collect();
        // 檔案裡沒有的補上自己的；檔案壞掉時，這樣才不會全部變回預設值
        let have: Vec<String> = kept.iter().filter_map(|l| key(l)).collect();
        let missing = own.lines().filter(|l| key(l).is_some_and(|k| !have.contains(&k) && !keys.contains(&k)));
        kept.iter().copied().chain(missing).chain(changed.iter().copied()).map(|l| format!("{l}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let window = Some(Placement { x: 5, y: 6, w: 900, h: 700, maximized: true });
        let mut s = Settings { show_hidden: true, sidebar_width: 222.0, window, volume: 0.25, ..Default::default() };
        s.plugins.set(Plugin::QuickLook, false);
        s.plugins.set(Plugin::FolderSize, true);
        s.tabs = vec!["::home".into(), r"C:\a=b".into()];
        s.active_tab = 1;
        s.lang = Some(Lang::Ja);
        s.look.colors[2] = Some(eframe::egui::Color32::from_rgb(1, 2, 3));
        (s.zoom, s.density, s.sidebar, s.start) = (125, Density::Relaxed, false, r"D:\a=b".into());
        (s.folder_view, s.iso_date, s.single_click) = (ViewMode::Tiles, true, true);
        s.update = Mode::Auto;
        s.saver = Saver { mode: SaverMode::Always, still: false, calm: true, cap: false, timers: false, sizes: true };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn saver_follows_the_power() {
        use crate::backend::power::Status;
        let plugged = Status::default();
        let battery = Status { battery: true, saver: false };
        let windows = Status { battery: false, saver: true };
        let at = |mode| Saver { mode, ..Saver::default() };
        assert!([plugged, battery, windows].iter().all(|p| !at(SaverMode::Off).active(*p)));
        assert!([plugged, battery, windows].iter().all(|p| at(SaverMode::Always).active(*p)));
        let b = at(SaverMode::Battery);
        assert!(!b.active(plugged) && b.active(battery) && b.active(windows));
        // 舊版存的設定沒有這幾行，要用預設值
        assert_eq!(Settings::parse("zoom=125\n").saver, Saver::default());
        assert_eq!(Settings::parse("saver=Sometimes\nsaver.cap=false\n").saver, Saver { cap: false, ..Saver::default() });
    }

    #[test]
    fn windows_do_not_undo_each_other() {
        let base = Settings { tabs: vec!["::home".into()], ..Default::default() };
        let mut other = base.clone();
        other.show_hidden = true;
        other.plugins.set(Plugin::Tags, false);
        let mine = Settings { sidebar_width: 300.0, tabs: vec!["::pc".into()], ..base.clone() };
        let got = Settings::parse(&mine.merge(&base, &other.to_text()));
        assert_eq!(got, Settings { sidebar_width: 300.0, tabs: vec!["::pc".into()], ..other });
    }

    /// 一個視窗改回預設值，也要能蓋掉檔案裡的舊值
    #[test]
    fn colors_can_be_reset() {
        let mut base = Settings::default();
        base.look.colors[0] = Some(eframe::egui::Color32::from_rgb(1, 2, 3));
        base.font = r"C:\a.ttf".into();
        let got = Settings::parse(&Settings::default().merge(&base, &base.to_text()));
        assert_eq!(got, Settings::default());
    }

    /// 比較新的版本寫的設定，舊的視窗關閉時不能刪掉
    #[test]
    fn unknown_lines_survive() {
        let base = Settings::default();
        let mine = Settings { zoom: 125, ..base.clone() };
        let latest = base.to_text() + "future_option=abc\nplugin.future=true\nlook.future=1\n";
        let t = mine.merge(&base, &latest);
        for l in ["future_option=abc", "plugin.future=true", "look.future=1", "zoom=125"] {
            assert_eq!(t.lines().filter(|x| *x == l).count(), 1, "{l}");
        }
        // 再存一次也不會越來越長
        assert_eq!(mine.merge(&mine, &t), t);
    }

    /// 檔案真的壞了的話，用這個視窗記得的補回來
    #[test]
    fn broken_file_is_rebuilt() {
        let base = Settings { font: r"C:\a.ttf".into(), tabs: vec!["::pc".into()], ..Settings::default() };
        let mine = Settings { zoom: 125, ..base.clone() };
        for bad in ["", "\0\0\0\0", "show_hidden=false\nshow_ext"] {
            assert_eq!(Settings::parse(&mine.merge(&base, bad)), mine, "{bad:?}");
        }
    }

    const ROUNDS: usize = 150;

    /// 模擬一個視窗反覆改自己的那一項；其他人的必須一直都在
    fn hammer(f: &Path, who: usize) {
        let mut base = Settings::parse(&store::read(f).unwrap().unwrap());
        for i in 0..ROUNDS {
            let mut s = base.clone();
            s.look.colors[who] = Some(eframe::egui::Color32::from_rgb(who as u8 + 1, i as u8, 7));
            // 忙的時候可能等不到，照程式的做法再試
            while s.save_to(f, &base).is_err() {}
            base = s;
            // 任何時候讀到的都是完整的
            if let Ok(now) = std::fs::read_to_string(f) {
                assert!(now.contains("font=keep.ttf\n") && now.ends_with('\n'), "第 {i} 次：{now}");
            }
        }
    }

    /// 由下面的測試當成另一個行程執行
    #[test]
    fn save_worker() {
        let Some(f) = std::env::var_os("EXPLORER_TEST_SAVE") else { return };
        let who = std::env::var("EXPLORER_TEST_WHO").unwrap().parse().unwrap();
        hammer(Path::new(&f), who);
    }

    #[test]
    fn windows_saving_together_lose_nothing() {
        let t = store::tests::Temp::new("together");
        let first = Settings { font: "keep.ttf".into(), zoom: 125, ..Settings::default() };
        std::fs::write(&t.0, first.to_text()).unwrap();
        let mut others: Vec<_> = (0..2)
            .map(|who| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "settings::tests::save_worker"])
                    .env("EXPLORER_TEST_SAVE", &t.0)
                    .env("EXPLORER_TEST_WHO", who.to_string())
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        std::thread::scope(|s| {
            for who in 2..4 {
                let f = &t.0;
                s.spawn(move || hammer(f, who));
            }
        });
        assert!(others.iter_mut().all(|c| c.wait().unwrap().success()));
        let got = Settings::parse(&std::fs::read_to_string(&t.0).unwrap());
        let mut want = first;
        for who in 0..4 {
            want.look.colors[who] = Some(eframe::egui::Color32::from_rgb(who as u8 + 1, (ROUNDS - 1) as u8, 7));
        }
        assert_eq!(got, want);
    }

    #[test]
    fn bad_values_fall_back() {
        assert_eq!(Settings::parse("sidebar_width=NaN\ndefault_view=Tiles\nwindow=1,2\n???\nzoom=5\nlang=xx\ndensity=?"), Settings::default());
        // 資料夾大小只接受選單裡有的數量
        assert_eq!(Settings::parse("size_keep=50000").size_keep, 50_000);
        assert_eq!(Settings::parse("size_keep=7").size_keep, Settings::default().size_keep);
        let s = Settings { size_keep: 1_000, ..Settings::default() };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }
}
