//! 使用者自己加的插件：檔頭、載入前的檢查、存放與開關。
//!
//! 一個插件是一個 `.rhai` 檔，放在設定檔旁邊的 `plugins` 資料夾。能不能執行由 `plugins.txt` 決定：
//! 裡面記著使用者看過並同意的內容的 SHA-256，檔案一改就失效，要重新確認。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use eframe::egui::Key;
use rhai::{ASTNode, Expr, FnCallExpr, Position, Stmt};

use crate::backend::hash::{Algorithm, Hasher, hex};
use crate::backend::http;
use crate::i18n;
use crate::script;
use crate::settings;
use crate::store;
use crate::theme::g;

/// 插件檔的大小上限；正常的腳本不會這麼大
pub const MAX_FILE: u64 = 256 << 10;

/// 插件要用到、必須先在檔頭宣告的權限
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Perm {
    Read,
    Write,
    Clipboard,
    Delete,
    Web,
    Run,
    Overwrite,
    Network,
    Ui,
    Theme,
    Auto,
}

impl Perm {
    pub const ALL: [Perm; 11] = [
        Perm::Read,
        Perm::Write,
        Perm::Clipboard,
        Perm::Delete,
        Perm::Web,
        Perm::Run,
        Perm::Overwrite,
        Perm::Network,
        Perm::Ui,
        Perm::Theme,
        Perm::Auto,
    ];
    /// (檔頭裡的名稱, 顯示名稱, 說明, 圖示)
    fn info(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Perm::Read => ("read", tr!("讀取檔案"), tr!("看得到目前資料夾與選取項目裡的檔名、大小和內容"), g::EYE),
            Perm::Write => {
                ("write", tr!("更動檔案"), tr!("改名、複製、移動、新增資料夾和檔案；不能覆蓋現有檔案，都可以復原"), g::RENAME)
            }
            Perm::Clipboard => ("clipboard", tr!("寫入剪貼簿"), tr!("會取代你剪貼簿裡的文字"), g::PASTE),
            Perm::Delete => ("delete", tr!("刪除檔案"), tr!("把檔案丟到資源回收筒；每次都會先問你"), g::DELETE),
            Perm::Web => ("web", tr!("開啟網址"), tr!("用瀏覽器開啟網頁；每次都會先讓你看網址"), g::GLOBE),
            Perm::Run => {
                ("run", tr!("執行程式"), tr!("啟動電腦上的程式，之後做什麼就不受這裡限制；每次都會先問你"), g::TERMINAL)
            }
            Perm::Overwrite => (
                "overwrite",
                tr!("取代現有檔案"),
                tr!("用新內容取代已經有的檔案，舊的會先放進資源回收筒；每次都會先問你"),
                g::REFRESH,
            ),
            Perm::Network => {
                ("network", tr!("連上網路"), tr!("自己連到檔頭寫明的網站收送資料；連不到其他網站，也連不到你的區域網路"), g::NETWORK)
            }
            Perm::Ui => ("ui", tr!("加入按鈕與面板"), tr!("在工具列、狀態列、右鍵選單加按鈕，或開面板和小視窗；都會標明是哪個插件"), g::DETAILS_PANE),
            Perm::Theme => ("theme", tr!("改變外觀"), tr!("暫時改變顏色與背景，不會動到你自己的外觀設定，隨時可以還原"), g::PALETTE),
            Perm::Auto => ("auto", tr!("自動執行"), tr!("不必你按，遇到檔頭寫明的時機就會自己執行"), g::CLOCK),
        }
    }
    pub fn id(self) -> &'static str {
        self.info().0
    }
    pub fn name(self) -> &'static str {
        self.info().1
    }
    pub fn about(self) -> &'static str {
        self.info().2
    }
    pub fn glyph(self) -> &'static str {
        self.info().3
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Perms(u16);

impl Perms {
    pub fn has(self, p: Perm) -> bool {
        self.0 >> p as u8 & 1 != 0
    }
    pub fn add(&mut self, p: Perm) {
        self.0 |= 1 << p as u8;
    }
}

/// 什麼時候可以用
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum When {
    /// 選取了東西
    Files,
    /// 在一般資料夾裡
    Folder,
    #[default]
    Any,
}

impl When {
    pub fn fits(self, in_folder: bool, selected: bool) -> bool {
        match self {
            When::Files => selected,
            When::Folder => in_folder,
            When::Any => in_folder || selected,
        }
    }
}

/// 插件的按鈕放在哪裡
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    Toolbar,
    Status,
    Menu,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Button {
    pub place: Spot,
    /// 按下後呼叫的腳本函式
    pub function: String,
    pub label: String,
}

/// 什麼時候自動執行
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum On {
    Start,
    OpenFolder,
    FilesAdded,
    Selection,
    /// 每幾分鐘
    Timer(u32),
}

impl On {
    fn parse(s: &str) -> Option<On> {
        Some(match s {
            "start" => On::Start,
            "open_folder" => On::OpenFolder,
            "files_added" => On::FilesAdded,
            "selection" => On::Selection,
            _ => On::Timer(s.strip_prefix("timer:")?.parse().ok().filter(|m| (1..=1440).contains(m))?),
        })
    }
    pub fn name(self) -> String {
        match self {
            On::Start => tr!("程式啟動時").into(),
            On::OpenFolder => tr!("開啟資料夾時").into(),
            On::FilesAdded => tr!("目前的資料夾出現新檔案時").into(),
            On::Selection => tr!("選取的項目改變時").into(),
            On::Timer(m) => trf!("每 {} 分鐘", m),
        }
    }
    /// 會呼叫腳本裡的哪個函式
    pub fn function(self) -> &'static str {
        match self {
            On::Start => "on_start",
            On::OpenFolder => "on_open_folder",
            On::FilesAdded => "on_files_added",
            On::Selection => "on_selection",
            On::Timer(_) => "on_timer",
        }
    }
}

/// 檔頭的 `// @名稱 內容`
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub author: String,
    /// 作者說的用途
    pub about: String,
    pub perms: Perms,
    pub when: When,
    /// 可以連到的網域
    pub hosts: Vec<String>,
    /// 作者建議的快速鍵；看不懂的當作沒有
    pub hotkey: String,
    pub buttons: Vec<Button>,
    pub on: Vec<On>,
}

