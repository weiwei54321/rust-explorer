//! 自訂插件在主程式這一側：何時執行、結果交給誰、開著的面板、等使用者確認的事、暫時改過的外觀。
//!
//! 腳本在背景執行緒跑，要做的事經由頻道送回來；app.rs 每次更新時呼叫 `tick` 取出要處理的結果。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{Context, Event};

use crate::addons::{self, Addon, Addons, Hotkey, Marker, On, Perm};
use crate::backend::dialog::Pick;
use crate::backend::zipfs;
use crate::look::{self, Look};
use crate::model::{Action, AppState};
use crate::script::{self, Answer, Call, Due, Job, Place, Plan, Question, Say, Step, Value, Values, View};
use crate::widget;

/// 同一個插件兩次自動執行至少隔這麼久
const GAP: Duration = Duration::from_secs(2);
/// 連續失敗幾次就關掉
const MAX_FAILS: u32 = 3;
/// 一分鐘內自動更動檔案超過這個次數，多半是自己觸發了自己
const MAX_CHANGES: usize = 10;
const MAX_MANUAL: usize = 4;
/// 超過時限這麼久還沒結束，就當作停不下來了
const STUCK: Duration = Duration::from_secs(10);
/// 一個插件最多留幾件等確認的事
const MAX_PENDING: usize = 10;

/// 一次執行要用到的東西；等使用者同意時先放在這裡
#[derive(Clone, Debug)]
pub struct Start {
    pub id: String,
    pub folder: Option<PathBuf>,
    pub selected: Vec<PathBuf>,
    call: Call,
    answer: Answer,
    auto: bool,
    /// 使用者同意時看到的網域；None = 沒有問過
    agreed: Option<Vec<String>>,
}

pub enum Waiting {
    Plan(Plan),
    /// 能讀檔案又能連網，執行前要先同意
    Start(Start),
}

pub struct Pending {
    pub serial: u64,
    pub id: String,
    pub what: Waiting,
}

pub struct Panel {
    pub id: String,
    pub view: View,
    /// 目前填的內容，介面直接改這裡
    pub values: Values,
    pub granted: Vec<PathBuf>,
    /// 腳本給的初始值；沒變的話，重畫時保留使用者填的
    given: Values,
}

/// 正在替哪一格選資料夾
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Ask(String),
    Panel(String, Place, String),
}

/// 要 app.rs 處理的結果
pub enum Outcome {
    /// 直接執行
    Plan(Plan),
    Confirm(Plan),
    Ask(Question),
    Gate(Start),
    /// (文字, 是不是錯誤)
    Toast(String, bool),
}

enum Msg {
    Say(Say),
    Done(Result<Plan, String>),
}

struct Running {
    serial: u64,
    id: String,
    auto: bool,
    /// 什麼都沒做時不必提醒
    silent: bool,
    stop: Arc<AtomicBool>,
    due: Due,
    /// 第一次看到它超過時限的時間；電腦睡眠醒來時，時限早就過了但它才剛要停
    late: Option<Instant>,
    mark: Option<Marker>,
}

impl Running {
    /// 最晚該結束的時間；None = 正在等使用者
    fn due(&self) -> Option<Instant> {
        self.due.lock().ok().and_then(|d| *d)
    }
}

/// 每個插件自動執行的紀錄
#[derive(Default)]
struct Track {
    fails: u32,
    last: Option<Instant>,
    /// 最近幾次自動更動檔案的時間
    changes: Vec<Instant>,
    timer: Option<Instant>,
}

struct Queued {
    id: String,
    on: On,
    folder: Option<PathBuf>,
    files: Vec<PathBuf>,
    after: Instant,
}

pub struct Host {
    pub panels: Vec<Panel>,
    pub pending: Vec<Pending>,
    channel: (mpsc::Sender<(u64, Msg)>, mpsc::Receiver<(u64, Msg)>),
    serial: u64,
    running: Vec<Running>,
    /// 已經停用或放棄、但執行緒還沒結束的；不佔名額，結果也不要了
    leaving: Vec<Running>,
    /// 等目前的視窗關掉才能給使用者看的
    out: VecDeque<Outcome>,
    looks: Vec<(String, BTreeMap<String, String>)>,
    target: RefCell<Option<Target>>,
    got: RefCell<Option<(String, PathBuf)>>,
    /// 使用者關掉的面板；自動執行不能再打開它
    closed: HashSet<(String, Place)>,
    /// 右邊的面板被拉出來變成小視窗的插件
    pub floating: HashSet<String>,
    /// 正在從右邊拉出來的面板，和滑鼠離視窗左上角多遠
    pub pulling: Option<(String, eframe::egui::Vec2)>,

