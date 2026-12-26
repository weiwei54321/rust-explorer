//! 把 .zip 當成唯讀資料夾瀏覽：列出內容、搜尋、把選取的項目解到指定的資料夾。
//!
//! ZIP 裡的項目用「假路徑」表示，例如 `C:\下載\a.zip\資料夾\檔案.txt`。這種路徑只能拿來顯示，
//! 任何會碰磁碟的動作都要先用 `inside()` 檢查。

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use zip::ZipArchive;
use zip::result::ZipError;

use super::listing::{self, lock};
use super::ops;
use crate::model::{Entry, EntryKind, Location};

type Archive = ZipArchive<BufReader<File>>;

// ───────────── 假路徑 ─────────────

static OPENED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
/// 沒開過任何 ZIP 時，`inside()` 不必付出任何代價
static ANY: AtomicBool = AtomicBool::new(false);

/// 記下瀏覽過的 ZIP，之後才認得出它裡面的假路徑。
pub fn remember(file: &Path) {
    lock(&OPENED).insert(file.to_path_buf());
    ANY.store(true, Ordering::Relaxed);
}

/// `p` 是某個瀏覽過的 ZIP「裡面」的項目時，回傳那個 ZIP。
pub fn inside(p: &Path) -> Option<PathBuf> {
    if !ANY.load(Ordering::Relaxed) {
        return None;
    }
    let known = lock(&OPENED);
    p.ancestors().skip(1).find(|a| known.contains(*a)).map(Path::to_path_buf)
}

pub fn is_zip(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
}

/// 一般路徑若落在 ZIP 裡（或本身就是 ZIP 檔），換成對應的 ZIP 位置。
pub fn locate(p: &Path) -> Option<Location> {
    if let Some(file) = inside(p) {
        let inner = p.strip_prefix(&file).ok()?.to_path_buf();
        return Some(Location::Zip { file, inner });
    }
    let local = !super::places::is_remote(p) && !super::places::wsl_missing(p);
    (local && is_zip(p) && p.is_file()).then(|| Location::Zip { file: p.to_path_buf(), inner: PathBuf::new() })
}

// ───────────── 讀取目錄 ─────────────

struct Item {
    index: usize,
    /// 以 `\` 分隔、可安全當成 Windows 檔名的相對路徑
    name: String,
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
}

fn message(e: &ZipError) -> String {
    match e {
        ZipError::Io(e) => match e.raw_os_error() {
            Some(2 | 3) => tr!("找不到這個壓縮檔。它可能已被移動、重新命名或刪除。").into(),
            Some(5) => tr!("您沒有存取這個壓縮檔的權限。").into(),
            Some(32 | 33) => tr!("這個壓縮檔正由另一個程式使用中。").into(),
            Some(112) => tr!("磁碟空間不足。").into(),
            _ => tr!("壓縮檔的內容已損毀。").into(),
        },
        ZipError::CompressionMethodNotSupported(_) => {
            tr!("這個壓縮檔使用了無法直接讀取的壓縮方式，請改用「全部解壓縮」。").into()
        }
        ZipError::InvalidPassword | ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) => {
            tr!("壓縮檔受密碼保護，無法在這裡開啟內容。").into()
        }
        _ => tr!("這不是有效的 ZIP 壓縮檔，或是檔案已損毀。").into(),
    }
}

fn open(file: &Path) -> Result<Archive, String> {
    let f = File::open(file).map_err(|e| message(&ZipError::Io(e)))?;
    ZipArchive::new(BufReader::new(f)).map_err(|e| message(&e))
}

/// 檔名編碼：先當 UTF-8，不合法才用系統字碼頁（繁中 Windows 早期壓的檔是 Big5）。
fn decode(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_owned(),
        Err(_) => ops::from_acp(raw),
    }
}

/// 把一段名稱變成合法的 Windows 檔名。
fn safe_part(s: &str) -> String {
    let mut t: String =
        s.chars().map(|c| if c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c }).collect();
    let keep = t.trim_end_matches([' ', '.']).len();
    if keep < t.len() {
        t = format!("{}{}", &t[..keep], "_".repeat(t[keep..].chars().count()));
    }
    let stem = t.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && n != "0");
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") {
        t.insert(0, '_');
    }
    t
}

/// 統一成 `資料夾\檔名`；含「..」的項目可能想寫到外面去，整個略過。
fn safe_name(raw: &str) -> Option<String> {
    let mut out = String::new();
    for part in raw.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            return None;
        }
        if !out.is_empty() {
            out.push('\\');
        }
        out += &safe_part(part);
    }
    (!out.is_empty()).then_some(out)
}

