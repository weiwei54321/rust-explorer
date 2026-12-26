//! 執行自訂插件。腳本看不到系統，只能用這裡提供的功能；會改變檔案或電腦的都先排成計畫，跑完才由主程式執行。

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use eframe::egui::ColorImage;
use rhai::{Array, Blob, CallFnOptions, Dynamic, Engine, EvalAltResult, FnPtr, ImmutableString, Map, OptimizationLevel, Position, Scope};

use crate::addons::{self, Perm, Perms};
use crate::backend::{http, image_edit, ops, places};
use crate::widget;
pub use crate::widget::{Answer, Place, Value, Values, View, Widget};

/// 腳本可以用的功能和需要的權限
pub const FUNCTIONS: [(&str, Option<Perm>); 52] = [
    ("selected", None),
    ("folder", None),
    ("message", None),
    ("name", None),
    ("stem", None),
    ("ext", None),
    ("parent", None),
    ("join", None),
    ("language", None),
    ("today", None),
    ("list", Some(Perm::Read)),
    ("read_text", Some(Perm::Read)),
    ("size", Some(Perm::Read)),
    ("modified", Some(Perm::Read)),
    ("is_dir", Some(Perm::Read)),
    ("exists", Some(Perm::Read)),
    ("rename", Some(Perm::Write)),
    ("copy_to", Some(Perm::Write)),
    ("move_to", Some(Perm::Write)),
    ("new_folder", Some(Perm::Write)),
    ("write_text", Some(Perm::Write)),
    ("copy_text", Some(Perm::Clipboard)),
    ("recycle", Some(Perm::Delete)),
    ("open_url", Some(Perm::Web)),
    ("run", Some(Perm::Run)),
    ("open", Some(Perm::Run)),
    ("read_bytes", Some(Perm::Read)),
    ("image_open", Some(Perm::Read)),
    ("write_bytes", Some(Perm::Write)),
    ("overwrite_text", Some(Perm::Overwrite)),
    ("overwrite_bytes", Some(Perm::Overwrite)),
    ("http_get", Some(Perm::Network)),
    ("http_post", Some(Perm::Network)),
    ("show_panel", Some(Perm::Ui)),
    ("show_window", Some(Perm::Ui)),
    ("close_panel", Some(Perm::Ui)),
    ("close_window", Some(Perm::Ui)),
    ("set_look", Some(Perm::Theme)),
    ("reset_look", Some(Perm::Theme)),
    ("ask", None),
    ("values", None),
    ("save", None),
    ("load", None),
    ("image_from", None),
    ("resize", None),
    ("crop", None),
    ("rotate", None),
    ("to_png", None),
    ("to_jpeg", None),
    ("data", None),
    ("encode_url", None),
    ("is_auto", None),
];

pub const TIME_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 15 });
/// 一次執行最多做幾個運算。語言自己的上限管不到陣列功能裡呼叫的函式，每次呼叫都從頭算。
const MAX_OPERATIONS: u64 = 50_000_000;
const MAX_STEPS: usize = 10_000;
const MAX_LIST: usize = 20_000;
const MAX_TEXT: u64 = 2 << 20;
/// 語言裡一段文字最多幾個位元組
const MAX_STRING: usize = 4 << 20;
/// 語言裡一個陣列最多幾項
const MAX_ARRAY: usize = 100_000;
pub const MAX_BYTES: usize = 64 << 20;
/// 一次執行裡，圖片、檔案內容和交給介面的畫面加起來最多佔這麼多記憶體
const MAX_HELD: usize = 512 << 20;
/// 腳本的變數最多佔這麼多記憶體，`MAX_HELD` 和計畫的內容另外算。語言本身的上限管不到函式帶著的資料。
const MAX_MEMORY: usize = 256 << 20;
/// 層層包起來的資料是一層層遞迴放掉的。能包幾層由記憶體上限決定，實測要的堆疊不到佔用記憶體的三倍，
/// 所以最小的也要五倍；要不到大的才用小的。這只是保留位址，用到才真的佔記憶體。
const STACKS: [usize; 4] = [16 * MAX_MEMORY, 12 * MAX_MEMORY, 8 * MAX_MEMORY, 5 * MAX_MEMORY];
/// 程式參數、連網的標頭加起來最多幾個位元組
const MAX_ARGS: usize = MAX_STRING;
const MAX_HEADERS: usize = 256 << 10;
/// 一次執行的訊息加起來最多幾個字；介面最多顯示 20 萬字，留一點給換行和說明
const MAX_SAID: usize = 198_000;
/// 計畫裡要寫的內容總量
const MAX_PLANNED: usize = 256 << 20;
/// 一次執行最多問幾次、更新幾次畫面
const MAX_ASKS: usize = 20;
const MAX_VIEWS: usize = 100;
const MAX_FETCHES: usize = 100;

/// 計畫裡的一個動作
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Rename(PathBuf, String),
    CopyTo(PathBuf, PathBuf),
    MoveTo(PathBuf, PathBuf),
    NewFolder(PathBuf),
    WriteText(PathBuf, String),
    WriteBytes(PathBuf, Arc<Vec<u8>>),
    /// 取代現有的檔案；舊的進資源回收筒
    Replace(PathBuf, Arc<Vec<u8>>),
    Recycle(PathBuf),
    CopyText(String),
    OpenUrl(String),
    Open(PathBuf),
    Run(String, Vec<String>),
}

/// 雙擊就會執行，或光是瀏覽資料夾就會起作用的檔案；產生這種檔案不算「單純的更動」
fn runnable(p: &Path) -> bool {
    const EXT: &str = " bat cmd ps1 psm1 psd1 vbs vbe js jse wsf wsh ws wsc sct hta reg url lnk inf scr exe com pif cpl dll msi msp mst msc \
        scf rhai jar py pyw pyz rb pl sh chm hlp application appref-ms msix msixbundle appx appxbundle appinstaller settingcontent-ms \
        library-ms search-ms searchconnector-ms website mht xll xlam iqy slk rdp diagcab gadget ade adp theme themepack \
        deskthemepack vhd vhdx iso img ";
    let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    // 只有副檔名的「.bat」也會執行，所以自己找最後一個點
    let ext = name.rsplit_once('.').map_or("", |n| n.1);
    ["desktop.ini", "autorun.inf"].contains(&name.as_str()) || !ext.is_empty() && EXT.contains(&format!(" {ext} "))
}