/// 讀檔頭時順便知道的事
#[derive(Default)]
struct Found {
    /// 不能安裝的理由
    bad: Vec<String>,
    /// 有寫網域但不能用；已經說過原因，不必再說沒有寫
    bad_host: bool,
    /// 檔頭本身就用到的權限
    uses: Vec<(Perm, &'static str, usize)>,
}

pub(crate) fn bidi(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{061c}')
}

fn clean(s: &str, max: usize) -> String {
    s.trim().chars().filter(|c| !c.is_control() && !bidi(*c)).take(max).collect()
}

impl Manifest {
    fn parse(src: &str) -> (Manifest, Found) {
        let mut m = Manifest::default();
        let mut found = Found::default();
        let (mut name, mut about) = (None, None);
        let lang = i18n::current().id();
        let lines = src.trim_start_matches('\u{feff}').lines().map(str::trim);
        for (n, l) in lines.enumerate().take_while(|(_, l)| l.is_empty() || l.starts_with("//")) {
            let Some(l) = l.trim_start_matches('/').trim_start().strip_prefix('@') else { continue };
            let (k, v) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
            let (k, own) = match k.split_once(':') {
                Some((k, l)) => (k, l.eq_ignore_ascii_case(lang)),
                None => (k, false),
            };
            let localized = l.starts_with(&format!("{k}:"));
            match k {
                "name" if own => name = Some(clean(v, 40)),
                "about" if own => about = Some(clean(v, 400)),
                _ if localized => {}
                "name" => m.name = clean(v, 40),
                "about" => m.about = clean(v, 400),
                "version" => m.version = clean(v, 20),
                "author" => m.author = clean(v, 40),
                "when" => {
                    m.when = match v.trim() {
                        "files" => When::Files,
                        "folder" => When::Folder,
                        _ => When::Any,
                    }
                }
                "permission" => {
                    for id in v.split([' ', ',']).filter(|s| !s.is_empty()) {
                        match Perm::ALL.into_iter().find(|p| p.id() == id) {
                            Some(p) => m.perms.add(p),
                            None => found.bad.push(trf!("要求了不認得的權限「{}」", clean(id, 20))),
                        }
                    }
                }
                "host" => {
                    for h in v.split([' ', ',']).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase) {
                        // 從瀏覽器複製的常帶著開頭；只連得到 https，去掉意思不變
                        let host = h.strip_prefix("https://").map_or(&*h, |r| r.strip_suffix('/').unwrap_or(r));
                        if m.hosts.len() < 20 && http::good_host(host) {
                            m.hosts.push(host.to_owned());
                        } else {
                            found.bad_host = true;
                            found.bad.push(trf!("第 {} 行的網域「{}」不能使用。只寫網域，例如 api.example.com", n + 1, clean(&h, 80)));
                        }
                    }
                }
                "hotkey" => m.hotkey = Hotkey::parse(v).map(|k| k.text()).unwrap_or_default(),
                "button" => {
                    let mut p = v.trim().splitn(3, char::is_whitespace);
                    let place = match p.next() {
                        Some("toolbar") => Some(Spot::Toolbar),
                        Some("status") => Some(Spot::Status),
                        Some("menu") => Some(Spot::Menu),
                        _ => None,
                    };
                    let function = p.next().unwrap_or_default().to_owned();
                    let label = clean(p.next().unwrap_or_default(), 30);
                    match place {
                        Some(place) if !label.is_empty() && m.buttons.len() < 10 => {
                            m.buttons.push(Button { place, function, label });
                            found.uses.push((Perm::Ui, "@button", n + 1));
                        }
                        _ => found.bad.push(trf!("第 {} 行的按鈕寫法不對", n + 1)),
                    }
                }
                "on" => {
                    for e in v.split([' ', ',', '|']).filter(|s| !s.is_empty()) {
                        match On::parse(e) {
                            Some(e) if m.on.iter().any(|o| o.function() == e.function()) => {}
                            Some(e) => {
                                m.on.push(e);
                                found.uses.push((Perm::Auto, "@on", n + 1));
                            }
                            None => found.bad.push(trf!("第 {} 行的自動執行時機「{}」看不懂", n + 1, clean(e, 30))),
                        }
                    }
                }
                _ => {}
            }
        }
        // 有目前語言的說明就用那一份；但原本的一定要有
        if !m.name.is_empty() {
            m.name = name.unwrap_or(m.name);
        }
        if !m.about.is_empty() {
            m.about = about.unwrap_or(m.about);
        }
        (m, found)
    }

    /// 同時能讀檔案又能連網：執行前要先問
    pub fn can_leak(&self) -> bool {
        self.perms.has(Perm::Read) && self.perms.has(Perm::Network)
    }
}

// ───────────── 快速鍵 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

/// 程式本身、egui 和 Windows 用掉的
const RESERVED: &str = "Ctrl+Shift+P Ctrl+Shift+Tab Ctrl+Tab Ctrl+Comma Ctrl+T Ctrl+W Ctrl+N Ctrl+L Alt+D F4 Ctrl+F Ctrl+E F3 \
    F5 Ctrl+R F11 Alt+P Alt+Left Alt+Right Alt+Up Alt+Down Ctrl+Shift+1 Ctrl+Shift+2 Ctrl+Shift+3 Ctrl+Shift+4 Ctrl+Shift+5 \
    Ctrl+Shift+6 Ctrl+Shift+7 Ctrl+Shift+8 Ctrl+Shift+N Ctrl+Shift+C Ctrl+C Ctrl+X Ctrl+V Ctrl+A Ctrl+Z Ctrl+Y Ctrl+D \
    Ctrl+Shift+Z Ctrl+Shift+V F2 F10 Shift+F10 Alt+Enter Ctrl+Enter Alt+F4 Ctrl+F4 Alt+Tab Alt+Space Alt+Escape Ctrl+Escape \
    Ctrl+Shift+Escape Ctrl+Alt+Delete Ctrl+Space Ctrl+Shift+Space Ctrl+Plus Ctrl+Shift+Plus Ctrl+Minus Ctrl+Equals \
    Ctrl+Shift+Equals Ctrl+0 Ctrl+Up Ctrl+Down Ctrl+Left Ctrl+Right Ctrl+Home Ctrl+End Ctrl+Backspace Ctrl+Delete";

impl Hotkey {
    /// 要有 Ctrl 或 Alt，或是 F1–F12，才不會搶走打字用的按鍵。
    pub fn parse(s: &str) -> Option<Hotkey> {
        let mut k = Hotkey { ctrl: false, shift: false, alt: false, key: Key::Escape };
        let mut key = None;
        for p in s.split('+').map(str::trim) {
            match p.to_ascii_lowercase().as_str() {
                "ctrl" => k.ctrl = true,
                "shift" => k.shift = true,
                "alt" => k.alt = true,
                low => {
                    let name = low.get(..1)?.to_ascii_uppercase() + low.get(1..)?;
                    if key.replace(Key::from_name(&name)?).is_some() {
                        return None;
                    }
                }
            }
        }
        k.key = key?;
        let function = (Key::F1..=Key::F12).contains(&k.key);
        (k.ctrl || k.alt || function).then_some(k)
    }

    pub fn text(self) -> String {
        let part = |on, s| if on { s } else { "" };
        format!("{}{}{}{}", part(self.ctrl, "Ctrl+"), part(self.shift, "Shift+"), part(self.alt, "Alt+"), self.key.name())
    }

    fn reserved(self) -> bool {
        RESERVED.split_whitespace().any(|r| Hotkey::parse(r) == Some(self))
    }
}

// ───────────── 檢查 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    Low,
    Medium,
    High,
}

/// 用到的一個功能和出現的行號
#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub function: &'static str,
    pub lines: Vec<usize>,
}

/// 不執行、只看程式碼得到的結果
#[derive(Clone, Debug)]
pub struct Report {
    pub manifest: Manifest,
    /// 程式碼實際會用到的，不是作者說的
    pub uses: BTreeMap<Perm, Vec<Use>>,
    /// 有任何一項就不能安裝
    pub blocked: Vec<String>,
    pub notes: Vec<String>,
    pub risk: Risk,
}

