//! 多語言。程式碼裡直接寫繁體中文，用 `tr!`／`trf!` 包起來；其他語言查 `locales/` 裡的對照表。
//! 對照表一行一句：「原文<Tab>譯文」。少翻一句時顯示原文，測試會抓出來。

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    ZhTw,
    ZhCn,
    En,
    Ja,
    Ko,
}

impl Lang {
    pub const ALL: [Lang; 5] = [Lang::ZhTw, Lang::ZhCn, Lang::En, Lang::Ja, Lang::Ko];

    /// 設定檔與插件檔頭用的代號，不可更動
    pub fn id(self) -> &'static str {
        match self {
            Lang::ZhTw => "zh-TW",
            Lang::ZhCn => "zh-CN",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
        }
    }
    pub fn from_id(id: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.id().eq_ignore_ascii_case(id))
    }
    /// 用該語言自己的寫法，看不懂目前語言的人也找得到
    pub fn name(self) -> &'static str {
        match self {
            Lang::ZhTw => "繁體中文",
            Lang::ZhCn => "简体中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
        }
    }
    fn source(self) -> &'static str {
        match self {
            Lang::ZhTw => "",
            Lang::ZhCn => include_str!("../locales/zh-CN.txt"),
            Lang::En => include_str!("../locales/en.txt"),
            Lang::Ja => include_str!("../locales/ja.txt"),
            Lang::Ko => include_str!("../locales/ko.txt"),
        }
    }
    fn table(self) -> &'static HashMap<String, String> {
        static TABLES: [OnceLock<HashMap<String, String>>; 5] = [const { OnceLock::new() }; 5];
        TABLES[self as usize].get_or_init(|| parse(self.source()))
    }
}

fn parse(text: &str) -> HashMap<String, String> {
    let plain = |s: &str| s.replace("\\n", "\n");
    text.lines().filter_map(|l| l.split_once('\t')).map(|(k, v)| (plain(k), plain(v))).collect()
}

static CURRENT: AtomicU8 = AtomicU8::new(Lang::ZhTw as u8);

pub fn current() -> Lang {
    Lang::ALL[CURRENT.load(Ordering::Relaxed) as usize]
}

/// Windows 顯示語言最接近的那一個
pub fn system() -> Lang {
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    match (id & 0x3ff, id >> 10) {
        // 台灣、香港、澳門
        (0x04, 1 | 3 | 5) => Lang::ZhTw,
        (0x04, _) => Lang::ZhCn,
        (0x11, _) => Lang::Ja,
        (0x12, _) => Lang::Ko,
        _ => Lang::En,
    }
}

/// None = 跟著 Windows。有變動時回傳 true。
pub fn set(choice: Option<Lang>) -> bool {
    let l = choice.unwrap_or_else(system);
    CURRENT.swap(l as u8, Ordering::Relaxed) != l as u8
}

/// 使用者選了和 Windows 不同的語言，系統給的名稱（桌面、下載、檔案資料夾…）要換成自己的翻譯
pub fn differs() -> bool {
    static SYSTEM: OnceLock<Lang> = OnceLock::new();
    current() != *SYSTEM.get_or_init(system)
}