/// 東西放到 `to` 之後，會不會出現在登入時自動打開的資料夾裡。`to` 要包含檔名：
/// 複製名為 Startup 的資料夾，或複製裡面有它的 Programs，都會和原本的合併。
fn startup(to: &Path) -> bool {
    let hit = |p: &Path| {
        let low = p.to_string_lossy().to_lowercase().replace('/', "\\");
        low.contains("\\start menu\\programs\\startup") || low.ends_with("\\start menu\\programs") || low.ends_with("\\start menu")
    };
    // 短檔名和連結要解開才看得出來
    hit(to) || real(to).is_some_and(|r| {
        let known = ["APPDATA", "ProgramData"].into_iter().filter_map(std::env::var_os);
        let known = known.filter_map(|d| std::fs::canonicalize(Path::new(&d).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup")).ok());
        hit(&r) || known.into_iter().any(|k| under(&k, &r) || under(&r, &k))
    })
}

impl Step {
    /// 動到檔案、可以用 Ctrl+Z 復原
    pub fn on_files(&self) -> bool {
        !matches!(self, Step::CopyText(_) | Step::OpenUrl(_) | Step::Open(_) | Step::Run(..))
    }
    /// 不論使用者怎麼設定，每次都要先問
    pub fn risky(&self) -> bool {
        match self {
            Step::Replace(..) | Step::Recycle(_) | Step::OpenUrl(_) | Step::Open(_) | Step::Run(..) => true,
            Step::Rename(p, n) => runnable(Path::new(n)) || startup(&p.with_file_name(n)),
            Step::WriteText(p, _) | Step::WriteBytes(p, _) => runnable(p) || startup(p),
            Step::CopyTo(p, d) | Step::MoveTo(p, d) => runnable(p) || startup(&d.join(p.file_name().unwrap_or_default())),
            _ => false,
        }
    }
    /// 做完以後會出現的檔案；同名時實際名稱可能不同
    pub fn makes(&self) -> Option<PathBuf> {
        match self {
            Step::Rename(p, n) => Some(p.with_file_name(n)),
            Step::CopyTo(p, d) | Step::MoveTo(p, d) => Some(d.join(p.file_name()?)),
            Step::NewFolder(p) | Step::WriteText(p, _) | Step::WriteBytes(p, _) | Step::Replace(p, _) => Some(p.clone()),
            _ => None,
        }
    }
    /// 會從原本位置消失的檔案
    pub fn source(&self) -> Option<&PathBuf> {
        match self {
            Step::Rename(p, _) | Step::MoveTo(p, _) | Step::Recycle(p) | Step::Replace(p, _) => Some(p),
            _ => None,
        }
    }
}

/// 計畫可以動到的範圍。排計畫和真正動手時都要檢查：前面的步驟可能改變了路徑通往哪裡。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Guard {
    /// 解開連結後的真正位置；腳本只能碰這裡面的東西
    roots: Vec<PathBuf>,
    /// 程式自己的設定與插件，任何插件都不能動
    own: Option<PathBuf>,
}

impl Guard {
    #[cfg(test)]
    pub fn of(roots: &[PathBuf]) -> Self {
        Guard { roots: roots.iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect(), own: None }
    }

    /// `real` 是解開連結後的位置
    fn inside(&self, real: &Path) -> bool {
        !self.own.as_ref().is_some_and(|o| real.starts_with(o)) && self.roots.iter().any(|a| real.starts_with(a))
    }

    /// 搬動、複製這個資料夾會連設定一起動到
    fn holds_own(&self, real: &Path) -> bool {
        self.own.as_ref().is_some_and(|o| o.starts_with(real))
    }

    /// 複製或搬移的結果會不會變成設定資料夾，或和它合併
    fn lands_on_own(&self, from: &Path, to: &Path) -> bool {
        from.file_name().and_then(|n| real(&to.join(n))).is_none_or(|r| self.holds_own(&r) || !self.inside(&r))
    }

    /// 執行每一步之前呼叫。
    pub fn check(&self, s: &Step) -> Result<(), String> {
        let refuse = |p: &Path| Err(trf!("「{}」已經改變或不在允許的範圍裡，沒有動它", p.display()));
        let copied = if let Step::CopyTo(p, _) = s { Some(p) } else { None };
        if let Some(p) = s.source().or(copied) {
            let there = std::fs::symlink_metadata(p).is_ok();
            let ok = there && real(p).is_some_and(|r| self.inside(&r) && !self.holds_own(&r));
            if !ok || copied.is_none() && places::is_protected(p) {
                return refuse(p);
            }
        }
        match s {
            Step::CopyTo(p, d) | Step::MoveTo(p, d) if !real(d).is_some_and(|r| self.inside(&r)) || self.lands_on_own(p, d) => refuse(d),
            Step::NewFolder(p) | Step::WriteText(p, _) | Step::WriteBytes(p, _) if !real(p).is_some_and(|r| self.inside(&r)) => refuse(p),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// 哪個插件排的
    pub id: String,
    pub steps: Vec<Step>,
    pub messages: Vec<String>,
    pub guard: Guard,
}

/// 要執行腳本的哪一部分
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Call {
    /// 從頭執行整份腳本
    #[default]
    Main,
    /// 只呼叫這個函式；它沒有參數時不傳
    Function(String, Value),
}

#[derive(Clone, Debug, Default)]
pub struct Job {
    pub id: String,
    pub perms: Perms,
    pub hosts: Vec<String>,
    pub folder: Option<PathBuf>,
    pub selected: Vec<PathBuf>,
    pub call: Call,
    /// 面板上目前填的內容，和使用者親自選的資料夾
    pub answer: Answer,
    /// 不是使用者按的
    pub auto: bool,
    /// 設為 true 就中途停下
    pub stop: Arc<AtomicBool>,
    pub due: Due,
}

/// 最晚什麼時候該結束；None = 正在等使用者
pub type Due = Arc<Mutex<Option<Instant>>>;

/// 執行途中要主程式處理的事
pub enum Say {
    Ask(Question),
    Show(View),
    Close(Place),
    /// 一項外觀設定；None = 全部還原
    Look(Option<(String, String)>),
}

/// 等使用者填的表單。沒有回答就丟掉 = 取消。
pub struct Question {
    pub id: String,
    pub title: String,
    pub fields: Vec<Widget>,
    /// 目前填的內容，介面直接改這裡
    pub values: Values,
    granted: Vec<PathBuf>,
    reply: mpsc::Sender<Answer>,
}

impl Question {
    /// 使用者用系統對話框替某一格選了資料夾。
    pub fn grant(&mut self, field: String, p: PathBuf) {
        self.values.insert(field, Value::Text(p.to_string_lossy().into_owned()));
        addons::remember_folder(&self.id, &p);
        self.granted.push(p);
    }
    pub fn answer(self) {
        let _ = self.reply.send(Answer { values: self.values, granted: self.granted });
    }
}

// ───────────── 大塊資料 ─────────────

#[derive(Debug)]
enum Big {
    Bytes(Arc<Vec<u8>>),
    Picture(Arc<ColorImage>),
}

/// 大塊資料佔用的記憶體，不算在腳本的變數裡；放掉時自動扣回。
#[derive(Debug)]
struct Hold {
    size: usize,
    total: Rc<Cell<usize>>,
    keep: Big,
}
impl Drop for Hold {
    fn drop(&mut self) {
        let owners = match &self.keep {
            Big::Bytes(b) => Arc::strong_count(b),
            Big::Picture(p) => Arc::strong_count(p),
        };
        // 計畫或介面還拿著的不是在這裡放掉，到執行結束都算還在用
        if owners == 1 {
            count(self.size as isize);
            self.total.set(self.total.get() - self.size);
        }
    }
}

/// 檔案內容。不用腳本語言自己的位元組陣列，那個有長度上限，也會一直複製。
#[derive(Clone, Debug)]
pub struct Data(Arc<Vec<u8>>, #[allow(dead_code)] Rc<Hold>);

#[derive(Clone, Debug)]
pub struct Img(Arc<ColorImage>, #[allow(dead_code)] Rc<Hold>);
impl Img {
    pub fn image(&self) -> Arc<ColorImage> {
        self.0.clone()
    }
}

type Fail = Box<EvalAltResult>;
type Res<T> = Result<T, Fail>;

fn fail<T>(m: impl Into<String>) -> Res<T> {
    Err(EvalAltResult::ErrorRuntime(m.into().into(), Position::NONE).into())
}

/// 語言自己的「太長了」錯誤
fn too_long<T>() -> Res<T> {
    Err(EvalAltResult::ErrorDataTooLarge("Length of string".into(), Position::NONE).into())
}

/// 超過長度就停下來
struct Short(String, usize);
impl Write for Short {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if self.0.len() + s.len() > self.1 {
            return Err(std::fmt::Error);
        }
        self.0.push_str(s);
        Ok(())
    }
}
fn short(f: impl FnOnce(&mut Short) -> std::fmt::Result) -> Res<String> {
    let mut out = Short(String::new(), MAX_STRING);
    if f(&mut out).is_err() { too_long() } else { Ok(out.0) }
}

/// 把任何值變成文字。直接用 `to_string` 會先全部組好才知道太長。
pub fn show(v: &Dynamic) -> Res<String> {
    short(|out| plain(out, v, false))
}

/// 照語言自己的寫法寫成文字，但函式只寫名稱：它帶著的資料可以一層加倍一層，二十幾層就用完記憶體。
/// `inside`：在陣列或對應表裡，文字要加引號。
pub fn plain(out: &mut dyn Write, v: &Dynamic, inside: bool) -> std::fmt::Result {
    if let Some(a) = v.read_lock::<Array>() {
        plain_array(out, &a)
    } else if let Some(m) = v.read_lock::<Map>() {
        plain_map(out, &m)
    } else if let Some(f) = v.read_lock::<FnPtr>() {
        write!(out, "Fn({})", f.fn_name())
    } else if v.is_shared() {
        plain(out, &v.clone().flatten(), inside)
    } else if inside {
        write!(out, "{v:?}")
    } else {
        write!(out, "{v}")
    }
}
fn plain_array(out: &mut dyn Write, a: &Array) -> std::fmt::Result {
    out.write_str("[")?;
    for (i, x) in a.iter().enumerate() {
        out.write_str(if i > 0 { ", " } else { "" })?;
        plain(out, x, true)?;
    }
    out.write_str("]")
}
fn plain_map(out: &mut dyn Write, m: &Map) -> std::fmt::Result {
    out.write_str("#{")?;
    for (i, (k, x)) in m.iter().enumerate() {
        write!(out, "{}{k:?}: ", if i > 0 { ", " } else { "" })?;
        plain(out, x, true)?;
    }
    out.write_str("}")
}

/// 複製這個值大約要多少記憶體；從 `left` 扣，扣完就回傳 None。文字和函式帶著的變數是共用的，不會真的複製。
fn weigh(v: &Dynamic, left: usize) -> Option<usize> {
    let left = left.checked_sub(size_of::<Dynamic>())?;
    if v.is_shared() {
        Some(left)
    } else if let Some(a) = v.read_lock::<Array>() {
        a.iter().try_fold(left, |n, x| weigh(x, n))
    } else if let Some(m) = v.read_lock::<Map>() {
        m.iter().try_fold(left, |n, (k, x)| weigh(x, n.checked_sub(k.len() + 32)?))
    } else if let Some(f) = v.read_lock::<FnPtr>() {
        f.iter_curry().try_fold(left.checked_sub(64)?, |n, x| weigh(x, n))
    } else {
        Some(left)
    }
}

/// 和 `plain` 一樣，函式只寫名稱
fn json(out: &mut Short, v: &Dynamic) -> std::fmt::Result {
    if let Ok(m) = v.as_map_ref() {
        return json_map(out, &m);
    }
    let Ok(a) = v.as_array_ref() else {
        return match v.read_lock::<FnPtr>() {
            Some(f) => write!(out, "{:?}", f.fn_name()),
            None => out.write_str(&json_one(v)),
        };
    };
    out.write_str("[")?;
    for (i, x) in a.iter().enumerate() {
        out.write_str(if i > 0 { "," } else { "" })?;
        json(out, x)?;
    }
    out.write_str("]")
}
fn json_map(out: &mut Short, m: &Map) -> std::fmt::Result {
    out.write_str("{")?;
    for (i, (k, x)) in m.iter().enumerate() {
        write!(out, "{}{k:?}:", if i > 0 { "," } else { "" })?;
        json(out, x)?;
    }
    out.write_str("}")
}
/// 單一個值照語言自己的寫法
fn json_one(v: &Dynamic) -> String {
    let all = rhai::format_map_as_json(&Map::from([("".into(), v.clone())]));
    all[4..all.len() - 1].to_owned()
}

/// 語言內建的功能裡，一次就能把內容放大很多倍的都先算大小再做；做到一半是停不下來的。
fn sized(e: &mut Engine) {
    fn swap(s: &mut ImmutableString, find: &str, to: &str) -> Res<()> {
        let n = s.matches(find).count();
        if s.is_empty() || n == 0 {
            return Ok(());
        }
        if s.len() - n * find.len() + n * to.len() > MAX_STRING {
            return too_long();
        }
        *s = s.replace(find, to).into();
        Ok(())
    }
    e.register_fn("replace", swap);
    e.register_fn("replace", |s: &mut ImmutableString, find: &str, to: char| swap(s, find, to.encode_utf8(&mut [0; 4])));
    e.register_fn("replace", |s: &mut ImmutableString, find: char, to: &str| swap(s, find.encode_utf8(&mut [0; 4]), to));
    e.register_fn("replace", |s: &mut ImmutableString, find: char, to: char| {
        swap(s, find.encode_utf8(&mut [0; 4]), to.encode_utf8(&mut [0; 4]))
    });
    // 對應表的名稱不算在語言的大小限制裡，所以不能直接放很多份或變成文字
    e.register_fn("pad", |a: &mut Array, n: i64, item: Dynamic| -> Res<()> {
        let more = usize::try_from(n).unwrap_or(0).saturating_sub(a.len());
        if more == 0 {
            return Ok(());
        }
        if a.len() + more > MAX_ARRAY {
            return Err(EvalAltResult::ErrorDataTooLarge("Size of array/BLOB".into(), Position::NONE).into());
        }
        if weigh(&item, 16 * MAX_STRING / more).is_none() {
            return Err(EvalAltResult::ErrorDataTooLarge("Size of array/BLOB".into(), Position::NONE).into());
        }
        a.resize(a.len() + more, item);
        Ok(())
    });
    for name in ["to_string", "print", "to_debug", "debug"] {
        e.register_fn(name, |a: &mut Array| short(|out| plain_array(out, a)));
        e.register_fn(name, |m: &mut Map| short(|out| plain_map(out, m)));
    }
    e.register_fn("to_json", |m: &mut Map| short(|out| json_map(out, m)));
    // 內建的會把文字當成函式名稱去呼叫，但找一段文字在哪裡時要的是比對
    fn find(a: &mut Array, s: &str, from: i64) -> i64 {
        let from = if from < 0 { a.len().saturating_sub(from.unsigned_abs() as usize) } else { from as usize };
        let same = |x: &Dynamic| x.as_immutable_string_ref().is_ok_and(|x| x.as_str() == s);
        a.iter().enumerate().skip(from).find(|x| same(x.1)).map_or(-1, |x| x.0 as i64)
    }
    e.register_fn("index_of", |a: &mut Array, s: ImmutableString| find(a, &s, 0));
    e.register_fn("index_of", |a: &mut Array, s: ImmutableString, from: i64| find(a, &s, from));
}

/// 記事本存的檔案開頭可能有 BOM，語法分析器不認得它。
pub fn code(src: &str) -> &str {
    src.trim_start_matches('\u{feff}')
}

/// 檢查和執行用同一套語法。
pub fn engine() -> Engine {
    let mut e = Engine::new();
    e.disable_symbol("eval");
    // 綁進函式的資料不算在大小限制裡，可以一直疊到記憶體用完
    e.disable_symbol("curry");
    e.set_optimization_level(OptimizationLevel::None);
    e.set_max_operations(MAX_OPERATIONS)
        .set_max_call_levels(48)
        .set_max_expr_depths(64, 48)
        .set_max_string_size(MAX_STRING)
        .set_max_array_size(MAX_ARRAY)
        .set_max_map_size(20_000)
        .set_max_variables(200)
        .set_max_functions(200);
    sized(&mut e);
    // 語言內建的會讓執行緒停住，時限和停用都管不到；用同名函式蓋掉，藏在文字裡呼叫也一樣
    e.register_fn("sleep", |_: i64| -> Res<()> { fail(tr!("插件不能暫停")) });
    e.register_fn("sleep", |_: f64| -> Res<()> { fail(tr!("插件不能暫停")) });
    // 數字欄填整數時就是整數，寫了 `.to_int()` 的也要能用
    e.register_fn("to_int", |n: i64| n);
    e.on_print(|_| {});
    e.on_debug(|_, _, _| {});
    e
}

struct Host {
    perms: Perms,
    folder: Option<PathBuf>,
    /// 允許的位置原本的寫法；碰磁碟之前先用文字比對
    given: Vec<PathBuf>,
    guard: Guard,
    plan: Plan,
    stop: Arc<AtomicBool>,
    end: Rc<Cell<Instant>>,
    /// 計畫裡要寫的位元組數
    planned: usize,
    /// 訊息已經有幾個字
    said: usize,
    id: String,
    hosts: Vec<String>,
    auto: bool,
    asks: usize,
    views: usize,
    fetches: usize,
    /// 記住的設定；第一次用到才讀
    saved: Option<BTreeMap<String, Value>>,
    values: Values,
    held: Rc<Cell<usize>>,
}

/// 名稱會被 Windows 當成裝置
fn device(name: &str) -> bool {
    let n = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = |p: &str| n.strip_prefix(p).is_some_and(|r| r.chars().count() == 1 && r.chars().all(|c| "0123456789¹²³".contains(c)));
    ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&n.as_str()) || numbered("COM") || numbered("LPT")
}

/// 最近一層存在的資料夾解開連結，再接回還不存在的部分。
fn real(p: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    tests::TOUCHED.with_borrow_mut(|v| v.push(p.to_path_buf()));
    let mut rest = vec![];
    let mut at = p;
    loop {
        if std::fs::symlink_metadata(at).is_ok() {
            let mut r = std::fs::canonicalize(at).ok()?;
            r.extend(rest.iter().rev());
            return Some(r);
        }
        rest.push(at.file_name()?);
        at = at.parent()?;
    }
}

impl Host {
    /// 停用或時間到之後，什麼都不能再做；語言本身的檢查是隔一段才做一次。
    fn alive(&self) -> Res<()> {
        if self.stop.load(Relaxed) || Instant::now() > self.end.get() { fail(tr!("執行太久，已經停止")) } else { Ok(()) }
    }

    fn need(&self, p: Perm) -> Res<()> {
        self.alive()?;
        if self.perms.has(p) { Ok(()) } else { fail(trf!("插件沒有說明它需要「{}」，已經擋下", p.name())) }
    }

    /// 把腳本給的路徑變成可以使用的路徑；超出範圍就擋下。
    fn path(&self, text: &str) -> Res<PathBuf> {
        if text.len() > 32_767 {
            return fail(tr!("路徑太長"));
        }
        let given = Path::new(text);
        let full = match (&self.folder, given.is_absolute()) {
            (_, true) => given.to_path_buf(),
            (Some(d), false) => d.join(given),
            _ => return fail(trf!("不知道「{}」在哪個資料夾", text)),
        };
        let bad = full.components().any(|c| match c {
            Component::ParentDir => true,
            Component::Normal(n) => {
                let n = n.to_string_lossy();
                // 冒號是 NTFS 的隱藏資料流；結尾的點和空白會被 Windows 去掉，同一個資料夾就有了兩種寫法
                n.contains(':') || n.ends_with(['.', ' ']) || device(&n)
            }
            _ => false,
        });
        if bad {
            return fail(trf!("不能使用「{}」這樣的路徑", text));
        }
        // 光是查 `\\主機\分享` 在不在就會連過去並送出登入資訊，所以先只看文字，通過了才去碰
        let outside = || fail(trf!("「{}」不在目前資料夾或選取的項目裡，已經擋下", text));
        if !self.given.iter().any(|g| under(&full, g)) {
            return outside();
        }
        let Some(r) = real(&full) else { return fail(trf!("找不到「{}」", text)) };
        if !self.guard.inside(&r) {
            return outside();
        }
        Ok(full.components().collect())
    }

    /// 要搬走、改名或刪除的項目
    fn target(&self, text: &str) -> Res<PathBuf> {
        let p = self.path(text)?;
        let here = self.folder.as_ref().and_then(|f| real(f));
        let at = real(&p);
        if places::is_protected(&p) || here.is_some() && at == here || at.is_none_or(|r| self.guard.holds_own(&r)) {
            return fail(trf!("不能更動「{}」", text));
        }
        Ok(p)
    }

    fn push(&mut self, s: Step) -> Res<()> {
        let path = |p: &Path| p.as_os_str().len();
        let size = match &s {
            Step::WriteText(p, t) | Step::Rename(p, t) => path(p) + t.len(),
            Step::WriteBytes(p, b) | Step::Replace(p, b) => path(p) + b.len(),
            Step::CopyTo(a, b) | Step::MoveTo(a, b) => path(a) + path(b),
            Step::NewFolder(p) | Step::Recycle(p) | Step::Open(p) => path(p),
            Step::CopyText(t) | Step::OpenUrl(t) => t.len(),
            Step::Run(p, a) => p.len() + a.iter().map(String::len).sum::<usize>(),
        };
        self.planned += size;
        if self.plan.steps.len() >= MAX_STEPS || self.planned > MAX_PLANNED {
            return fail(tr!("要做的事太多，已經停止"));
        }
        // 計畫裡的內容由 `MAX_PLANNED` 限制，不佔腳本的額度；檔案內容已經另外算了
        if !matches!(s, Step::WriteBytes(..) | Step::Replace(..)) {
            count(-(size as isize));
        }
        self.plan.steps.push(s);
        Ok(())
    }

    /// 複製和搬移不能碰到程式自己的設定。
    fn transfer(&self, s: Step) -> Res<Step> {
        if let Step::CopyTo(p, d) | Step::MoveTo(p, d) = &s
            && (self.guard.lands_on_own(p, d) || real(p).is_none_or(|r| self.guard.holds_own(&r)))
        {
            return fail(trf!("不能更動「{}」", d.display()));
        }
        Ok(s)
    }

    /// 還不存在的新檔案
    fn fresh(&self, text: &str) -> Res<PathBuf> {
        let file = self.path(text)?;
        good_name(&file.file_name().unwrap_or_default().to_string_lossy())?;
        if std::fs::symlink_metadata(&file).is_ok() {
            return fail(trf!("「{}」已經存在，這個動作不會覆蓋檔案（要取代得用 overwrite 權限的功能）", text));
        }
        Ok(file)
    }

    /// 要被取代的檔案；一定要已經存在，而且不是連結
    fn existing(&self, text: &str) -> Res<PathBuf> {
        let file = self.target(text)?;
        match std::fs::symlink_metadata(&file) {
            Ok(m) if m.is_file() => Ok(file),
            _ => fail(trf!("「{}」不是現有的檔案，不能取代", text)),
        }
    }

    /// 還放不放得下這麼多大塊資料
    fn room(&self, n: usize) -> Res<()> {
        if self.held.get().saturating_add(n) > MAX_HELD { fail(tr!("同時處理的圖片和檔案太大，已經停止")) } else { Ok(()) }
    }

    fn hold(&self, size: usize, keep: Big) -> Res<Rc<Hold>> {
        self.room(size)?;
        self.held.set(self.held.get() + size);
        count(-(size as isize));
        Ok(Rc::new(Hold { size, total: self.held.clone(), keep }))
    }

    /// 即將交給介面的東西改算成大塊資料；`before` 是開始準備它之前的 `USED`。
    fn give(&self, before: isize) -> Res<()> {
        let n = usize::try_from(USED.get().wrapping_sub(before)).unwrap_or(0);
        self.room(n)?;
        self.held.set(self.held.get() + n);
        USED.set(before);
        Ok(())
    }

    /// 把很多個值變成文字，加起來最多 `most` 個位元組；超過就用 `why` 回報。
    fn texts<'a>(&self, all: impl Iterator<Item = (&'a str, &'a Dynamic)>, most: usize, why: &str) -> Res<Vec<(String, String)>> {
        let mut left = most;
        let mut out = vec![];
        for (k, v) in all {
            self.alive()?;
            // 每一項本身也佔地方，空白的也要算
            let Some(n) = left.checked_sub(k.len() + 32) else { return fail(why) };
            let mut t = Short(String::new(), n);
            if plain(&mut t, v, false).is_err() {
                return fail(why);
            }
            left = n - t.0.len();
            out.push((k.to_owned(), t.0));
        }
        Ok(out)
    }

    fn data(&self, b: Vec<u8>) -> Res<Data> {
        self.alive()?;
        if b.len() > MAX_BYTES {
            return fail(tr!("內容太大，插件一次最多處理 64 MB"));
        }
        let (n, b) = (b.capacity(), Arc::new(b));
        Ok(Data(b.clone(), self.hold(n, Big::Bytes(b))?))
    }

    fn read(&self, text: &str) -> Res<Data> {
        self.need(Perm::Read)?;
        let file = self.path(text)?;
        if io(text, std::fs::metadata(&file))?.len() > MAX_BYTES as u64 {
            return fail(tr!("內容太大，插件一次最多處理 64 MB"));
        }
        self.data(io(text, std::fs::read(&file))?)
    }

    fn image(&self, c: ColorImage) -> Res<Img> {
        let (n, c) = (c.pixels().len() * 4, Arc::new(c));
        Ok(Img(c.clone(), self.hold(n, Big::Picture(c))?))
    }

    /// 先看尺寸，超過上限的不解碼。
    fn decode(&self, b: &[u8]) -> Res<Img> {
        self.alive()?;
        match image_edit::size(b) {
            Some((w, h)) if image_edit::fits(w.into(), h.into()) => self.room(w as usize * h as usize * 4)?,
            Some(_) => return fail(tr!("圖片尺寸太大")),
            None => return fail(tr!("看不懂這個圖片格式")),
        }
        match image_edit::decode(b) {
            Some(c) => self.image(c),
            None => fail(tr!("看不懂這個圖片格式")),
        }
    }

    fn saved(&mut self) -> &mut BTreeMap<String, Value> {
        self.saved.get_or_insert_with(|| {
            let text = addons::data(&self.id);
            let map = if text.is_empty() { None } else { engine().parse_json(&text, true).ok() };
            let mut room = widget::Room::default();
            map.into_iter().flatten().filter_map(|(k, v)| Some((k.to_string(), Value::from_script(&v, &mut room).ok()?))).collect()
        })
    }

    fn save(&mut self, k: &str, v: &Dynamic) -> Res<()> {
        self.alive()?;
        let v = Value::from_script(v, &mut widget::Room::default()).or_else(fail)?;
        if k.is_empty() || k.len() > 200 {
            return fail(tr!("設定的名稱要有 1 到 200 個字元"));
        }
        let old = if v == Value::Unit { self.saved().remove(k) } else { self.saved().insert(k.into(), v) };
        let mut text = String::new();
        Value::Map(self.saved().clone().into_iter().collect()).json(&mut text);
        let result = if text.len() > addons::MAX_DATA {
            Err(tr!("插件最多只能記住 256 KB 的設定").to_owned())
        } else {
            addons::save_data(&self.id, &text)
        };
        result.or_else(|m| {
            match old {
                Some(v) => self.saved().insert(k.into(), v),
                None => self.saved().remove(k),
            };
            fail(m)
        })
    }
}

/// 只比對文字：`p` 是不是 `root` 或在它底下。磁碟機、網路和特殊前綴都要一模一樣。
fn under(p: &Path, root: &Path) -> bool {
    let low = |p: &Path| p.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
    low(p).starts_with(&low(root))
}

thread_local! {
    /// 這條執行緒要來、還沒還的記憶體
    static USED: Cell<isize> = const { Cell::new(0) };
    #[cfg(test)]
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

/// 數每條執行緒用了多少記憶體；其他都交給系統。每個動作之後都要知道有沒有超過，問系統太慢。
struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

/// 系統替每一塊記憶體多花的位元組
const EXTRA: isize = 16;

/// 要到了才算
fn got(p: *mut u8, n: isize) -> *mut u8 {
    if !p.is_null() {
        count(n);
    }
    p
}

fn count(n: isize) {
    // 執行緒結束的途中可能已經讀不到
    let _ = USED.try_with(|u| {
        u.set(u.get().wrapping_add(n));
        #[cfg(test)]
        let _ = PEAK.try_with(|p| p.set(p.get().max(u.get())));
    });
}

// SAFETY: 全部原樣轉給 System，只多做加減；計數不會配置記憶體，也不會 panic
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        got(unsafe { System.alloc(l) }, l.size() as isize + EXTRA)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        got(unsafe { System.alloc_zeroed(l) }, l.size() as isize + EXTRA)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        count(-(l.size() as isize + EXTRA));
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        got(unsafe { System.realloc(p, l, n) }, n as isize - l.size() as isize)
    }
}

/// 在別的執行緒配置的東西換成自己的一份。直接在這裡放掉，會變成還了沒借過的記憶體。
fn adopt<T: Clone>(t: T) -> T {
    let own = t.clone();
    let used = USED.get();
    drop(t);
    USED.set(used);
    own
}

/// 從現在起，這條執行緒有沒有多用超過 `MAX_MEMORY`。
fn too_much() -> impl Fn() -> bool {
    let used = USED.get();
    move || USED.get().wrapping_sub(used) > MAX_MEMORY as isize
}

/// 執行腳本用的執行緒，堆疊特別大（見 `STACKS`）。回傳有沒有開始。
#[must_use]
pub fn thread(work: impl FnOnce() + Send + 'static) -> bool {
    start(&STACKS, work)
}

fn start(sizes: &[usize], work: impl FnOnce() + Send + 'static) -> bool {
    let work = Arc::new(Mutex::new(Some(work)));
    sizes.iter().any(|size| {
        let w = work.clone();
        let go = move || {
            let w = w.lock().ok().and_then(|mut w| w.take());
            if let Some(w) = w {
                w();
            }
        };
        std::thread::Builder::new().stack_size(*size).spawn(go).is_ok()
    })
}

fn good_name(n: &str) -> Res<()> {
    if n.encode_utf16().count() > 255 {
        return fail(tr!("檔名太長"));
    }
    match ops::bad_name(n) {
        Some(why) => fail(trf!("「{}」不能當檔名：{}", n, why)),
        None if device(n) => fail(trf!("「{}」不能當檔名：{}", n, tr!("這是 Windows 保留的名稱"))),
        None => Ok(()),
    }
}

fn io<T>(p: &str, r: std::io::Result<T>) -> Res<T> {
    r.or_else(|e| fail(trf!("無法讀取「{}」：{}", p, ops::io_message(&e))))
}

/// 只收完整、看得懂的 http／https 網址。
fn good_url(u: &str) -> bool {
    let low = u.to_ascii_lowercase();
    let rest = low.strip_prefix("https://").or_else(|| low.strip_prefix("http://"));
    let host = rest.and_then(|r| r.split(['/', '?', '#']).next()).unwrap_or_default();
    // 「@」前面的帳號可以用來假冒網域
    !host.is_empty()
        && !host.contains(['@', '\\'])
        && u.len() <= 2000
        && u.chars().all(|c| !c.is_control() && !c.is_whitespace() && !matches!(c, '"' | '<' | '>' | '\\' | '`'))
}

fn text(p: &Path) -> Option<String> {
    p.to_str().map(str::to_owned)
}

fn files(e: &mut Engine, host: &Rc<RefCell<Host>>) {
    let array = |v: Vec<PathBuf>| -> Array { v.iter().filter_map(|p| text(p)).map(Into::into).collect() };
    let part = |f: fn(&Path) -> Option<&std::ffi::OsStr>| {
        move |p: &str| f(Path::new(p)).unwrap_or_default().to_string_lossy().into_owned()
    };
    e.register_fn("name", part(Path::file_name));
    e.register_fn("stem", part(Path::file_stem));
    e.register_fn("ext", part(Path::extension));
    e.register_fn("parent", |p: &str| Path::new(p).parent().and_then(text).unwrap_or_default());
    e.register_fn("join", |a: &str, b: &str| text(&Path::new(a).join(b)).unwrap_or_default());
    e.register_fn("language", || crate::i18n::current().id());
    e.register_fn("today", crate::backend::listing::today);

    let h = host.clone();
    e.register_fn("message", move |m: Dynamic| -> Res<()> {
        let mut h = h.borrow_mut();
        if h.said >= MAX_SAID || h.plan.messages.len() >= 1000 {
            return Ok(());
        }
        let all = show(&m)?;
        let mut rest = all.chars().filter(|c| !c.is_control() || *c == '\n');
        let mut text: String = rest.by_ref().take(MAX_SAID - h.said).collect();
        h.said += text.chars().count();
        if rest.next().is_some() || h.plan.messages.len() == 999 {
            h.said = MAX_SAID;
            text += "\n";
            text += tr!("（內容太長，後面的沒有顯示）");
        }
        h.plan.messages.push(text);
        Ok(())
    });
    let h = host.clone();
    e.register_fn("folder", move || h.borrow().folder.as_deref().and_then(text).unwrap_or_default());

    let h = host.clone();
    e.register_fn("list", move |p: &str| -> Res<Array> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        let d = io(p, std::fs::read_dir(h.path(p)?))?;
        let mut v: Vec<PathBuf> = d.flatten().map(|e| e.path()).take(MAX_LIST + 1).collect();
        if v.len() > MAX_LIST {
            return fail(trf!("「{}」裡的項目太多", p));
        }
        v.sort();
        Ok(array(v))
    });
    let h = host.clone();
    e.register_fn("read_text", move |p: &str| -> Res<String> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        let file = h.path(p)?;
        if io(p, std::fs::metadata(&file))?.len() > MAX_TEXT {
            return fail(trf!("「{}」太大，插件最多只能讀 2 MB 的文字", p));
        }
        let b = io(p, std::fs::read(&file))?;
        Ok(String::from_utf8_lossy(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).into_owned())
    });
    let h = host.clone();
    e.register_fn("size", move |p: &str| -> Res<i64> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        Ok(io(p, std::fs::metadata(h.path(p)?))?.len() as i64)
    });
    let h = host.clone();
    e.register_fn("modified", move |p: &str| -> Res<String> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        let t = io(p, std::fs::metadata(h.path(p)?).and_then(|m| m.modified()))?;
        Ok(crate::backend::listing::iso_date(t))
    });
    let h = host.clone();
    e.register_fn("is_dir", move |p: &str| -> Res<bool> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        Ok(h.path(p)?.is_dir())
    });
    let h = host.clone();
    e.register_fn("exists", move |p: &str| -> Res<bool> {
        let h = h.borrow();
        h.need(Perm::Read)?;
        Ok(std::fs::symlink_metadata(h.path(p)?).is_ok())
    });

    let h = host.clone();
    e.register_fn("rename", move |p: &str, n: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        good_name(n)?;
        let p = h.target(p)?;
        if p.file_name().is_some_and(|old| old == n) {
            return Ok(());
        }
        h.push(Step::Rename(p, n.into()))
    });
    let h = host.clone();
    e.register_fn("copy_to", move |p: &str, d: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        let s = h.transfer(Step::CopyTo(h.path(p)?, h.path(d)?))?;
        h.push(s)
    });
    let h = host.clone();
    e.register_fn("move_to", move |p: &str, d: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        let s = h.transfer(Step::MoveTo(h.target(p)?, h.path(d)?))?;
        h.push(s)
    });
    let h = host.clone();
    e.register_fn("new_folder", move |p: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        let p = h.path(p)?;
        good_name(&p.file_name().unwrap_or_default().to_string_lossy())?;
        h.push(Step::NewFolder(p))
    });
    let h = host.clone();
    e.register_fn("write_text", move |p: &str, t: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        let file = h.fresh(p)?;
        h.push(Step::WriteText(file, t.into()))
    });
    let h = host.clone();
    e.register_fn("recycle", move |p: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Delete)?;
        let p = h.target(p)?;
        h.push(Step::Recycle(p))
    });
    let h = host.clone();
    e.register_fn("copy_text", move |t: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Clipboard)?;
        h.push(Step::CopyText(t.into()))
    });
    let h = host.clone();
    e.register_fn("open_url", move |u: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Web)?;
        if !good_url(u) {
            return fail(trf!("只能開啟一般的 http 或 https 網址：{}", u.chars().take(100).collect::<String>()));
        }
        h.push(Step::OpenUrl(u.into()))
    });
    let h = host.clone();
    e.register_fn("open", move |p: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Run)?;
        let p = h.path(p)?;
        h.push(Step::Open(p))
    });
    let h = host.clone();
    e.register_fn("run", move |program: &str, args: Array| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Run)?;
        if program.trim().is_empty() || program.contains(char::is_control) {
            return fail(tr!("沒有指定要執行的程式"));
        }
        let args = h.texts(args.iter().map(|a| ("", a)), MAX_ARGS, tr!("程式參數太長"))?;
        let args: Vec<String> = args.into_iter().map(|a| a.1).collect();
        if args.iter().any(|a| a.contains('\0')) {
            return fail(tr!("程式參數裡有無效的字元"));
        }
        h.push(Step::Run(program.into(), args))
    });
}