const SHELLS: [&str; 14] = [
    "powershell", "pwsh", "cmd", "wscript", "cscript", "mshta", "rundll32", "regsvr32", "certutil", "bitsadmin", "curl",
    "reg", "schtasks", "msiexec",
];

const SENSITIVE: [&str; 9] =
    [".ssh", "id_rsa", "login data", "cookies", "wallet", "appdata", "system32", "startup", "credential"];

#[derive(Default)]
struct Walk {
    uses: BTreeMap<Perm, BTreeMap<&'static str, Vec<usize>>>,
    /// (內容, 行)
    texts: Vec<(String, usize)>,
    /// 文字和物件裡的名稱；和功能同名時可能是藏起來的呼叫，也可能只是巧合
    names: Vec<(String, usize)>,
    /// 執行時才決定要呼叫哪個功能
    indirect: Vec<usize>,
    /// 執行時才決定要啟動哪個程式、打開或連到哪個網址
    hidden_run: Vec<usize>,
    hidden_url: Vec<usize>,
    hidden_net: Vec<usize>,
}

fn line(p: Position) -> usize {
    p.line().unwrap_or(0)
}

impl Walk {
    fn hit(&mut self, name: &str, at: usize) {
        if let Some((n, Some(p))) = script::FUNCTIONS.iter().find(|f| f.0 == name) {
            let v = self.uses.entry(*p).or_default().entry(n).or_default();
            if !v.contains(&at) {
                v.push(at);
            }
        }
    }

    fn call(&mut self, f: &FnCallExpr, method: bool, at: usize) {
        self.hit(&f.name, at);
        // 寫成 `程式.run(參數)` 時，第一個參數在前面，看不出來是不是固定的
        let fixed = !method && matches!(f.args.first(), Some(Expr::StringConstant(..)));
        // 這些接受函式名稱的文字，不必寫 `Fn`；直接寫出來的文字和匿名函式看得到內容，不算
        const TAKES_FN: [&str; 16] = [
            "map", "filter", "reduce", "reduce_rev", "some", "all", "find", "find_map", "for_each", "sort", "sort_by", "order_by", "drain", "retain", "dedup",
            "zip",
        ];
        let seen = |e: &Expr| {
            // 匿名函式用到外面的變數時會包成一個區塊，最後一句是 `curry`；其他的區塊可以算出任何文字
            let e = match e {
                Expr::Stmt(b) => match b.statements().last() {
                    Some(Stmt::Expr(e)) if matches!(&**e, Expr::FnCall(..)) => e,
                    _ => return false,
                },
                e => e,
            };
            e.is_constant() || matches!(e, Expr::FnCall(f, _) if f.name == "Fn" || f.name == "curry")
        };
        if f.name == "Fn" || TAKES_FN.contains(&f.name.as_str()) {
            for e in &f.args {
                if let Expr::StringConstant(s, _) = e {
                    self.hit(s, at);
                }
            }
        }
        // `zip` 的第一個參數是另一個陣列
        let skip = usize::from(!method) + usize::from(f.name == "zip");
        if TAKES_FN.contains(&f.name.as_str()) && f.args.iter().skip(skip).any(|e| !seen(e)) {
            self.indirect.push(at);
        }
        match f.name.as_str() {
            "Fn" if !fixed => self.indirect.push(at),
            "run" if !fixed => self.hidden_run.push(at),
            "open_url" if !fixed => self.hidden_url.push(at),
            "http_get" | "http_post" if !fixed => self.hidden_net.push(at),
            _ => {}
        }
    }

    fn visit(&mut self, n: &ASTNode) {
        match n {
            ASTNode::Stmt(Stmt::FnCall(f, p)) => self.call(f, false, line(*p)),
            // 語法樹自己的走訪會漏掉 `break` 後面的運算式
            ASTNode::Stmt(Stmt::BreakLoop(Some(e), ..)) => {
                e.walk(&mut vec![], &mut |path: &[ASTNode]| {
                    if let Some(n) = path.last() {
                        self.visit(n);
                    }
                    true
                });
            }
            ASTNode::Expr(Expr::Map(m, p)) => self.names.extend(m.0.iter().map(|(k, _)| (k.name.to_string(), line(*p)))),
            ASTNode::Expr(Expr::FnCall(f, p)) => self.call(f, false, line(*p)),
            ASTNode::Expr(Expr::MethodCall(f, p)) => self.call(f, true, line(*p)),
            ASTNode::Expr(Expr::StringConstant(s, p)) => {
                // 多半只是普通的文字，但繞個圈也能變成呼叫
                self.names.push((s.to_string(), line(*p)));
                self.texts.push((s.to_string(), line(*p)));
            }
            _ => {}
        }
    }
}

fn lines_text(v: &[usize]) -> String {
    let mut v = v.to_vec();
    v.sort_unstable();
    v.dedup();
    let more = v.len() > 5;
    v.truncate(5);
    let s = crate::i18n::list(&v);
    if more { s + "…" } else { s }
}

