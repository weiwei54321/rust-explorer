//! 使用者設定，存成 key=value 純文字檔。

use std::path::PathBuf;

use crate::model::ViewMode;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub show_hidden: bool,
    pub show_extensions: bool,
    pub details_pane: bool,
    pub checkboxes: bool,
    pub default_view: ViewMode,
    pub sidebar_width: f32,
    pub details_width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_hidden: false,
            show_extensions: true,
            details_pane: false,
            checkboxes: false,
            default_view: ViewMode::Details,
            sidebar_width: 158.0,
            details_width: 300.0,
        }
    }
}

fn file() -> Option<PathBuf> {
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
                "default_view" => {
                    if let Some(m) = ViewMode::ALL.into_iter().find(|m| format!("{m:?}") == v) {
                        s.default_view = m;
                    }
                }
                _ => {}
            }
        }
        s
    }

    fn to_text(&self) -> String {
        format!(
            "show_hidden={}\nshow_extensions={}\ndetails_pane={}\ncheckboxes={}\ndefault_view={:?}\nsidebar_width={}\ndetails_width={}\n",
            self.show_hidden, self.show_extensions, self.details_pane, self.checkboxes,
            self.default_view, self.sidebar_width, self.details_width
        )
    }

    pub fn save(&self) {
        if let Some(f) = file() {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(f, self.to_text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = Settings { show_hidden: true, default_view: ViewMode::Tiles, sidebar_width: 222.0, ..Default::default() };
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn bad_values_fall_back() {
        assert_eq!(Settings::parse("sidebar_width=NaN\ndefault_view=Nope\n???"), Settings::default());
    }
}