    queue: Vec<Queued>,
    tracks: BTreeMap<String, Track>,
    started: bool,
    checked: bool,
    /// (分頁, 資料夾)
    seen: Option<(u64, PathBuf)>,
    /// 目前資料夾已經知道的項目；沒有插件要用時不收集
    names: Option<HashSet<PathBuf>>,
    fresh: bool,
    /// 插件自己產生的檔案，不算新出現的
    mine: HashSet<PathBuf>,
    quiet: Option<Instant>,
    selection: Option<(HashSet<PathBuf>, Instant, bool)>,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            panels: vec![],
            pending: vec![],
            channel: mpsc::channel(),
            serial: 0,
            running: vec![],
            leaving: vec![],
            out: VecDeque::new(),
            looks: vec![],
            target: RefCell::default(),
            got: RefCell::default(),
            closed: HashSet::new(),
            floating: HashSet::new(),
            pulling: None,
            queue: vec![],
            tracks: BTreeMap::new(),
            started: false,
            checked: false,
            seen: None,
            names: None,
            fresh: false,
            mine: HashSet::new(),
            quiet: None,
            selection: None,
        }
    }
}

impl Host {
    pub fn busy(&self, id: &str) -> bool {
        // 還沒真的結束就再跑一次，停不下來的會愈積愈多
        self.running.iter().chain(&self.leaving).any(|r| r.id == id)
    }

    // ───────── 外觀 ─────────

    /// 最後改外觀的插件
    pub fn look_by(&self) -> Option<&str> {
        self.looks.last().map(|l| l.0.as_str())
    }

    /// 畫面實際要用的外觀。`plain`：正在顯示安全確認或設定視窗，用使用者自己的，插件才不能讓警告看不清楚。
    pub fn look(&self, user: &Look, plain: bool) -> Look {
        let mut l = user.clone();
        if !plain {
            for (k, v) in self.looks.iter().flat_map(|l| &l.1) {
                l.set(k, v);
            }
        }
        l
    }

    pub fn reset_look(&mut self, id: &str) {
        self.looks.retain(|l| l.0 != id);
    }

    fn set_look(&mut self, id: &str, change: Option<(String, String)>) {
        let Some((k, v)) = change else { return self.reset_look(id) };
        // 最後改的排在最後，蓋過其他插件的
        let mut all = self.looks.iter().position(|l| l.0 == id).map(|i| self.looks.remove(i).1).unwrap_or_default();
        all.insert(k, v);
        self.looks.push((id.into(), all));
    }

    // ───────── 面板 ─────────

    fn show(&mut self, id: &str, view: View, auto: bool) {
        let old = self.panels.iter().position(|p| p.id == id && p.view.place == view.place);
        // 自動執行不能跳出視窗，也不能把使用者關掉的面板再打開
        if auto && old.is_none() && (view.place == Place::Window || self.closed.contains(&(id.into(), view.place))) {
            return;
        }
        let mut given = Values::default();
        widget::defaults(&view.widgets, &mut given);
        let mut p = Panel { id: id.into(), view, values: given.clone(), granted: vec![], given };
        let Some(i) = old else { return self.panels.push(p) };
        let old = &mut self.panels[i];
        for (k, v) in &mut p.values {
            if old.given.get(k) == Some(v)
                && let Some(now) = old.values.remove(k)
            {
                *v = now;
            }
        }
        p.granted = std::mem::take(&mut old.granted);
        *old = p;
    }

    /// 使用者關掉的
    pub fn close(&mut self, id: &str, place: Place) {
        self.panels.retain(|p| p.id != id || p.view.place != place);
        self.closed.insert((id.into(), place));
    }

    /// 開始選資料夾；選好後由 app.rs 呼叫 `picked`。
    pub fn pick(&self, t: Target) -> Action {
        *self.target.borrow_mut() = Some(t);
        Action::Pick(Pick::AddonFolder)
    }

    pub fn picked(&mut self, p: PathBuf) {
        match self.target.take() {
            Some(Target::Ask(field)) => *self.got.borrow_mut() = Some((field, p)),
            Some(Target::Panel(id, place, field)) => {
                if let Some(x) = self.panels.iter_mut().find(|x| x.id == id && x.view.place == place) {
                    addons::remember_folder(&id, &p);
                    x.values.insert(field, Value::Text(p.to_string_lossy().into_owned()));
                    x.granted.push(p);
                }
            }
            None => {}
        }
    }

    /// 替輸入框選好的資料夾
    pub fn take_pick(&self) -> Option<(String, PathBuf)> {
        self.got.take()
    }

    // ───────── 避免自己觸發自己 ─────────

    /// 即將執行插件的計畫
    pub fn did(&mut self, p: &Plan) {
        self.mine.extend(p.steps.iter().filter_map(Step::makes));
    }

    /// 插件的動作實際產生的檔案
    pub fn made(&mut self, v: &[PathBuf]) {
        self.mine.extend(v.iter().cloned());
    }

    /// 復原與重做放回來的檔案不算新出現的
    pub fn hush(&mut self) {
        self.quiet = Some(Instant::now() + Duration::from_secs(2));
    }

    /// 目前分頁載入完成
    pub fn loaded(&mut self) {
        self.fresh = true;
    }

    // ───────── 執行 ─────────