/// 檢查插件；只解析程式碼，不會執行任何一行。
pub fn inspect(src: &str) -> Report {
    let (manifest, found) = Manifest::parse(src);
    let mut blocked = found.bad;
    let mut notes = vec![];
    if manifest.name.is_empty() {
        blocked.push(tr!("檔頭沒有寫名稱（// @name）").to_owned());
    }
    if manifest.about.is_empty() {
        blocked.push(tr!("檔頭沒有說明用途（// @about），無法讓你知道它要做什麼").to_owned());
    }
    for (i, l) in src.lines().enumerate() {
        if l.chars().any(bidi) {
            blocked.push(trf!("第 {} 行有會改變文字顯示順序的隱藏字元，看到的和實際執行的可能不同", i + 1));
        }
        if l.trim_start_matches('\u{feff}').contains(['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}']) {
            notes.push(trf!("第 {} 行有看不見的字元", i + 1));
        }
        if l.chars().count() > 1000 {
            notes.push(trf!("第 {} 行特別長，可能藏了不想讓人看到的內容", i + 1));
        }
    }

    let mut w = Walk::default();
    for (p, what, at) in found.uses {
        w.uses.entry(p).or_default().entry(what).or_default().push(at);
    }
    match script::engine().compile(script::code(src)) {
        Ok(ast) => {
            ast.walk(&mut |path| {
                if let Some(n) = path.last() {
                    w.visit(n);
                }
                true
            });
            // 按鈕和自動執行一定要說得出會跑哪一段程式
            let called = manifest.buttons.iter().map(|b| b.function.as_str()).chain(manifest.on.iter().map(|o| o.function()));
            for f in called {
                if !ast.iter_functions().any(|x| x.name == f && x.params.len() <= 1) {
                    blocked.push(trf!("找不到檔頭提到的函式「{}」", clean(f, 40)));
                }
            }
        }
        Err(e) => blocked.push(trf!("第 {} 行讀不懂：{}", line(e.position()), e.err_type())),
    }

    // 光是有這個名稱不能擋下（例如 `size: 3`），但有宣告的權限要讓人看到在哪一行
    for (k, at) in std::mem::take(&mut w.names) {
        if script::FUNCTIONS.iter().any(|(n, p)| *n == k && p.is_some_and(|p| manifest.perms.has(p))) {
            w.hit(&k, at);
        }
    }
    let mut risk = Risk::Low;
    for (p, f) in &w.uses {
        if !manifest.perms.has(*p) {
            let lines: Vec<usize> = f.values().flatten().copied().collect();
            blocked.push(trf!("用到了「{}」（第 {} 行）卻沒有在檔頭說明", p.name(), lines_text(&lines)));
        }
    }
    for p in Perm::ALL {
        if manifest.perms.has(p) && !w.uses.contains_key(&p) {
            // 可能是多寫的，也可能是藏起來了，所以當成最危險的
            risk = Risk::High;
            notes.push(trf!("要求了「{}」，但程式碼裡看不出在哪裡用到", p.name()));
        }
    }

    // 檢查總有看不出來的寫法，所以以宣告的為準；沒宣告的執行時一定會被擋下
    let used = |p| manifest.perms.has(p) || w.uses.contains_key(&p);
    if used(Perm::Network) && manifest.hosts.is_empty() && !found.bad_host {
        blocked.push(tr!("會連上網路，卻沒有寫明連到哪些網域（// @host）").to_owned());
    }
    if !used(Perm::Network) && !manifest.hosts.is_empty() {
        notes.push(tr!("寫了會連到的網域，但程式碼裡沒有用到").to_owned());
    }
    if [Perm::Write, Perm::Delete, Perm::Web, Perm::Overwrite, Perm::Network, Perm::Auto].into_iter().any(used) {
        risk = risk.max(Risk::Medium);
    }
    if used(Perm::Overwrite) {
        notes.push(tr!("會取代現有的檔案；舊檔會先放進資源回收筒，放不進去就不會取代").into());
    }
    if used(Perm::Network) {
        let list = crate::i18n::list(&manifest.hosts);
        if used(Perm::Read) {
            risk = Risk::High;
            notes.push(trf!("既能讀檔案又能連網，有機會把檔案內容送到 {}；預設每次執行前都會問你", list));
        } else {
            notes.push(trf!("目前資料夾的路徑、選取的檔名和你填的內容，都有機會送到 {}", list));
        }
        if used(Perm::Auto) {
            risk = Risk::High;
            notes.push(tr!("會自動執行又能連網，你沒有操作時也可能在傳資料").into());
        }
        if manifest.hosts.iter().any(|h| h.starts_with('*')) {
            notes.push(tr!("網域寫的是「*」開頭，範圍包含底下所有的子網域").into());
        }
    }
    if used(Perm::Auto) && (used(Perm::Run) || used(Perm::Delete) || used(Perm::Overwrite)) {
        risk = Risk::High;
        notes.push(tr!("會自動排出刪除、取代或執行程式的動作；這些一定會先等你確認").into());
    }
    if used(Perm::Run) {
        risk = Risk::High;
        notes.push(tr!("會啟動其他程式，那個程式能做的事和你自己執行它時一樣多").into());
    }
    if used(Perm::Read) && used(Perm::Web) {
        risk = Risk::High;
        notes.push(tr!("既能讀檔案又能開啟網址，有機會把檔案內容藏在網址裡送出去").into());
    }
    let mut grave = vec![];
    let mut severe = |v: &[usize], text: String| {
        if !v.is_empty() {
            grave.push(text);
        }
    };
    severe(&w.indirect, trf!("第 {} 行在執行時才決定要用哪個功能，檢查時看不出來；沒有宣告的權限仍然會被擋下", lines_text(&w.indirect)));
    severe(&w.hidden_run, trf!("第 {} 行在執行時才決定要啟動哪個程式", lines_text(&w.hidden_run)));
    severe(&w.hidden_net, trf!("第 {} 行在執行時才決定要連到哪個網址；仍然只能連到檔頭寫明的網域", lines_text(&w.hidden_net)));
    severe(&w.hidden_url, trf!("第 {} 行的網址在執行時才組成", lines_text(&w.hidden_url)));
    for (t, l) in &w.texts {
        let low = t.to_lowercase();
        let program = low.rsplit(['\\', '/']).next().unwrap_or_default().trim_end_matches(".exe");
        if SHELLS.contains(&program) && used(Perm::Run) {
            severe(&[*l], trf!("第 {} 行提到「{}」，它可以執行任意指令", l, clean(t, 40)));
        }
        if let Some(s) = SENSITIVE.iter().find(|s| low.contains(*s)) {
            severe(&[*l], trf!("第 {} 行提到「{}」，那裡常放密碼或系統檔案", l, s));
        }
        if low.contains("http://") || low.contains("https://") {
            notes.push(trf!("第 {} 行的網址：{}", l, clean(t, 100)));
        }
        if t.len() >= 200 && !t.contains(char::is_whitespace) {
            severe(&[*l], trf!("第 {} 行有一長串看不懂的資料，可能是編碼過的內容", l));
        }
    }
    if !grave.is_empty() {
        risk = Risk::High;
    }
    // 嚴重的排在前面
    grave.append(&mut notes);
    let mut notes = grave;
    notes.dedup();
    let uses = w
        .uses
        .into_iter()
        .map(|(p, f)| (p, f.into_iter().map(|(function, lines)| Use { function, lines }).collect()))
        .collect();
    Report { manifest, uses, blocked, notes, risk }
}

// ───────────── 存放 ─────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    /// 沒有看過，或看過之後被改過
    Unreviewed,
    /// 檢查不通過或讀不到
    Broken,
}

#[derive(Clone, Debug)]
pub struct Addon {
    /// 檔名（不含副檔名）
    pub id: String,
    pub manifest: Manifest,
    pub status: Status,
    pub on: bool,
    /// 只做可以復原的更動時，不必每次都問
    pub quick: bool,
    /// 自動執行時，可以復原的更動直接做；否則全部等使用者確認
    pub auto: bool,
    /// 能讀檔案又能連網的，執行前不必再問
    pub net: bool,
    /// 使用者設定的快速鍵；空白 = 沒有
    pub hotkey: String,
}

/// 可以各自開關的同意項目
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opt {
    Quick,
    Auto,
    Net,
}

