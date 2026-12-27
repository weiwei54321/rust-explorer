//! 往下讀整個資料夾的背景工作：資料夾大小、空間分析、尋找重複檔案。
//!
//! 一律不跟隨捷徑連結（junction、symlink），也不讀網路位置，否則可能沒完沒了。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::Context;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

use super::hash::{self, Algorithm};
use super::listing::{self, lock};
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

/// 資料夾大小算到哪裡了；給要說明原因的地方（快速預覽）用。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeState {
    Ready(Total),
    /// 正在算，到目前為止數到的
    Counting(Total),
    /// 排隊中，還沒開始
    Waiting,
    /// 省電中，不計算
    Held,
    /// 捷徑連結（junction、symlink），不跟進去算
    Link,
    /// 網路位置、ZIP 裡面：不計算
    Skipped,
}

/// 算大小時順便記下往下幾層子資料夾的大小，點進去時就不必再讀一次
const SUB_DEPTH: usize = 2;
/// 一個資料夾最多順便記下這麼多個子資料夾，記住的名額才不會被一個大資料夾佔滿
const SUB_MAX: usize = 500;

/// 往下數整個資料夾，`run` 隨時記下進度；`keep_going` 回傳 false 就放棄。
/// 一層就可能有幾十萬個項目，所以邊讀邊加，只留下子資料夾的路徑。
/// 順便算出往下 `SUB_DEPTH` 層每個子資料夾的大小（最多 `SUB_MAX` 個）。
fn total(root: &Path, run: &Run, keep_going: impl Fn() -> bool) -> Option<(Total, Vec<(PathBuf, Total)>)> {
    let mut t = Total::default();
    let mut subs: Vec<(PathBuf, Total)> = vec![];
    // 資料夾、在第幾層、它算在 `subs` 裡的哪幾個底下
    let mut todo: Vec<(PathBuf, usize, [Option<usize>; SUB_DEPTH])> = vec![(root.to_path_buf(), 0, [None; SUB_DEPTH])];
    let mut seen = 0u32;
    while let Some((d, depth, up)) = todo.pop() {
        if !keep_going() {
            return None;
        }
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen = seen.wrapping_add(1);
            if seen.is_multiple_of(2048) {
                if !keep_going() {
                    return None;
                }
                run.show(&t);
            }
            // Windows 上這一步不會再碰磁碟
            let Ok(m) = e.metadata() else { continue };
            let redirected = m.file_attributes() & REPARSE != 0;
            if m.is_dir() {
                // 與 `read` 相同：雲端之類重新導向的資料夾不進去
                if !redirected {
                    t.dirs += 1;
                    for &i in up.iter().flatten() {
                        subs[i].1.dirs += 1;
                    }
                    let mut mine = up;
                    if depth < SUB_DEPTH && subs.len() < SUB_MAX {
                        mine[depth] = Some(subs.len());
                        subs.push((e.path(), Total::default()));
                    }
                    todo.push((e.path(), depth + 1, mine));
                }
            } else if !(redirected && m.file_type().is_symlink()) {
                t.files += 1;
                t.bytes += m.len();
                for &i in up.iter().flatten() {
                    subs[i].1.files += 1;
                    subs[i].1.bytes += m.len();
                }
            }
        }
        run.show(&t);
    }
    Some((t, subs))
}

/// 子資料夾自己算大概要多久：照項目數的比例分。決定多久之後重算。
fn share(took: Duration, part: Total, whole: Total) -> Duration {
    let n = |t: Total| (t.files + t.dirs + 1) as f64;
    took.mul_f64((n(part) / n(whole)).min(1.0))
}

/// 正在算的那一次：進度與停止。
#[derive(Default)]
struct Run {
    stop: AtomicBool,
    /// 讓位給快速預覽要的資料夾：停下後重新排隊
    bumped: AtomicBool,
    bytes: AtomicU64,
    files: AtomicU64,
    dirs: AtomicU64,
}

impl Run {
    fn show(&self, t: &Total) {
        self.bytes.store(t.bytes, Ordering::Relaxed);
        self.files.store(t.files, Ordering::Relaxed);
        self.dirs.store(t.dirs, Ordering::Relaxed);
    }

    fn so_far(&self) -> Total {
        Total {
            bytes: self.bytes.load(Ordering::Relaxed),
            files: self.files.load(Ordering::Relaxed),
            dirs: self.dirs.load(Ordering::Relaxed),
        }
    }

