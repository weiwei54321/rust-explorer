//! 每個資料夾各自的檢視方式與排序，和原版檔案總管一樣。
//! 存在設定檔旁邊的 `views.txt`，一行一個資料夾，最近用到的在最後。

use std::collections::HashMap;
use std::path::PathBuf;

use crate::model::{Location, SortKey, ViewMode};
use crate::settings;

/// 超過就忘掉最久沒用到的
const LIMIT: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FolderView {
    pub view: ViewMode,
    pub sort: SortKey,
    pub ascending: bool,
    pub group: Option<SortKey>,
}

impl FolderView {
    fn initial(loc: &Location, view: ViewMode) -> Self {
        let gallery = *loc == Location::Gallery;
        FolderView {
            view: if gallery { ViewMode::Large } else { view },
            sort: if gallery { SortKey::Modified } else { SortKey::Name },
            ascending: !gallery,
            group: None,
        }
    }
}

#[derive(Default)]
pub struct Views {
    /// 值的第一欄是新舊順序
    map: HashMap<String, (u64, FolderView)>,
    clock: u64,
    /// 沒有調整過的資料夾用哪種檢視
    pub usual: Option<ViewMode>,
}

fn file() -> Option<PathBuf> {
    settings::file().map(|f| f.with_file_name(match f.file_stem() {
        // 測試會指定自己的設定檔，檢視記錄也要跟著分開
        Some(s) if s != "settings" => format!("{}.views.txt", s.to_string_lossy()),
        _ => "views.txt".into(),
    }))
}

fn key(loc: &Location) -> Option<String> {
    match loc {
        Location::Home | Location::ThisPc => None,
        Location::Gallery => Some("::gallery".into()),
        Location::Network => Some("::network".into()),
        _ => loc.full_path().map(|p| p.to_string_lossy().to_lowercase()),
    }
}

impl Views {
    fn initial(&self, loc: &Location) -> FolderView {
        FolderView::initial(loc, self.usual.unwrap_or(ViewMode::Details))
    }
    pub fn load(usual: ViewMode) -> Self {
        let mut v = Views { usual: Some(usual), ..Views::default() };
        v.reload();
        v
    }

    /// 讀不到（例如正被備份程式鎖住）時沿用手上的，免得等一下存成空的。
    fn reload(&mut self) {
        match file().map(std::fs::read_to_string) {
            Some(Ok(t)) => *self = Views { usual: self.usual, ..Self::parse(&t) },
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => *self = Views { usual: self.usual, ..Self::default() },
            _ => {}
        }
    }

    fn parse(text: &str) -> Self {
        let mut v = Views::default();
        for line in text.lines() {
            let mut p = line.splitn(5, '|');
            let mut next = || p.next().unwrap_or_default();
            let (view, sort, asc, group, key) = (next(), next(), next(), next(), next());
            let sort_key = |s: &str| SortKey::ALL.into_iter().find(|k| format!("{k:?}") == s);
            let (Some(view), Some(sort)) =
                (ViewMode::ALL.into_iter().find(|m| format!("{m:?}") == view), sort_key(sort))
            else {
                continue;
            };
            if !key.is_empty() {
                v.put(key.to_owned(), FolderView { view, sort, ascending: asc == "true", group: sort_key(group) });
            }
        }
        v
    }

    fn put(&mut self, key: String, view: FolderView) {
        self.clock += 1;
        self.map.insert(key, (self.clock, view));
    }

    fn to_text(&self) -> String {
        let mut all: Vec<_> = self.map.iter().collect();
        all.sort_by_key(|(_, (at, _))| *at);
        let skip = all.len().saturating_sub(LIMIT);
        all.into_iter()
            .skip(skip)
            .map(|(k, (_, v))| {
                let group = v.group.map(|g| format!("{g:?}")).unwrap_or_default();
                format!("{:?}|{:?}|{}|{group}|{k}\n", v.view, v.sort, v.ascending)
            })
            .collect()
    }

    pub fn get(&self, loc: &Location) -> FolderView {
        key(loc).and_then(|k| self.map.get(&k)).map(|(_, v)| *v).unwrap_or_else(|| self.initial(loc))
    }

    pub fn set(&mut self, loc: &Location, view: FolderView) {
        let Some(k) = key(loc) else { return };
        if self.get(loc) == view {
            return;
        }
        // 其他視窗可能也改過，先讀回最新的再合併，才不會互相蓋掉
        self.reload();
        if view == self.initial(loc) {
            self.map.remove(&k);
        } else {
            self.put(k, view);
        }
        self.save();
    }

    fn save(&self) {
        let Some(f) = file() else { return };
        if let Some(d) = f.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        // 先寫到旁邊再換上去，寫到一半當掉也不會弄壞原本的記錄
        let tmp = f.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, self.to_text()).is_ok() && std::fs::rename(&tmp, &f).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_each_folder() {
        let a = FolderView { view: ViewMode::Tiles, sort: SortKey::Size, ascending: false, group: Some(SortKey::Type) };
        let mut v = Views::default();
        v.put(r"c:\甲|乙".into(), a);
        let v = Views::parse(&v.to_text());
        assert_eq!(v.get(&Location::Path(r"C:\甲|乙".into())), a);
        assert_eq!(v.get(&Location::Path(r"C:\丙".into())).view, ViewMode::Details);
        assert_eq!(v.get(&Location::Gallery).view, ViewMode::Large);
        assert!(Views::parse("壞掉的內容\n|||").map.is_empty());
    }

    #[test]
    fn forgets_the_oldest() {
        let mut v = Views::default();
        for i in 0..LIMIT + 5 {
            v.put(format!("p{i}"), v.initial(&Location::Gallery));
        }
        let v = Views::parse(&v.to_text());
        assert_eq!(v.map.len(), LIMIT);
        assert!(!v.map.contains_key("p4") && v.map.contains_key("p5"));
    }
}