/// 使用者在檢查視窗按下同意；`src` 就是當時看到的內容。
#[derive(Clone, Debug, Default)]
pub struct Consent {
    pub id: String,
    pub src: String,
    /// true = 開啟，false = 只是新增
    pub enable: bool,
    /// 同上面 `Addon` 的兩個欄位；預設都不同意
    pub auto: bool,
    pub net: bool,
    /// 要設定的快速鍵；空白 = 維持原本的
    pub hotkey: String,
    /// 新增時：要取代的那一份在檢查當下的雜湊值
    pub replaces: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Record {
    on: bool,
    quick: bool,
    auto: bool,
    net: bool,
    hotkey: String,
    sha: String,
}

#[derive(Default)]
pub struct Addons {
    pub list: Vec<Addon>,
}

/// 設定檔旁邊的檔案；測試用別的設定檔時跟著分開。
fn beside(name: &str) -> Option<PathBuf> {
    settings::file().map(|f| match f.file_stem() {
        Some(s) if s != "settings" => f.with_file_name(format!("{}.{name}", s.to_string_lossy())),
        _ => f.with_file_name(name),
    })
}

pub fn folder() -> Option<PathBuf> {
    beside("plugins")
}

fn sha(src: &[u8]) -> Option<String> {
    let mut h = Hasher::new(Algorithm::Sha256)?;
    h.update(src).then(|| h.finish()).flatten().map(|b| hex(&b))
}

/// 讀插件檔；太大或不是 UTF-8 的不收。
pub fn read(p: &Path) -> Result<String, String> {
    let m = std::fs::metadata(p).map_err(|e| crate::backend::ops::io_message(&e))?;
    if m.len() > MAX_FILE {
        return Err(tr!("檔案太大，不像是插件。").into());
    }
    let b = std::fs::read(p).map_err(|e| crate::backend::ops::io_message(&e))?;
    String::from_utf8(b).map_err(|_| tr!("這個檔案不是 UTF-8 文字。").into())
}

/// 由檔名決定代號；只留安全的字元，不會跑出插件資料夾。
pub fn id_from(p: &Path) -> String {
    let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let id: String = stem.chars().map(|c| if ok(c) { c } else { '-' }).take(40).collect();
    let id = id.trim_matches('-');
    let device = ["con", "prn", "aux", "nul"].contains(&id)
        || (id.len() == 4 && (id.starts_with("com") || id.starts_with("lpt")) && id.ends_with(|c: char| c.is_ascii_digit()));
    if id.is_empty() || device {
        // 例如全是中文的檔名：用內容以外的固定方式取名，同一個檔再裝一次才會是更新
        let h = stem.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        return format!("plugin-{h:016x}");
    }
    id.to_owned()
}

/// 讀不到時回傳錯誤，不能當成沒有記錄：寫回去就會弄丟其他插件的設定。
fn records() -> Result<BTreeMap<String, Record>, String> {
    let Some(f) = beside("plugins.txt") else { return Ok(BTreeMap::new()) };
    match std::fs::read_to_string(f) {
        Ok(t) => Ok(parse_records(&t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(crate::backend::ops::io_message(&e)),
    }
}

fn parse_records(text: &str) -> BTreeMap<String, Record> {
    let one = |l: &str| {
        let mut p = l.splitn(4, '|');
        let (on, quick, sha, id) = (p.next()?, p.next()?, p.next()?, p.next()?);
        // 第二欄原本只有 quick／ask，後來的設定接在後面
        let has = |f: &str| quick.split(',').any(|x| x == f);
        let hotkey = quick.split(',').find_map(|x| x.strip_prefix("key=")).unwrap_or_default().to_owned();
        Some((
            id.to_owned(),
            Record { on: on == "on", quick: has("quick"), auto: has("auto"), net: has("net"), hotkey, sha: sha.into() },
        ))
    };
    text.lines().filter_map(one).collect()
}

fn record_line(id: &str, r: &Record) -> String {
    let mut f = if r.quick { "quick" } else { "ask" }.to_owned();
    f += if r.auto { ",auto" } else { "" };
    f += if r.net { ",net" } else { "" };
    if !r.hotkey.is_empty() {
        f += &format!(",key={}", r.hotkey);
    }
    format!("{}|{f}|{}|{id}\n", if r.on { "on" } else { "off" }, r.sha)
}

/// 讀取、修改、寫回；失敗時記錄不變。
fn change_records(f: impl FnOnce(&mut BTreeMap<String, Record>)) -> Result<(), String> {
    let file = beside("plugins.txt").ok_or(tr!("找不到設定資料夾"))?;
    change_records_in(&file, f)
}

fn change_records_in(file: &Path, f: impl FnOnce(&mut BTreeMap<String, Record>)) -> Result<(), String> {
    let edit = |old: Option<&str>| {
        let mut r = parse_records(old.unwrap_or_default());
        f(&mut r);
        // 第一行讓檔案就算沒有插件也不是空的，才分得出是不是只寫了一半
        let lines = r.iter().map(|x| record_line(x.0, x.1));
        std::iter::once("# plugins\n".to_owned()).chain(lines).collect()
    };
    store::change(file, edit).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => tr!("設定檔正由其他視窗使用，請再試一次。").into(),
        _ => crate::backend::ops::io_message(&e),
    })
}

// ───────────── 插件記住的東西 ─────────────

pub const MAX_DATA: usize = 256 << 10;

/// `json` 是插件自己存的，`folders` 是使用者親自選給它的資料夾
fn data_file(id: &str, kind: &str) -> Option<PathBuf> {
    beside("plugins-data").map(|d| d.join(format!("{id}.{kind}")))
}

fn write_data(id: &str, kind: &str, text: &str) -> Result<(), String> {
    let p = data_file(id, kind).ok_or(tr!("找不到設定資料夾"))?;
    let write = || {
        std::fs::create_dir_all(p.parent().unwrap_or(&p))?;
        // 先寫好再換過去，寫到一半中斷也不會弄丟原本的
        let new = p.with_extension(format!("{kind}.new"));
        std::fs::write(&new, text)?;
        std::fs::rename(&new, &p)
    };
    write().map_err(|e| crate::backend::ops::io_message(&e))
}

pub fn data(id: &str) -> String {
    let p = data_file(id, "json").filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_DATA as u64));
    p.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
}

pub fn save_data(id: &str, json: &str) -> Result<(), String> {
    write_data(id, "json", json)
}

pub fn has_data(id: &str) -> bool {
    ["json", "folders"].iter().any(|k| data_file(id, k).is_some_and(|p| p.exists()))
}

pub fn clear_data(id: &str) {
    for k in ["json", "folders"] {
        _ = data_file(id, k).map(std::fs::remove_file);
    }
}

/// 「執行中」的標記。執行期間開著檔案不放；程式當掉時檔案會留下來，但不再有人開著。
pub struct Marker(Option<std::fs::File>, PathBuf);

impl Marker {
    pub fn new(id: &str, serial: u64) -> Option<Marker> {
        use std::os::windows::fs::OpenOptionsExt;
        let p = data_file(id, &format!("{}-{serial}.running", std::process::id()))?;
        std::fs::create_dir_all(p.parent()?).ok()?;
        let f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(&p).ok()?;
        Some(Marker(Some(f), p))
    }
}

impl Drop for Marker {
    fn drop(&mut self) {
        self.0 = None;
        let _ = std::fs::remove_file(&self.1);
    }
}

#[cfg(test)]
pub fn marked(id: &str) -> bool {
    let files = beside("plugins-data").and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
    files.into_iter().any(|f| f.file_name().to_string_lossy().starts_with(&format!("{id}.{}-", std::process::id())))
}

/// 上次執行到一半時程式就當掉的插件。別的視窗正在執行的刪不掉，不會算進來。
pub fn crashed() -> Vec<String> {
    let files = beside("plugins-data").and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
    let one = |p: PathBuf| {
        let n = p.file_name()?.to_str()?.strip_suffix(".running")?.to_owned();
        std::fs::remove_file(&p).ok()?;
        Some(n.rsplit_once('.')?.0.to_owned())
    };
    let mut v: Vec<String> = files.filter_map(|f| one(f.path())).collect();
    v.dedup();
    v
}

/// 使用者用系統對話框選給這個插件的資料夾；下次帶出同一個時不必重選。
pub fn picked_folders(id: &str) -> Vec<PathBuf> {
    let t = data_file(id, "folders").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    t.lines().map(PathBuf::from).collect()
}