/// 檔案內容與圖片
fn binary(e: &mut Engine, host: &Rc<RefCell<Host>>) {
    e.register_type_with_name::<Data>("Data");
    e.register_type_with_name::<Img>("Image");
    e.register_get("width", |i: &mut Img| i.0.resolution()[0] as i64);
    e.register_get("height", |i: &mut Img| i.0.resolution()[1] as i64);
    e.register_get("size", |d: &mut Data| d.0.len() as i64);
    e.register_fn("len", |d: &mut Data| d.0.len() as i64);
    e.register_fn("text", |d: &mut Data| -> Res<String> {
        if d.0.len() as u64 > MAX_TEXT { fail(tr!("內容太大，不能當成文字")) } else { Ok(String::from_utf8_lossy(&d.0).into_owned()) }
    });
    // 取出一小段，可以逐個位元組看
    e.register_fn("slice", |d: &mut Data, from: i64, n: i64| -> Blob {
        let from = from.clamp(0, d.0.len() as i64) as usize;
        let n = n.clamp(0, 100_000).min((d.0.len() - from) as i64) as usize;
        d.0[from..from + n].to_vec()
    });
    let h = host.clone();
    e.register_fn("data", move |b: Blob| h.borrow().data(b));
    let h = host.clone();
    e.register_fn("data", move |s: &str| h.borrow().data(s.into()));
    let h = host.clone();
    e.register_fn("+", move |a: Data, b: Data| -> Res<Data> {
        if a.0.len() + b.0.len() > MAX_BYTES {
            return fail(tr!("內容太大，插件一次最多處理 64 MB"));
        }
        h.borrow().data([a.0.as_slice(), b.0.as_slice()].concat())
    });

    let h = host.clone();
    e.register_fn("read_bytes", move |p: &str| h.borrow().read(p));
    let h = host.clone();
    e.register_fn("image_open", move |p: &str| -> Res<Img> {
        let h = h.borrow();
        h.decode(&h.read(p)?.0)
    });
    let h = host.clone();
    e.register_fn("image_from", move |d: Data| h.borrow().decode(&d.0));

    let edit = |e: &mut Engine, name: &str, f: fn(&Host, &Img, [i64; 4]) -> Res<Img>| {
        let (a, b, c) = (host.clone(), host.clone(), host.clone());
        let run = move |h: &Host, i: &Img, n: [i64; 4]| h.alive().and_then(|()| f(h, i, n));
        match name {
            "rotate" => _ = e.register_fn(name, move |i: Img, x: i64| run(&a.borrow(), &i, [x, 0, 0, 0])),
            "resize" => _ = e.register_fn(name, move |i: Img, x: i64, y: i64| run(&b.borrow(), &i, [x, y, 0, 0])),
            _ => _ = e.register_fn(name, move |i: Img, x: i64, y: i64, w: i64, h: i64| run(&c.borrow(), &i, [x, y, w, h])),
        }
    };
    edit(e, "rotate", |h, i, [deg, ..]| {
        if deg % 90 != 0 {
            return fail(tr!("只能轉 90 度的倍數"));
        }
        // 先確定放得下再做；過程中還要一份一樣大的
        h.room(i.0.pixels().len() * 8)?;
        h.image(image_edit::rotate((*i.0).clone(), deg / 90))
    });
    edit(e, "resize", |h, i, [w, y, ..]| {
        if !image_edit::fits(w, y) {
            return fail(tr!("圖片尺寸太大或不正確"));
        }
        h.room((w * y * 8) as usize)?;
        match image_edit::resize(&i.0, w as u32, y as u32) {
            Some(c) => h.image(c),
            None => fail(tr!("無法處理這張圖片")),
        }
    });
    edit(e, "crop", |h, i, [x, y, w, t]| {
        let [iw, ih] = i.0.resolution().map(|n| n as i64);
        let inside = |at: i64, n: i64, max: i64| at >= 0 && n > 0 && at.checked_add(n).is_some_and(|e| e <= max);
        if !inside(x, w, iw) || !inside(y, t, ih) {
            return fail(tr!("裁切的範圍超出圖片"));
        }
        h.room((w * t * 4) as usize)?;
        h.image(image_edit::crop(&i.0, x as usize, y as usize, w as usize, t as usize))
    });
    let save = |h: &Host, i: &Img, q: Option<u8>| {
        h.alive()?;
        match image_edit::encode(&i.0, q) {
            Some(b) => h.data(b),
            None => fail(tr!("無法處理這張圖片")),
        }
    };
    let h = host.clone();
    e.register_fn("to_png", move |i: Img| save(&h.borrow(), &i, None));
    let h = host.clone();
    e.register_fn("to_jpeg", move |i: Img, q: i64| save(&h.borrow(), &i, Some(q.clamp(1, 100) as u8)));

    let h = host.clone();
    e.register_fn("write_bytes", move |p: &str, d: Data| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Write)?;
        let file = h.fresh(p)?;
        h.push(Step::WriteBytes(file, d.0.clone()))
    });
    let h = host.clone();
    e.register_fn("overwrite_bytes", move |p: &str, d: Data| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Overwrite)?;
        let file = h.existing(p)?;
        h.push(Step::Replace(file, d.0.clone()))
    });
    let h = host.clone();
    e.register_fn("overwrite_text", move |p: &str, t: &str| -> Res<()> {
        let mut h = h.borrow_mut();
        h.need(Perm::Overwrite)?;
        let file = h.existing(p)?;
        let d = h.data(t.into())?;
        h.push(Step::Replace(file, d.0.clone()))
    });
}

