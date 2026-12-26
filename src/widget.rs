//! 自訂插件的輸入框與面板：腳本只描述要有哪些元件，由主程式畫，所以畫不到自己的範圍外。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::ColorImage;
use rhai::{Array, Dynamic, Map};

/// 在執行緒之間傳遞的腳本值
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Value {
    #[default]
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

/// 每個輸入元件目前的值
pub type Values = BTreeMap<String, Value>;

const MAX_DEPTH: usize = 12;

/// 一次交給主程式的內容還可以有多少；腳本裡的字串是共用的，複製出來可能大好幾倍。
pub struct Room {
    widgets: usize,
    bytes: usize,
}

impl Default for Room {
    fn default() -> Self {
        Room { widgets: MAX_WIDGETS, bytes: 8 << 20 }
    }
}

impl Room {
    fn take(&mut self, n: usize) -> Result<(), String> {
        self.bytes = self.bytes.checked_sub(n).ok_or(tr!("一次給的內容太多"))?;
        Ok(())
    }
    fn text(&mut self, d: &Dynamic, max: usize) -> Result<String, String> {
        let s = text(d, max);
        self.take(s.len() + 16)?;
        Ok(s)
    }
}

impl Value {
    pub fn text(&self) -> String {
        match self {
            Value::Text(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Int(n) => n.to_string(),
            Value::Float(n) => n.to_string(),
            _ => String::new(),
        }
    }

    /// 其他型別（檔案內容、圖片、函式）不能離開這次執行，變成空值。
    pub fn from_script(d: &Dynamic, room: &mut Room) -> Result<Value, String> {
        Self::convert(d, 0, room)
    }

    fn convert(d: &Dynamic, depth: usize, room: &mut Room) -> Result<Value, String> {
        room.take(16)?;
        if depth > MAX_DEPTH {
            return Ok(Value::Unit);
        }
        Ok(if let Ok(b) = d.as_bool() {
            Value::Bool(b)
        } else if let Ok(n) = d.as_int() {
            Value::Int(n)
        } else if let Ok(n) = d.as_float() {
            Value::Float(n)
        } else if let Ok(s) = d.as_immutable_string_ref() {
            room.take(s.len())?;
            Value::Text(s.to_string())
        } else if let Ok(c) = d.as_char() {
            Value::Text(c.into())
        } else if let Ok(a) = d.as_array_ref() {
            Value::List(a.iter().map(|x| Self::convert(x, depth + 1, room)).collect::<Result<_, _>>()?)
        } else if let Ok(m) = d.as_map_ref() {
            let mut one = |(k, v): (&rhai::Identifier, &Dynamic)| {
                room.take(k.len())?;
                Ok((k.to_string(), Self::convert(v, depth + 1, room)?))
            };
            Value::Map(m.iter().map(&mut one).collect::<Result<_, String>>()?)
        } else {
            Value::Unit
        })
    }

    pub fn into_script(self) -> Dynamic {
        match self {
            Value::Unit => Dynamic::UNIT,
            Value::Bool(b) => b.into(),
            Value::Int(n) => n.into(),
            // 數字欄填 3 就給 3，拿去組檔名才不會變成 3.0
            Value::Float(n) if n.fract() == 0.0 && n.abs() < 1e15 => (n as i64).into(),
            Value::Float(n) => n.into(),
            Value::Text(s) => s.into(),
            Value::List(v) => v.into_iter().map(Value::into_script).collect::<Array>().into(),
            Value::Map(v) => v.into_iter().map(|(k, v)| (k.into(), v.into_script())).collect::<Map>().into(),
        }
    }

    pub fn json(&self, out: &mut String) {
        let quote = |s: &str, out: &mut String| {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' | '\\' => out.extend(['\\', c]),
                    c if c.is_control() && (c as u32) < 0x10000 => *out += &format!("\\u{:04x}", c as u32),
                    c => out.push(c),
                }
            }
            out.push('"');
        };
        match self {
            Value::Unit => *out += "null",
            Value::Bool(b) => *out += &b.to_string(),
            Value::Int(n) => *out += &n.to_string(),
            Value::Float(n) if n.is_finite() => *out += &format!("{n:?}"),
            Value::Float(_) => *out += "null",
            Value::Text(s) => quote(s, out),
            Value::List(v) => {
                out.push('[');
                for (i, x) in v.iter().enumerate() {
                    *out += if i > 0 { "," } else { "" };
                    x.json(out);
                }
                out.push(']');
            }
            Value::Map(v) => {
                out.push('{');
                for (i, (k, x)) in v.iter().enumerate() {
                    *out += if i > 0 { "," } else { "" };
                    quote(k, out);
                    out.push(':');
                    x.json(out);
                }
                out.push('}');
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Widget {
    Heading(String),
    Label(String),
    Line,
    Progress { value: f32, label: String },
    /// 按下後呼叫腳本裡的 `function`
    Button { label: String, function: String, value: Value, primary: bool },
    Input { id: String, label: String, value: String },
    Number { id: String, label: String, value: f64, min: f64, max: f64 },
    Check { id: String, label: String, value: bool },
    Choice { id: String, label: String, options: Vec<String>, value: String },
    Folder { id: String, label: String, value: String },
    /// `function` 空白 = 只能看；按下時的值是該項的 `.1`
    List { items: Vec<(String, Value)>, function: String },
    /// 按下時的值是第幾列
    Table { columns: Vec<String>, rows: Vec<Vec<String>>, function: String },
    Picture { image: Arc<ColorImage> },
    Row(Vec<Widget>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Place {
    /// 內容區旁邊
    Side,
    /// 可以移動的小視窗
    Window,
}

#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub title: String,
    pub place: Place,
    pub widgets: Vec<Widget>,
}

const MAX_WIDGETS: usize = 400;
const MAX_ITEMS: usize = 5000;

/// 只收前面幾個字，夠了就停；整個寫完再截短，表格的每一格都可能要很久。
struct Start {
    out: String,
    left: usize,
    /// 還能看幾個字；全是不能用的字元時才停得下來
    look: usize,
}
impl std::fmt::Write for Start {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for c in s.chars() {
            if self.left == 0 || self.look == 0 {
                return Err(std::fmt::Error);
            }
            self.look -= 1;
            if (!c.is_control() || c == '\n') && !crate::addons::bidi(c) {
                self.out.push(c);
                self.left -= 1;
            }
        }
        Ok(())
    }
}

fn text(d: &Dynamic, max: usize) -> String {
    let mut s = Start { out: String::new(), left: max, look: max * 8 + 1000 };
    if !d.is_unit() {
        let _ = crate::script::plain(&mut s, d, false);
    }
    s.out
}

fn get(m: &Map, k: &str) -> Dynamic {
    m.get(k).cloned().unwrap_or_default()
}

fn number(d: &Dynamic, other: f64) -> f64 {
    d.as_float().ok().or(d.as_int().ok().map(|n| n as f64)).filter(|n| n.is_finite()).unwrap_or(other)
}

/// 把腳本的陣列變成元件；不認得的說明是哪一個。
pub fn widgets(a: &Array) -> Result<Vec<Widget>, String> {
    let mut room = Room::default();
    a.iter().map(|d| widget(d, 0, &mut room)).collect()
}

fn widget(d: &Dynamic, depth: usize, room: &mut Room) -> Result<Widget, String> {
    room.widgets = room.widgets.checked_sub(1).ok_or(tr!("畫面上的元件太多"))?;
    if let Some(p) = d.read_lock::<crate::script::Img>() {
        return Ok(Widget::Picture { image: p.image() });
    }
    let bad = || trf!("看不懂的元件：{}", text(d, 60));
    // 直接寫文字就當成一段說明
    if d.is_string() {
        return Ok(Widget::Label(room.text(d, 20_000)?));
    }
    let m = d.as_map_ref().map_err(|_| bad())?;
    let list = |k: &str| get(&m, k).into_array().unwrap_or_default();
    let kind = text(&get(&m, "type"), 20);
    let mut s = |k: &str| room.text(&get(&m, k), if kind == "label" { 20_000 } else { 2000 });
    let (id, label, function, value) = (s("id")?, s("label")?, s("on")?, s("value")?);
    Ok(match kind.as_str() {
        "heading" => Widget::Heading(label),
        "label" => Widget::Label(label),
        "line" => Widget::Line,
        "progress" => Widget::Progress { value: number(&get(&m, "value"), 0.0).clamp(0.0, 1.0) as f32, label },
        "button" => {
            let primary = get(&m, "primary").as_bool().unwrap_or(false);
            Widget::Button { label, function, value: Value::from_script(&get(&m, "value"), room)?, primary }
        }
        "input" => Widget::Input { id, label, value },
        "number" => {
            let (min, max) = (number(&get(&m, "min"), -1e12), number(&get(&m, "max"), 1e12));
            let max = max.max(min);
            Widget::Number { id, label, value: number(&get(&m, "value"), 0.0).clamp(min, max), min, max }
        }
        "check" => Widget::Check { id, label, value: get(&m, "value").as_bool().unwrap_or(false) },
        "choice" => {
            let options: Vec<String> = list("options").iter().take(200).map(|o| room.text(o, 200)).collect::<Result<_, _>>()?;
            let value = if options.contains(&value) { value } else { options.first().cloned().unwrap_or_default() };
            Widget::Choice { id, label, options, value }
        }
        "folder" => Widget::Folder { id, label, value },
        "list" => {
            let mut item = |d: &Dynamic| {
                Ok(match d.as_map_ref() {
                    Ok(m) => (room.text(&get(&m, "label"), 500)?, Value::from_script(&get(&m, "value"), room)?),
                    Err(_) => (room.text(d, 500)?, Value::from_script(d, room)?),
                })
            };
            let items = list("items").iter().take(MAX_ITEMS).map(&mut item).collect::<Result<_, String>>()?;
            Widget::List { items, function }
        }
        "table" => {
            let mut cells = |d: &Dynamic| -> Result<Vec<String>, String> {
                let a = d.as_array_ref().map_err(|_| bad())?;
                a.iter().take(20).map(|c| room.text(c, 500)).collect()
            };
            let columns = cells(&get(&m, "columns"))?;
            let rows = list("rows").iter().take(MAX_ITEMS).map(&mut cells).collect::<Result<_, _>>()?;
            Widget::Table { columns, rows, function }
        }
        "row" if depth < 3 => {
            Widget::Row(list("items").iter().map(|d| widget(d, depth + 1, room)).collect::<Result<_, _>>()?)
        }
        _ => return Err(bad()),
    })
}

/// 每個輸入元件一開始的值
pub fn defaults(w: &[Widget], out: &mut Values) {
    for w in w {
        let (id, v) = match w {
            Widget::Input { id, value, .. } | Widget::Choice { id, value, .. } | Widget::Folder { id, value, .. } => {
                (id, Value::Text(value.clone()))
            }
            Widget::Number { id, value, .. } => (id, Value::Float(*value)),
            Widget::Check { id, value, .. } => (id, Value::Bool(*value)),
            Widget::Row(v) => {
                defaults(v, out);
                continue;
            }
            _ => continue,
        };
        out.insert(id.clone(), v);
    }
}

/// 使用者填好的內容，以及他用系統對話框親自選的資料夾
#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub values: Values,
    pub granted: Vec<PathBuf>,
}

/// 給腳本用的建構函式：(名稱, 種類, 參數對應的欄位, 至少要給幾個)。
pub const BUILDERS: [(&str, &str, &[&str], usize); 14] = [
    ("heading", "heading", &["label"], 1),
    ("label", "label", &["label"], 1),
    ("line", "line", &[], 0),
    ("progress", "progress", &["value", "label"], 1),
    ("button", "button", &["label", "on", "value"], 2),
    ("input", "input", &["id", "label", "value"], 2),
    ("number", "number", &["id", "label", "value", "min", "max"], 3),
    ("checkbox", "check", &["id", "label", "value"], 2),
    ("choice", "choice", &["id", "label", "options", "value"], 3),
    ("folder_input", "folder", &["id", "label", "value"], 2),
    ("list_box", "list", &["items", "on"], 1),
    ("table", "table", &["columns", "rows", "on"], 2),
    ("row", "row", &["items"], 1),
    ("primary_button", "button", &["label", "on", "value"], 2),
];