    /// 停用、移除或內容改變時：停下來，並收掉它留下的一切。
    pub fn forget(&mut self, id: &str) {
        for r in self.running.extract_if(.., |r| r.id == id) {
            r.stop.store(true, Relaxed);
            self.leaving.push(r);
        }
        self.panels.retain(|p| p.id != id);
        self.pending.retain(|p| p.id != id);
        self.queue.retain(|q| q.id != id);
        self.closed.retain(|c| c.0 != id);
        self.floating.remove(id);
        self.tracks.remove(id);
        self.reset_look(id);
        self.out.retain(|o| match o {
            Outcome::Plan(p) | Outcome::Confirm(p) => p.id != id,
            Outcome::Ask(q) => q.id != id,
            Outcome::Gate(s) => s.id != id,
            Outcome::Toast(..) => true,
        });
    }

    fn spawn(&mut self, ctx: &Context, s: Start) {
        self.serial += 1;
        let (serial, stop) = (self.serial, Arc::new(AtomicBool::new(false)));
        let silent = s.auto || s.call != Call::Main;
        let due = Due::new(Some(Instant::now() + script::TIME_LIMIT).into());
        let mark = Marker::new(&s.id, serial);
        self.running.push(Running { serial, id: s.id.clone(), auto: s.auto, silent, stop: stop.clone(), due: due.clone(), late: None, mark });
        let (tx, ctx) = (self.channel.0.clone(), ctx.clone());
        let ok = script::thread(move || {
            let (say_tx, say_ctx) = (tx.clone(), ctx.clone());
            let work = move || {
                let (src, net) = Addons::trusted(&s.id)?;
                // 權限以這份剛核對過的內容為準
                let m = addons::inspect(&src).manifest;
                if s.auto && !m.perms.has(Perm::Auto) {
                    return Err(tr!("插件沒有說明它會自動執行，已經擋下").to_owned());
                }
                // 別的視窗可能剛更新過插件，所以用實際要跑的這份再判斷一次
                if m.can_leak() && !net && s.agreed.as_ref() != Some(&m.hosts) {
                    return Err(tr!("插件的內容剛才改變了，請再執行一次").to_owned());
                }
                let job = Job {
                    id: s.id,
                    perms: m.perms,
                    hosts: m.hosts,
                    folder: s.folder,
                    selected: s.selected,
                    call: s.call,
                    answer: s.answer,
                    auto: s.auto,
                    stop,
                    due,
                };
                script::run(&src, job, move |x| {
                    let _ = say_tx.send((serial, Msg::Say(x)));
                    say_ctx.request_repaint();
                })
            };
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let r = r.unwrap_or_else(|_| Err(tr!("插件執行時發生未預期的錯誤").into()));
            let _ = tx.send((serial, Msg::Done(r)));
            ctx.request_repaint();
        });
        if !ok {
            let m = tr!("記憶體不足，無法執行插件。請先關閉一些程式").to_owned();
            let _ = self.channel.0.send((serial, Msg::Done(Err(m))));
        }
    }

    /// 停不下來的插件，和多久後要再看一次。
    fn stuck(&mut self, now: Instant) -> (Vec<String>, Option<Duration>) {
        let (mut ids, mut next) = (vec![], None::<Duration>);
        for r in &mut self.running {
            let Some(due) = r.due() else {
                r.late = None;
                continue;
            };
            r.late = if now < due { None } else { r.late.or(Some(now)) };
            let at = r.late.map_or(due, |l| l + STUCK);
            if now >= at {
                ids.push(r.id.clone());
            } else {
                next = Some(next.map_or(at - now, |n| n.min(at - now)));
            }
        }
        (ids, next)
    }

    /// 程式正常結束：收掉「執行中」的標記，才不會以為是當掉。早該結束卻還在跑的留著，下次啟動時才會關掉它。
    pub fn shutdown(&mut self) {
        let now = Instant::now();
        for mut r in self.running.drain(..).chain(self.leaving.drain(..)) {
            r.stop.store(true, Relaxed);
            if r.due().is_some_and(|d| now > d + Duration::from_secs(1)) {
                // 不放掉，檔案就會留下來；程式結束時系統會關閉它
                std::mem::forget(r.mark.take());
            }
        }
    }

    fn wait(&mut self, id: &str, what: Waiting) {
        if self.pending.iter().filter(|p| p.id == id).count() < MAX_PENDING {
            self.serial += 1;
            self.pending.push(Pending { serial: self.serial, id: id.into(), what });
        }
    }
}