fn network(e: &mut Engine, host: &Rc<RefCell<Host>>, end: &Rc<Cell<Instant>>) {
    // 不握著 host 連線，才不會擋到別的功能
    let fetch = {
        let (host, end) = (host.clone(), end.clone());
        move |url: &str, body: Option<&[u8]>, headers: Map| -> Res<Map> {
            // 請求會交給另一條執行緒，由它放掉
            let before = USED.get();
            let (hosts, headers) = {
                let mut h = host.borrow_mut();
                h.need(Perm::Network)?;
                h.fetches += 1;
                if h.fetches > MAX_FETCHES {
                    return fail(tr!("連線次數太多，已經停止"));
                }
                let headers = h.texts(headers.iter().map(|(k, v)| (k.as_str(), v)), MAX_HEADERS, tr!("連網的標頭太長"))?;
                (h.hosts.clone(), headers)
            };
            let r = http::fetch(http::Request { url: url.into(), body: body.map(<[u8]>::to_vec), headers, hosts, deadline: end.get() });
            USED.set(before);
            let r = adopt(r.map_err(adopt).or_else(fail)?);
            let mut m = Map::new();
            m.insert("ok".into(), (200..300).contains(&r.status).into());
            m.insert("status".into(), i64::from(r.status).into());
            m.insert("type".into(), r.kind.into());
            m.insert("body".into(), Dynamic::from(host.borrow().data(r.body)?));
            Ok(m)
        }
    };
    let f = fetch.clone();
    e.register_fn("http_get", move |u: &str| f(u, None, Map::new()));
    let f = fetch.clone();
    e.register_fn("http_get", move |u: &str, h: Map| f(u, None, h));
    let f = fetch.clone();
    e.register_fn("http_post", move |u: &str, b: &str, h: Map| f(u, Some(b.as_bytes()), h));
    e.register_fn("http_post", move |u: &str, b: Data, h: Map| fetch(u, Some(&b.0), h));
    e.register_fn("encode_url", |s: &str| http::encode(s, true));
}