pub fn remember_folder(id: &str, p: &Path) {
    let mut v = picked_folders(id);
    v.retain(|x| x != p);
    v.push(p.to_path_buf());
    let from = v.len().saturating_sub(20);
    let text: String = v[from..].iter().filter_map(|p| p.to_str()).map(|s| format!("{s}\n")).collect();
    let _ = write_data(id, "folders", &text);
}

impl Addons {
    pub fn load() -> Self {
        let mut a = Addons::default();
        a.reload();
        a
    }

    /// 其他視窗可能改過，使用者也可能直接動了資料夾裡的檔案。
    pub fn reload(&mut self) {
        let rec = match records() {
            Ok(r) => r,
            // 暫時讀不到的話先照舊；真正要執行時還會再核對一次
            Err(_) if !self.list.is_empty() => return,
            Err(_) => BTreeMap::new(),
        };
        self.list.clear();
        let Some(files) = folder().and_then(|d| std::fs::read_dir(d).ok()) else { return };
        for p in files.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "rhai")).take(200) {
            let Some(id) = p.file_stem().map(|s| s.to_string_lossy().into_owned()) else { continue };
            let r = rec.get(&id).cloned().unwrap_or_default();
            let mut a = Addon {
                id,
                manifest: Manifest::default(),
                status: Status::Broken,
                on: false,
                quick: r.quick,
                auto: r.auto,
                net: r.net,
                hotkey: r.hotkey,
            };
            if let Ok(src) = read(&p) {
                a.manifest = Manifest::parse(&src).0;
                let known = sha(src.as_bytes()).as_ref() == Some(&r.sha);
                a.status = if known { Status::Ready } else { Status::Unreviewed };
                a.on = known && r.on;
            }
            if a.manifest.name.is_empty() {
                a.manifest.name = a.id.clone();
            }
            self.list.push(a);
        }
        self.list.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    }

    pub fn get(&self, id: &str) -> Option<&Addon> {
        self.list.iter().find(|a| a.id == id)
    }

    fn path(id: &str) -> Option<PathBuf> {
        folder().map(|d| d.join(format!("{id}.rhai")))
    }

    /// 裝著的那一份現在的雜湊值
    pub fn installed_sha(id: &str) -> Option<String> {
        std::fs::read(Self::path(id)?).ok().and_then(|b| sha(&b))
    }

    pub fn source(id: &str) -> Result<String, String> {
        read(&Self::path(id).ok_or(tr!("找不到設定資料夾"))?)
    }

    /// 要執行的內容，和是否同意過不必再問就連網。一定要是開啟中，而且和使用者同意的一模一樣。
    pub fn trusted(id: &str) -> Result<(String, bool), String> {
        let src = Self::source(id)?;
        match records()?.get(id) {
            Some(r) if r.on && sha(src.as_bytes()).as_ref() == Some(&r.sha) => Ok((src, r.net)),
            _ => Err(tr!("插件的內容和你同意的不同，請重新檢查並啟用。").into()),
        }
    }

    /// 新增或取代時才寫入插件檔；啟用只核對，使用者剛在編輯器存的內容不能被蓋掉。
    pub fn accept(&mut self, c: &Consent) -> Result<(), String> {
        let p = Self::path(&c.id).ok_or(tr!("找不到設定資料夾"))?;
        if !inspect(&c.src).blocked.is_empty() {
            return Err(tr!("這個插件沒有通過檢查。").into());
        }
        let sha = sha(c.src.as_bytes()).ok_or(tr!("無法計算雜湊值"))?;
        if let Err(e) = place(&p, c) {
            // 重新開啟檢查視窗時，要顯示檔案被改過
            self.reload();
            return Err(e);
        }
        change_records(|r| {
            // 內容可能不同了，以前同意的都要重來；快速鍵是使用者自己的設定，留著
            let old = r.get(&c.id).map(|r| r.hotkey.clone()).unwrap_or_default();
            let hotkey = Hotkey::parse(&c.hotkey).map(|k| k.text()).filter(|k| self.key_problem(k, &c.id).is_none()).unwrap_or(old);
            // 使用者選過的資料夾是給原本那份程式碼的
            if r.get(&c.id).is_none_or(|r| r.sha != sha) {
                _ = data_file(&c.id, "folders").map(std::fs::remove_file);
            }
            r.insert(c.id.clone(), Record { on: c.enable, quick: false, auto: c.auto, net: c.net, hotkey, sha });
        })?;
        self.reload();
        Ok(())
    }

    /// 裝著的那一份被改過，和使用者同意時的不同；取代它會弄丟那些修改。
    pub fn edited(id: &str) -> bool {
        let Ok(src) = Self::source(id) else { return false };
        let known = records().ok().and_then(|r| r.get(id).map(|r| r.sha.clone()));
        known.is_none() || known != sha(src.as_bytes())
    }

    fn change(&mut self, id: &str, f: impl FnOnce(&mut Record)) -> Result<(), String> {
        let r = change_records(|r| {
            if let Some(x) = r.get_mut(id) {
                f(x);
            }
        });
        self.reload();
        r
    }

    pub fn turn_off(&mut self, id: &str) -> Result<(), String> {
        self.change(id, |r| r.on = false)
    }

    pub fn set(&mut self, id: &str, o: Opt, on: bool) -> Result<(), String> {
        self.change(id, |r| match o {
            Opt::Quick => r.quick = on,
            Opt::Auto => r.auto = on,
            Opt::Net => r.net = on,
        })
    }

    /// 這組按鍵為什麼不能給 `id` 用。
    pub fn key_problem(&self, key: &str, id: &str) -> Option<String> {
        let Some(k) = Hotkey::parse(key) else {
            return Some(tr!("請用含有 Ctrl 或 Alt 的組合，或 F1–F12").into());
        };
        if k.reserved() {
            return Some(trf!("「{}」是內建的快速鍵", k.text()));
        }
        let other = self.list.iter().find(|a| a.id != id && Hotkey::parse(&a.hotkey) == Some(k))?;
        Some(trf!("「{}」已經給插件「{}」使用", k.text(), other.manifest.name))
    }

    /// 空白 = 移除
    pub fn set_hotkey(&mut self, id: &str, key: &str) -> Result<(), String> {
        let key = key.trim();
        if !key.is_empty()
            && let Some(why) = self.key_problem(key, id)
        {
            return Err(why);
        }
        let k = Hotkey::parse(key).map(|k| k.text()).unwrap_or_default();
        self.change(id, |r| r.hotkey = k)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        // 先拿掉記錄：之後就算刪不掉檔案，它也不能執行
        change_records(|r| _ = r.remove(id))?;
        let gone = Self::path(id).map_or(Ok(()), std::fs::remove_file).map_err(|e| crate::backend::ops::io_message(&e));
        if gone.is_ok() {
            clear_data(id);
        }
        self.reload();
        gone
    }
}

