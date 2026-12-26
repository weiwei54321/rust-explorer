//! 往下讀整個資料夾的背景工作：資料夾大小、空間分析、尋找重複檔案。
//!
//! 一律不跟隨捷徑連結（junction、symlink），也不讀網路位置，否則可能沒完沒了。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Context;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

use super::hash::{self, Algorithm};
use super::listing::lock;
use super::places;

const REPARSE: u32 = 0x400;
/// 內容只在雲端，讀取會觸發下載
const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

pub fn allowed(p: &Path) -> bool {
    !places::is_remote(p) && !places::wsl_missing(p) && super::zipfs::inside(p).is_none()
}

struct Found {
    path: PathBuf,
    name: String,
    dir: bool,
    size: u64,
    modified: Option<SystemTime>,
    attributes: u32,
}

/// 一層內容；讀不到就當作空的（權限不足的系統資料夾很常見）。
fn read(dir: &Path) -> Vec<Found> {
    let Ok(rd) = fs::read_dir(dir) else { return vec![] };
    rd.flatten()
        .filter_map(|e| {
            // Windows 上這一步不會再碰磁碟
            let m = e.metadata().ok()?;
            let a = m.file_attributes();
            let dir = m.is_dir();
            if a & REPARSE != 0 && (dir || m.file_type().is_symlink()) {
                return None;
            }
            let size = if dir { 0 } else { m.len() };
            let name = e.file_name().to_string_lossy().into_owned();
            Some(Found { path: e.path(), name, dir, size, modified: m.modified().ok(), attributes: a })
        })
        .collect()
}

// ───────────── 資料夾大小 ─────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Total {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
}

fn total(root: &Path, keep_going: impl Fn() -> bool) -> Option<Total> {
    let mut t = Total::default();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        if !keep_going() {
            return None;
        }
        for f in read(&d) {
            if f.dir {
                t.dirs += 1;
                todo.push(f.path);
            } else {
                t.files += 1;
                t.bytes += f.size;
            }
        }
    }
    Some(t)
}

struct Slot {
    value: Option<Total>,
    at: Instant,
    busy: bool,
    /// 上次算了多久
    took: Duration,
}

#[derive(Default)]
struct SizeState {
    queue: VecDeque<PathBuf>,
    slots: HashMap<PathBuf, Slot>,
}

struct SizeShared {
    state: Mutex<SizeState>,
    wake: Condvar,
    /// 換資料夾時加一，讓還在算的停下來
    generation: AtomicU64,
    /// 省電中：只顯示算好的，不重算也不算新的
    hold: AtomicBool,
}

/// 資料夾大小的快取與背景計算。
pub struct Sizes {
    shared: Arc<SizeShared>,
    started: OnceLock<()>,
    ctx: Context,
}

const STALE: Duration = Duration::from_secs(60);
/// 算得越久的資料夾越晚才重算：至少隔 `STALE`，或是花掉時間的這麼多倍
const STALE_TIMES: u32 = 30;
const STALE_MAX: Duration = Duration::from_secs(30 * 60);

/// 算好的大小多久之後要重算。只看得到資料夾裡面一層的變化，所以只能定時重算；
/// 但像使用者資料夾這種要讀好幾秒的，每分鐘重讀一次太耗電。
fn stale_after(took: Duration) -> Duration {
    (took * STALE_TIMES).clamp(STALE, STALE_MAX)
}

impl Sizes {
    pub fn new(ctx: &Context) -> Self {
        let shared = SizeShared {
            state: Mutex::default(),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
            hold: AtomicBool::new(false),
        };
        Sizes { shared: Arc::new(shared), started: OnceLock::new(), ctx: ctx.clone() }
    }