/// 同一個詞在別的語言有不同譯法時，後面加「##情境」區分，例如「內容##檢視」；情境不會顯示出來。
pub fn tr(s: &'static str) -> &'static str {
    let own = || s.split_once("##").map_or(s, |(text, _)| text);
    match current() {
        Lang::ZhTw => own(),
        l => l.table().get(s).map_or_else(own, String::as_str),
    }
}

/// 依序填入 `{}`；譯文要調換順序時寫 `{0}`、`{1}`。
pub fn fill(template: &str, args: &[&dyn Display]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(template.len() + 16);
    let (mut rest, mut next) = (template, 0);
    while let Some(i) = rest.find('{') {
        let Some(len) = rest[i..].find('}') else { break };
        out.push_str(&rest[..i]);
        let slot = &rest[i + 1..i + len];
        let k = slot.parse().unwrap_or(next);
        next += 1;
        if let Some(a) = args.get(k) {
            let _ = write!(out, "{a}");
        }
        rest = &rest[i + len + 1..];
    }
    out + rest
}

/// 把幾個項目串成一句，分隔符號依目前的語言。
pub fn list<T: Display>(items: impl IntoIterator<Item = T>) -> String {
    join(current(), items)
}

fn join<T: Display>(l: Lang, items: impl IntoIterator<Item = T>) -> String {
    let sep = match l {
        Lang::ZhTw | Lang::ZhCn | Lang::Ja => "、",
        Lang::En | Lang::Ko => ", ",
    };
    items.into_iter().map(|i| i.to_string()).collect::<Vec<_>>().join(sep)
}

/// 翻成目前的語言。
#[macro_export]
macro_rules! tr {
    ($s:literal) => {
        $crate::i18n::tr($s)
    };
}

/// 有參數的句子；參數一律用 `{}` 代表，不能寫格式。
#[macro_export]
macro_rules! trf {
    ($s:literal $(, $a:expr)* $(,)?) => {
        $crate::i18n::fill($crate::i18n::tr($s), &[$(&$a as &dyn std::fmt::Display),*])
    };
}

/// 只標記要翻譯，不在這裡翻：常數用，顯示時再交給 `tr`。
#[macro_export]
macro_rules! mark {
    ($s:literal) => {
        $s
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// 程式碼裡所有 `tr!`、`trf!`、`mark!` 的原文
    fn used() -> BTreeSet<String> {
        fn files(d: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() { files(&e.path(), out) } else { out.push(e.path()) }
            }
        }
        let mut v = vec![];
        files(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut v);
        let mut out = BTreeSet::new();
        for f in v.into_iter().filter(|f| f.file_name().is_some_and(|n| n != "i18n.rs")) {
            let text = std::fs::read_to_string(&f).unwrap();
            for name in ["tr!(", "trf!(", "mark!("] {
                for (at, _) in text.match_indices(name) {
                    let s = text[at + name.len()..].trim_start();
                    let Some(s) = s.strip_prefix('"') else { continue };
                    let (mut key, mut esc) = (String::new(), false);
                    for c in s.chars() {
                        match (esc, c) {
                            (true, 'n') => key.push('\n'),
                            (true, c) => key.push(c),
                            (false, '\\') => {}
                            (false, '"') => break,
                            (false, c) => key.push(c),
                        }
                        esc = !esc && c == '\\';
                    }
                    out.insert(key);
                }
            }
        }
        out
    }

    /// 用到第幾個參數
    fn slots(s: &str) -> Vec<usize> {
        let mut v: Vec<usize> = s
            .split('{')
            .skip(1)
            .enumerate()
            .map(|(i, p)| p.split('}').next().unwrap().parse().unwrap_or(i))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn every_language_is_complete() {
        let used = used();
        assert!(used.len() > 300);
        let mut bad = vec![];
        for l in Lang::ALL.into_iter().skip(1) {
            let t = l.table();
            for k in &used {
                match t.get(k) {
                    None => bad.push(format!("{} 少了：{k}", l.id())),
                    Some(v) if v.trim().is_empty() || slots(k) != slots(v) => {
                        bad.push(format!("{} 參數不對：{k} → {v}", l.id()))
                    }
                    _ => {}
                }
            }
            bad.extend(t.keys().filter(|k| !used.contains(*k)).map(|k| format!("{} 沒用到：{k}", l.id())));
            assert_eq!(t.len(), l.source().lines().filter(|l| l.contains('\t')).count(), "{} 有重複的句子", l.id());
        }
        assert!(bad.is_empty(), "\n{}", bad.join("\n"));
    }

    #[test]
    fn context_is_not_shown() {
        assert_eq!(tr("內容##檢視"), "內容");
    }

    #[test]
    fn fill_in_order() {
        assert_eq!(fill("{} 和 {}", &[&1, &"b"]), "1 和 b");
        assert_eq!(fill("{1}, {0}!", &[&1, &"b"]), "b, 1!");
        assert_eq!(fill("沒有 {", &[]), "沒有 {");
    }

    #[test]
    fn lists_use_each_language_separator() {
        assert_eq!(Lang::ALL.map(|l| join(l, [1, 2])), ["1、2", "1、2", "1, 2", "1、2", "1, 2"]);
        assert_eq!(join(Lang::En, ["a"]), "a");
    }

    #[test]
    fn ids_round_trip() {
        for l in Lang::ALL {
            assert_eq!(Lang::from_id(l.id()), Some(l));
        }
        assert_eq!(Lang::from_id("xx"), None);
    }
}