/// 輸入框、面板、外觀、記住的設定
fn interface(e: &mut Engine, host: &Rc<RefCell<Host>>, end: &Rc<Cell<Instant>>, due: &Due, say: &Rc<dyn Fn(Say)>) {
    for (name, kind, params, least) in widget::BUILDERS {
        for n in least..=params.len() {
            let make = move |a: &[Dynamic]| {
                let mut m: Map = params.iter().zip(a).map(|(k, v)| ((*k).into(), v.clone())).collect();
                m.insert("type".into(), kind.into());
                if name.starts_with("primary") {
                    m.insert("primary".into(), true.into());
                }
                m
            };
            match n {
                0 => e.register_fn(name, move || make(&[])),
                1 => e.register_fn(name, move |a: Dynamic| make(&[a])),
                2 => e.register_fn(name, move |a: Dynamic, b: Dynamic| make(&[a, b])),
                3 => e.register_fn(name, move |a: Dynamic, b: Dynamic, c: Dynamic| make(&[a, b, c])),
                4 => e.register_fn(name, move |a: Dynamic, b: Dynamic, c: Dynamic, d: Dynamic| make(&[a, b, c, d])),
                _ => e.register_fn(name, move |a: Dynamic, b: Dynamic, c: Dynamic, d: Dynamic, x: Dynamic| make(&[a, b, c, d, x])),
            };
        }
    }

    let (h, s, end, due) = (host.clone(), say.clone(), end.clone(), due.clone());
    e.register_fn("ask", move |title: &str, fields: Array| -> Res<Dynamic> {
        let (rx, q) = {
            let mut h = h.borrow_mut();
            h.alive()?;
            if h.auto {
                return fail(tr!("自動執行時不能跳出輸入框"));
            }
            h.asks += 1;
            if h.asks > MAX_ASKS {
                return fail(tr!("問太多次了，已經停止"));
            }
            let before = USED.get();
            let fields = widget::widgets(&fields).or_else(fail)?;
            let mut values = Values::default();
            widget::defaults(&fields, &mut values);
            let (reply, rx) = mpsc::channel();
            let title = title.chars().filter(|c| !c.is_control() && !addons::bidi(*c)).take(200).collect();
            let q = Question { id: h.id.clone(), title, fields, values, granted: vec![], reply };
            h.give(before)?;
            (rx, q)
        };
        let begin = Instant::now();
        set_due(&due, None);
        s(Say::Ask(q));
        let a = rx.recv().map(adopt);
        // 等使用者的時間不算
        end.set(end.get() + begin.elapsed());
        set_due(&due, Some(end.get()));
        let mut h = h.borrow_mut();
        let Ok(a) = a else {
            // 按了取消就別再問，否則關不掉
            h.asks = MAX_ASKS;
            return Ok(Dynamic::UNIT);
        };
        h.grant(&a);
        Ok(a.values.into_iter().map(|(k, v)| (k.into(), v.into_script())).collect::<Map>().into())
    });
    let h = host.clone();
    e.register_fn("values", move || -> Map {
        h.borrow().values.iter().map(|(k, v)| (k.into(), v.clone().into_script())).collect()
    });
    let h = host.clone();
    e.register_fn("is_auto", move || h.borrow().auto);

    let h = host.clone();
    e.register_fn("save", move |k: &str, v: Dynamic| h.borrow_mut().save(k, &v));
    let h = host.clone();
    e.register_fn("load", move |k: &str, other: Dynamic| -> Dynamic {
        h.borrow_mut().saved().get(k).cloned().map_or(other, Value::into_script)
    });

    for (place, show, close) in [(Place::Side, "show_panel", "close_panel"), (Place::Window, "show_window", "close_window")] {
        let (h, s) = (host.clone(), say.clone());
        e.register_fn(show, move |title: &str, w: Array| -> Res<()> {
            h.borrow_mut().view(Perm::Ui)?;
            let before = USED.get();
            let title = title.chars().filter(|c| !c.is_control() && !addons::bidi(*c)).take(100).collect();
            let view = View { title, place, widgets: widget::widgets(&w).or_else(fail)? };
            h.borrow().give(before)?;
            s(Say::Show(view));
            Ok(())
        });
        let (h, s) = (host.clone(), say.clone());
        e.register_fn(close, move || -> Res<()> {
            h.borrow_mut().view(Perm::Ui)?;
            s(Say::Close(place));
            Ok(())
        });
    }
    let (h, s) = (host.clone(), say.clone());
    e.register_fn("set_look", move |k: &str, v: Dynamic| -> Res<()> {
        h.borrow_mut().view(Perm::Theme)?;
        let v = show(&v)?;
        if v.len() > 1000 || !crate::addon_host::good_look(k, &v) {
            return fail(trf!("不能把外觀的「{}」設成「{}」", k, v.chars().take(100).collect::<String>()));
        }
        s(Say::Look(Some((k.into(), v))));
        Ok(())
    });
    let (h, s) = (host.clone(), say.clone());
    e.register_fn("reset_look", move || -> Res<()> {
        h.borrow_mut().view(Perm::Theme)?;
        s(Say::Look(None));
        Ok(())
    });
}

impl Host {
    fn view(&mut self, p: Perm) -> Res<()> {
        self.need(p)?;
        self.views += 1;
        if self.views > MAX_VIEWS { fail(tr!("更新畫面太多次，已經停止")) } else { Ok(()) }
    }

    /// 使用者親自選的資料夾，腳本可以用。以前選過、這次又填同一個的也算。
    fn grant(&mut self, a: &Answer) {
        let old = addons::picked_folders(&self.id);
        let again = old.into_iter().filter(|p| a.values.values().any(|v| matches!(v, Value::Text(t) if Path::new(t) == p)));
        for p in a.granted.iter().cloned().chain(again) {
            if let Ok(r) = std::fs::canonicalize(&p) {
                self.guard.roots.push(r);
                self.given.push(p);
            }
        }
    }
}

fn set_due(d: &Due, at: Option<Instant>) {
    if let Ok(mut d) = d.lock() {
        *d = at;
    }
}

/// 可以執行多久
fn time_limit() -> Duration {
    #[cfg(test)]
    if let Some(d) = tests::LIMIT.get() {
        return d;
    }
    TIME_LIMIT
}

/// 在背景執行緒執行。回傳排好的計畫，或給使用者看的錯誤；途中的事用 `say` 通知。
pub fn run(src: &str, job: Job, say: impl Fn(Say) + 'static) -> Result<Plan, String> {
    let given: Vec<PathBuf> = job.folder.iter().chain(&job.selected).cloned().collect();
    let roots = given.iter().filter_map(|p| std::fs::canonicalize(p).ok()).collect();
    let own = crate::settings::file().and_then(|f| std::fs::canonicalize(f.parent()?).ok());
    let end = Rc::new(Cell::new(Instant::now() + time_limit()));
    set_due(&job.due, Some(end.get()));
    let host = Rc::new(RefCell::new(Host {
        perms: job.perms,
        folder: job.folder,
        given,
        guard: Guard { roots, own },
        stop: job.stop.clone(),
        end: end.clone(),
        plan: Plan { id: job.id.clone(), ..Plan::default() },
        planned: 0,
        said: 0,
        id: job.id,
        hosts: job.hosts,
        auto: job.auto,
        asks: 0,
        views: 0,
        fetches: 0,
        saved: None,
        values: job.answer.values.clone(),
        held: Rc::default(),
    }));
    host.borrow_mut().grant(&job.answer);
    let say: Rc<dyn Fn(Say)> = Rc::new(say);
    let mut e = engine();
    files(&mut e, &host);
    binary(&mut e, &host);
    network(&mut e, &host, &end);
    interface(&mut e, &host, &end, &job.due, &say);
    let picked: Vec<String> = job.selected.iter().filter_map(|p| text(p)).collect();
    e.register_fn("selected", move || -> Array { picked.iter().cloned().map(Into::into).collect() });
    let stop = job.stop;
    let full = too_much();
    // 語言傳來的次數在陣列功能裡每次呼叫都重來，所以自己算。有些功能（像 `sort_by`）會把錯誤吞掉，停過就要一直停
    let (done, over) = (Cell::new(0u64), Rc::new(Cell::new(false)));
    let halt = over.clone();
    #[cfg(not(test))]
    let most = MAX_OPERATIONS;
    #[cfg(test)]
    let most = tests::MOST.get();
    e.on_progress(move |_| {
        let n = done.get() + 1;
        done.set(n);
        if !halt.get() {
            let late = n % 16 == 0 && Instant::now() > end.get();
            halt.set(late || n > most || stop.load(Relaxed) || full());
        }
        halt.get().then_some(Dynamic::UNIT)
    });

    let mut scope = Scope::new();
    let r = e.compile(code(src)).map_err(Fail::from).and_then(|ast| match job.call {
        Call::Main => e.run_ast_with_scope(&mut scope, &ast),
        Call::Function(name, v) => {
            let Some(n) = ast.iter_functions().find(|f| f.name == name).map(|f| f.params.len()) else {
                return fail(trf!("找不到函式「{}」", name));
            };
            // 只跑這個函式，不從頭執行整份腳本
            let o = CallFnOptions::new().eval_ast(false);
            let args = if n == 0 { vec![] } else { vec![v.into_script()] };
            e.call_fn_with_options::<Dynamic>(o, &mut scope, &ast, name, args).map(|_| ())
        }
    });
    let r = if over.get() {
        let at = r.err().map_or(Position::NONE, |e| e.position());
        Err(EvalAltResult::ErrorTerminated(Dynamic::UNIT, at).into())
    } else {
        r
    };
    if let Err(err) = r {
        return Err(explain(&err));
    }
    // 函式都還握著 host，所以用搬走的
    let mut h = host.borrow_mut();
    let guard = std::mem::take(&mut h.guard);
    Ok(Plan { guard, ..std::mem::take(&mut h.plan) })
}

