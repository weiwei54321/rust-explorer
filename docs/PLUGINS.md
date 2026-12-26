# 自己寫插件

一個插件就是一個 `.rhai` 文字檔，用 [Rhai](https://rhai.rs/book/) 腳本語言寫成，不必安裝任何開發工具。
插件可以處理選取的檔案、加按鈕和面板、詢問使用者、自動執行、連網、編輯圖片、改變外觀。
會更動檔案的事不會馬上發生，會先列出來讓使用者確認。

這份是入門。要查欄位、函式、錯誤訊息和限制，請看[插件查詢表](PLUGINS-REFERENCE.md)。

- [五分鐘做出第一個插件](#五分鐘做出第一個插件)
- [檔頭怎麼寫](#檔頭怎麼寫)
- [完整例子](#完整例子)
- [Rhai 語法速記](#rhai-語法速記)
- [出現錯誤時](#出現錯誤時)
- [給 AI 的規格](#給-ai-的規格)

## 五分鐘做出第一個插件

這個插件會在選取的檔名前面加上今天的日期。

**1. 建立檔案。** 用記事本貼上下面的內容，存成 `my-first.rhai`，放在哪裡都可以。
「存檔類型」選「所有檔案」，不然會存成 `my-first.rhai.txt`；編碼選 UTF-8。

```rhai
// @name 我的第一個插件
// @about 在選取的檔名前面加上今天的日期
// @permission write
// @when files

for p in selected() {
    rename(p, today() + " " + name(p));
}
```

**2. 新增。** 按視窗右下角的拼圖圖示，選「新增自訂插件…」，挑剛才的檔案。視窗會列出它的用途、實際會做的事和風險，按「新增插件」。

**3. 啟用。** 新增後預設是關閉的。再按一次拼圖圖示，開啟它的開關，看過警告後按「我了解風險，啟用」。

**4. 執行。** 選取幾個檔案，用下面任何一種方式執行：

- 拼圖選單裡的「執行」
- 在檔案上按右鍵，選「工具」，再選插件名稱

**5. 確認。** 視窗會列出每一個要改的名稱，按下確認才會真的改。改錯了可以按 Ctrl+Z 復原。

### 修改插件

新增時程式會把檔案複製到自己的插件資料夾，之後改原本的檔案不會有作用。要更新有兩種做法：

- 改原本的檔案，再用「新增自訂插件…」選一次。檔名相同就會取代舊的。
- 從拼圖選單選「開啟插件資料夾」，直接改裡面的檔案。

兩種做法都會讓插件變成關閉，要重新檢查並啟用。這樣別的程式就不能偷偷換掉你同意過的內容。

## 檔頭怎麼寫

檔案最前面的 `//` 註解是檔頭，告訴程式這個插件叫什麼、會做什麼。遇到第一行程式碼就結束，寫在後面的不算。

- `@name`、`@about`：名稱和用途，一定要寫。
- `@permission`：用到的權限。例如改名要 `write`，看檔案大小要 `read`，見[權限與警告](PLUGINS-REFERENCE.md#權限與警告)。
- `@when`：什麼時候可以執行。`files` 要先選取項目，`folder` 要在資料夾裡，`any` 是兩者有一個就行，沒寫就是 `any`。
- `@host`：連網時要寫，必須和網址裡的網域完全一樣，見[網域](PLUGINS-REFERENCE.md#網域)。

還有按鈕、快速鍵、自動執行等欄位，見[檔頭](PLUGINS-REFERENCE.md#檔頭)。

## 完整例子

[`examples/plugins`](../examples/plugins) 裡還有可以直接新增的檔案。

- [只讀取：列出最大的檔案](#只讀取列出最大的檔案)
- [更動檔案：依月份分類](#更動檔案依月份分類)
- [新增文字檔：產生清單](#新增文字檔產生清單)
- [剪貼簿：複製成 Markdown 清單](#剪貼簿複製成-markdown-清單)
- [刪除：清掉暫存檔](#刪除清掉暫存檔)
- [開啟網址](#開啟網址)
- [執行程式](#執行程式)
- [輸入框與記住設定](#輸入框與記住設定)
- [按鈕、面板與視窗](#按鈕面板與視窗)
- [改變外觀](#改變外觀)
- [自動執行](#自動執行)
- [連網](#連網)
- [連網、面板和定時更新](#連網面板和定時更新)
- [圖片](#圖片)
- [覆蓋檔案](#覆蓋檔案)

### 只讀取：列出最大的檔案

```rhai
// @name 最大的十個檔案
// @about 列出目前資料夾裡最大的十個檔案，不會更動任何東西
// @permission read
// @when folder

let files = list(folder()).filter(|p| !is_dir(p));
files.sort(|a, b| size(b) - size(a));

let report = "";
for (p, i) in files {
    if i >= 10 { break; }
    report += `${size(p) / 1024} KB　${name(p)}` + "\n";
}
message(if report == "" { "這裡沒有檔案。" } else { report });
```

### 更動檔案：依月份分類

```rhai
// @name 依月份分類
// @about 把選取的檔案移到以修改年月命名的資料夾，例如「2026-12」
// @permission read write
// @when files

let made = [];
for p in selected() {
    if is_dir(p) { continue; }
    let month = modified(p).sub_string(0, 7);
    let dir = join(parent(p), month);
    if !made.contains(dir) {
        made.push(dir);
        if !exists(dir) { new_folder(dir); }
    }
    move_to(p, dir);
}
```

### 新增文字檔：產生清單

```rhai
// @name 產生檔案清單
// @about 把目前資料夾的檔名寫成一個新的文字檔
// @permission read write
// @when folder

let text = "";
for p in list(folder()) {
    text += name(p) + "\r\n";
}
let file = join(folder(), `清單 ${today()}.txt`);
if exists(file) {
    message("今天的清單已經有了，請先移走舊的。");
} else {
    write_text(file, text);
}
```

### 剪貼簿：複製成 Markdown 清單

```rhai
// @name 複製成 Markdown 清單
// @about 把選取項目的檔名變成 Markdown 清單，放進剪貼簿
// @permission clipboard
// @when files

let text = "";
for p in selected() {
    text += "- " + name(p) + "\n";
}
copy_text(text);
message("已複製");
```

### 刪除：清掉暫存檔

```rhai
// @name 清理暫存檔
// @about 把目前資料夾裡的 .tmp 和 .bak 檔丟到資源回收筒
// @permission read delete
// @when folder

let n = 0;
for p in list(folder()) {
    if ["tmp", "bak"].contains(ext(p).to_lower()) && !is_dir(p) {
        recycle(p);
        n += 1;
    }
}
if n == 0 { message("沒有要清理的檔案。"); }
```

### 開啟網址

```rhai
// @name 開啟 Rhai 說明
// @about 用瀏覽器開啟 Rhai 的說明網頁
// @permission web

open_url("https://rhai.rs/book/");
```

### 執行程式

```rhai
// @name 用記事本開啟
// @about 用記事本開啟選取的檔案
// @permission run
// @when files

for p in selected() {
    run("notepad.exe", [p]);
}
```

### 輸入框與記住設定

`ask` 會停下來等使用者填完，等待的時間不算在 15 秒裡。按取消會得到 `()`，要先檢查再使用。

```rhai
// @name 加上前綴
// @about 詢問要加在檔名前面的文字，並記住上次輸入的內容
// @permission write
// @when files
// @hotkey Ctrl+Alt+Q

let a = ask("要在檔名前面加什麼？", [
    input("prefix", "前綴", load("prefix", "")),
    checkbox("date", "再加上今天的日期", load("date", false)),
]);
if a != () {
    save("prefix", a.prefix);
    save("date", a.date);
    let prefix = a.prefix + if a.date { today() + " " } else { "" };
    if prefix != "" {
        for p in selected() {
            rename(p, prefix + name(p));
        }
    }
}
```

不要用輸入框問密碼，也不要用 `save` 存密碼，存下來的是沒有加密的文字。使用者可以在插件的詳細視窗清除存下的資料。

`@hotkey` 是建議的快速鍵，要不要用由使用者決定，見[快速鍵](PLUGINS-REFERENCE.md#快速鍵)。

### 按鈕、面板與視窗

按鈕寫在檔頭，三項依序是位置、要呼叫的函式、顯示的文字，見[按鈕](PLUGINS-REFERENCE.md#按鈕)。按下時只呼叫那個函式，不會從頭執行整份腳本，
所以下面的例子在最外層也呼叫一次 `refresh()`，這樣按「執行」時才有作用。

```rhai
// @name 資料夾摘要
// @about 在旁邊的面板列出目前資料夾最大的檔案，按一下檔名可以複製路徑
// @permission read clipboard ui
// @button toolbar refresh 摘要
// @when folder

refresh();

fn refresh() {
    let files = list(folder()).filter(|p| !is_dir(p));
    files.sort(|a, b| size(b) - size(a));
    let total = 0;
    let items = [];
    for p in files {
        total += size(p);
        if items.len() < 10 {
            items.push(#{ label: `${size(p) / 1024} KB　${name(p)}`, value: p });
        }
    }
    show_panel("資料夾摘要", [
        label(`${files.len()} 個檔案，共 ${total / 1024} KB`),
        heading("最大的檔案"),
        list_box(items, "pick"),
        line(),
        row([button("重新整理", "refresh"), button("關閉", "hide")]),
    ]);
}

fn pick(path) {
    copy_text(path);
}

fn hide() {
    close_panel();
}
```

面板固定在檔案清單右邊。拖著它的標題列往外拉，或按標題列上的「變成可以拖動的小視窗」，就能放到別的位置；按「固定在右邊」會放回去。
小視窗一開始就能拖動。兩種都只能留在檔案區裡，不會蓋到工具列和側邊欄。要用哪一種由插件決定，位置由使用者決定。

小視窗的用法一樣。按鈕呼叫的函式用 `values()` 取得使用者填的內容：

```rhai
// @name 批次編號
// @about 開一個小視窗設定名稱和起始號碼，再把選取的檔案依序編號
// @permission write ui
// @when files

show_window("批次編號", [
    input("base", "名稱", "照片"),
    number("start", "從幾號開始", 1, 0, 900),
    primary_button("套用到選取的檔案", "apply"),
]);

fn apply() {
    let v = values();
    let n = v.start.to_int();
    for p in selected() {
        let digits = "000" + n;
        let digits = digits.sub_string(digits.len() - 3);
        let end = if ext(p) == "" { "" } else { "." + ext(p) };
        rename(p, `${v.base} ${digits}${end}`);
        n += 1;
    }
}
```

元件的位置和標題列都由程式決定，標題列一定會顯示插件名稱。使用者可以隨時關閉面板。

### 改變外觀

```rhai
// @name 夜間配色
// @about 在狀態列加兩個按鈕，切換夜間配色和原本的外觀
// @permission theme ui
// @button status night 夜間
// @button status day 原本

night();

fn night() {
    set_look("scheme", "midnight");
    set_look("color.accent", "#ffb454");
}

fn day() {
    reset_look();
}
```

改變是暫時的，停用插件或關閉程式就會還原。可以改的項目見[外觀項目](PLUGINS-REFERENCE.md#外觀項目)。

### 自動執行

用 `@on` 寫時機，再寫一個對應名稱的函式。這裡是出現新檔案時呼叫 `on_files_added`，其他時機見[自動執行](PLUGINS-REFERENCE.md#自動執行)。

```rhai
// @name 自動整理新檔案
// @about 資料夾出現新的圖片或 PDF 時，移到「圖片」或「文件」資料夾
// @permission read write auto
// @on files_added
// @when folder

tidy(list(folder()));

fn on_files_added(files) {
    tidy(files);
}

fn tidy(files) {
    let kinds = #{ jpg: "圖片", jpeg: "圖片", png: "圖片", pdf: "文件" };
    let made = [];
    for p in files {
        let kind = kinds[ext(p).to_lower()];
        if kind == () || is_dir(p) { continue; }
        let dir = join(parent(p), kind);
        if !made.contains(dir) {
            made.push(dir);
            if !exists(dir) { new_folder(dir); }
        }
        move_to(p, dir);
    }
}
```

自動執行時不會打擾使用者：要做的更動會先放著，拼圖圖示上出現數字，等使用者點開確認。

### 連網

`@host` 要和網址裡的網域**完全一樣**。下面的網址是 `https://zh.wikipedia.org/…`，所以寫 `zh.wikipedia.org`；只寫 `wikipedia.org` 會連不到。

```rhai
// @name 查維基百科
// @about 輸入一個詞，到中文維基百科查摘要並顯示
// @permission network
// @host zh.wikipedia.org

let a = ask("要查什麼？", [input("word", "詞")]);
if a != () && a.word != "" {
    let r = http_get("https://zh.wikipedia.org/api/rest_v1/page/summary/" + encode_url(a.word));
    if r.ok {
        let page = parse_json(r.body.text());
        message(page.title + "\n\n" + page.extract);
    } else if r.status == 404 {
        message("找不到這個詞。");
    } else {
        message(`網站回應錯誤：${r.status}`);
    }
}
```

這個例子會標成高風險，因為網址後半段要到執行時才知道。實際上仍然只連得到 `@host` 寫的網域。

- 連得上但網站回答失敗時，`r.ok` 是 `false`，要像上面一樣自己處理。
- 連不上時腳本會停下來並顯示原因，見[連網時的錯誤](PLUGINS-REFERENCE.md#連網時)。
- API 金鑰寫在腳本裡就等於公開，分享前要拿掉。

### 連網、面板和定時更新

小工具常見的寫法：按按鈕或每隔一段時間，從網站拿資料放進面板。

```rhai
// @name 目前氣溫
// @about 在旁邊的面板顯示台北目前的氣溫，每 30 分鐘更新一次。資料來自 Open-Meteo
// @permission network ui auto
// @host api.open-meteo.com
// @button toolbar refresh 氣溫
// @on timer:30

refresh();

fn refresh() {
    let r = http_get("https://api.open-meteo.com/v1/forecast?latitude=25.03&longitude=121.57&current=temperature_2m&timezone=auto");
    if !r.ok {
        show_panel("目前氣溫", [label(`網站回應錯誤：${r.status}`)]);
        return;
    }
    let now = parse_json(r.body.text()).current;
    show_panel("目前氣溫", [
        heading(`${now.temperature_2m}°C`),
        label("資料時間：" + now.time),
        row([button("重新整理", "refresh"), button("關閉", "hide")]),
    ]);
}

fn on_timer() {
    refresh();
}

fn hide() {
    close_panel();
}
```

- 三個權限各有用途：`network` 連網、`ui` 加按鈕和面板、`auto` 定時執行。
- API 的網域是 `api.open-meteo.com`，不是網站首頁的 `open-meteo.com`。寫錯會被擋下，或得到 404。
- 按「執行」、按工具列的按鈕和時間到，都會呼叫同一個 `refresh()`。
- 使用者關掉面板後，定時更新不會再把它打開，要按按鈕才會。
- 因為會自動執行又會連網，啟用時會標成高風險，並要求使用者另外勾選同意。

### 圖片

```rhai
// @name 縮小圖片
// @about 把選取的圖片縮到寬度 1600 以內，另存成 JPEG，原本的檔案不會改變
// @permission read write
// @when files

let n = 0;
for p in selected() {
    if !["jpg", "jpeg", "png", "bmp"].contains(ext(p).to_lower()) { continue; }
    let to = join(parent(p), stem(p) + " 縮小.jpg");
    if exists(to) { continue; }
    let img = image_open(p);
    if img.width > 1600 {
        img = resize(img, 1600, max(1, img.height * 1600 / img.width));
    }
    write_bytes(to, to_jpeg(img, 85));
    n += 1;
}
if n == 0 { message("沒有要處理的圖片。"); }
```

### 覆蓋檔案

```rhai
// @name 清除行尾空白
// @about 刪掉選取的文字檔每一行後面多餘的空白，直接取代原本的檔案
// @permission read overwrite
// @when files

let n = 0;
for p in selected() {
    if !["txt", "md", "csv"].contains(ext(p).to_lower()) { continue; }
    let old = read_text(p);
    // 不是 UTF-8 的檔案讀進來會有這個符號，存回去會壞掉
    if old.contains("\ufffd") { continue; }
    let lines = old.split("\n");
    for i in 0..lines.len() {
        lines[i] = trim_end(lines[i]);
    }
    let text = "";
    for (s, i) in lines {
        text += if i == 0 { s } else { "\n" + s };
    }
    if text != old {
        overwrite_text(p, text);
        n += 1;
    }
}
if n == 0 { message("沒有需要清理的檔案。"); }

fn trim_end(s) {
    let end = if s.ends_with("\r") { "\r" } else { "" };
    while s.ends_with(" ") || s.ends_with("\t") || s.ends_with("\r") {
        s.truncate(s.len() - 1);
    }
    s + end
}
```

## Rhai 語法速記

```rhai
let n = 1;                           // 變數要先用 let 宣告
let list = ["a", "b"];               // 陣列
let map = #{ width: 10, name: "x" }; // 對應表，用 map.width 取值
let text = `有 ${list.len()} 項`;    // 反引號可以插入運算結果
if n == 1 && text != "" { n += 1; } else { n = 0; }
for item in list { text += item; }
let found = list.filter(|x| x == "a").len();
let parts = "a,b,c".split(",");
let part = "abcdef".sub_string(0, 3);
let up = "abc".to_upper();
fn double(x) { x * 2 }               // 最後一行的值就是回傳值
n = double(n);
let info = parse_json(`{"a": [1, 2]}`); // 讀 JSON，用 info.a[0] 取值
let json = info.to_json();
let most = max(3, 5);                   // 也有 min
```

容易寫錯的地方：

- 反引號裡的 `\n` 不會變成換行，要換行請接上 `"\n"`。
- 用 `fn` 定義的函式看不到外面的變數，需要的東西要當參數傳進去。
- `文字.replace("a", "b")` 會直接改原本的變數，沒有回傳值。
- `len()` 算的是字數，`size()` 才是檔案大小。
- 按鈕、面板和自動執行只呼叫那個函式。寫在函式外面的變數它看不到，要保留的東西用 `save` 和 `load`。
- 有些字保留給語言，不能當變數或函式名稱，例如 `go`、`new`、`match`、`case`、`default`、`with`、`use`。
- Windows 路徑的反斜線在 `"` 裡要寫兩次，例如 `"sub\\a.txt"`。寫成 `"sub/a.txt"` 也可以。

## 出現錯誤時

訊息會寫出是第幾行。到[錯誤訊息與解法](PLUGINS-REFERENCE.md#錯誤訊息與解法)找同一句話，分成[新增時](PLUGINS-REFERENCE.md#新增時)、[執行時](PLUGINS-REFERENCE.md#執行時)和[連網時](PLUGINS-REFERENCE.md#連網時)三張表。

## 給 AI 的規格

把下面這段連同你的需求一起貼給 AI：

```text
請寫一個 RustExplorer 檔案總管的插件，只輸出一個 .rhai 檔的完整內容，語言是 Rhai。

檔頭放在最前面，每行一個 // 註解：
// @name 名稱（必填，40 字內）
// @about 用途（必填，如實說明會做什麼，400 字內）
// @permission 用到的權限，空白分隔（沒用到就不要寫）
// @when files（有選取項目）、folder（在資料夾裡）或 any（在資料夾裡，或有選取項目；不是哪裡都能用）
// @hotkey Ctrl+Alt+Q（建議的快速鍵，可省略）
// @button toolbar|status|menu 函式名 按鈕文字（要 ui 權限）
// @on start open_folder files_added selection timer:分鐘（要 auto 權限）
// @host api.example.com（連網時必填，只寫網域，要和網址裡的完全一樣：寫 example.com 連不到 api.example.com）

可以用的函式只有這些，加上 Rhai 內建的文字、陣列、對應表、數學和 parse_json 功能。方括號是可省略的參數：
不需權限：selected() 陣列、folder()、name(p)、stem(p)、ext(p) 不含句點、parent(p)、join(a, b)、today() 如 2026-12-26、language()、message(內容)、ask(標題, [元件]) 回傳對應表或 ()、save(名稱, 值)、load(名稱, 預設值)、values() 面板上填的內容、is_auto()、encode_url(文字)
元件：heading(文字)、label(文字)、line()、progress(0到1[, 文字])、input(代號, 文字[, 初始值])、number(代號, 文字, 初始值[, 最小, 最大]) 填整數得到整數、填小數得到小數，要整數用 .to_int()、checkbox(代號, 文字[, 初始值])、choice(代號, 文字, [選項][, 初始值])、folder_input(代號, 文字)、button(文字, "函式"[, 值])、primary_button(文字, "函式"[, 值])、list_box([文字或 #{label, value}][, "函式"])、table([欄名], [[格]][, "函式"])、row([元件])
圖片：image_from(內容)、resize(圖, 寬, 高)、crop(圖, 左, 上, 寬, 高)、rotate(圖, 90的倍數)、to_png(圖)、to_jpeg(圖, 品質)、data(文字)；圖片有 .width .height，內容有 .size .text() .slice(起點, 個數)
read：list(資料夾) 完整路徑陣列、read_text(p)、size(p)、modified(p) 如 2026-12-26 19:38、is_dir(p)、exists(p)、read_bytes(p)、image_open(p)
write：rename(p, 新名稱)、copy_to(p, 資料夾)、move_to(p, 資料夾)、new_folder(p)、write_text(p, 內容)、write_bytes(p, 內容) 都不能覆蓋
overwrite：overwrite_text(p, 內容)、overwrite_bytes(p, 內容) 檔案要已經存在
network：http_get(網址[, #{標頭}])、http_post(網址, 內容, #{標頭}) 回傳 #{ok, status, type, body}，文字用 body.text()；404 這類失敗時 ok 是 false，要自己處理；連不上時腳本會停止
ui：show_panel(標題, [元件])、show_window(標題, [元件])、close_panel()、close_window()
theme：set_look(項目, 值)、reset_look()；項目有 mode、scheme、color.accent 等
clipboard：copy_text(內容)
delete：recycle(p)
web：open_url(網址)
run：open(p)、run(程式, [參數])

規則：
- 不要用清單以外的功能，也不能用 eval、curry、import 和 sleep。
- 只能碰目前資料夾和選取的項目，路徑不能有 ..，每一層的名稱結尾不能是點或空白。
- 更動只是排進清單，腳本結束後才執行，所以之後的 exists 看不到變化。
- 反引號字串裡的 \n 不會換行，要用 "\n"。
- fn 看不到外面的變數，要用參數傳。
- replace 會直接修改變數，沒有回傳值。
- 按鈕、面板和自動執行只呼叫指定的函式（最多一個參數），不會從頭執行，也看不到函式外的變數；要保留的東西用 save 和 load。
- 自動執行呼叫 on_start、on_open_folder、on_files_added(檔案陣列)、on_selection、on_timer，裡面不能用 ask。
- 有用 @button 或 @on 時，最外層也要做一次事，不然按「執行」沒有作用。
- API 的網域常和網站首頁不同，用 API 文件上的網址，不要自己猜。
- 只宣告真的用到的權限，網址和程式名稱盡量寫成固定文字。
- 沒有事情可做時，用 message 告訴使用者原因。
- 15 秒內要跑完，最多 10,000 個動作；訊息加起來約 20 萬字。
```
