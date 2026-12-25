//! 使用者設定，存成 key=value 純文字檔。

use std::path::PathBuf;

use crate::backend::window::Placement;
use crate::plugins::{Plugin, Plugins};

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
}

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
        file().and_then(|f| std::fs::read_to_string(f).ok()).map(|t| Self::parse(&t)).unwrap_or_default()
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
        t += &format!("volume={}\n", self.volume);
        if !self.tabs.is_empty() {
            // 路徑裡不可能有「|」
            t += &format!("tabs={}\nactive_tab={}\n", self.tabs.join("|"), self.active_tab);
        }
        t
    }

    /// 只寫入和 `base`（上次讀取或儲存時的樣子）不同的項目，不蓋掉其他視窗剛改的設定。
    pub fn save_changes(&self, base: &Settings) {
        let Some(f) = file() else { return };
        let text = match std::fs::read_to_string(&f) {
            Ok(latest) => self.merge(base, &latest),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.to_text(),
            // 檔案在但讀不到，寫下去會弄丟別的設定
            Err(_) => return,
        };
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(f, text);
    }

    fn merge(&self, base: &Settings, latest: &str) -> String {
        let latest = Settings::parse(latest).to_text();
        let (own, base) = (self.to_text(), base.to_text());
        let field = |l: &str| l.split_once('=').map(|(k, _)| format!("{k}="));
        let changed: Vec<&str> = own.lines().filter(|l| !base.lines().any(|b| b == *l)).collect();
        let keys: Vec<String> = changed.iter().filter_map(|l| field(l)).collect();
        let kept = latest.lines().filter(|l| field(l).is_none_or(|k| !keys.contains(&k)));
        kept.chain(changed.iter().copied()).map(|l| format!("{l}\n")).collect()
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
        assert_eq!(Settings::parse(&s.to_text()), s);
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

    #[test]
    fn bad_values_fall_back() {
        assert_eq!(Settings::parse("sidebar_width=NaN\ndefault_view=Tiles\nwindow=1,2\n???"), Settings::default());
    }
}