fn explain(e: &EvalAltResult) -> String {
    let mut inner = e;
    while let EvalAltResult::ErrorInFunctionCall(_, _, next, _) = inner {
        inner = next;
    }
    let what = match inner {
        EvalAltResult::ErrorTerminated(..) | EvalAltResult::ErrorTooManyOperations(_) => tr!("執行太久或用太多記憶體，已經停止").to_owned(),
        EvalAltResult::ErrorRuntime(m, _) => show(m).unwrap_or_default(),
        e => {
            let mut s = e.to_string();
            // 行號另外寫，不留重複的
            if let Some(i) = s.rfind(" (line ") {
                s.truncate(i);
            }
            s
        }
    };
    match inner.position().line().or(e.position().line()) {
        Some(l) => trf!("第 {} 行：{}", l, what),
        None => what,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// 真的去碰過磁碟或網路的路徑
        pub(super) static TOUCHED: RefCell<Vec<PathBuf>> = const { RefCell::new(vec![]) };
        /// 這條執行緒跑腳本的時限；機器忙的時候才不會誤判
        pub(super) static LIMIT: Cell<Option<Duration>> = const { Cell::new(None) };
        /// 最多幾個運算；調小才不用等很久
        pub(super) static MOST: Cell<u64> = const { Cell::new(MAX_OPERATIONS) };
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(n: &str) -> Self {
            let d = std::env::temp_dir().join(format!("explorer_script_{n}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(d.join("in").join("sub")).unwrap();
            std::fs::write(d.join("in").join("a.txt"), "甲\n乙").unwrap();
            std::fs::write(d.join("secret.txt"), "x").unwrap();
            Tmp(d)
        }
        fn go(&self, perms: &[Perm], src: &str) -> Result<Plan, String> {
            let mut p = Perms::default();
            perms.iter().for_each(|x| p.add(*x));
            let folder = self.0.join("in");
            let job = Job { id: "t".into(), perms: p, selected: vec![folder.join("a.txt")], folder: Some(folder), ..Job::default() };
            run(src, job, |_| {})
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn plans_without_touching_anything() {
        let t = Tmp::new("plan");
        let src = r#"
            for p in selected() { rename(p, stem(p) + "-1." + ext(p)); }
            new_folder("new");
            copy_to("a.txt", "new");
            message(`${read_text("a.txt").split("\n").len()} ${list(folder()).len()} ${size("a.txt")}`);
        "#;
        let p = t.go(&[Perm::Read, Perm::Write], src).unwrap();
        let d = t.0.join("in");
        let want = vec![
            Step::Rename(d.join("a.txt"), "a-1.txt".into()),
            Step::NewFolder(d.join("new")),
            Step::CopyTo(d.join("a.txt"), d.join("new")),
        ];
        assert_eq!((p.steps, p.messages), (want, vec!["2 2 7".to_owned()]));
        assert!(d.join("a.txt").exists() && !d.join("new").exists());
    }

    #[test]
    fn undeclared_permissions_are_stopped() {
        let t = Tmp::new("perm");
        for (f, p) in FUNCTIONS.iter().filter_map(|(f, p)| Some((f, (*p)?))) {
            let args = match *f {
                "rename" | "copy_to" | "move_to" | "write_text" => r#"("a.txt", "b")"#,
                "run" => r#"("notepad", [])"#,
                "write_bytes" | "overwrite_bytes" => r#"("a.txt", data("b"))"#,
                "overwrite_text" => r#"("a.txt", "b")"#,
                "http_post" => r#"("https://example.com/", "", #{})"#,
                "http_get" => r#"("https://example.com/")"#,
                "show_panel" | "show_window" => r#"("a", [])"#,
                "close_panel" | "close_window" | "reset_look" => "()",
                "set_look" => r#"("blur", "10")"#,
                _ => r#"("a.txt")"#,
            };
            let others: Vec<Perm> = Perm::ALL.into_iter().filter(|x| *x != p).collect();
            let e = t.go(&others, &format!("{f}{args};")).unwrap_err();
            assert!(e.contains(p.name()), "{f}: {e}");
            // 藏在函式指標裡也一樣
            let hidden = format!(r#"let f = Fn("{}" + "{}"); f.call{args};"#, &f[..1], &f[1..]);
            assert!(t.go(&others, &hidden).unwrap_err().contains(p.name()), "{f}");
        }
    }

    #[test]
    fn cannot_leave_the_folder() {
        let t = Tmp::new("escape");
        let secret = t.0.join("secret.txt").display().to_string().replace('\\', "\\\\");
        for p in [
            "..\\\\secret.txt", "../secret.txt", "sub\\\\..\\\\..\\\\secret.txt", &secret, "C:\\\\Windows\\\\win.ini", "C:secret.txt",
            "\\\\Windows\\\\win.ini", "a.txt:hidden", "NUL", "sub\\\\con.txt", "\\\\\\\\evil\\\\share\\\\a", "\\\\\\\\.\\\\C:",
        ] {
            assert!(t.go(&Perm::ALL, &format!(r#"exists("{p}");"#)).is_err(), "{p}");
            assert!(t.go(&Perm::ALL, &format!(r#"recycle("{p}");"#)).is_err(), "{p}");
            assert!(t.go(&Perm::ALL, &format!(r#"write_text("{p}", "");"#)).is_err(), "{p}");
            assert!(t.go(&Perm::ALL, &format!(r#"write_bytes("{p}", data(""));"#)).is_err(), "{p}");
            assert!(t.go(&Perm::ALL, &format!(r#"overwrite_text("{p}", "");"#)).is_err(), "{p}");
            assert!(t.go(&Perm::ALL, &format!(r#"read_bytes("{p}");"#)).is_err(), "{p}");
        }
        for s in [
            r#"rename("a.txt", "..\\b.txt");"#, r#"rename("a.txt", "NUL");"#, "recycle(folder());", r#"recycle(".");"#,
            r#"write_text("a.txt", "x");"#, r#"open_url("file:///C:/");"#, r#"open_url("https://a@b.c/");"#, r#"open_url("ms-settings:");"#,
        ] {
            assert!(t.go(&Perm::ALL, s).is_err(), "{s}");
        }
        assert!(t.go(&Perm::ALL, r#"open_url("https://example.com/?q=甲"); write_text("sub\\b.txt", "x");"#).is_ok());
    }

    #[test]
    fn runaway_scripts_stop() {
        let t = Tmp::new("loop");
        let begin = Instant::now();
        for s in ["loop { }", "fn f() { f() } f();", r#"let s = "x"; loop { s += s; }"#, "let a = [0]; loop { a += a; }"] {
            assert!(t.go(&[], s).is_err(), "{s}");
        }
        assert!(begin.elapsed() < TIME_LIMIT * 3);
    }

    #[test]
    fn dangerous_steps_always_ask() {
        assert!(Step::WriteText("a.bat".into(), String::new()).risky());
        assert!(Step::Rename("a.txt".into(), "a.LNK".into()).risky());
        assert!(!Step::Rename("a.txt".into(), "b.txt".into()).risky());
        assert!(Step::Recycle("a".into()).risky() && Step::OpenUrl(String::new()).risky());
    }

    /// 會問問題的腳本；`reply` 決定怎麼回答
    fn asks(t: &Tmp, src: &str, auto: bool, reply: impl Fn(Question) + 'static) -> Result<Plan, String> {
        let mut perms = Perms::default();
        Perm::ALL.into_iter().for_each(|p| perms.add(p));
        let job = Job { id: "t".into(), perms, folder: Some(t.0.join("in")), auto, ..Job::default() };
        run(src, job, move |s| {
            if let Say::Ask(q) = s {
                reply(q);
            }
        })
    }

    #[test]
    fn asking() {
        let t = Tmp::new("ask");
        let src = r#"
            let r = ask("要加什麼？", [input("p", "前綴", "x"), number("n", "數量", 3, 1, 5), checkbox("c", "全部", true), choice("k", "種類", ["a", "b"])]);
            if r == () { message("cancel"); let again = ask("再問", []); message(again == ()); } else { message(`${r.p} ${r.n.to_int()} ${r.c} ${r.k}`); }
        "#;
        let p = asks(&t, src, false, |mut q| {
            q.values.insert("p".into(), Value::Text("新".into()));
            // 等待的時間比執行上限還久也沒關係
            std::thread::spawn(move || {
                std::thread::sleep(TIME_LIMIT + Duration::from_secs(1));
                q.answer();
            });
        });
        assert_eq!(p.unwrap().messages, ["新 3 true a"]);
        // 取消後不能一直再問
        assert!(asks(&t, src, false, drop).is_err());
        assert!(asks(&t, src, true, Question::answer).is_err());
    }

    #[test]
    fn only_folders_picked_by_the_user() {
        let t = Tmp::new("grant");
        let secret = t.0.join("secret.txt").display().to_string().replace('\\', "\\\\");
        let src = format!(r#"ask("a", [folder_input("d", "資料夾")]); message(read_text("{secret}"));"#);
        let dir = t.0.clone();
        // 只是填了文字不算
        let typed = dir.display().to_string();
        let r = asks(&t, &src, false, move |mut q| {
            q.values.insert("d".into(), Value::Text(typed.clone()));
            q.answer();
        });
        assert!(r.is_err());
        let r = asks(&t, &src, false, move |mut q| {
            q.grant("d".into(), dir.clone());
            q.answer();
        });
        addons::clear_data("t");
        assert_eq!(r.unwrap().messages, ["x"]);
    }

    #[test]
    fn overwriting_asks_and_keeps_the_original() {
        let t = Tmp::new("over");
        let p = t.go(&[Perm::Overwrite], r#"overwrite_text("a.txt", "new");"#).unwrap();
        assert!(matches!(&p.steps[..], [Step::Replace(f, b)] if f.ends_with("a.txt") && ***b == *b"new"));
        assert!(p.steps[0].risky() && p.steps[0].on_files() && p.steps[0].source().is_some());
        assert_eq!(std::fs::read_to_string(t.0.join("in").join("a.txt")).unwrap(), "甲\n乙");
        // write 權限不能覆蓋，overwrite 也不能憑空新增
        assert!(t.go(&[Perm::Write], r#"write_bytes("a.txt", data("x"));"#).is_err());
        assert!(t.go(&[Perm::Overwrite], r#"overwrite_text("none.txt", "x");"#).is_err());
        assert!(t.go(&[Perm::Overwrite], r#"overwrite_text("sub", "x");"#).is_err());
        assert!(Step::WriteBytes("a.exe".into(), Arc::default()).risky());
    }

    #[test]
    fn bytes_and_pictures() {
        let t = Tmp::new("bytes");
        let img = ColorImage::filled([8, 4], eframe::egui::Color32::RED);
        std::fs::write(t.0.join("in").join("p.png"), image_edit::encode(&img, None).unwrap()).unwrap();
        let src = r#"
            let i = image_open("p.png");
            let j = i.resize(4, 2).rotate(90).crop(0, 0, 2, 3);
            let d = to_png(j);
            message(`${i.width} ${i.height} ${j.width} ${j.height} ${d.slice(1, 3)} ${data("ab") + data("c")}`);
            message(image_from(d).width);
            message((data("ab") + data("c")).text());
            write_bytes("q.jpg", to_jpeg(i, 80));
        "#;
        let p = t.go(&[Perm::Read, Perm::Write], src).unwrap();
        assert!(p.messages[0].starts_with("8 4 2 3 [80, 78, 71]") || p.messages[0].starts_with("8 4 2 3 [50 4e 47]") || p.messages[0].starts_with("8 4 2 3 [504e47]"), "{:?}", p.messages);
        assert_eq!(p.messages[1..], ["2", "abc"]);
        assert!(matches!(&p.steps[..], [Step::WriteBytes(_, b)] if b.starts_with(b"\xff\xd8")));
        for s in [
            r#"image_open("a.txt");"#, r#"image_open("p.png").resize(100000, 100000);"#, r#"image_open("p.png").resize(-1, 5);"#,
            r#"image_open("p.png").crop(7, 0, 2, 1);"#, r#"image_open("p.png").crop(9223372036854775807, 0, 2, 1);"#,
            r#"let d = data("x"); loop { d = d + d; }"#,
            // 一張張留著也會用完額度
            r#"let a = []; let i = image_open("p.png"); loop { a.push(i.resize(7000, 7000)); }"#,
        ] {
            assert!(t.go(&[Perm::Read], s).is_err(), "{s}");
        }
    }

    #[test]
    fn network_only_reaches_declared_hosts() {
        let t = Tmp::new("net");
        for u in ["https://example.com/", "https://127.0.0.1/", "http://example.com/", "https://localhost/", "file:///c:/"] {
            assert!(t.go(&[Perm::Network], &format!(r#"http_get("{u}");"#)).is_err(), "{u}");
        }
    }

    #[test]
    fn remembering() {
        let t = Tmp::new("save");
        let id = format!("t-save-{}", std::process::id());
        let go = |src: &str| {
            run(src, Job { id: id.clone(), folder: Some(t.0.join("in")), ..Job::default() }, |_| {}).map(|p| p.messages)
        };
        go(r#"save("a", #{ n: -3, f: 1.5, t: "引\"號\\\n", l: [true, ()] }); save("b", 1); save("b", ());"#).unwrap();
        let got = go(r#"let a = load("a", 0); message(`${a.n} ${a.f} ${a.t} ${a.l.len()} ${load("b", "none")}`);"#);
        assert!(go(r#"let s = "x"; s.pad(300000, "x"); save("big", s);"#).is_err());
        assert_eq!(go(r#"message(load("big", 1));"#).unwrap(), ["1"]);
        addons::clear_data(&id);
        assert_eq!(got.unwrap(), ["-3 1.5 引\"號\\\n 2 none"]);
        assert_eq!(go(r#"message(load("a", 0));"#).unwrap(), ["0"]);
    }

    #[test]
    fn calling_one_function() {
        let t = Tmp::new("call");
        let go = |name: &str, v: Value| {
            let answer = Answer { values: Values::from([("x".into(), Value::Text("v".into()))]), granted: vec![] };
            let job = Job { id: "t".into(), folder: Some(t.0.join("in")), call: Call::Function(name.into(), v), answer, ..Job::default() };
            run(r#"message("top"); fn a() { message(values().x); } fn b(v) { message(v); }"#, job, |_| {}).map(|p| p.messages)
        };
        assert_eq!(go("a", Value::Int(1)).unwrap(), ["v"]);
        assert_eq!(go("b", Value::Int(1)).unwrap(), ["1"]);
        // 不能從介面直接呼叫內建功能
        assert!(go("folder", Value::Unit).is_err());
    }

    #[test]
    fn widgets_are_checked() {
        let t = Tmp::new("ui");
        let ok = r#"show_panel("a", [heading("h"), "文字", line(), progress(0.5), button("b", "go", 1), primary_button("c", "go"),
            list_box(["x", #{ label: "y", value: 2 }], "go"), table(["a"], [["1"]]), row([label("l"), input("i", "I")])]);"#;
        assert!(t.go(&[Perm::Ui], ok).is_ok(), "{:?}", t.go(&[Perm::Ui], ok));
        for bad in ["show_panel(\"a\", [1]);", "show_panel(\"a\", [#{ type: \"html\" }]);", "let a = []; for i in 0..500 { a.push(line()); } show_panel(\"a\", a);"] {
            assert!(t.go(&[Perm::Ui], bad).is_err(), "{bad}");
        }
    }

    /// 跑一段腳本，回傳過程中這條執行緒最多多用了多少記憶體
    fn peak(t: &Tmp, src: &str) -> (Result<Plan, String>, isize) {
        let begin = USED.get();
        PEAK.set(begin);
        let r = t.go(&Perm::ALL, src);
        (r, PEAK.get() - begin)
    }

    #[test]
    fn one_call_cannot_blow_up() {
        let t = Tmp::new("blow");
        LIMIT.set(Some(TIME_LIMIT * 20));
        let start = r#"let s = ""; s.pad(30000, "x"); let t = ""; t.pad(9000, "y"); "#;
        // 每一圈長度加倍：22 圈是四百萬份
        let twice = "let f = || 1; for i in 0..22 { let g = f; let h = f; f = || [g, h]; } let a = [f]; let m = #{ a: f }; ";
        // 名稱不算在語言的大小限制裡
        let key = r#"let k = ""; k.pad(3000000, "\x01"); let m = #{}; m[k] = 1; "#;
        for s in [
            format!(r#"{start}s.replace("x", t);"#), format!(r#"{start}s.replace('x', t);"#), format!(r#"{start}s.replace("", t);"#),
            format!(r#"{start}Fn("re" + "place").call(s, "x", t);"#),
            format!("{key}let a = []; a.pad(1000, m);"),
            format!("{key}m.to_string();"), format!("{key}`${{m}}`;"), format!("{key}\"\" + [m];"), format!("{key}print(m);"), format!("{key}m.to_json();"),
            format!("{key}message([m]);"), format!("{key}throw m;"), format!("{key}set_look(\"blur\", m);"), format!("{key}run(\"notepad\", [m]);"),
            format!("{key}http_get(\"https://example.com/\", #{{ a: m }});"),
        ] {
            let (r, n) = peak(&t, &s);
            assert!(r.as_ref().is_err_and(|e| !e.contains("Syntax")) && n < 100 << 20, "{s}: {n} {r:?}");
        }
        // 這些做得完，但不能把函式帶著的資料也寫出來，元件裡太長的內容則只取前面
        for s in [format!("{twice}m.to_json();"), format!("{twice}message(a);"), format!(r#"{key}show_panel("a", [heading(m), label([m])]);"#)] {
            let (r, n) = peak(&t, &s);
            assert!(r.is_ok() && n < 100 << 20, "{s}: {n} {r:?}");
        }
    }

    /// 在另一條執行緒跑，最多等 60 秒；None = 停不下來
    fn within(src: &str, limit: Duration, most: u64, stop: Arc<AtomicBool>) -> Option<Result<Plan, String>> {
        let (tx, rx) = mpsc::channel();
        let src = src.to_owned();
        let ok = thread(move || {
            LIMIT.set(Some(limit));
            MOST.set(most);
            let mut perms = Perms::default();
            Perm::ALL.into_iter().for_each(|p| perms.add(p));
            let _ = tx.send(run(&src, Job { id: "t".into(), perms, stop, ..Job::default() }, |_| {}));
        });
        assert!(ok);
        rx.recv_timeout(Duration::from_secs(60)).ok()
    }

    #[test]
    fn array_functions_can_be_stopped() {
        let words = tr!("執行太久或用太多記憶體，已經停止");
        let nested = "fn g() { let b = []; b.pad(30000, 1); b.for_each(|| 1); } let a = []; a.pad(30000, 1); a.for_each(|| g());";
        let sort = "let a = []; a.pad(3000, 1); let i = 0; a.sort_by(|x, y| { let b = []; b.pad(3000, 1); b.sort_by(|p, q| { let c = []; c.pad(3000, 1); c.sort_by(|r, s| 0); 0 }); 0 });";
        let dedup = "let a = []; a.pad(3000, 1); a.dedup(|x, y| { let b = []; b.pad(3000, 1); b.dedup(|p, q| { let d = []; d.pad(3000, 1); d.dedup(|r, s| false); false }); false });";
        // 錯誤被吞掉之後，也不能當作正常做完
        for s in [nested, sort, dedup] {
            let r = within(s, Duration::from_millis(500), MAX_OPERATIONS, Arc::default());
            assert!(r.as_ref().is_some_and(|r| r.as_ref().is_err_and(|e| e.contains(words))), "{s}: {r:?}");
        }
        // 時間還很多，但運算次數到了
        let r = within(nested, Duration::from_secs(600), 1_000_000, Arc::default());
        assert!(r.is_some_and(|r| r.is_err_and(|e| e.contains(words))));
        // 使用者停用
        let stop = Arc::<AtomicBool>::default();
        let s = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            s.store(true, Relaxed);
        });
        // 只有停用才能讓它在等待的時間裡結束
        assert!(within(nested, Duration::from_secs(600), u64::MAX, stop).is_some_and(|r| r.is_err()));
    }

    #[test]
    fn many_long_values_are_added_up_while_reading() {
        let t = Tmp::new("many");
        LIMIT.set(Some(TIME_LIMIT * 20));
        // 每一項寫成文字，連帶著的資料都寫出來的話是 4 MB
        let big = r#"let f = || 1; for i in 0..16 { let g = f; let h = f; f = || [g, h]; } let a = []; a.pad(45000, [f]); let m = #{}; for i in 0..8000 { m["h" + i] = [f]; } "#;
        for (s, why) in [
            (r#"let b = []; b.pad(99000, f); run("notepad", b);"#, tr!("程式參數太長")), (r#"http_get("https://example.com/", m);"#, tr!("連網的標頭太長")),
            (r#"http_post("https://example.com/", "", m);"#, tr!("連網的標頭太長")),
        ] {
            let (r, n) = peak(&t, &format!("{big}{s}"));
            assert!(r.as_ref().is_err_and(|e| e.contains(why)) && n < 100 << 20, "{s}: {n} {:?}", r.err());
        }
        let (r, n) = peak(&t, &format!(r#"{big}run("notepad", a);"#));
        assert!(r.is_ok() && n < 100 << 20, "{n}");
        // 一般長度的不受影響
        let p = t.go(&[Perm::Run], r#"run("notepad", ["a b", 1, 2.5, 'c', ["d"], ""]);"#).unwrap();
        assert_eq!(p.steps, [Step::Run("notepad".into(), ["a b", "1", "2.5", "c", "[\"d\"]", ""].map(String::from).to_vec())]);
    }

    #[test]
    fn table_cells_are_cut_early() {
        let chain = "let f = || 1; for i in 0..50000 { let g = f; f = || g; } let r = []; r.pad(20, [f]); let rows = []; rows.pad(1500, r);";
        let r = within(&format!(r#"{chain} show_panel("a", [table(["x"], rows)]);"#), TIME_LIMIT * 4, MAX_OPERATIONS, Arc::default());
        assert!(r.as_ref().is_some_and(|r| r.is_ok()), "{r:?}");
    }

    #[test]
    fn pictures_and_plans_have_their_own_room() {
        let t = Tmp::new("room");
        LIMIT.set(Some(TIME_LIMIT * 20));
        let img = ColorImage::filled([8, 4], eframe::egui::Color32::RED);
        std::fs::write(t.0.join("in").join("p.png"), image_edit::encode(&img, None).unwrap()).unwrap();
        // 三張 128 MB 的圖片，超過變數的上限；放掉的可以再用
        let src = r#"
            let i = image_open("p.png");
            let a = []; for n in 0..3 { a.push(i.resize(8000, 4000)); }
            a.clear();
            for n in 0..6 { let b = i.resize(8000, 4000); b = b.crop(0, 0, 4000, 4000).rotate(90); }
            write_bytes("q.jpg", to_jpeg(i, 80));
        "#;
        let (r, n) = peak(&t, src);
        assert!(r.is_ok(), "{n} {r:?}");
        // 要寫的文字不佔變數的額度
        let src = r#"let s = "x"; s.pad(4000000, "x"); for i in 0..66 { write_text("n" + i, s); }"#;
        assert_eq!(t.go(&[Perm::Write], src).unwrap().steps.len(), 66);
        // 放進計畫卻失敗的，不能變成多出來的額度
        let src = r#"let s = "x"; s.pad(4000000, "x"); for i in 0..200 { try { write_bytes("n" + i, data(s)); } catch { } } throw "";"#;
        let begin = USED.get();
        let (r, _) = peak(&t, src);
        // 放得進計畫的在結束時才放掉
        assert!(r.is_err() && USED.get() - begin > -(MAX_PLANNED as isize + (8 << 20)), "{}", USED.get() - begin);
        // 已經交給介面的不佔變數的額度
        let views = |n: usize| format!(r#"let s = "x"; s.pad(20000, "x"); let a = []; a.pad(190, s); for i in 0..{n} {{ show_panel("a", a); }}"#);
        assert!(t.go(&[Perm::Ui], &views(60)).is_ok());
    }

    #[test]
    fn memory_is_counted_right() {
        let begin = USED.get();
        // 沒要到的不算
        let mut v = vec![0u8; 100];
        assert!(v.try_reserve_exact(1 << 60).is_err() && Vec::<u8>::new().try_reserve_exact(1 << 60).is_err());
        drop(v);
        assert_eq!(USED.get(), begin);
        // 別的執行緒給的放掉後不能變負的
        let r = std::thread::spawn(|| http::Reply { status: 200, kind: String::new(), body: vec![1; 10 << 20] }).join().unwrap();
        let before = USED.get();
        let r = adopt(r);
        assert!((10 << 20..11 << 20).contains(&(USED.get() - before)));
        drop(r);
        assert!((USED.get() - before).abs() < 1000);
    }

    #[test]
    fn too_late_for_anything() {
        let t = Tmp::new("late");
        LIMIT.set(Some(Duration::ZERO));
        for s in [r#"data("x");"#, r#"run("a", ["b"]);"#] {
            assert!(t.go(&[Perm::Run], s).is_err(), "{s}");
        }
        LIMIT.set(None);
        // 開不了執行緒要說出來
        assert!(!start(&[1 << 60, 1 << 59], || {}));
        // 介面看得到時限，等使用者的時候沒有
        let job = Job { id: "t".into(), ..Job::default() };
        let due = job.due.clone();
        let seen = Rc::new(Cell::new(false));
        let (d, s) = (due.clone(), seen.clone());
        run(r#"ask("a", []);"#, job, move |x| {
            s.set(d.lock().unwrap().is_none());
            drop(x);
        }).unwrap();
        assert!(seen.get() && due.lock().unwrap().is_some());
    }

    #[test]
    fn replaced_builtins_work_the_same() {
        let t = Tmp::new("same");
        let src = r#"
            let s = "a-b-c"; s.replace("-", "+"); message(s); s.replace("+", '/'); message(s); s.replace('/', ", "); message(s); s.replace('a', 'z'); message(s);
            let a = [1, "x", 'c', 2.5, (), true, #{ k: [1] }]; message(a); message(a.to_string()); message(`${a}`); message("" + a); message(a.len());
            let m = #{ a: 1, b: "引\"", c: [1, ()] }; message(m); message(m.to_json()); message(m.len());
            let p = [1]; p.pad(3, "z"); message(p); p.pad(2, 0); message(p.len());
            let w = ["open", "b", "open"]; message([w.index_of("open"), w.index_of("open", 1), w.index_of("open", -1), w.index_of("b", -1), w.index_of("no"), w.index_of(|x| x == "b"), [1, 2].index_of(2)]);
            let n = 5; let f = |x| x + n; message(f); message([1].map(f));
        "#;
        let a = r#"[1, "x", 'c', 2.5, (), true, #{"k": [1]}]"#;
        let want = [
            "a+b+c", "a/b/c", "a, b, c", "z, b, c", a, a, a, a, "7", r#"#{"a": 1, "b": "引\"", "c": [1, ()]}"#, r#"{"a":1,"b":"引\"","c":[1,null]}"#, "3",
            r#"[1, "z", "z"]"#, "3", "[0, 2, 2, -1, -1, 1, 1]",
        ];
        let got = t.go(&[Perm::Run], src).unwrap();
        assert_eq!((&got.messages[..want.len()], got.steps.len()), (&want.map(String::from)[..], 0));
        assert!(got.messages[15].starts_with("Fn") && got.messages[16] == "[6]", "{:?}", got.messages);
    }

    #[test]
    fn chained_closures_do_not_crash() {
        let t = Tmp::new("chain");
        // 用滿記憶體上限的深度，放掉時也撐得住；用最小的那種堆疊
        let deep: String = (0..32).map(|i| format!("a{i}: ")).fold("f".into(), |s, k| format!("#{{ {k}{s} }}"));
        let deep = format!("let f = || 1; loop {{ let g = {deep}; f = || g; }}");
        for src in [
            "let f = || 1; loop { let g = f; f = || g; }",
            "let f = || 1; loop { let g = [[[[[[f]]]]]]; f = || g; }",
            "let f = || 1; loop { let g = [[[[[[[[[[[[[[[[f]]]]]]]]]]]]]]]]; let h = [[[[[[[[[[[[[[[[g]]]]]]]]]]]]]]]]; f = || h; }",
            &deep,
            "let f = || 1; loop { let g = #{ a: #{ a: #{ a: #{ a: f } } } }; f = || g; }",
        ] {
            let (tx, rx) = mpsc::channel();
            let (dir, text) = (t.0.join("in"), src.to_owned());
            let ok = start(&STACKS[3..], move || {
                LIMIT.set(Some(TIME_LIMIT * 10));
                let r = run(&text, Job { id: "t".into(), folder: Some(dir), ..Job::default() }, |_| {});
                tx.send(r.is_err()).unwrap();
            });
            assert!(ok);
            assert_eq!(rx.recv_timeout(TIME_LIMIT * 20), Ok(true), "{src}");
        }
        // 上限一到，最深的資料（一層層放進陣列、函式或對應表）放掉時需要的堆疊要夠
        let (tx, rx) = mpsc::channel();
        let ok = start(&STACKS[3..], move || {
            let full = too_much();
            let mut n = 0;
            let mut d = Dynamic::ONE;
            while !full() {
                d = Map::from([("a".into(), std::mem::take(&mut d))]).into();
                n += 1;
            }
            drop(d);
            tx.send(n).unwrap();
        });
        assert!(ok && rx.recv_timeout(TIME_LIMIT * 20).unwrap() > 300_000);
        let t = Tmp::new("normal");
        let src = "let n = 2; let add = |x| x + n; let twice = |x| add.call(add.call(x)); message([1, 2].map(twice));";
        assert_eq!(t.go(&[], src).unwrap().messages, ["[5, 6]"]);
    }

    #[test]
    fn messages_have_a_total_limit() {
        let t = Tmp::new("said");
        let count = |p: Plan| p.messages.iter().map(|m| m.chars().count()).sum::<usize>();
        let p = t.go(&[], r#"let s = "字"; s.pad(15000, "字"); for i in 0..900 { message(s); }"#).unwrap();
        assert!(p.messages.last().unwrap().ends_with(tr!("（內容太長，後面的沒有顯示）")));
        let n = count(p);
        assert!((190_000..=200_000).contains(&n), "{n}");
        let p = t.go(&[], r#"message("a"); let s = "x"; s.pad(50000, "x"); message(s);"#).unwrap();
        assert_eq!((p.messages.len(), count(p)), (2, 50_001));
    }

    #[test]
    fn startup_folder_always_asks() {
        let menu = Path::new(r"C:\Users\a\AppData\Roaming\Microsoft\Windows\Start Menu");
        let programs = menu.join("Programs");
        for s in [
            Step::CopyTo("kit/Startup".into(), programs.clone()), Step::MoveTo("kit/startup".into(), programs.clone()),
            Step::CopyTo("kit/Programs".into(), menu.into()), Step::CopyTo("kit/Start Menu".into(), menu.parent().unwrap().into()),
            Step::CopyTo("a.txt".into(), programs.join("Startup")), Step::Rename(programs.join("kit"), "Startup".into()),
            Step::WriteText(programs.join("Startup").join("a.txt"), String::new()),
        ] {
            assert!(s.risky(), "{s:?}");
        }
        assert!(!Step::CopyTo("kit/other".into(), programs).risky() && !Step::CopyTo("Startup".into(), r"D:\x".into()).risky());
    }

    #[test]
    fn names_windows_would_change_are_refused() {
        let t = Tmp::new("dots");
        for p in ["sub.", "sub ", "sub./x", "sub /x", "sub../x", "a.txt.", "a.txt ", ".../x"] {
            let s = format!(r#"exists("{p}");"#);
            assert!(t.go(&[Perm::Read], &s).is_err(), "{p}");
            assert!(t.go(&[Perm::Write], &format!(r#"new_folder("{p}");"#)).is_err(), "{p}");
        }
        assert!(t.go(&[Perm::Read], r#"exists("."); exists("./sub/x"); exists(".git");"#).is_ok());
    }

    /// 光是查一下 `\\主機\分享` 在不在，Windows 就會連過去並送出登入資訊，所以連碰都不能碰。
    #[test]
    fn outside_paths_are_refused_before_touching_them() {
        let t = Tmp::new("touch");
        let here = t.0.join("in");
        for p in [
            r"\\evil.example\s\x", r"\\?\UNC\evil.example\s\x", r"\\.\UNC\evil.example\s\x", r"\\?\GLOBALROOT\Device\Mup\evil\s",
            r"\\.\pipe\x", r"\\?\C:\Windows\win.ini", "//evil.example/s/x", r"C:\Windows\win.ini", r"\Windows\win.ini", "C:win.ini", r"Q:\x",
        ] {
            let q = p.replace('\\', "\\\\");
            for f in [
                format!(r#"exists("{q}")"#), format!(r#"list("{q}")"#), format!(r#"copy_to("a.txt", "{q}")"#), format!(r#"recycle("{q}")"#),
                format!(r#"write_text("{q}", "")"#), format!(r#"overwrite_text("{q}", "")"#), format!(r#"image_open("{q}")"#),
            ] {
                TOUCHED.with_borrow_mut(Vec::clear);
                // 錯誤被接住也一樣
                t.go(&Perm::ALL, &format!("try {{ {f}; }} catch {{ message(\"stopped\"); }}")).unwrap();
                let bad: Vec<PathBuf> = TOUCHED.take().into_iter().filter(|x| !x.starts_with(&here)).collect();
                assert!(bad.is_empty(), "{f}: {bad:?}");
            }
        }
        // 完整路徑、大小寫不同的寫法仍然可以用
        let full = here.join("A.TXT").display().to_string().to_uppercase().replace('\\', "\\\\");
        assert!(t.go(&[Perm::Read], &format!(r#"exists("{full}");"#)).is_ok());
    }

    #[test]
    fn names_in_text_still_need_permission() {
        let t = Tmp::new("names");
        for src in [r#"let f = "recycle"; ["a.txt"].map(f);"#, r#"let f = "rec" + "ycle"; Fn(f).call("a.txt");"#] {
            assert!(t.go(&[], src).is_err(), "{src}");
            assert_eq!(t.go(&[Perm::Delete], src).unwrap().steps.len(), 1, "{src}");
        }
    }

    #[test]
    fn scripts_cannot_sleep() {
        let t = Tmp::new("sleep");
        let begin = Instant::now();
        for s in ["sleep(2);", "sleep(2.0);", r#"Fn("sl" + "eep").call(2);"#, r#"Fn("sl" + "eep").call(2.0);"#] {
            assert!(t.go(&[], s).is_err(), "{s}");
        }
        assert!(begin.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn stopped_scripts_do_nothing_more() {
        let t = Tmp::new("stop");
        let id = format!("t-stop-{}", std::process::id());
        let stop = Arc::new(AtomicBool::new(true));
        let job = Job { id: id.clone(), folder: Some(t.0.join("in")), stop, ..Job::default() };
        let r = run(r#"save("a", 1);"#, job, |_| {});
        let left = addons::has_data(&id);
        addons::clear_data(&id);
        assert!(r.is_err() && !left);
    }

    #[test]
    fn deep_nesting_does_not_crash() {
        // 這種資料放掉時是一層層遞迴的；一般 2 MB 的堆疊大約兩萬層就溢位，整個程式跟著結束
        let (tx, rx) = mpsc::channel();
        let done = tx.clone();
        let ok = thread(move || {
            let mut d = Dynamic::ONE;
            (0..100_000).for_each(|_| d = vec![std::mem::take(&mut d)].into());
            drop(d);
            done.send(()).unwrap();
        });
        assert!(ok);
        rx.recv_timeout(TIME_LIMIT * 10).unwrap();
        // 不同寫法在時限內能疊多深都要撐得住
        let t = Tmp::new("deep");
        for src in [
            "let a = 1; for i in 0..90000 { a = [a]; }",
            "let a = [1]; loop { let b = []; b.push(a.pop()); a.push(b); }",
            "let a = [1]; loop { let b = [a.pop()]; a.push(b); }",
            "let a = #{ x: 1 }; loop { let b = #{ x: a.remove(\"x\") }; a.x = b; }",
        ] {
            let (tx, dir) = (tx.clone(), t.0.join("in"));
            let ok = thread(move || {
                let _ = run(src, Job { id: "t".into(), folder: Some(dir), ..Job::default() }, |_| {});
                tx.send(()).unwrap();
            });
            assert!(ok);
            rx.recv_timeout(TIME_LIMIT * 10).unwrap();
        }
    }

    #[test]
    fn memory_is_limited() {
        let t = Tmp::new("mem");
        for s in [
            r#"let s = "x"; s.pad(4000000, "x"); let v = []; let i = 0; loop { v.push(Fn("x").curry(s + i)); i += 1; }"#,
            r#"fn f(s, i) { let t = s + i; || t } let s = "x"; s.pad(4000000, "x"); let v = []; let i = 0; loop { v.push(f(s, i)); i += 1; }"#,
            r#"let f = Fn("x"); for i in 0..28 { f = Fn("x").curry(f).curry(f); }"#,
        ] {
            let (r, n) = peak(&t, s);
            assert!(r.is_err() && n < 300 << 20, "{s}: {n}");
        }
        // 介面一次給太多內容
        let s = r#"let s = "x"; s.pad(4000000, "x"); let a = []; for i in 0..500 { a.push(#{ label: "", value: s }); } show_panel("a", [list_box(a, "f")]);"#;
        assert!(t.go(&[Perm::Ui], s).is_err());
    }

    #[test]
    fn plans_have_a_size() {
        let t = Tmp::new("size");
        LIMIT.set(Some(TIME_LIMIT * 40));
        let long = |n: usize| format!(r#"let s = "x"; s.pad({n}, "x"); "#);
        assert!(t.go(&Perm::ALL, &(long(300) + r#"rename("a.txt", s);"#)).is_err());
        assert!(t.go(&Perm::ALL, &(long(40_000) + r#"exists(s);"#)).is_err());
        let e = t.go(&Perm::ALL, &(long(4_000_000) + r#"loop { run("a", [s]); }"#)).unwrap_err();
        assert!(e.contains(tr!("要做的事太多，已經停止")), "{e}");
        assert!(t.go(&Perm::ALL, &(long(4_000_000) + r#"set_look("scheme", s);"#)).is_err());
        assert!(t.go(&Perm::ALL, r#"loop { set_look("blur", 1); }"#).unwrap_err().contains(tr!("更新畫面太多次，已經停止")));
    }

    #[test]
    fn files_that_run_are_recognised() {
        for n in [".bat", ".LNK", "a.pif", "a.library-ms", "a.settingcontent-ms", "desktop.ini", "Autorun.inf", "a.py", "a.jar", "x.b.msc"] {
            assert!(Step::WriteText(n.into(), String::new()).risky() && Step::Rename("a".into(), n.into()).risky(), "{n}");
        }
        for n in ["a.txt", "bat", "a.ini", "bat.png"] {
            assert!(!Step::WriteText(n.into(), String::new()).risky(), "{n}");
        }
        assert!(Step::CopyTo("a.bat".into(), "d".into()).risky() && Step::MoveTo("a.exe".into(), "d".into()).risky());
        let start = r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\StartUp";
        assert!(Step::CopyTo("a.txt".into(), start.into()).risky() && !Step::CopyTo("a.txt".into(), "d".into()).risky());
    }

    /// 前面的步驟改變了路徑通往哪裡，動手前要看得出來。
    #[test]
    fn guard_checks_again() {
        let t = Tmp::new("guard");
        let d = t.0.join("in");
        let g = Guard::of(&[d.clone()]);
        let ok = |s: Step| g.check(&s).is_ok();
        assert!(ok(Step::CopyTo(d.join("a.txt"), d.join("sub"))) && ok(Step::WriteText(d.join("n"), String::new())));
        // 來源不見了、目的地在外面、沒有範圍
        assert!(!ok(Step::Rename(d.join("none"), "x".into())) && !ok(Step::CopyTo(d.join("a.txt"), t.0.clone())));
        assert!(!ok(Step::Recycle(t.0.join("secret.txt"))) && !ok(Step::WriteText(t.0.join("n"), String::new())));
        assert!(Guard::default().check(&Step::Recycle(d.join("a.txt"))).is_err());
        // 排計畫時還沒有、執行時才變成通往外面的連結
        let link = d.join("dir2");
        assert!(ok(Step::WriteText(link.join("x"), String::new())));
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).args([&link, &t.0]).status();
        if made.is_ok_and(|s| s.success()) && std::fs::canonicalize(&link).is_ok_and(|r| r == std::fs::canonicalize(&t.0).unwrap()) {
            assert!(!ok(Step::WriteText(link.join("x"), String::new())) && !ok(Step::CopyTo(link.join("secret.txt"), d.clone())));
        } else {
            println!("這裡不能建立 junction，沒有測到連結");
        }
        // 複製的結果不能和設定資料夾合併，也不能連它一起搬
        std::fs::create_dir_all(d.join("kit").join("own")).unwrap();
        std::fs::create_dir_all(d.join("own")).unwrap();
        let g = Guard { own: std::fs::canonicalize(d.join("own")).ok(), ..g.clone() };
        assert!(g.check(&Step::CopyTo(d.join("kit").join("own"), d.clone())).is_err());
        assert!(g.check(&Step::CopyTo(d.join("own"), d.join("sub"))).is_err());
        assert!(g.check(&Step::MoveTo(d.clone(), d.join("sub"))).is_err());
        assert!(g.check(&Step::CopyTo(d.join("a.txt"), d.join("sub"))).is_ok());
    }
}