fn items(zip: &Archive) -> Vec<Item> {
    let mut v = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let Ok(e) = zip.by_index_data(index) else { continue };
        let raw = decode(e.name_raw());
        let Some(name) = safe_name(&raw) else { continue };
        let modified = e.last_modified().and_then(|t| {
            listing::local_time([t.year(), t.month().into(), t.day().into(), t.hour().into(), t.minute().into(), t.second().into()])
        });
        v.push(Item { index, name, dir: raw.ends_with(['/', '\\']), size: e.size(), modified });
    }
    v
}

/// `name` 相對於資料夾 `dir` 的剩餘部分；不在裡面時為 None。不分大小寫。
fn below<'a>(name: &'a str, dir: &str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(name);
    }
    let mut it = name.char_indices();
    for d in dir.chars() {
        let (_, c) = it.next()?;
        if c != d && !c.to_lowercase().eq(d.to_lowercase()) {
            return None;
        }
    }
    it.next().and_then(|(i, c)| (c == '\\').then(|| &name[i + 1..]))
}

fn entry(full: PathBuf, name: &str, dir: bool, item: Option<&Item>) -> Entry {
    let ext = listing::lower_ext(name.as_ref());
    Entry {
        name: name.to_owned(),
        path: full,
        kind: if dir { EntryKind::Folder } else { EntryKind::File },
        size: item.filter(|_| !dir).map(|i| i.size),
        modified: item.and_then(|i| i.modified),
        created: None,
        type_name: if dir { listing::type_name("", true) } else { listing::type_name(&ext, false) },
        hidden: false,
        drive: None,
    }
}

/// 整個壓縮檔的檔案清單：(路徑, 大小, 是不是資料夾)。
pub fn outline(file: &Path) -> Result<Vec<(String, u64, bool)>, String> {
    let mut v: Vec<_> = items(&open(file)?).into_iter().map(|i| (i.name, i.size, i.dir)).collect();
    v.sort_by_cached_key(|i| i.0.to_lowercase());
    Ok(v)
}

/// 列出一層。
pub(super) fn list(file: &Path, inner: &Path, mut push: impl FnMut(Entry) -> bool) -> Result<(), String> {
    let all = items(&open(file)?);
    let dir = inner.to_string_lossy();
    let root = file.join(inner);
    let mut found = dir.is_empty();
    // 有些壓縮檔不記錄資料夾本身，要從檔案的路徑推出來
    let mut folders: HashMap<String, (String, Option<usize>)> = HashMap::new();
    let mut files = HashSet::new();
    for (n, i) in all.iter().enumerate() {
        found |= i.dir && i.name.to_lowercase() == dir.to_lowercase();
        let Some(rest) = below(&i.name, &dir) else { continue };
        found = true;
        match rest.split_once('\\') {
            Some((first, _)) => _ = folders.entry(first.to_lowercase()).or_insert_with(|| (first.to_owned(), None)),
            None if i.dir => {
                folders.entry(rest.to_lowercase()).or_insert_with(|| (rest.to_owned(), None)).1 = Some(n);
            }
            None => {
                if files.insert(rest) && !push(entry(root.join(rest), rest, false, Some(i))) {
                    return Ok(());
                }
            }
        }
    }
    if !found {
        return Err(tr!("壓縮檔裡已經沒有這個資料夾。").into());
    }
    for (name, at) in folders.into_values() {
        if !push(entry(root.join(&name), &name, true, at.map(|n| &all[n]))) {
            break;
        }
    }
    Ok(())
}