    fn halt(&self, bump: bool) {
        if bump {
            self.bumped.store(true, Ordering::SeqCst);
        }
        self.stop.store(true, Ordering::SeqCst);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

struct Slot {
    value: Option<Total>,
    at: Instant,
    /// `value` 是什麼時候算好的；存到硬碟用
    got: Option<SystemTime>,
    /// 不管多久前算的，下次要時都重算（重新整理、從硬碟讀回的舊數字）
    old: bool,
    busy: bool,
    /// 上次算了多久
    took: Duration,
    /// 快速預覽在等，排在清單前面
    urgent: bool,
    /// 清單的「大小」欄也要
    listed: bool,
    /// 是捷徑連結，不計算
    link: bool,
    /// 正在算的話，它的進度
    run: Option<Arc<Run>>,
}

impl Slot {
    fn asked(value: Option<Total>, took: Duration, got: Option<SystemTime>, urgent: bool) -> Self {
        let at = Instant::now();
        Slot { value, at, got, old: false, busy: true, took, urgent, listed: !urgent, link: false, run: None }
    }

    fn fresh(&self) -> bool {
        !self.old && self.at.elapsed() < stale_after(self.took)
    }
}

/// 同時最多算幾個資料夾；同一顆機械硬碟上一次只算一個
const WORKERS: usize = 2;
/// 記憶體裡最少留這麼多個資料夾的大小，設定只限制存到硬碟的數量
const SLOTS_MIN: usize = 20_000;

#[derive(Default)]
struct Board {
    /// 快速預覽要的，先算
    urgent: VecDeque<PathBuf>,
    queue: VecDeque<PathBuf>,
    slots: HashMap<PathBuf, Slot>,
    /// 正在算的，以及它在哪顆機械硬碟上
    running: Vec<(PathBuf, Option<u32>)>,
    /// 磁碟機代號 → 機械硬碟編號；SSD 和查不到的是 None
    disks: HashMap<char, Option<u32>>,
}

impl Board {
    fn disk(&mut self, p: &Path) -> Option<u32> {
        let c = listing::drive_letter(p)?;
        *self.disks.entry(c).or_insert_with(|| spinning_disk(c))
    }

    /// 這顆機械硬碟上已經有一個在算了。
    /// 資料已在系統快取時兩個同時算會快一些（D:\ 整個清單約 28 秒 vs 50 秒），
    /// 但沒在快取時讀寫頭會來回跳，所以刻意一次一個；預覽要的會插隊。
    fn disk_busy(&self, disk: Option<u32>) -> bool {
        disk.is_some() && self.running.iter().any(|r| r.1 == disk)
    }

    fn line(&mut self, urgent: bool) -> &mut VecDeque<PathBuf> {
        if urgent { &mut self.urgent } else { &mut self.queue }
    }

    /// 下一個可以開始算的：預覽要的優先。同一顆機械硬碟一次只算一個，兩個一起算磁頭會來回跑，反而都變慢。
    fn next(&mut self) -> Option<PathBuf> {
        for urgent in [true, false] {
            let mut i = 0;
            while let Some(p) = self.line(urgent).get(i).cloned() {
                if !self.slots.get(&p).is_some_and(|s| s.busy && s.run.is_none()) {
                    // 已經不需要，或已經有人在算
                    self.line(urgent).remove(i);
                    continue;
                }
                let disk = self.disk(&p);
                if self.running.len() < WORKERS && !self.disk_busy(disk) {
                    self.line(urgent).remove(i);
                    self.running.push((p.clone(), disk));
                    return Some(p);
                }
                i += 1;
            }
        }
        None
    }

    /// 預覽要的 `p` 剛排進來：被清單要的擋住時（同一顆機械硬碟正在算別的，或兩條都在忙），請那個先讓位。
    fn make_way(&mut self, p: &Path) {
        let disk = self.disk(p);
        let same_disk = self.disk_busy(disk);
        if !same_disk && self.running.len() < WORKERS {
            return;
        }
        let victim = self
            .running
            .iter()
            .filter(|r| !same_disk || r.1 == disk)
            .find_map(|r| self.slots.get(&r.0).filter(|s| !s.urgent).and_then(|s| s.run.clone()));
        if let Some(run) = victim {
            run.halt(true);
        }
    }

    /// 算別的資料夾時順便得到的大小。正在算的和捷徑連結不動；排隊等著算的就不必算了。
    fn learn(&mut self, p: PathBuf, total: Total, took: Duration, got: SystemTime) {
        if self.slots.get(&p).is_some_and(|v| v.run.is_some() || v.link) {
            return;
        }
        let at = Instant::now();
        let v = Slot {
            value: Some(total),
            at,
            got: Some(got),
            old: false,
            busy: false,
            took,
            urgent: false,
            listed: false,
            link: false,
            run: None,
        };
        self.slots.insert(p, v);
    }

    /// 記太多時丟掉最久沒更新的；正在算或排隊的不動。
    /// 記憶體裡至少留 `SLOTS_MIN` 個，存到硬碟的才照設定（`keep`）。
    fn trim(&mut self, keep: usize) {
        let limit = keep.max(SLOTS_MIN);
        // 多留一些再整理，才不會每算完一個就排序一次
        if self.slots.len() <= limit + limit / 4 {
            return;
        }
        let mut idle: Vec<(Instant, PathBuf)> =
            self.slots.iter().filter(|(_, v)| !v.busy).map(|(p, v)| (v.at, p.clone())).collect();
        idle.sort_unstable_by_key(|x| x.0);
        let extra = self.slots.len().saturating_sub(limit);
        for (_, p) in idle.into_iter().take(extra) {
            self.slots.remove(&p);
        }
    }

    /// 預覽不再需要 `p`。清單也要的話改回一般順序，否則停下來。
    fn forget(&mut self, p: &Path) {
        let Some(v) = self.slots.get_mut(p).filter(|v| v.urgent) else { return };
        v.urgent = false;
        if !v.busy {
            return;
        }
        let (listed, run, value) = (v.listed, v.run.clone(), v.value);
        if listed {
            if let Some(i) = self.urgent.iter().position(|q| q == p) {
                self.urgent.remove(i);
                self.queue.push_back(p.to_path_buf());
            }
            return;
        }
        if let Some(r) = run {
            r.halt(false);
        }
        self.urgent.retain(|q| q != p);
        match value {
            // 留著舊的數字，但下次要時重算
            Some(_) => {
                if let Some(v) = self.slots.get_mut(p) {
                    (v.busy, v.run, v.old) = (false, None, true);
                }
            }
            None => _ = self.slots.remove(p),
        }
    }
}

struct SizeShared {
    state: Mutex<Board>,
    wake: Condvar,
    /// 換資料夾時加一，讓還在算的停下來
    generation: AtomicU64,
    /// 省電中：只顯示算好的，不重算也不算新的
    hold: AtomicBool,
    started: OnceLock<()>,
    ctx: Context,
    /// 算好的存在這裡，下次啟動先顯示；None = 不存（測試）
    file: Option<PathBuf>,
    /// 有新算好的還沒存
    dirty: AtomicBool,
    saved_at: Mutex<Instant>,
    /// 最多存幾個資料夾（設定）
    keep: AtomicUsize,
}

impl SizeShared {
    /// `urgent`：快速預覽要的，排在清單前面。
    fn ask(self: &Arc<Self>, p: &Path, urgent: bool) -> SizeState {
        let held = self.hold.load(Ordering::Relaxed);
        let mut s = lock(&self.state);
        if let Some(v) = s.slots.get_mut(p)
            && (v.busy || held || v.fresh())
        {
            if v.busy && !urgent {
                v.listed = true;
            }
            let promote = v.busy && urgent && !v.urgent;
            if promote {
                v.urgent = true;
            }
            let waiting = v.run.is_none();
            let state = match (v.value, &v.run) {
                (Some(t), _) => SizeState::Ready(t),
                _ if v.link => SizeState::Link,
                (None, Some(r)) => SizeState::Counting(r.so_far()),
                (None, None) if held && !v.busy => SizeState::Held,
                (None, None) => SizeState::Waiting,
            };
            if promote && waiting {
                if let Some(i) = s.queue.iter().position(|q| q == p) {
                    s.queue.remove(i);
                }
                s.urgent.push_front(p.to_path_buf());
                s.make_way(p);
                drop(s);
                self.wake.notify_all();
            }
            return state;
        }
        if !allowed(p) {
            return SizeState::Skipped;
        }
        if held {
            return SizeState::Held;
        }
        let (value, took, got) = s.slots.get(p).map_or((None, Duration::ZERO, None), |v| (v.value, v.took, v.got));
        s.slots.insert(p.to_path_buf(), Slot::asked(value, took, got, urgent));
        if urgent {
            s.urgent.push_front(p.to_path_buf());
            s.make_way(p);
        } else {
            s.queue.push_back(p.to_path_buf());
        }
        drop(s);
        self.started.get_or_init(|| {
            for _ in 0..WORKERS {
                let sh = self.clone();
                std::thread::spawn(move || size_worker(&sh));
            }
        });
        self.wake.notify_all();
        value.map_or(SizeState::Waiting, SizeState::Ready)
    }
}

/// 資料夾大小的快取與背景計算。複製出來的共用同一份。
#[derive(Clone)]
pub struct Sizes {
    shared: Arc<SizeShared>,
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
    /// 不存到硬碟（測試用）
    #[cfg(test)]
    pub fn new(ctx: &Context) -> Self {
        Self::with_file(ctx, None, KEEP_SIZES)
    }

    /// 讀回上次存的大小，之後算好的也存進 `sizes_file()`，最多 `keep` 個資料夾。
    pub fn stored(ctx: &Context, keep: usize) -> Self {
        Self::with_file(ctx, sizes_file(), keep)
    }

    fn with_file(ctx: &Context, file: Option<PathBuf>, keep: usize) -> Self {
        let mut board = Board::default();
        if let Some(text) = file.as_deref().and_then(|f| crate::store::read(f).ok().flatten()) {
            let now = SystemTime::now();
            let mut kept = parse_kept(&text);
            // 設定改小了：只讀最近算的
            kept.sort_by_key(|k| std::cmp::Reverse(k.got));
            kept.truncate(keep);
            for k in kept {
                let age = now.duration_since(k.got).unwrap_or_default();
                let at = Instant::now().checked_sub(age);
                let slot = Slot {
                    value: Some(k.total),
                    at: at.unwrap_or_else(Instant::now),
                    got: Some(k.got),
                    // 開機沒多久時算不出那麼早的時間點，就當作舊的
                    old: at.is_none(),
                    busy: false,
                    took: k.took,
                    urgent: false,
                    listed: false,
                    link: false,
                    run: None,
                };
                board.slots.insert(k.path, slot);
            }
        }
        let shared = SizeShared {
            state: Mutex::new(board),
            wake: Condvar::new(),
            generation: AtomicU64::new(0),
            hold: AtomicBool::new(false),
            started: OnceLock::new(),
            ctx: ctx.clone(),
            file,
            dirty: AtomicBool::new(false),
            saved_at: Mutex::new(Instant::now()),
            keep: AtomicUsize::new(keep),
        };
        Sizes { shared: Arc::new(shared) }
    }

    /// 設定改了最多存幾個資料夾
    pub fn set_keep(&self, keep: usize) {
        self.shared.keep.store(keep, Ordering::Relaxed);
    }

    /// 空間分析算完了：`root` 和往下 `SUB_DEPTH` 層的資料夾大小都記下來，清單裡就不必再算一次。
    /// `took` 是整個分析花的時間。
    pub fn learn_tree(&self, root: &Node, took: Duration) {
        let Some(path) = &root.path else { return };
        // 與 `size_worker` 相同：網路位置和捷徑連結不記
        if !allowed(path) || fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
            return;
        }
        let (whole, got) = (root.total(), SystemTime::now());
        let mut s = lock(&self.shared.state);
        let mut todo = vec![(root, 0)];
        while let Some((n, depth)) = todo.pop() {
            if let Some(p) = n.path.as_ref().filter(|_| n.dir) {
                s.learn(p.clone(), n.total(), share(took, n.total(), whole), got);
            }
            if depth < SUB_DEPTH {
                todo.extend(n.children.iter().map(|c| (c, depth + 1)));
            }
        }
        s.trim(self.shared.keep.load(Ordering::Relaxed));
        drop(s);
        self.shared.dirty.store(true, Ordering::Relaxed);
        self.shared.ctx.request_repaint();
    }

    /// 把算好的大小存起來（和其他視窗存的合併）。關閉視窗時呼叫；平常背景會定時存。
    pub fn save(&self) {
        self.shared.save();
    }

    /// 還沒算好時回傳 None，並排進背景工作。只對看得到的項目呼叫。
    pub fn get(&self, p: &Path) -> Option<Total> {
        match self.shared.ask(p, false) {
            SizeState::Ready(t) => Some(t),
            _ => None,
        }
    }

    /// 快速預覽正在看 `p`：排到清單前面。丟掉回傳值就表示不再需要，只有預覽要的計算會停下來。
    pub fn watch(&self, p: &Path) -> Watch {
        Watch { shared: self.shared.clone(), path: p.to_path_buf() }
    }

    /// 離開資料夾：放棄還沒算完的。
    pub fn leave(&self) {
        self.shared.generation.fetch_add(1, Ordering::Relaxed);
        let mut s = lock(&self.shared.state);
        s.queue.clear();
        s.urgent.clear();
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
        lock(&self.shared.state).slots.values_mut().for_each(|v| v.old = true);
    }
}

/// 快速預覽正在看的資料夾，見 `Sizes::watch`。
pub struct Watch {
    shared: Arc<SizeShared>,
    path: PathBuf,
}

impl Watch {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn state(&self) -> SizeState {
        self.shared.ask(&self.path, true)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        lock(&self.shared.state).forget(&self.path);
    }
}

fn size_worker(sh: &SizeShared) {
    loop {
        let (p, run, generation) = {
            let mut s = lock(&sh.state);
            loop {
                if let Some(p) = s.next() {
                    let run = Arc::new(Run::default());
                    if let Some(v) = s.slots.get_mut(&p) {
                        v.run = Some(run.clone());
                    }
                    break (p, run, sh.generation.load(Ordering::Relaxed));
                }
                s = sh.wake.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let start = Instant::now();
        // 一律不跟進捷徑連結：C:\ 裡指向另一顆硬碟的連結，也會讓那顆硬碟跟著轉
        let link = fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink());
        let found = if link {
            None
        } else {
            total(&p, &run, || sh.generation.load(Ordering::Relaxed) == generation && !run.stopped())
        };
        let took = start.elapsed();
        let (t, subs) = found.map_or((None, vec![]), |(t, subs)| (Some(t), subs));
        let bumped = run.bumped.load(Ordering::SeqCst) && sh.generation.load(Ordering::Relaxed) == generation;
        let now = SystemTime::now();
        let mut s = lock(&sh.state);
        s.running.retain(|r| r.0 != p);
        let mine = s.slots.get(&p).is_some_and(|v| v.run.as_ref().is_some_and(|r| Arc::ptr_eq(r, &run)));
        if mine && (link || t.is_some()) {
            let got = t.map(|_| now);
            let at = Instant::now();
            let v =
                Slot { value: t, at, got, old: false, busy: false, took, urgent: false, listed: false, link, run: None };
            s.slots.insert(p, v);
            sh.dirty.store(true, Ordering::Relaxed);
        } else if mine && bumped {
            // 讓位給預覽，等一下從頭再算（剛讀過的部分在系統快取裡，第二次快很多）
            let urgent = s.slots.get_mut(&p).map(|v| {
                v.run = None;
                v.urgent
            });
            if urgent == Some(true) { s.urgent.push_back(p) } else { s.queue.push_front(p) }
        } else if mine {
            match s.slots.get(&p).and_then(|v| v.value) {
                Some(_) => s.slots.get_mut(&p).into_iter().for_each(|v| (v.busy, v.run) = (false, None)),
                None => _ = s.slots.remove(&p),
            }
        }
        // 子資料夾是完整算過的，已經離開這個資料夾也留著
        if let Some(whole) = t
            && !subs.is_empty()
        {
            for (sub, part) in subs {
                s.learn(sub, part, share(took, part, whole), now);
            }
            sh.dirty.store(true, Ordering::Relaxed);
        }
        s.trim(sh.keep.load(Ordering::Relaxed));
        drop(s);
        sh.wake.notify_all();
        // 一次完成很多個小資料夾時，不必每個都重畫
        sh.ctx.request_repaint_after(Duration::from_millis(60));
        // 程式當掉時也不會全部白算
        if lock(&sh.saved_at).elapsed() > SAVE_EVERY {
            sh.save();
        }
    }
}

/// 背景最久多久存一次
const SAVE_EVERY: Duration = Duration::from_secs(120);
/// 硬碟上預設最多記幾個資料夾，留最近算的；設定裡可以改
pub const KEEP_SIZES: usize = 10_000;

/// 存在硬碟上的一筆大小
#[derive(Clone, Debug, PartialEq)]
struct Kept {
    path: PathBuf,
    total: Total,
    took: Duration,
    got: SystemTime,
}

fn sizes_file() -> Option<PathBuf> {
    let f = crate::settings::file()?;
    // 測試用的設定檔各自有自己的
    Some(if std::env::var_os("EXPLORER_CONFIG").is_some() { f.with_extension("sizes.txt") } else { f.with_file_name("sizes.txt") })
}

/// 一行一筆：「位元組|檔案數|資料夾數|算了幾毫秒|算好的時間（秒）|路徑」。路徑不會有「|」。
fn parse_kept(text: &str) -> Vec<Kept> {
    let mut v = vec![];
    for line in text.lines() {
        let f: Vec<&str> = line.splitn(6, '|').collect();
        let [bytes, files, dirs, took, got, path] = f[..] else { continue };
        let (Ok(bytes), Ok(files), Ok(dirs), Ok(took), Ok(got)) =
            (bytes.parse(), files.parse(), dirs.parse(), took.parse::<u64>(), got.parse::<u64>())
        else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        v.push(Kept {
            path: path.into(),
            total: Total { bytes, files, dirs },
            took: Duration::from_millis(took),
            got: SystemTime::UNIX_EPOCH + Duration::from_secs(got),
        });
    }
    v
}

/// 同一個資料夾留最新的，最多 `keep` 筆。空的也留一個換行，`store` 才分得出不是寫到一半。
fn kept_text(mut v: Vec<Kept>, keep: usize) -> String {
    v.sort_by_key(|k| std::cmp::Reverse(k.got));
    let mut seen = HashSet::new();
    let mut out = String::new();
    for k in v.into_iter().filter(|k| seen.insert(k.path.to_string_lossy().to_lowercase())).take(keep) {
        let secs = k.got.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let t = k.total;
        out += &format!("{}|{}|{}|{}|{}|{}\n", t.bytes, t.files, t.dirs, k.took.as_millis(), secs, k.path.display());
    }
    if out.is_empty() { "\n".into() } else { out }
}

impl SizeShared {
    fn save(&self) {
        *lock(&self.saved_at) = Instant::now();
        let Some(file) = &self.file else { return };
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        let mine: Vec<Kept> = lock(&self.state)
            .slots
            .iter()
            .filter(|(_, v)| !v.link)
            .filter_map(|(p, v)| Some(Kept { path: p.clone(), total: v.value?, took: v.took, got: v.got? }))
            .collect();
        let merged = |old: Option<&str>| {
            let mut all = parse_kept(old.unwrap_or_default());
            all.extend(mine);
            kept_text(all, self.keep.load(Ordering::Relaxed))
        };
        if crate::store::change(file, merged).is_err() {
            // 下次再試
            self.dirty.store(true, Ordering::Relaxed);
        }
    }
}

/// 磁碟機在機械硬碟上的話回傳硬碟編號（同一顆硬碟一次只算一個資料夾）；SSD 和查不到的是 None。
pub(super) fn spinning_disk(letter: char) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
        OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty, VOLUME_DISK_EXTENTS,
    };
    unsafe {
        // 不要求任何存取權：只問裝置資訊，不必系統管理員，也不會讓硬碟轉起來
        let name = windows::core::HSTRING::from(format!(r"\\.\{letter}:"));
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let h = CreateFileW(&name, 0, share, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            ..Default::default()
        };
        let mut seek = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut n = 0u32;
        let (q_at, q_len) = ((&raw const q).cast(), size_of_val(&q) as u32);
        let asked = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(q_at),
            q_len,
            Some((&raw mut seek).cast()),
            size_of_val(&seek) as u32,
            Some(&mut n),
            None,
        );
        let r = (asked.is_ok() && seek.IncursSeekPenalty != 0).then(|| {
            let mut ext = VOLUME_DISK_EXTENTS::default();
            let got = DeviceIoControl(
                h,
                IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                None,
                0,
                Some((&raw mut ext).cast()),
                size_of_val(&ext) as u32,
                Some(&mut n),
                None,
            );
            // 跨好幾顆硬碟的磁碟區查不出單一編號，就當作自己一顆
            if got.is_ok() && ext.NumberOfDiskExtents == 1 { ext.Extents[0].DiskNumber } else { 0x1_0000 + letter as u32 }
        });
        let _ = CloseHandle(h);
        r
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
    /// 底下有幾個資料夾（不算自己）
    pub dirs: u64,
    /// 是資料夾；檔案和合併的小項目是 false
    pub dir: bool,
    /// 由大到小
    pub children: Vec<Node>,
}

