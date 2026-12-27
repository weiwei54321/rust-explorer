//! 暫存籃：從各處收集的檔案和資料夾。存成「d|路徑」（資料夾）或「f|路徑」的純文字檔，
//! 關掉程式再開還在。好幾個視窗共用同一份，每次改之前先讀回最新的。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Shelf {
    /// (路徑, 是不是資料夾)；加入時記下，之後畫圖示不必再碰磁碟
    items: Vec<(PathBuf, bool)>,
    /// None = 不存（測試）
    file: Option<PathBuf>,
}

fn file() -> Option<PathBuf> {
    let f = crate::settings::file()?;
    // 測試用的設定檔各自有自己的暫存籃
    Some(if std::env::var_os("EXPLORER_CONFIG").is_some() { f.with_extension("shelf.txt") } else { f.with_file_name("shelf.txt") })
}

fn parse(text: &str) -> Vec<(PathBuf, bool)> {
    let mut v: Vec<(PathBuf, bool)> = vec![];
    for l in text.lines() {
        let (dir, p) = match l.split_once('|') {
            Some(("d", p)) => (true, p),
            Some(("f", p)) => (false, p),
            _ => continue,
        };
        if !p.is_empty() && !v.iter().any(|x| x.0 == Path::new(p)) {
            v.push((p.into(), dir));
        }
    }
    v
}

/// 空的也留一個換行，`store` 才分得出不是寫到一半。
fn text(items: &[(PathBuf, bool)]) -> String {
    if items.is_empty() {
        return "\n".into();
    }
    items.iter().map(|(p, dir)| format!("{}|{}\n", if *dir { "d" } else { "f" }, p.display())).collect()
}

impl Shelf {
    pub fn load() -> Self {
        let file = file();
        let items = file.as_deref().and_then(|f| crate::store::read(f).ok().flatten()).map_or_else(Vec::new, |t| parse(&t));
        Shelf { items, file }
    }

    /// 以檔案裡最新的為準來改，其他視窗加的不會不見；存不進去時至少這個視窗看得到。
    fn edit(&mut self, f: impl Fn(&mut Vec<(PathBuf, bool)>)) -> bool {
        let Some(file) = self.file.clone() else {
            f(&mut self.items);
            return true;
        };
        let saved = crate::store::change(&file, |old| {
            if let Some(old) = old {
                self.items = parse(old);
            }
            f(&mut self.items);
            text(&self.items)
        })
        .is_ok();
        if !saved {
            f(&mut self.items);
        }
        saved
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// (路徑, 是不是資料夾)
    pub fn iter(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.items.iter().map(|(p, d)| (p.as_path(), *d))
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|x| x.0.clone()).collect()
    }

    /// 加入還沒在裡面的；回傳加了幾個，以及有沒有存成。
    pub fn add(&mut self, new: Vec<(PathBuf, bool)>) -> (usize, bool) {
        let n = new.iter().filter(|(p, _)| !self.items.iter().any(|x| x.0 == *p)).count();
        if n == 0 {
            return (0, true);
        }
        let saved = self.edit(|items| {
            for (p, dir) in &new {
                if !items.iter().any(|x| x.0 == *p) {
                    items.push((p.clone(), *dir));
                }
            }
        });
        (n, saved)
    }

    pub fn remove(&mut self, p: &Path) -> bool {
        self.edit(|items| items.retain(|x| x.0 != p))
    }

    pub fn clear(&mut self) -> bool {
        self.edit(Vec::clear)
    }

    /// 本程式搬移或改名之後跟著走；`leaving` 裡的（從暫存籃整批搬走的）真的搬走了就拿掉。
    pub fn moved(&mut self, pairs: &[(PathBuf, PathBuf)], leaving: &mut HashSet<PathBuf>) -> bool {
        let gone: Vec<PathBuf> = pairs.iter().filter(|(from, _)| leaving.remove(from)).map(|(from, _)| from.clone()).collect();
        let touched = |p: &Path| gone.iter().any(|g| g == p) || pairs.iter().any(|(from, _)| crate::tags::under(p, from).is_some());
        if !self.items.iter().any(|x| touched(&x.0)) {
            return true;
        }
        self.edit(|items| {
            items.retain(|x| !gone.contains(&x.0));
            for (p, _) in items.iter_mut() {
                for (from, to) in pairs {
                    if let Some(r) = crate::tags::under(p, from) {
                        *p = if r.as_os_str().is_empty() { to.clone() } else { to.join(r) };
                        break;
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("explorer-shelf-{name}-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&f);
        f
    }

    #[test]
    fn kept_after_restart_and_shared() {
        let f = temp("restart");
        let mut a = Shelf { items: vec![], file: Some(f.clone()) };
        // 沒有副檔名的檔案要記成檔案，不是資料夾
        assert_eq!(a.add(vec![(r"C:\x\LICENSE".into(), false), (r"C:\x\dest".into(), true)]), (2, true));
        assert_eq!(a.add(vec![(r"C:\x\LICENSE".into(), false)]), (0, true));
        let mut b = Shelf { items: parse(&std::fs::read_to_string(&f).unwrap()), file: Some(f.clone()) };
        assert_eq!(b.iter().collect::<Vec<_>>(), vec![(Path::new(r"C:\x\LICENSE"), false), (Path::new(r"C:\x\dest"), true)]);
        // 另一個視窗加的，這個視窗改的時候不會不見
        b.add(vec![(r"D:\從別的視窗".into(), false)]);
        a.remove(Path::new(r"C:\x\dest"));
        assert_eq!(a.paths(), vec![PathBuf::from(r"C:\x\LICENSE"), PathBuf::from(r"D:\從別的視窗")]);
        a.clear();
        assert!(a.is_empty() && std::fs::read_to_string(&f).unwrap() == "\n");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn follows_moves() {
        let mut s = Shelf { items: vec![(r"C:\a\b.txt".into(), false), (r"C:\c.txt".into(), false)], file: None };
        let mut leaving = HashSet::new();
        assert!(s.moved(&[(r"C:\a".into(), r"D:\a".into())], &mut leaving));
        assert_eq!(s.paths(), vec![PathBuf::from(r"D:\a\b.txt"), PathBuf::from(r"C:\c.txt")]);
        // 從暫存籃整批搬走的，搬好就拿掉
        leaving.insert(r"C:\c.txt".into());
        s.moved(&[(r"C:\c.txt".into(), r"E:\c.txt".into())], &mut leaving);
        assert_eq!(s.paths(), vec![PathBuf::from(r"D:\a\b.txt")]);
        assert!(leaving.is_empty());
    }

    #[test]
    fn bad_lines_are_skipped() {
        assert_eq!(parse("d|C:\\a\nx|C:\\b\nf|\nf|C:\\c\nf|C:\\c\n"), vec![(r"C:\a".into(), true), (r"C:\c".into(), false)]);
    }
}