/// 在 `inner` 底下找名稱符合的項目。
pub(super) fn search(
    file: &Path,
    inner: &Path,
    matches: impl Fn(&str) -> bool,
    mut push: impl FnMut(Entry) -> bool,
) -> Result<(), String> {
    let all = items(&open(file)?);
    let dir = inner.to_string_lossy();
    let mut seen = HashSet::new();
    for i in &all {
        let Some(rest) = below(&i.name, &dir) else { continue };
        let skip = i.name.len() - rest.len();
        let ends = rest.match_indices('\\').map(|(k, _)| (k, true)).chain([(rest.len(), i.dir)]);
        for (k, is_dir) in ends {
            let full = &i.name[..skip + k];
            let name = full.rsplit('\\').next().unwrap_or(full);
            if matches(name) && seen.insert(full.to_lowercase()) {
                let own = (k == rest.len()).then_some(i);
                if !push(entry(file.join(full), name, is_dir, own)) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

// ───────────── 解出選取的項目 ─────────────

/// 把 `wanted`（ZIP 內的假路徑）連同子項目解到空資料夾 `dest`。回傳最上層的路徑。
pub(super) fn extract(
    file: &Path,
    wanted: &[PathBuf],
    dest: &Path,
    stop: impl Fn() -> bool,
) -> Result<Vec<PathBuf>, String> {
    let mut zip = open(file)?;
    let all = items(&zip);
    // 選取的項目本身（小寫）→ 去掉多長的上層路徑
    let wanted: HashMap<String, usize> = wanted
        .iter()
        .filter_map(|p| p.strip_prefix(file).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .map(|s| (s.to_lowercase(), s.rfind('\\').map_or(0, |i| i + 1)))
        .collect();
    let owner = |name: &str| {
        let lower = name.to_lowercase();
        lower.match_indices('\\').map(|(k, _)| k).chain([lower.len()]).find_map(|k| wanted.get(&lower[..k]).copied())
    };
    let mut top: Vec<PathBuf> = vec![];
    for i in &all {
        if stop() {
            return Err(tr!("已取消").into());
        }
        let Some(cut) = owner(&i.name) else { continue };
        // 大小寫轉換可能改變長度，切在字元邊界外就保守地用完整路徑
        let rel = Path::new(i.name.get(cut..).unwrap_or(&i.name));
        let mut out = dest.join(rel);
        if i.dir {
            fs::create_dir_all(&out).map_err(|e| message(&ZipError::Io(e)))?;
        } else {
            if let Some(d) = out.parent() {
                fs::create_dir_all(d).map_err(|e| message(&ZipError::Io(e)))?;
            }
            out = write_one(&mut zip, i, out, &stop)?;
        }
        if let Ok(r) = out.strip_prefix(dest)
            && let Some(first) = r.components().next()
        {
            let t = dest.join(first);
            if !top.contains(&t) {
                top.push(t);
            }
        }
    }
    if top.is_empty() { Err(tr!("壓縮檔裡已經沒有這些項目。").into()) } else { Ok(top) }
}

fn write_one(zip: &mut Archive, i: &Item, want: PathBuf, stop: &impl Fn() -> bool) -> Result<PathBuf, String> {
    let io = |e: std::io::Error| message(&ZipError::Io(e));
    let mut src = zip.by_index(i.index).map_err(|e| message(&e))?;
    // ZIP 裡可以有只差大小寫的兩個檔案，Windows 放不下，後面的換個名字
    let (mut path, mut n) = (want.clone(), 1);
    let mut f = loop {
        match File::create_new(&path) {
            Ok(f) => break f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => {
                n += 1;
                let stem = want.file_stem().unwrap_or_default().to_string_lossy();
                let ext = want.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                path = want.with_file_name(format!("{stem} ({n}){ext}"));
            }
            Err(e) => return Err(io(e)),
        }
    };
    let mut buf = vec![0u8; 128 << 10];
    let mut total = 0u64;
    loop {
        if stop() {
            return Err(tr!("已取消").into());
        }
        let k = src.read(&mut buf).map_err(io)?;
        if k == 0 {
            break;
        }
        total += k as u64;
        // 內容比宣稱的還大：檔案已損毀，或是故意要塞滿磁碟
        if total > i.size {
            return Err(tr!("壓縮檔的內容已損毀。").into());
        }
        f.write_all(&buf[..k]).map_err(io)?;
    }
    if let Some(t) = i.modified {
        let _ = f.set_modified(t);
    }
    Ok(path)
}

// ───────────── 暫存 ─────────────

fn temp_root() -> PathBuf {
    std::env::temp_dir().join("RustExplorer-zip")
}

/// 建立一個新的空暫存資料夾，幾天後由 `clean_temp` 清掉。
pub(super) fn new_temp() -> std::io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = temp_root().join(format!("{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    // 行程編號會重複使用，舊的同名資料夾可能還在
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 解到新的暫存資料夾，用來開啟或複製。`read_only`：開啟的是副本，改了也不會存回 ZIP，
/// 設成唯讀讓編輯器提醒使用者另存新檔。
pub fn extract_to_temp(file: &Path, wanted: &[PathBuf], read_only: bool) -> Result<Vec<PathBuf>, String> {
    let dir = new_temp().map_err(|e| message(&ZipError::Io(e)))?;
    let r = extract(file, wanted, &dir, || false);
    match &r {
        Ok(top) => {
            ops::mark_of_the_web(file, &dir);
            for p in top.iter().filter(|p| read_only && p.is_file()) {
                if let Ok(m) = fs::metadata(p) {
                    let mut perm = m.permissions();
                    perm.set_readonly(true);
                    let _ = fs::set_permissions(p, perm);
                }
            }
        }
        Err(_) => _ = fs::remove_dir_all(&dir),
    }
    r
}

/// 清掉幾天前留下的暫存。只動我們自己建立的資料夾；在背景執行緒呼叫。
pub fn clean_temp() {
    const KEEP: Duration = Duration::from_secs(3 * 24 * 3600);
    let Ok(rd) = fs::read_dir(temp_root()) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > KEEP));
        if old {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(n: &str) -> Self {
            let d = std::env::temp_dir().join(format!("explorer-zipfs-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Tmp(d)
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make(at: &Path, files: &[(&str, &[u8])]) {
        let mut z = zip::ZipWriter::new(File::create(at).unwrap());
        for (n, data) in files {
            z.start_file(*n, SimpleFileOptions::default()).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }

    fn names(file: &Path, inner: &str) -> Vec<String> {
        let mut v = vec![];
        list(file, Path::new(inner), |e| {
            v.push(format!("{}{}", e.name, if e.is_dir() { "\\" } else { "" }));
            true
        })
        .unwrap();
        v.sort();
        v
    }

    #[test]
    fn browse_search_extract() {
        let t = Tmp::new("browse");
        let f = t.0.join("a.zip");
        // 沒有資料夾項目，也混用兩種分隔符號
        make(&f, &[("讀我.txt", b"hi"), ("圖/一.png", b"1"), ("圖\\深\\二.png", b"22"), ("圖/深/三.txt", b"333")]);
        assert_eq!(names(&f, ""), ["圖\\", "讀我.txt"]);
        assert_eq!(names(&f, "圖"), ["一.png", "深\\"]);
        assert_eq!(names(&f, r"圖\深"), ["三.txt", "二.png"]);
        assert!(list(&f, Path::new("沒有"), |_| true).is_err());

        let mut hits = vec![];
        search(&f, Path::new(""), |n| n.contains(".png") || n == "深", |e| {
            hits.push(e.path.strip_prefix(&f).unwrap().display().to_string());
            true
        })
        .unwrap();
        hits.sort();
        assert_eq!(hits, [r"圖\一.png", r"圖\深", r"圖\深\二.png"]);

        let out = t.0.join("out");
        fs::create_dir(&out).unwrap();
        let top = extract(&f, &[f.join(r"圖\深"), f.join("讀我.txt")], &out, || false).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(fs::read(out.join(r"深\二.png")).unwrap(), b"22");
        assert_eq!(fs::read(out.join("讀我.txt")).unwrap(), b"hi");
        assert!(!out.join("圖").exists() && !out.join("一.png").exists());
        assert!(extract(&f, &[f.join("沒有")], &out, || false).is_err());
    }

    #[test]
    fn hostile_names_stay_inside() {
        assert_eq!(safe_name("../../x"), None);
        assert_eq!(safe_name("a/../../x"), None);
        assert_eq!(safe_name("/etc/passwd").as_deref(), Some(r"etc\passwd"));
        assert_eq!(safe_name("C:/Windows/x.dll").as_deref(), Some(r"C_\Windows\x.dll"));
        assert_eq!(safe_name("a.txt:stream").as_deref(), Some("a.txt_stream"));
        assert_eq!(safe_name("con.txt").as_deref(), Some("_con.txt"));
        assert_eq!(safe_name("com1").as_deref(), Some("_com1"));
        assert_eq!(safe_name("common").as_deref(), Some("common"));
        assert_eq!(safe_name("x. .").as_deref(), Some("x___"));

        let t = Tmp::new("hostile");
        let f = t.0.join("a.zip");
        make(&f, &[("../跑出去.txt", b"x"), ("好.txt", b"ok"), ("好.TXT", b"ok2")]);
        let out = t.0.join("out");
        fs::create_dir(&out).unwrap();
        assert_eq!(names(&f, "").len(), 2);
        extract(&f, &[f.join("好.txt")], &out, || false).unwrap();
        // 只差大小寫的兩個檔案都要留下來
        assert_eq!(fs::read_dir(&out).unwrap().count(), 2);
        assert!(!t.0.join("跑出去.txt").exists());
    }

    #[test]
    fn broken_and_cancelled() {
        let t = Tmp::new("broken");
        let f = t.0.join("a.zip");
        fs::write(&f, b"not a zip").unwrap();
        assert!(list(&f, Path::new(""), |_| true).unwrap_err().contains("有效"));
        make(&f, &[("a.txt", b"x")]);
        assert!(extract(&f, &[f.join("a.txt")], &t.0, || true).is_err());
    }

    #[test]
    fn pseudo_paths() {
        let t = Tmp::new("pseudo");
        let f = t.0.join("b.ZIP");
        make(&f, &[("d/a.txt", b"x")]);
        assert_eq!(locate(&f), Some(Location::Zip { file: f.clone(), inner: PathBuf::new() }));
        remember(&f);
        assert_eq!(inside(&f), None);
        assert_eq!(inside(&f.join(r"d\a.txt")), Some(f.clone()));
        assert_eq!(locate(&f.join("d")), Some(Location::Zip { file: f.clone(), inner: "d".into() }));
        assert_eq!(locate(&t.0), None);
    }
}
