//! 顏色標籤，存成「顏色|路徑」的純文字檔。檔案在本程式裡改名或搬移時標籤會跟著走。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::Color32;

pub const COLORS: [(&str, Color32); 7] = [
    (mark!("紅色"), Color32::from_rgb(0xe8, 0x4a, 0x4a)),
    (mark!("橘色"), Color32::from_rgb(0xf2, 0x8c, 0x28)),
    (mark!("黃色"), Color32::from_rgb(0xe8, 0xc0, 0x20)),
    (mark!("綠色"), Color32::from_rgb(0x3f, 0xb0, 0x5a)),
    (mark!("藍色"), Color32::from_rgb(0x2f, 0x8f, 0xf0)),
    (mark!("紫色"), Color32::from_rgb(0xa0, 0x60, 0xe0)),
    (mark!("灰色"), Color32::from_rgb(0x90, 0x90, 0x90)),
];

#[derive(Default)]
pub struct Tags {
    /// 小寫路徑 → (顏色, 原本的寫法)
    map: HashMap<String, (usize, PathBuf)>,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn file() -> Option<PathBuf> {
    let f = crate::settings::file()?;
    // 測試用的設定檔各自有自己的標籤檔
    Some(if std::env::var_os("EXPLORER_CONFIG").is_some() { f.with_extension("tags.txt") } else { f.with_file_name("tags.txt") })
}

impl Tags {
    pub fn load() -> Self {
        let mut t = Tags::default();
        t.reload();
        t
    }

    /// 其他視窗可能也改過，更動前先讀回最新的；讀不到時沿用手上的。
    fn reload(&mut self) {
        match file().map(std::fs::read_to_string) {
            Some(Ok(t)) => *self = Self::parse(&t),
            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => *self = Self::default(),
            _ => {}
        }
    }

    fn parse(text: &str) -> Self {
        let mut t = Tags::default();
        for l in text.lines() {
            if let Some((c, p)) = l.split_once('|')
                && let Some(c) = c.parse::<usize>().ok().filter(|&c| c < COLORS.len())
            {
                t.map.insert(key(Path::new(p)), (c, p.into()));
            }
        }
        t
    }

    /// 空的也留一個換行，`store` 才分得出不是寫到一半。
    fn text(&self) -> String {
        let mut v: Vec<String> = self.map.values().map(|(c, p)| format!("{c}|{}\n", p.display())).collect();
        v.sort();
        if v.is_empty() { "\n".into() } else { v.concat() }
    }

    /// 以檔案裡最新的為準來改，其他視窗加的不會不見；存不進去時至少這個視窗看得到。
    fn edit(&mut self, f: impl Fn(&mut Tags)) -> bool {
        let saved = file().is_some_and(|file| {
            let new = |old: Option<&str>| {
                *self = Self::parse(old.unwrap_or_default());
                f(self);
                self.text()
            };
            crate::store::change(&file, new).is_ok()
        });
        if !saved {
            self.reload();
            f(self);
        }
        saved
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    pub fn get(&self, p: &Path) -> Option<usize> {
        if self.map.is_empty() { None } else { self.map.get(&key(p)).map(|v| v.0) }
    }
    pub fn all(&self) -> impl Iterator<Item = (usize, &PathBuf)> {
        self.map.values().map(|(c, p)| (*c, p))
    }

    /// 回傳有沒有存好
    pub fn set(&mut self, paths: &[PathBuf], color: Option<usize>) -> bool {
        self.edit(|t| {
            for p in paths {
                match color {
                    Some(c) => _ = t.map.insert(key(p), (c, p.clone())),
                    None => _ = t.map.remove(&key(p)),
                }
            }
        })
    }

    /// 改名或搬移後，本身和裡面所有項目的標籤都要換到新路徑。
    /// 每個 frame 都會呼叫，沒有搬移時不能碰磁碟。回傳有沒有存好。
    pub fn moved(&mut self, pairs: &[(PathBuf, PathBuf)]) -> bool {
        if pairs.is_empty() {
            return true;
        }
        self.reload();
        // 大多數搬移都跟標籤無關，不必去排隊寫檔
        if self.map.values().any(|(_, p)| pairs.iter().any(|(from, _)| under(p, from).is_some())) {
            self.edit(|t| {
                for (from, to) in pairs {
                    t.moved_one(from, to);
                }
            })
        } else {
            true
        }
    }

    fn moved_one(&mut self, from: &Path, to: &Path) {
        let hit: Vec<String> =
            self.map.iter().filter(|(_, (_, p))| under(p, from).is_some()).map(|(k, _)| k.clone()).collect();
        for k in &hit {
            if let Some((c, p)) = self.map.remove(k) {
                let new = under(&p, from).map(|r| if r.as_os_str().is_empty() { to.to_path_buf() } else { to.join(r) });
                let new = new.unwrap_or(p);
                self.map.insert(key(&new), (c, new));
            }
        }
    }
}

/// `p` 在 `dir` 裡（或就是它）時的相對路徑，不分大小寫。
pub fn under(p: &Path, dir: &Path) -> Option<PathBuf> {
    let mut a = p.components();
    for d in dir.components() {
        let c = a.next()?;
        if c != d && c.as_os_str().to_string_lossy().to_lowercase() != d.as_os_str().to_string_lossy().to_lowercase() {
            return None;
        }
    }
    Some(a.as_path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_moves() {
        let mut t = Tags::parse("0|C:\\A\\x.txt\n3|C:\\A\\子\\y.txt\n9|C:\\bad\n4|C:\\Ab\\z\n");
        assert_eq!(t.map.len(), 3);
        assert_eq!(t.get(Path::new(r"c:\a\X.TXT")), Some(0));
        t.moved_one(Path::new(r"c:\a"), Path::new(r"D:\新"));
        assert_eq!(t.get(Path::new(r"D:\新\x.txt")), Some(0));
        assert_eq!(t.get(Path::new(r"D:\新\子\y.txt")), Some(3));
        assert_eq!(t.get(Path::new(r"C:\A\x.txt")), None);
        assert_eq!(t.get(Path::new(r"C:\Ab\z")), Some(4));
        t.moved_one(Path::new(r"D:\新\x.txt"), Path::new(r"D:\新\w.txt"));
        assert_eq!(t.get(Path::new(r"D:\新\w.txt")), Some(0));
        assert_eq!(Tags::parse(&t.text()).map, t.map);
        assert_eq!(Tags::default().text(), "\n");
        // 沒有搬移就不重讀檔案，存不進去的標籤才會留在畫面上
        let n = t.map.len();
        assert!(t.moved(&[]) && n > 0 && t.map.len() == n);
    }
}