/// 外觀設定的名稱和值能不能用；圖片與影片只收本機磁碟上的，規則和匯入主題檔相同。
pub fn good_look(k: &str, v: &str) -> bool {
    const KEYS: [&str; 15] = [
        "mode", "scheme", "back", "image", "video", "animate", "rest", "fit", "blur", "cover", "whole", "from", "to", "angle", "color",
    ];
    if v.chars().any(char::is_control) || !KEYS.contains(&k.split('.').next().unwrap_or_default()) {
        return false;
    }
    let local = || {
        let l = Look::import(&Look { image: v.into(), ..Look::default() }.export());
        l.is_some_and(|l| l.image == v)
    };
    match k {
        "image" | "video" => local(),
        "from" | "to" => look::parse_color(v).is_some(),
        "blur" | "cover" => v.parse().is_ok_and(|n: u8| n <= 100),
        "angle" => v.parse().is_ok_and(|n: u16| n < 360),
        // 空白 = 改回預設
        _ if k.starts_with("color") => {
            look::Part::ALL.iter().any(|p| k.strip_prefix("color.") == Some(p.id())) && (v.is_empty() || look::parse_color(v).is_some())
        }
        _ => true,
    }
}

fn name(st: &AppState, id: &str) -> String {
    st.addons.get(id).map(|a| a.manifest.name.clone()).unwrap_or_default()
}