    /// 還沒算好時回傳 None，並排進背景工作。只對看得到的項目呼叫。
    pub fn get(&self, p: &Path) -> Option<Total> {
        let mut s = lock(&self.shared.state);
        if let Some(v) = s.slots.get(p)
            && (v.busy || v.at.elapsed() < stale_after(v.took) || self.shared.hold.load(Ordering::Relaxed))
        {
            return v.value;
        }
        if !allowed(p) || self.shared.hold.load(Ordering::Relaxed) {
            return None;
        }
        let (value, took) = s.slots.get(p).map_or((None, Duration::ZERO), |v| (v.value, v.took));
        s.slots.insert(p.to_path_buf(), Slot { value, at: Instant::now(), busy: true, took });
        s.queue.push_back(p.to_path_buf());
        drop(s);
        self.started.get_or_init(|| {
            for _ in 0..2 {
                let (sh, ctx) = (self.shared.clone(), self.ctx.clone());
                std::thread::spawn(move || size_worker(&sh, &ctx));
            }
        });
        self.shared.wake.notify_one();
        value
    }

    /// 離開資料夾：放棄還沒算完的。
    pub fn leave(&self) {
        self.shared.generation.fetch_add(1, Ordering::Relaxed);
        let mut s = lock(&self.shared.state);
        s.queue.clear();
        s.slots.retain(|_, v| !v.busy);
    }

    /// 省電時停下：還在算的放棄，之後只顯示算好的。
    pub fn hold(&self, on: bool) {
        self.shared.hold.store(on, Ordering::Relaxed);
        if on {
            self.leave();
        }
    }

    /// 使用者要求重新整理：全部重算，但先保留舊值免得畫面閃爍。
    pub fn refresh(&self) {
        self.leave();
        let old = Instant::now().checked_sub(STALE_MAX).unwrap_or_else(Instant::now);
        lock(&self.shared.state).slots.values_mut().for_each(|v| v.at = old);
    }
}