impl Node {
    fn total(&self) -> Total {
        Total { bytes: self.bytes, files: self.files, dirs: self.dirs }
    }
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
                kids.push(Node { name: f.name, path: Some(f.path), bytes: f.size, files: 1, ..Node::default() });
            }
        }
    }
    let sum = |v: &[Node]| v.iter().fold((0, 0, 0), |a, k| (a.0 + k.bytes, a.1 + k.files, a.2 + k.dirs + u64::from(k.dir)));
    let (bytes, files, dirs) = sum(&kids[..]);
    if bytes < DETAIL && !top {
        kids.clear();
    }
    kids.sort_by(|a, b| b.bytes.cmp(&a.bytes));
    if kids.len() > KEEP {
        let rest = kids.split_off(KEEP);
        let (b, f, d) = sum(&rest[..]);
        kids.push(Node { name: trf!("其他 {} 個項目", rest.len()), bytes: b, files: f, dirs: d, ..Node::default() });
    }
    kids.shrink_to_fit();
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    Node { name, path: Some(root.to_path_buf()), bytes, files, dirs, dir: true, children: kids }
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
        // 預覽要能說出「省電中」，而不是一直說正在計算
        assert_eq!(sizes.watch(&dir).state(), SizeState::Held);
        assert!(lock(&sizes.shared.state).queue.is_empty() && sizes.shared.started.get().is_none());
        sizes.hold(false);
        assert_eq!(sizes.get(&dir), None);
        assert!(lock(&sizes.shared.state).slots.contains_key(&dir));
    }

    fn board(disks: &[(char, Option<u32>)]) -> Board {
        let mut b = Board::default();
        b.disks.extend(disks.iter().copied());
        b
    }

    /// 與 `SizeShared::ask` 排隊的方式相同，但不開執行緒
    fn ask(b: &mut Board, p: &str, urgent: bool) {
        let p = PathBuf::from(p);
        b.slots.insert(p.clone(), Slot::asked(None, Duration::ZERO, None, urgent));
        if urgent {
            b.urgent.push_front(p.clone());
            b.make_way(&p);
        } else {
            b.queue.push_back(p);
        }
    }

    /// 像工作執行緒那樣拿下一個開始算
    fn start(b: &mut Board) -> Option<String> {
        let p = b.next()?;
        b.slots.get_mut(&p).unwrap().run = Some(Arc::new(Run::default()));
        Some(p.to_string_lossy().into_owned())
    }

    fn run_of(b: &Board, p: &str) -> Arc<Run> {
        b.slots[Path::new(p)].run.clone().unwrap()
    }

    /// 像工作執行緒那樣收尾：讓位的重新排隊
    fn finish(b: &mut Board, p: &str) {
        b.running.retain(|r| r.0 != Path::new(p));
        let v = b.slots.get_mut(Path::new(p)).unwrap();
        let bumped = v.run.take().unwrap().bumped.load(Ordering::SeqCst);
        if bumped {
            b.queue.push_front(p.into());
        } else {
            b.slots.remove(Path::new(p));
        }
    }

    #[test]
    fn one_folder_at_a_time_per_spinning_disk() {
        // D: 和 E: 是同一顆機械硬碟的兩個磁碟區，C: 是 SSD
        let mut b = board(&[('D', Some(1)), ('E', Some(1)), ('C', None)]);
        for p in [r"D:\a", r"E:\b", r"C:\c", r"C:\d"] {
            ask(&mut b, p, false);
        }
        assert_eq!(start(&mut b).as_deref(), Some(r"D:\a"));
        // E:\b 要等同一顆硬碟上的 D:\a；SSD 上的可以一起算
        assert_eq!(start(&mut b).as_deref(), Some(r"C:\c"));
        assert_eq!(start(&mut b), None, "兩條都在忙");
        finish(&mut b, r"D:\a");
        assert_eq!(start(&mut b).as_deref(), Some(r"E:\b"));
        finish(&mut b, r"C:\c");
        assert_eq!(start(&mut b).as_deref(), Some(r"C:\d"));
    }

    #[test]
    fn preview_goes_first_and_list_work_steps_aside() {
        let mut b = board(&[('D', Some(1))]);
        ask(&mut b, r"D:\big", false);
        ask(&mut b, r"D:\other", false);
        assert_eq!(start(&mut b).as_deref(), Some(r"D:\big"));
        let big = run_of(&b, r"D:\big");
        // 預覽要同一顆硬碟上的資料夾：正在算的清單項目先停下來讓位
        ask(&mut b, r"D:\small", true);
        assert!(big.stopped() && big.bumped.load(Ordering::SeqCst));
        assert_eq!(start(&mut b), None, "停下來之前硬碟還在忙");
        finish(&mut b, r"D:\big");
        assert_eq!(start(&mut b).as_deref(), Some(r"D:\small"));
        // 讓位的排回最前面，預覽的算完就輪到它
        finish(&mut b, r"D:\small");
        assert_eq!(start(&mut b).as_deref(), Some(r"D:\big"));

        // SSD：還有空的執行緒就不必讓位；兩條都忙時才請清單的讓
        let mut b = board(&[('C', None)]);
        ask(&mut b, r"C:\list", false);
        assert_eq!(start(&mut b).as_deref(), Some(r"C:\list"));
        ask(&mut b, r"C:\p", true);
        assert!(!run_of(&b, r"C:\list").stopped());
        assert_eq!(start(&mut b).as_deref(), Some(r"C:\p"));
        ask(&mut b, r"C:\q", true);
        assert!(run_of(&b, r"C:\list").stopped(), "清單的讓位");
        assert!(!run_of(&b, r"C:\p").stopped(), "預覽的不互相搶");
    }

    #[test]
    fn preview_only_work_stops_when_the_preview_moves_on() {
        let mut b = board(&[('D', Some(1))]);
        ask(&mut b, r"D:\p", true);
        assert_eq!(start(&mut b).as_deref(), Some(r"D:\p"));
        let run = run_of(&b, r"D:\p");
        b.forget(Path::new(r"D:\p"));
        assert!(run.stopped() && !run.bumped.load(Ordering::SeqCst));
        assert!(!b.slots.contains_key(Path::new(r"D:\p")));

        // 清單也要的不停，只是不再優先
        ask(&mut b, r"D:\q", true);
        b.slots.get_mut(Path::new(r"D:\q")).unwrap().listed = true;
        b.forget(Path::new(r"D:\q"));
        assert!(b.urgent.is_empty() && b.queue.contains(&PathBuf::from(r"D:\q")));
        assert!(b.slots[Path::new(r"D:\q")].busy);
    }

    /// 等背景算完
    fn settled(w: &Watch) -> SizeState {
        for _ in 0..200 {
            match w.state() {
                SizeState::Waiting | SizeState::Counting(_) => std::thread::sleep(Duration::from_millis(25)),
                s => return s,
            }
        }
        panic!("算不完：{}", w.path().display());
    }

    #[test]
    fn saved_sizes_round_trip() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let k = |p: &str, bytes, got| Kept {
            path: p.into(),
            total: Total { bytes, files: 2, dirs: 1 },
            took: Duration::from_millis(1500),
            got: at(got),
        };
        let v = vec![k(r"C:\a", 10, 100), k(r"D:\有 空白\b", 20, 300), k(r"c:\A", 5, 50)];
        let text = kept_text(v.clone(), KEEP_SIZES);
        // 同一個資料夾（不分大小寫）只留最新的，新的排前面
        assert_eq!(parse_kept(&text), vec![k(r"D:\有 空白\b", 20, 300), k(r"C:\a", 10, 100)]);
        // 設定改小時留最近算的
        assert_eq!(parse_kept(&kept_text(v, 1)), vec![k(r"D:\有 空白\b", 20, 300)]);
        assert_eq!(kept_text(vec![], KEEP_SIZES), "\n");
        // 壞掉的行略過
        assert_eq!(parse_kept("x|1|2|3|4|C:\\a\n1|2|3|4|5|\n1|2|3\n").len(), 0);
        let many: Vec<Kept> = (0..KEEP_SIZES as u64 + 5).map(|i| k(&format!(r"C:\{i}"), i, i)).collect();
        assert_eq!(parse_kept(&kept_text(many, KEEP_SIZES)).len(), KEEP_SIZES);
    }

    #[test]
    fn saved_sizes_show_at_once() {
        let d = std::env::temp_dir().join(format!("explorer-scan-saved-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("fresh")).unwrap();
        fs::create_dir_all(d.join("old")).unwrap();
        let file = d.join("sizes.txt");
        let now = SystemTime::now();
        let mut kept = vec![
            Kept { path: d.join("fresh"), total: Total { bytes: 7, files: 1, dirs: 0 }, took: Duration::ZERO, got: now },
            Kept {
                path: d.join("old"),
                total: Total { bytes: 9, files: 1, dirs: 0 },
                took: Duration::ZERO,
                got: now - Duration::from_secs(3600),
            },
        ];
        // 其他視窗存的
        let other = PathBuf::from(r"Z:\別的視窗");
        kept.push(Kept { path: other.clone(), total: Total::default(), took: Duration::ZERO, got: now });
        fs::write(&file, kept_text(kept, KEEP_SIZES)).unwrap();

        let ctx = Context::default();
        let sizes = Sizes::with_file(&ctx, Some(file.clone()), KEEP_SIZES);
        // 剛算過的直接用，不必重算
        assert_eq!(sizes.get(&d.join("fresh")), Some(Total { bytes: 7, files: 1, dirs: 0 }));
        assert!(sizes.shared.started.get().is_none() && lock(&sizes.shared.state).queue.is_empty());
        // 舊的先顯示舊數字，同時排進去重算
        assert_eq!(sizes.get(&d.join("old")), Some(Total { bytes: 9, files: 1, dirs: 0 }));
        assert!(sizes.shared.started.get().is_some());
        let busy = || lock(&sizes.shared.state).slots.get(&d.join("old")).is_some_and(|v| v.busy);
        for _ in 0..200 {
            if !busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(sizes.get(&d.join("old")), Some(Total::default()));
        sizes.save();
        let saved = parse_kept(&fs::read_to_string(&file).unwrap());
        let find = |p: &Path| saved.iter().find(|k| k.path == p).map(|k| k.total);
        assert_eq!(find(&d.join("old")), Some(Total::default()), "重算後的存回去");
        assert_eq!(find(&d.join("fresh")).map(|t| t.bytes), Some(7));
        assert_eq!(find(&other), Some(Total::default()), "其他視窗存的不能不見");
        // 測試用的 Sizes 不寫任何檔案
        Sizes::new(&ctx).save();
        let _ = fs::remove_dir_all(&d);
    }

    /// 等 `p` 算完
    fn wait_done(sizes: &Sizes, p: &Path) {
        let busy = || lock(&sizes.shared.state).slots.get(p).is_some_and(|v| v.busy);
        for _ in 0..400 {
            if !busy() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("{} 一直沒算完", p.display());
    }

    #[test]
    fn sub_folders_known_after_parent() {
        let d = std::env::temp_dir().join(format!("explorer-scan-subs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("x/y/z")).unwrap();
        fs::write(d.join("x/1.bin"), [1u8; 10]).unwrap();
        fs::write(d.join("x/y/z/2.bin"), [1u8; 5]).unwrap();
        let sizes = Sizes::new(&Context::default());
        assert_eq!(sizes.get(&d), None);
        wait_done(&sizes, &d);
        assert_eq!(sizes.get(&d), Some(Total { bytes: 15, files: 2, dirs: 3 }));
        // 下兩層不必再算
        let (x, y) = (d.join("x"), d.join("x").join("y"));
        let z = y.join("z");
        assert_eq!(sizes.get(&x), Some(Total { bytes: 15, files: 2, dirs: 2 }));
        assert_eq!(sizes.get(&y), Some(Total { bytes: 5, files: 1, dirs: 1 }));
        let idle = |p: &Path| lock(&sizes.shared.state).slots.get(p).is_some_and(|v| !v.busy);
        assert!(idle(&x) && idle(&y));
        // 第三層照常排隊去算
        assert_eq!(sizes.get(&z), None);
        wait_done(&sizes, &z);
        assert_eq!(sizes.get(&z), Some(Total { bytes: 5, files: 1, dirs: 0 }));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn sub_folders_are_capped() {
        let d = std::env::temp_dir().join(format!("explorer-scan-cap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for i in 0..SUB_MAX + 20 {
            fs::create_dir_all(d.join(format!("{i}"))).unwrap();
        }
        let (t, subs) = total(&d, &Run::default(), || true).unwrap();
        assert_eq!(t.dirs, (SUB_MAX + 20) as u64);
        assert_eq!(subs.len(), SUB_MAX);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn disk_map_sizes_are_learned() {
        let d = std::env::temp_dir().join(format!("explorer-scan-map-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("a/b/c")).unwrap();
        // 空間分析不列出很小的資料夾的內容，要夠大才看得到下兩層
        fs::write(d.join("a/b/c/1.bin"), vec![1u8; 300 << 10]).unwrap();
        fs::write(d.join("a/2.bin"), [1u8; 3]).unwrap();
        let sizes = Sizes::new(&Context::default());
        sizes.learn_tree(&tree(&d, &Progress::default()), Duration::from_secs(1));
        let (t, subs) = total(&d, &Run::default(), || true).unwrap();
        assert_eq!(sizes.get(&d), Some(t));
        for (p, part) in subs {
            assert_eq!(sizes.get(&p), Some(part), "{}", p.display());
        }
        // 沒有因此去讀磁碟
        assert!(sizes.shared.started.get().is_none());
        // 第三層沒有記
        assert_eq!(lock(&sizes.shared.state).slots.len(), 3);
        assert!(!lock(&sizes.shared.state).slots.contains_key(&d.join("a").join("b").join("c")));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn trim_drops_oldest() {
        let mut b = Board::default();
        let start = Instant::now();
        let n = SLOTS_MIN + SLOTS_MIN / 4 + 1;
        for i in 0..n {
            let p = PathBuf::from(format!(r"C:\{i}"));
            b.learn(p.clone(), Total::default(), Duration::ZERO, SystemTime::now());
            b.slots.get_mut(&p).unwrap().at = start + Duration::from_millis(i as u64);
        }
        // 最舊的那個正在排隊：不能丟
        b.slots.get_mut(Path::new(r"C:\0")).unwrap().busy = true;
        b.trim(KEEP_SIZES);
        assert_eq!(b.slots.len(), SLOTS_MIN);
        assert!(b.slots.contains_key(Path::new(r"C:\0")));
        assert!(!b.slots.contains_key(Path::new(r"C:\1")));
        assert!(b.slots.contains_key(&PathBuf::from(format!(r"C:\{}", n - 1))));
        // 設定比最少的還多時照設定
        let mut b = Board::default();
        for i in 0..SLOTS_MIN * 2 {
            b.learn(PathBuf::from(format!(r"C:\{i}")), Total::default(), Duration::ZERO, SystemTime::now());
        }
        b.trim(SLOTS_MIN * 2);
        assert_eq!(b.slots.len(), SLOTS_MIN * 2);
    }

    #[test]
    fn links_are_not_followed() {
        let d = std::env::temp_dir().join(format!("explorer-scan-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("real")).unwrap();
        fs::write(d.join("real/x.bin"), vec![1u8; 1000]).unwrap();
        // junction 不需要系統管理員或開發人員模式
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(d.join("link"))
            .arg(d.join("real"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));

        let sizes = Sizes::new(&Context::default());
        assert_eq!(settled(&sizes.watch(&d.join("link"))), SizeState::Link);
        let one = Total { bytes: 1000, files: 1, dirs: 0 };
        assert_eq!(settled(&sizes.watch(&d.join("real"))), SizeState::Ready(one));
        // 上一層也不把連結裡的算進去
        assert_eq!(settled(&sizes.watch(&d)), SizeState::Ready(Total { dirs: 1, ..one }));
        fs::remove_dir(d.join("link")).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn disk_kind_can_be_asked_without_admin() {
        // 結果看機器，只確認問得到也不會當掉；不存在的磁碟機回答 None
        let _ = spinning_disk('C');
        let used = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
        if let Some(free) = (0..26).rev().find(|i| used & (1 << i) == 0) {
            assert_eq!(spinning_disk((b'A' + free as u8) as char), None);
        }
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

        let run = Run::default();
        let (t, subs) = total(&d, &run, || true).unwrap();
        assert_eq!((t.bytes, t.files, t.dirs), (3 * (300 << 10) + 3, 8, 2));
        assert_eq!(run.so_far(), t, "進度最後就是結果");
        assert!(total(&d, &Run::default(), || false).is_none());
        // 順便算出的子資料夾
        let a = Total { bytes: 2 * (300 << 10) + 3, files: 7, dirs: 1 };
        let b = Total { bytes: 300 << 10, files: 1, dirs: 0 };
        let mut subs = subs;
        subs.sort_by(|x, y| x.0.cmp(&y.0));
        assert_eq!(subs, [(d.join("a"), a), (d.join("a").join("b"), b)]);

        let p = Progress::default();
        let n = tree(&d, &p);
        assert_eq!((n.bytes, n.files, n.dirs, n.dir), (t.bytes, 8, 2, true));
        assert_eq!(n.children[0].name, "a");
        assert_eq!(n.children[0].children.len(), 7);
        // 空間分析和資料夾大小算出來的要一樣
        assert_eq!(n.children[0].total(), a);
        assert!(n.children.iter().any(|c| c.name == "1.bin" && !c.dir));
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