/// 正在下載或寫到一半的檔案，等它換成正式的名稱再說
fn unfinished(p: &Path) -> bool {
    const EXT: [&str; 7] = ["crdownload", "part", "partial", "tmp", "download", "opdownload", "filepart"];
    let n = p.file_name().unwrap_or_default().to_string_lossy();
    n.starts_with("~$") || p.extension().is_some_and(|e| EXT.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn selected(st: &AppState) -> Vec<PathBuf> {
    let v = st.tab().selected_paths();
    if v.iter().any(|p| zipfs::inside(p).is_some()) { vec![] } else { v }
}

fn begin(st: &mut AppState, ctx: &Context, s: Start) -> Vec<Outcome> {
    let Some(a) = st.addons.get(&s.id).filter(|a| a.on) else { return vec![] };
    if st.host.busy(&s.id) || st.host.running.iter().filter(|r| !r.auto).count() >= MAX_MANUAL {
        return vec![Outcome::Toast(trf!("「{}」還在執行。", a.manifest.name), false)];
    }
    if a.manifest.can_leak() && !a.net {
        return vec![Outcome::Gate(s)];
    }
    st.host.spawn(ctx, s);
    vec![]
}

/// 使用者按了插件（`function` = None）或它的按鈕。
pub fn manual(st: &mut AppState, ctx: &Context, folder: Option<PathBuf>, id: &str, function: Option<String>) -> Vec<Outcome> {
    let Some(a) = st.addons.get(id).filter(|a| a.on) else { return vec![] };
    if function.as_ref().is_some_and(|f| !a.manifest.buttons.iter().any(|b| b.function == *f)) {
        return vec![];
    }
    let picked = st.tab().selected_paths();
    if !a.manifest.when.fits(folder.is_some(), !picked.is_empty()) || picked.iter().any(|p| zipfs::inside(p).is_some()) {
        return vec![Outcome::Toast(tr!("這個插件不能用在這裡。請到一般資料夾，或先選取檔案。").into(), true)];
    }
    st.host.closed.retain(|c| c.0 != id);
    let call = function.map_or(Call::Main, |f| Call::Function(f, Value::Unit));
    begin(st, ctx, Start { id: id.into(), folder, selected: picked, call, answer: Answer::default(), auto: false, agreed: None })
}

/// 使用者按了面板或小視窗裡的元件。
pub fn widget(
    st: &mut AppState,
    ctx: &Context,
    folder: Option<PathBuf>,
    id: &str,
    place: Place,
    function: String,
    value: Value,
) -> Vec<Outcome> {
    let Some(p) = st.host.panels.iter().find(|p| p.id == id && p.view.place == place) else { return vec![] };
    let answer = Answer { values: p.values.clone(), granted: p.granted.clone() };
    let s = Start { id: id.into(), folder, selected: selected(st), call: Call::Function(function, value), answer, auto: false, agreed: None };
    begin(st, ctx, s)
}

/// 使用者同意這次可以讀檔案並連網。
pub fn approved(st: &mut AppState, ctx: &Context, s: Start) -> Vec<Outcome> {
    if st.host.busy(&s.id) {
        return vec![Outcome::Toast(trf!("「{}」還在執行。", name(st, &s.id)), false)];
    }
    // 同意視窗列出的是這份檔頭
    if let Some(hosts) = st.addons.get(&s.id).filter(|a| a.on).map(|a| a.manifest.hosts.clone()) {
        // 使用者就在前面，結果直接給他看
        st.host.spawn(ctx, Start { auto: false, agreed: Some(hosts), ..s });
    }
    vec![]
}

/// 使用者點了等待確認的事；`open` = false 是不做了。
pub fn pending(st: &mut AppState, serial: u64, open: bool) -> Vec<Outcome> {
    let Some(i) = st.host.pending.iter().position(|p| p.serial == serial) else { return vec![] };
    let p = st.host.pending.remove(i);
    if !open || st.addons.get(&p.id).is_none_or(|a| !a.on) {
        return vec![];
    }
    vec![match p.what {
        Waiting::Plan(p) => Outcome::Confirm(p),
        Waiting::Start(s) => Outcome::Gate(s),
    }]
}

/// 使用者設定的快速鍵。只在沒有打字、也沒有開著的視窗時呼叫。
pub fn hotkey(ctx: &Context, st: &AppState) -> Vec<Action> {
    let mut out = vec![];
    for a in st.addons.list.iter().filter(|a| a.on && !a.hotkey.is_empty()) {
        // 設定之後才變成內建的，或檔案被改過而重複的，都不能搶
        let Some(k) = Hotkey::parse(&a.hotkey).filter(|_| st.addons.key_problem(&a.hotkey, &a.id).is_none()) else { continue };
        let hit = |e: &Event| {
            matches!(e, Event::Key { key, pressed: true, repeat: false, modifiers: m, .. }
                if *key == k.key && (m.ctrl, m.shift, m.alt) == (k.ctrl, k.shift, k.alt))
        };
        let pressed = ctx.input_mut(|i| {
            let n = i.events.len();
            i.events.retain(|e| !hit(e));
            i.events.len() != n
        });
        if pressed {
            out.push(Action::AddonRun(a.id.clone()));
        }
    }
    out
}

/// 每次更新時呼叫；`folder` 是目前的一般資料夾。
pub fn tick(ctx: &Context, st: &mut AppState, folder: Option<PathBuf>) -> Vec<Outcome> {
    let gone: Vec<String> = {
        let h = &st.host;
        let used = h.running.iter().map(|r| &r.id).chain(h.panels.iter().map(|p| &p.id));
        let used = used.chain(h.looks.iter().map(|l| &l.0)).chain(h.pending.iter().map(|p| &p.id));
        used.filter(|id| st.addons.get(id).is_none_or(|a| !a.on)).cloned().collect()
    };
    gone.iter().for_each(|id| st.host.forget(id));

    let mut now = vec![];
    if !std::mem::replace(&mut st.host.checked, true) {
        for id in addons::crashed() {
            if st.addons.get(&id).is_some_and(|a| a.on) {
                now.push(switch_off(st, &id, tr!("上次執行它的時候，程式意外結束了")));
            }
        }
    }
    while let Ok((serial, m)) = st.host.channel.1.try_recv() {
        let Some(i) = st.host.running.iter().position(|r| r.serial == serial) else {
            if matches!(m, Msg::Done(_)) {
                st.host.leaving.retain(|r| r.serial != serial);
            }
            continue;
        };
        let (id, auto) = (st.host.running[i].id.clone(), st.host.running[i].auto);
        match m {
            Msg::Say(Say::Ask(q)) => st.host.out.push_back(Outcome::Ask(q)),
            Msg::Say(Say::Show(v)) => {
                st.host.running[i].silent = true;
                st.host.show(&id, v, auto);
            }
            Msg::Say(Say::Close(place)) => st.host.panels.retain(|p| p.id != id || p.view.place != place),
            Msg::Say(Say::Look(l)) => {
                st.host.running[i].silent = true;
                st.host.set_look(&id, l);
            }
            Msg::Done(r) => {
                let run = st.host.running.remove(i);
                if auto {
                    now.extend(auto_done(st, &id, r));
                } else {
                    let o = manual_done(st, run.silent, &id, r);
                    st.host.out.extend(o);
                }
            }
        }
    }
    let (stuck, look) = st.host.stuck(Instant::now());
    for id in stuck {
        now.push(switch_off(st, &id, tr!("它執行太久，而且停不下來")));
    }
    let wait = watch(ctx, st, folder);
    for d in wait.into_iter().chain(look) {
        ctx.request_repaint_after(d);
    }
    if st.tool.is_none()
        && let Some(o) = st.host.out.pop_front()
    {
        now.push(o);
    }
    now
}

fn manual_done(st: &AppState, silent: bool, id: &str, r: Result<Plan, String>) -> Option<Outcome> {
    let plan = match r {
        Ok(p) => p,
        Err(m) => return Some(Outcome::Toast(format!("{}: {m}", name(st, id)), true)),
    };
    if silent && plan.steps.is_empty() && plan.messages.is_empty() {
        return None;
    }
    let quick = st.addons.get(id).is_some_and(|a| a.quick);
    let ask = plan.steps.iter().any(|s| s.risky() || s.on_files() && !quick);
    Some(if ask { Outcome::Confirm(plan) } else { Outcome::Plan(plan) })
}

/// 關掉一直出錯的插件並通知。
fn switch_off(st: &mut AppState, id: &str, why: &str) -> Outcome {
    let text = trf!("「{}」已經自動關閉：{}", name(st, id), why);
    let saved = st.addons.turn_off(id);
    st.host.forget(id);
    let text = saved.err().map_or(text.clone(), |e| format!("{text}\n{e}"));
    Outcome::Toast(text, true)
}

fn auto_done(st: &mut AppState, id: &str, r: Result<Plan, String>) -> Vec<Outcome> {
    let title = name(st, id);
    let track = st.host.tracks.entry(id.into()).or_default();
    let mut plan = match r {
        Ok(p) => p,
        Err(m) => {
            track.fails += 1;
            if track.fails >= MAX_FAILS {
                return vec![switch_off(st, id, &trf!("自動執行連續失敗 {} 次。{}", MAX_FAILS, m))];
            }
            return vec![Outcome::Toast(format!("{title}: {m}"), true)];
        }
    };
    track.fails = 0;
    let mut out = vec![];
    // 自動執行不能跳出視窗，訊息一律用不搶焦點的提示
    let text = std::mem::take(&mut plan.messages).join(" ");
    if !text.is_empty() {
        let short: String = text.chars().take(200).collect();
        out.push(Outcome::Toast(format!("{title}: {short}"), false));
    }
    if plan.steps.is_empty() {
        return out;
    }
    let safe = plan.steps.iter().all(|s| s.on_files() && !s.risky());
    if !safe || !st.addons.get(id).is_some_and(|a| a.auto) {
        st.host.wait(id, Waiting::Plan(plan));
        return out;
    }
    let now = Instant::now();
    track_change(st.host.tracks.entry(id.into()).or_default(), now);
    if st.host.tracks[id].changes.len() > MAX_CHANGES {
        out.push(switch_off(st, id, tr!("短時間內自動更動檔案太多次，可能是自己觸發了自己")));
        return out;
    }
    out.push(Outcome::Plan(plan));
    out
}

fn track_change(t: &mut Track, now: Instant) {
    t.changes.retain(|c| now.duration_since(*c) < Duration::from_secs(60));
    t.changes.push(now);
}

/// 新出現的檔案：不在 `old` 裡、不是插件自己做的、也不是還在下載的。
fn added(old: &HashSet<PathBuf>, now: &HashSet<PathBuf>, mine: &mut HashSet<PathBuf>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = now.difference(old).filter(|p| !mine.remove(*p)).cloned().collect();
    v.sort();
    v
}

/// 看有沒有該自動執行的，並開始下一個。回傳多久後要再看一次。
fn watch(ctx: &Context, st: &mut AppState, folder: Option<PathBuf>) -> Option<Duration> {
    let now = Instant::now();
    let auto: Vec<(String, Vec<On>)> = {
        let on = |a: &&Addon| a.on && a.manifest.perms.has(Perm::Auto) && !a.manifest.on.is_empty();
        st.addons.list.iter().filter(on).map(|a| (a.id.clone(), a.manifest.on.clone())).collect()
    };
    if auto.is_empty() {
        st.host.names = None;
        st.host.selection = None;
        st.host.queue.clear();
        return None;
    }
    let wants = |f: &str| auto.iter().any(|a| a.1.iter().any(|o| o.function() == f));
    let mut next: Option<Duration> = None;
    let mut soon = |d: Duration| next = Some(next.map_or(d, |n| n.min(d)));
    let mut fire: Vec<(On, Vec<PathBuf>, Duration)> = vec![];
    let ready = !st.tab().loading;

    if !st.host.started && ready {
        st.host.started = true;
        fire.push((On::Start, vec![], Duration::ZERO));
    }

    let here = folder.clone().map(|f| (st.tab().id, f));
    let list = |st: &AppState| st.tab().entries.iter().map(|e| e.path.clone()).filter(|p| !unfinished(p)).collect::<HashSet<_>>();
    if st.host.seen != here {
        if ready {
            st.host.names = (here.is_some() && wants("on_files_added")).then(|| list(st));
            st.host.mine.clear();
            st.host.fresh = false;
            st.host.selection = None;
            if here.is_some() {
                fire.push((On::OpenFolder, vec![], Duration::from_millis(300)));
            }
            st.host.seen = here;
        }
    } else if st.host.fresh && ready && here.is_some() && wants("on_files_added") {
        // 還在搬檔案時清單會一直變，做完再比
        if st.ops.is_busy() {
            soon(Duration::from_millis(500));
        } else {
            st.host.fresh = false;
            let new = list(st);
            let quiet = st.host.quiet.is_some_and(|q| now < q);
            let h = &mut st.host;
            if let Some(old) = h.names.replace(new)
                && !quiet
            {
                let v = added(&old, h.names.as_ref().unwrap_or(&old), &mut h.mine);
                if !v.is_empty() {
                    // 稍等一下，讓別的程式把內容寫完
                    fire.push((On::FilesAdded, v, Duration::from_secs(1)));
                }
            }
        }
    }

    if wants("on_selection") {
        let set = &st.tabs[st.active].selection.set;
        match &mut st.host.selection {
            Some((old, at, told)) if old == set => {
                if !*told {
                    let wait = Duration::from_millis(400).saturating_sub(now.duration_since(*at));
                    if wait.is_zero() {
                        *told = true;
                        fire.push((On::Selection, vec![], Duration::ZERO));
                    } else {
                        soon(wait);
                    }
                }
            }
            // 剛開始看時的選取不算改變
            s => {
                let first = s.is_none();
                let set = st.tabs[st.active].selection.set.clone();
                st.host.selection = Some((set, now, first));
                soon(Duration::from_millis(400));
            }
        }
    }

    // 省電時定時執行先停下，也不排喚醒；時間已經到了的，等不省電時馬上補跑一次
    let rest = st.saves(|s| s.timers);
    for (id, on) in &auto {
        for o in on {
            if let On::Timer(m) = o
                && !rest
            {
                let every = Duration::from_secs(u64::from(*m) * 60);
                let t = st.host.tracks.entry(id.clone()).or_default();
                let at = *t.timer.get_or_insert(now + every);
                if now >= at {
                    t.timer = Some(now + every);
                    enqueue(&mut st.host.queue, id, *o, &folder, vec![], now);
                    soon(every);
                } else {
                    soon(at - now);
                }
            }
        }
        for (o, files, after) in &fire {
            if on.contains(o) {
                enqueue(&mut st.host.queue, id, *o, &folder, files.clone(), now + *after);
            }
        }
    }

    // 一次只跑一個自動的，同一個插件要隔一段時間
    let mut i = 0;
    while i < st.host.queue.len() {
        let q = &st.host.queue[i];
        let last = st.host.tracks.get(&q.id).and_then(|t| t.last).map_or(q.after, |l| q.after.max(l + GAP));
        if now < last {
            soon(last - now);
            i += 1;
            continue;
        }
        if st.host.busy(&q.id) || st.host.running.iter().any(|r| r.auto) {
            i += 1;
            continue;
        }
        let q = st.host.queue.remove(i);
        st.host.tracks.entry(q.id.clone()).or_default().last = Some(now);
        let Some(a) = st.addons.get(&q.id) else { continue };
        let picked = if q.folder == folder { selected(st) } else { vec![] };
        let general = matches!(q.on, On::Start | On::Timer(_));
        if !general && !a.manifest.when.fits(q.folder.is_some(), !picked.is_empty() || !q.files.is_empty()) {
            continue;
        }
        let value = match q.on {
            On::FilesAdded => {
                Value::List(q.files.iter().filter_map(|p| p.to_str()).map(|s| Value::Text(s.into())).collect())
            }
            _ => Value::Unit,
        };
        let call = Call::Function(q.on.function().into(), value);
        let ask = a.manifest.can_leak() && !a.net;
        let s = Start { id: q.id, folder: q.folder, selected: picked, call, answer: Answer::default(), auto: true, agreed: None };
        if !ask {
            st.host.spawn(ctx, s);
            continue;
        }
        // 同一種時機只留最新的一件
        let same = |w: &Waiting| {
            matches!((w, &s.call), (Waiting::Start(Start { call: Call::Function(a, _), .. }), Call::Function(b, _)) if a == b)
        };
        st.host.pending.retain(|p| p.id != s.id || !same(&p.what));
        let id = s.id.clone();
        st.host.wait(&id, Waiting::Start(s));
    }
    next
}

/// 還沒輪到的同一種事件合併成一次。
fn enqueue(queue: &mut Vec<Queued>, id: &str, on: On, folder: &Option<PathBuf>, files: Vec<PathBuf>, after: Instant) {
    let old = queue.iter_mut().find(|q| q.id == id && q.on == on && (on != On::FilesAdded || q.folder == *folder));
    match old {
        Some(q) => {
            q.folder.clone_from(folder);
            q.after = after;
            for f in files {
                if !q.files.contains(&f) && q.files.len() < 2000 {
                    q.files.push(f);
                }
            }
        }
        None => queue.push(Queued { id: id.into(), on, folder: folder.clone(), files, after }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::Widget;

    fn set(v: &[&str]) -> HashSet<PathBuf> {
        v.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn own_changes_do_not_count_as_new() {
        let mut h = Host::default();
        let plan = Plan { steps: vec![Step::Rename("d/a".into(), "b".into()), Step::CopyTo("x/c".into(), "d".into())], ..Plan::default() };
        h.did(&plan);
        h.made(&[PathBuf::from("d/c (2)")]);
        let now = set(&["d/b", "d/c", "d/c (2)", "d/new"]);
        assert_eq!(added(&set(&["d/a"]), &now, &mut h.mine), vec![PathBuf::from("d/new")]);
        // 只抵銷一次；之後別人放進來的同名檔案還是新的
        assert_eq!(added(&HashSet::new(), &set(&["d/b"]), &mut h.mine), vec![PathBuf::from("d/b")]);
        assert!(unfinished(Path::new("a.zip.crdownload")) && !unfinished(Path::new("a.zip")));
    }

    fn run(serial: u64, id: &str, auto: bool, due: Option<Instant>, mark: bool) -> Running {
        let mark = if mark { Marker::new(id, serial) } else { None };
        Running { serial, id: id.into(), auto, silent: false, stop: Arc::default(), due: Due::new(due.into()), late: None, mark }
    }

    #[test]
    fn plugins_that_never_end_are_given_up() {
        let (mut h, now) = (Host::default(), Instant::now());
        let sec = Duration::from_secs;
        h.running = vec![run(1, "ok", true, Some(now + sec(5)), false), run(2, "asking", false, None, false), run(3, "hung", true, Some(now), false)];
        // 剛超過時限的先等一下，並記得到時候要再看
        assert_eq!(h.stuck(now + sec(1)), (vec![], Some(sec(4))));
        assert_eq!(h.stuck(now + sec(4)), (vec![], Some(sec(1))));
        // 電腦睡了很久才醒來，也要從看到的時候算起
        h.running.push(run(4, "slept", false, Some(now), false));
        let ids = h.stuck(now + sec(4000)).0;
        assert_eq!(ids, ["hung"]);
        let stop = h.running[2].stop.clone();
        h.forget("hung");
        // 不佔位置，但真的結束之前不能再開一個
        assert!(stop.load(Relaxed) && h.running.iter().all(|r| r.id != "hung") && h.busy("hung"));
    }

    #[test]
    fn closing_remembers_plugins_that_never_end() {
        let (mut h, now) = (Host::default(), Instant::now());
        let id = |n: &str| format!("t-close-{n}-{}", std::process::id());
        let old = now.checked_sub(Duration::from_secs(5)).unwrap();
        h.running = vec![
            run(1, &id("ok"), false, Some(now + Duration::from_secs(5)), true), run(2, &id("asking"), false, None, true),
            run(3, &id("hung"), true, Some(old), true), run(4, &id("left"), true, Some(old), true),
        ];
        h.forget(&id("left"));
        h.shutdown();
        let left = |n: &str| addons::marked(&id(n));
        assert_eq!(["ok", "asking", "hung", "left"].map(left), [false, false, true, true]);
    }

    #[test]
    fn events_are_merged() {
        let (mut q, t) = (vec![], Instant::now());
        let d = Some(PathBuf::from("d"));
        enqueue(&mut q, "a", On::FilesAdded, &d, vec!["1".into()], t);
        enqueue(&mut q, "a", On::FilesAdded, &d, vec!["1".into(), "2".into()], t);
        enqueue(&mut q, "a", On::FilesAdded, &Some("e".into()), vec!["3".into()], t);
        enqueue(&mut q, "a", On::Selection, &d, vec![], t);
        enqueue(&mut q, "a", On::Selection, &d, vec![], t);
        assert_eq!(q.iter().map(|q| q.files.len()).collect::<Vec<_>>(), [2, 1, 0]);
    }

    #[test]
    fn repeated_changes_are_counted() {
        let (mut t, now) = (Track::default(), Instant::now());
        (0..=MAX_CHANGES).for_each(|_| track_change(&mut t, now));
        assert!(t.changes.len() > MAX_CHANGES);
        track_change(&mut t, now + Duration::from_secs(61));
        assert_eq!(t.changes.len(), 1);
    }

    #[test]
    fn look_is_only_borrowed() {
        let user = Look { blur: 7, ..Look::default() };
        let mut h = Host::default();
        h.set_look("a", Some(("blur".into(), "50".into())));
        h.set_look("b", Some(("blur".into(), "60".into())));
        assert_eq!((h.look(&user, false).blur, h.look_by()), (60, Some("b")));
        // 確認視窗開著時不受影響
        assert_eq!(h.look(&user, true), user);
        h.forget("b");
        assert_eq!(h.look(&user, false).blur, 50);
        h.set_look("a", None);
        assert_eq!(h.look(&user, false), user);
        assert!(good_look("image", r"C:\a\b.png") && good_look("color.text", "#112233") && good_look("blur", "10"));
        for (k, v) in [
            ("image", r"\\evil\share\a.png"), ("video", "//evil/a.mp4"), ("image", "a.png"), ("font", "x"), ("color.nope", "#112233"),
            ("blur", "101"), ("from", "red"), ("scheme", "a\nlook.image=\\\\evil\\a"),
        ] {
            assert!(!good_look(k, v), "{k}={v}");
        }
    }

    #[test]
    fn panels_keep_what_was_typed() {
        let view = |v: &str, place| View { title: String::new(), place, widgets: vec![Widget::Input { id: "x".into(), label: String::new(), value: v.into() }] };
        let mut h = Host::default();
        h.show("a", view("1", Place::Side), false);
        h.panels[0].values.insert("x".into(), Value::Text("typed".into()));
        h.show("a", view("1", Place::Side), true);
        assert_eq!(h.panels[0].values["x"].text(), "typed");
        h.show("a", view("2", Place::Side), true);
        assert_eq!((h.panels.len(), h.panels[0].values["x"].text()), (1, "2".into()));
        // 自動執行不能跳出視窗，也不能重開被關掉的面板
        h.show("a", view("1", Place::Window), true);
        h.close("a", Place::Side);
        h.show("a", view("1", Place::Side), true);
        assert!(h.panels.is_empty());
        h.show("a", view("1", Place::Window), false);
        assert_eq!(h.panels.len(), 1);
    }
}