fn size_worker(sh: &SizeShared, ctx: &Context) {
    loop {
        let (p, generation) = {
            let mut s = lock(&sh.state);
            loop {
                if let Some(p) = s.queue.pop_front() {
                    break (p, sh.generation.load(Ordering::Relaxed));
                }
                s = sh.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let start = Instant::now();
        let t = total(&p, || sh.generation.load(Ordering::Relaxed) == generation);
        let took = start.elapsed();
        let mut s = lock(&sh.state);
        if s.slots.len() > 20_000 {
            s.slots.retain(|_, v| v.busy);
        }
        if let (Some(t), Some(v)) = (t, s.slots.get_mut(&p)) {
            *v = Slot { value: Some(t), at: Instant::now(), busy: false, took };
        }
        drop(s);
        // 一次完成很多個小資料夾時，不必每個都重畫
        ctx.request_repaint_after(Duration::from_millis(60));
    }
}

// ───────────── 可取消的工作 ─────────────

#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    cancel: AtomicBool,
}

impl Progress {
    pub fn keep_going(&self) -> bool {
        !self.cancel.load(Ordering::Relaxed)
    }
}

/// 丟掉這個值就會取消背景工作。
pub struct Task<T> {
    pub progress: Arc<Progress>,
    rx: Receiver<T>,
}

impl<T: Send + 'static> Task<T> {
    pub fn start(ctx: &Context, work: impl FnOnce(&Progress) -> T + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let progress = Arc::new(Progress::default());
        let (p, ctx) = (progress.clone(), ctx.clone());
        // 掃描是遞迴的，路徑很深時預設的堆疊可能不夠
        let _ = std::thread::Builder::new().stack_size(32 << 20).spawn(move || {
            let _ = tx.send(work(&p));
            ctx.request_repaint();
        });
        Task { progress, rx }
    }
    pub fn poll(&self) -> Option<T> {
        self.rx.try_recv().ok()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

// ───────────── 空間分析 ─────────────

#[derive(Debug, Default)]
pub struct Node {
    pub name: String,
    /// None = 很多小項目合在一起
    pub path: Option<PathBuf>,
    pub bytes: u64,
    pub files: u64,
    /// 由大到小
    pub children: Vec<Node>,
}

/// 每層只留最大的這些，其餘合併；整顆磁碟掃下來記憶體才不會爆掉
const KEEP: usize = 60;
/// 比這小的資料夾不留內容
const DETAIL: u64 = 256 << 10;

pub fn tree(root: &Path, p: &Progress) -> Node {
    level(root, p, true)
}

fn level(root: &Path, p: &Progress, top: bool) -> Node {
    let mut kids = vec![];
    if p.keep_going() {
        for f in read(root) {
            if f.dir {
                kids.push(Node { name: f.name, ..level(&f.path, p, false) });
            } else {
                p.files.fetch_add(1, Ordering::Relaxed);
                p.bytes.fetch_add(f.size, Ordering::Relaxed);
                kids.push(Node { name: f.name, path: Some(f.path), bytes: f.size, files: 1, children: vec![] });
            }
        }
    }
    let (bytes, files) = kids.iter().fold((0, 0), |a, k| (a.0 + k.bytes, a.1 + k.files));
    if bytes < DETAIL && !top {
        kids.clear();
    }
    kids.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    if kids.len() > KEEP {
        let rest = kids.split_off(KEEP);
        let sum = rest.iter().fold((0, 0), |a, k| (a.0 + k.bytes, a.1 + k.files));
        kids.push(Node { name: trf!("其他 {} 個項目", rest.len()), bytes: sum.0, files: sum.1, ..Node::default() });
    }
    kids.shrink_to_fit();
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    Node { name, path: Some(root.to_path_buf()), bytes, files, children: kids }
}

// ───────────── 重複檔案 ─────────────

/// 掃描當時看到的檔案
#[derive(Clone, Debug)]
pub struct Seen {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl Seen {
    /// 檔案還在，而且掃描後沒有被改過。會碰磁碟。
    pub fn unchanged(&self) -> bool {
        fs::symlink_metadata(&self.path).is_ok_and(|m| {
            m.is_file() && m.len() == self.size && self.modified.is_some() && m.modified().ok() == self.modified
        })
    }
}

#[derive(Debug)]
pub struct Same {
    pub size: u64,
    pub files: Vec<Seen>,
}

/// 可以安全刪掉勾選的（true）檔案：它們都沒變，而且至少有一個沒勾的也沒變。
pub fn still_same(files: &[(Seen, bool)]) -> bool {
    files.iter().filter(|f| f.1).all(|f| f.0.unchanged()) && files.iter().any(|f| !f.1 && f.0.unchanged())
}

/// (磁碟區, 檔案編號)；同一個檔案的硬連結會相同
fn file_id(p: &Path) -> Option<(u32, u64)> {
    let f = fs::File::open(p).ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.ok()?;
    Some((i.dwVolumeSerialNumber, u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow)))
}

/// 先比大小，再比開頭 64 KB，最後才比整個檔案。回傳由浪費最多空間的排起。
pub fn duplicates(root: &Path, p: &Progress) -> Vec<Same> {
    let mut by_size: HashMap<u64, Vec<Seen>> = HashMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        if !p.keep_going() {
            return vec![];
        }
        for f in read(&d) {
            if f.dir {
                if !matches!(f.name.as_str(), "$Recycle.Bin" | "$RECYCLE.BIN" | "System Volume Information") {
                    todo.push(f.path);
                }
            } else if f.size > 0 && f.attributes & CLOUD == 0 {
                p.files.fetch_add(1, Ordering::Relaxed);
                by_size.entry(f.size).or_default().push(Seen { path: f.path, size: f.size, modified: f.modified });
            }
        }
    }
    const HEAD: u64 = 64 << 10;
    let split = |v: Vec<Seen>, limit: u64| {
        let mut m: HashMap<Vec<u8>, Vec<Seen>> = HashMap::new();
        for f in v {
            let tick = |n| {
                p.bytes.fetch_add(n, Ordering::Relaxed);
                p.keep_going()
            };
            if let Ok(h) = hash::file(&f.path, &[Algorithm::Sha256], limit, tick) {
                m.entry(h.into_iter().next().unwrap_or_default()).or_default().push(f);
            }
        }
        m.into_values().filter(|v| v.len() > 1)
    };
    let mut out = vec![];
    for (size, v) in by_size.into_iter().filter(|(_, v)| v.len() > 1) {
        for v in split(v, HEAD) {
            let groups: Vec<_> = if size <= HEAD { vec![v] } else { split(v, u64::MAX).collect() };
            for mut files in groups {
                files.sort_by_key(|f| (f.path.as_os_str().len(), f.path.clone()));
                // 硬連結是同一份資料，刪掉也不會多出空間
                let mut ids = HashSet::new();
                files.retain(|f| file_id(&f.path).is_none_or(|id| ids.insert(id)));
                if files.len() > 1 {
                    out.push(Same { size, files });
                }
            }
        }
        if !p.keep_going() {
            return vec![];
        }
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.size * (s.files.len() as u64 - 1)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_folders_wait_longer() {
        assert_eq!(stale_after(Duration::ZERO), STALE);
        assert_eq!(stale_after(Duration::from_millis(500)), STALE);
        assert_eq!(stale_after(Duration::from_secs(4)), Duration::from_secs(120));
        assert_eq!(stale_after(Duration::from_secs(600)), STALE_MAX);
    }

    #[test]
    fn held_sizes_do_not_scan() {
        let ctx = Context::default();
        let sizes = Sizes::new(&ctx);
        let dir = std::env::temp_dir();
        sizes.hold(true);
        assert_eq!(sizes.get(&dir), None);
        assert!(lock(&sizes.shared.state).queue.is_empty() && sizes.started.get().is_none());
        sizes.hold(false);
        assert_eq!(sizes.get(&dir), None);
        assert!(lock(&sizes.shared.state).slots.contains_key(&dir));
    }

    #[test]
    fn sizes_tree_duplicates() {
        let d = std::env::temp_dir().join(format!("explorer-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/b")).unwrap();
        let big = vec![7u8; 300 << 10];
        let mut other = big.clone();
        // 開頭相同、結尾不同，一定要讀完整個檔案才分得出來
        *other.last_mut().unwrap() = 8;
        fs::write(d.join("1.bin"), &big).unwrap();
        fs::write(d.join("a/2.bin"), &big).unwrap();
        fs::write(d.join("a/b/3.bin"), &other).unwrap();
        fs::write(d.join("a/s.txt"), "x").unwrap();
        fs::write(d.join("a/t.txt"), "x").unwrap();
        fs::write(d.join("a/u.txt"), "y").unwrap();
        fs::write(d.join("a/empty1"), "").unwrap();
        fs::write(d.join("a/empty2"), "").unwrap();

        let t = total(&d, || true).unwrap();
        assert_eq!((t.bytes, t.files, t.dirs), (3 * (300 << 10) + 3, 8, 2));
        assert_eq!(total(&d, || false), None);

        let p = Progress::default();
        let n = tree(&d, &p);
        assert_eq!((n.bytes, n.files), (t.bytes, 8));
        assert_eq!(n.children[0].name, "a");
        assert_eq!(n.children[0].children.len(), 7);
        // 最上層再小也要列出內容，下一層才省略
        fs::create_dir_all(d.join("tiny/in")).unwrap();
        fs::write(d.join("tiny/in/v.txt"), "vv").unwrap();
        let n = tree(&d.join("tiny"), &p);
        assert_eq!((n.children.len(), n.children[0].children.len()), (1, 0));

        // 硬連結不算重複
        fs::hard_link(d.join("1.bin"), d.join("a/b/link.bin")).unwrap();
        fs::hard_link(d.join("a/b/3.bin"), d.join("a/b/link3.bin")).unwrap();
        let same = duplicates(&d, &Progress::default());
        assert_eq!(same.len(), 2);
        let paths = |s: &Same| s.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&same[0]), [d.join("1.bin"), d.join("a").join("2.bin")]);
        assert_eq!(same[1].files.len(), 2);

        // 掃描後有變動的不能刪
        let ticked = |s: &Same| s.files.iter().cloned().enumerate().map(|(i, f)| (f, i > 0)).collect::<Vec<_>>();
        let (big, small) = (ticked(&same[0]), ticked(&same[1]));
        assert!(still_same(&big) && still_same(&small));
        assert!(!still_same(&big.iter().map(|f| (f.0.clone(), true)).collect::<Vec<_>>()));
        fs::remove_file(d.join("1.bin")).unwrap();
        assert!(!still_same(&big), "保留的那份不見了");
        let edited = fs::File::options().write(true).open(&small[1].0.path).unwrap();
        edited.set_modified(SystemTime::now() + Duration::from_secs(5)).unwrap();
        drop(edited);
        assert!(!still_same(&small), "要刪的那份改過了");
        fs::remove_dir_all(&d).unwrap();
    }
}