/// 把同意的內容放到 `p`；和使用者看的時候不同就不動它。
fn place(p: &Path, c: &Consent) -> Result<(), String> {
    let now = match std::fs::read(p) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(crate::backend::ops::io_message(&e)),
    };
    let same = now.as_deref() == Some(c.src.as_bytes());
    if c.enable {
        return if same { Ok(()) } else { Err(tr!("插件檔案剛剛又改過了，請看過新的內容再啟用。").into()) };
    }
    if same {
        return Ok(());
    }
    if now.is_some() && now.as_deref().and_then(sha) != c.replaces {
        return Err(tr!("原本裝著的插件剛剛又改過了，沒有取代它。請再新增一次。").into());
    }
    store::write(p, c.src.as_bytes()).map_err(|e| crate::backend::ops::io_message(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 視窗開著時使用者在編輯器存了檔，不能用舊內容蓋掉
    #[test]
    fn accepting_never_overwrites_newer_edits() {
        let t = store::tests::Temp::new("accept");
        let p = t.0.with_extension("rhai");
        let c = |enable, replaces: Option<&str>| Consent {
            src: "seen".into(),
            enable,
            replaces: replaces.and_then(|s| sha(s.as_bytes())),
            ..Consent::default()
        };
        let text = || std::fs::read_to_string(&p).unwrap();
        assert!(place(&p, &c(true, None)).is_err() && !p.exists());
        place(&p, &c(false, None)).unwrap();
        assert_eq!(text(), "seen");
        place(&p, &c(true, None)).unwrap();
        std::fs::write(&p, "edited").unwrap();
        for c in [c(true, None), c(false, None), c(false, Some("older"))] {
            assert!(place(&p, &c).is_err());
            assert_eq!(text(), "edited");
        }
        // 看過要取代的就是這一份
        place(&p, &c(false, Some("edited"))).unwrap();
        assert_eq!(text(), "seen");
    }

    /// 防毒之類的程式暫時鎖住記錄檔時，不能把其他插件的記錄清掉
    #[test]
    fn unreadable_records_are_not_replaced() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = store::tests::Temp::new("records");
        let add = |id: &str| {
            let r = Record { on: true, hotkey: "Ctrl+Alt+J".into(), sha: "s".into(), ..Record::default() };
            change_records_in(&t.0, |all| _ = all.insert(id.into(), r))
        };
        add("a").unwrap();
        {
            let _hold = std::fs::OpenOptions::new().read(true).share_mode(2).open(&t.0).unwrap();
            assert!(add("b").is_err());
        }
        add("c").unwrap();
        let all = parse_records(&std::fs::read_to_string(&t.0).unwrap());
        assert_eq!(all.keys().collect::<Vec<_>>(), ["a", "c"]);
        assert!(all["a"].on && all["a"].hotkey == "Ctrl+Alt+J");
        for id in ["a", "c"] {
            change_records_in(&t.0, |r| _ = r.remove(id)).unwrap();
        }
        assert!(parse_records(&std::fs::read_to_string(&t.0).unwrap()).is_empty());
    }

    const HEAD: &str = "// @name 測試\n// @about 測試用\n";

    fn check(perms: &str, body: &str) -> Report {
        inspect(&format!("{HEAD}// @permission {perms}\n{body}"))
    }

    #[test]
    fn header() {
        let r = inspect("\u{feff}// @name 甲\n// @version 1.2\n// @author 某人\n// @about 用途\n// @about:xx other\n// @permission read, write\n// @when files\nlet x = 1;\n// @name 乙");
        let m = &r.manifest;
        assert_eq!((m.name.as_str(), m.version.as_str(), m.author.as_str(), m.about.as_str()), ("甲", "1.2", "某人", "用途"));
        assert!(m.perms.has(Perm::Read) && m.perms.has(Perm::Write) && !m.perms.has(Perm::Run));
        assert_eq!(m.when, When::Files);
        assert!(r.blocked.is_empty(), "{:?}", r.blocked);
        // 沒有說明用途的不能裝
        assert_eq!(inspect("// @name 甲\nlet x = 1;").blocked.len(), 1);
        assert_eq!(inspect("// @about:en only english\n// @name 甲").blocked.len(), 1);
        assert_eq!(check("fly", "").blocked.len(), 1);
    }

    #[test]
    fn finds_every_way_to_call() {
        for body in [
            r#"recycle("a");"#,
            r#""a".recycle();"#,
            r#"let x = selected()[0].recycle();"#,
            r#"fn f(p) { if true { recycle(p) } } for p in selected() { f(p); }"#,
            r#"let f = Fn("recycle"); f.call("a");"#,
            r#"selected().for_each(|p| recycle(p));"#,
            r#"let s = `${recycle("a")}`;"#,
            r#"let m = #{ a: recycle("a") };"#,
            r#"switch 1 { 1 => recycle("a"), _ => () }"#,
            r#"try { recycle("a") } catch { }"#,
            r#"selected().map("recycle");"#,
        ] {
            let r = check("read", body);
            assert!(r.uses.contains_key(&Perm::Delete), "{body}");
            assert!(!r.blocked.is_empty(), "{body}");
            assert!(check("delete", body).blocked.is_empty(), "{body}: {:?}", check("delete", body).blocked);
        }
    }

    #[test]
    fn risk_levels() {
        assert_eq!(check("", "message(folder());").risk, Risk::Low);
        assert_eq!(check("write", r#"rename(selected()[0], "a");"#).risk, Risk::Medium);
        assert_eq!(check("run", r#"run("notepad", []);"#).risk, Risk::High);
        assert_eq!(check("read web", r#"read_text("a"); open_url("https://example.com");"#).risk, Risk::High);
        assert_eq!(check("web", r#"open_url("https://example.com/" + 1);"#).risk, Risk::High);
        assert_eq!(check("", r#"let f = Fn("a" + "b");"#).risk, Risk::High);
        assert_eq!(check("read", r#"read_text("C:\\Users\\me\\.ssh\\id");"#).risk, Risk::High);
        assert!(check("read write", "message(folder());").notes.len() >= 2);
    }

    #[test]
    fn hidden_text_and_broken_code_are_refused() {
        assert!(!check("", "let a = 1; //\u{202e} x").blocked.is_empty());
        assert!(!check("", "let a = ;").blocked.is_empty());
        assert!(!check("", r#"eval("1");"#).blocked.is_empty());
        assert!(!check("", r#"import "x" as y;"#).blocked.is_empty());
        assert!(!check("", "let a = 1; //\u{200b} x").notes.is_empty());
    }

    #[test]
    fn ids_stay_in_the_folder() {
        for (p, id) in [(r"C:\a\My Plugin.rhai", "my-plugin"), (r"C:\a\...rhai", ""), ("con.rhai", ""), ("整理.rhai", "")] {
            let got = id_from(Path::new(p));
            assert!(!got.contains(['.', '\\', '/', ':']) && !got.is_empty() && got != "con");
            if !id.is_empty() {
                assert_eq!(got, id);
            }
        }
        assert_eq!(id_from(Path::new("整理.rhai")), id_from(Path::new(r"D:\整理.rhai")));
    }

    #[test]
    fn record_lines() {
        let r = parse_records("on|quick|ab|x\noff|ask|cd|y|z\nbad\n");
        assert_eq!(r.len(), 2);
        assert!(r["x"].on && r["x"].quick && !r["y|z"].on);
        let new = Record { on: true, auto: true, net: true, hotkey: "Ctrl+Alt+K".into(), sha: "ab".into(), ..Record::default() };
        assert_eq!(parse_records(&record_line("x", &new))["x"], new);
    }

    #[test]
    fn network_must_say_where() {
        let get = r#"http_get("https://api.example.com/");"#;
        let with = |perm: &str, head: &str, body: &str| inspect(&format!("{HEAD}// @permission {perm}\n{head}\n{body}"));
        assert!(!with("network", "", get).blocked.is_empty());
        let ok = with("network", "// @host api.example.com, *.cdn.net", get);
        assert!(ok.blocked.is_empty(), "{:?}", ok.blocked);
        assert_eq!((ok.risk, ok.manifest.hosts.len(), ok.manifest.can_leak()), (Risk::Medium, 2, false));
        let leak = with("network read", "// @host api.example.com", r#"http_post("https://api.example.com/", read_text("a"), #{});"#);
        assert!(leak.risk == Risk::High && leak.manifest.can_leak());
        for h in ["localhost", "127.0.0.1", "*", "*.com", "a.local", "example.com/x", "http://a.com", "https://a.com/x", "https://", "https://u@a.com", "https://a.com:8443"] {
            assert_eq!(with("network", &format!("// @host {h}"), get).blocked.len(), 1, "{h}");
        }
        for h in ["https://api.example.com", "HTTPS://API.example.com/"] {
            let r = with("network", &format!("// @host {h}"), get);
            assert!(r.blocked.is_empty() && r.manifest.hosts == ["api.example.com"], "{h} {:?}", r.blocked);
        }
    }

    #[test]
    fn automatic_and_buttons() {
        let with = |perm: &str, head: &str, body: &str| inspect(&format!("{HEAD}// @permission {perm}\n{head}\n{body}"));
        let r = with("auto ui", "// @on files_added|timer:5\n// @button toolbar tidy 執行 看看", "fn on_files_added(v) {} fn on_timer() {} fn tidy() {}");
        assert!(r.blocked.is_empty(), "{:?}", r.blocked);
        assert_eq!(r.manifest.on, [On::FilesAdded, On::Timer(5)]);
        assert_eq!(r.manifest.buttons, [Button { place: Spot::Toolbar, function: "tidy".into(), label: "執行 看看".into() }]);
        // 沒宣告權限、沒有對應的函式、寫錯的時機
        assert!(!with("", "// @on start", "fn on_start() {}").blocked.is_empty());
        assert!(!with("", "// @button menu tidy 甲", "fn tidy() {}").blocked.is_empty());
        assert!(!with("auto", "// @on start", "").blocked.is_empty());
        assert!(!with("auto", "// @on timer:0", "fn on_timer() {}").blocked.is_empty());
        assert_eq!(with("auto delete", "// @on start", r#"fn on_start() { recycle("a"); }"#).risk, Risk::High);
    }

    #[test]
    fn hotkeys() {
        assert_eq!(Hotkey::parse(" ctrl + alt+k").unwrap().text(), "Ctrl+Alt+K");
        for bad in ["", "K", "Shift+K", "Ctrl", "Ctrl+K+J", "Ctrl+甲"] {
            assert_eq!(Hotkey::parse(bad), None, "{bad}");
        }
        for r in RESERVED.split_whitespace() {
            assert!(Hotkey::parse(r).is_some_and(Hotkey::reserved), "{r}");
        }
        let one = |id: &str, key: &str| Addon {
            id: id.into(),
            manifest: Manifest::default(),
            status: Status::Ready,
            on: true,
            quick: false,
            auto: false,
            net: false,
            hotkey: key.into(),
        };
        let a = Addons { list: vec![one("a", "Ctrl+Alt+K"), one("b", "")] };
        assert!(a.key_problem("alt+ctrl+k", "b").is_some() && a.key_problem("Ctrl+Alt+K", "a").is_none());
        assert!(a.key_problem("Ctrl+C", "b").is_some() && a.key_problem("F8", "b").is_none());
    }

    #[test]
    fn hidden_calls_never_look_harmless() {
        for body in [
            r#"let x = loop { break recycle("q"); };"#,
            r#"while true { break if true { recycle("q") } else { 1 }; }"#,
            r#"["x"].map("re" + "cycle");"#,
            r#"["x"].filter("rec" + "ycle");"#,
            r#"[["-c", "evil"]].reduce("rec" + "ycle", "powershell");"#,
            r#"let k = #{recycle: 1}.keys()[0]; ["q"].map(k);"#,
        ] {
            let r = check("delete", body);
            assert!(r.risk == Risk::High || r.uses.contains_key(&Perm::Delete), "{body}: {r:?}");
        }
        for body in [r#"let x = loop { break recycle("q"); };"#, r#"while true { break if true { recycle("q") } else { 1 }; }"#] {
            assert!(!check("", body).blocked.is_empty(), "{body}");
        }
        for body in [r#"["a.txt"].map("recycle");"#, r#"Fn("recycle").call("a.txt");"#] {
            assert!(!check("", body).blocked.is_empty(), "{body}");
        }
        // 繞過變數的看不出來，但執行當下沒有宣告就一定擋下，宣告了就標出是哪一行
        let body = r#"let f = "recycle"; ["a.txt"].map(f);"#;
        assert!(check("delete", body).uses.contains_key(&Perm::Delete));
        // 宣告了卻看不出哪裡用到，不能當成低風險
        assert_eq!(check("run delete network read", "let a = 1;").risk, Risk::High);
        // 一般的寫法不受影響
        assert_eq!(check("write", r#"selected().map(|p| rename(p, "a")); let m = #{ size: 1, list: 2 };"#).risk, Risk::Medium);
        assert!(check("", r#"let m = #{ size: 1 }; message(m.size); ask("", [input("n", "名稱", "list")]);"#).blocked.is_empty());
    }

    #[test]
    fn computed_names_are_pointed_out() {
        // 先寫一個看得到的用法，再用算出來的名稱真正呼叫
        let check = |body: &str| inspect(&format!("// @name a\n// @about b\n// @permission delete\nrecycle(\"a\");\n{body}"));
        let told = |r: &Report| r.notes.iter().any(|n| n.starts_with(&trf!("第 {} 行在執行時才決定要用哪個功能，檢查時看不出來；沒有宣告的權限仍然會被擋下", 5)));
        for body in [
            r#"["a"].map({ "re" + "cycle" });"#, r#"["a"].map({ let f = "re"; f + "cycle" });"#, r#"["a"].map({ if true { "re" + "cycle" } });"#,
            r#"[["a"]].sort_by("re" + "cycle");"#, r#"["a"].zip(["b"], "re" + "cycle");"#, r#"let f = "re" + "cycle"; ["a"].filter(f);"#,
        ] {
            assert!(told(&check(body)), "{body}");
        }
        for body in [
            r#"let n = "x"; selected().map(|p| p + n);"#, r#"selected().filter(|p| p != "");"#, r#"let b = [1]; [2].zip(b, |x, y| x + y);"#,
            r#"let s = "-"; "a-b".index_of(s); ["a"].index_of(s);"#,
        ] {
            assert!(!told(&check(body)), "{body}");
        }
    }

    #[test]
    fn crashes_leave_a_mark() {
        let id = format!("t.crash-{}", std::process::id());
        let m = Marker::new(&id, 1).unwrap();
        // 還在執行的不算
        assert!(!crashed().contains(&id));
        drop(m);
        assert!(!crashed().contains(&id));
        // 當掉時來不及收拾
        let p = data_file(&id, "1-1.running").unwrap();
        std::fs::write(&p, "").unwrap();
        assert!(crashed().contains(&id) && !p.exists());
    }
}
