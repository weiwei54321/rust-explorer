# 自己寫插件

一個插件就是一個 `.rhai` 文字檔，用 [Rhai](https://rhai.rs/book/) 腳本語言寫成，不必安裝任何開發工具。
插件可以處理選取的檔案、加按鈕和面板、詢問使用者、自動執行、連網、編輯圖片、改變外觀。
會更動檔案的事不會馬上發生，會先列出來讓使用者確認。

- [五分鐘做出第一個插件](#五分鐘做出第一個插件)
- [檔頭](#檔頭)
- [權限與警告](#權限與警告)
- [函式](#函式)
- [完整例子](#完整例子)
- [Rhai 語法速記](#rhai-語法速記)
- [錯誤訊息與解法](#錯誤訊息與解法)
- [限制](#限制)
- [安全模型](#安全模型)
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

## 檔頭

檔案最前面的 `//` 註解是檔頭。遇到第一行程式碼就結束，寫在後面的不算。

| 欄位 | 必填 | 說明 |
| --- | --- | --- |
| `@name` | 是 | 名稱，最多 40 字 |
| `@about` | 是 | 用途，最多 400 字。使用者會拿它和實際行為比對，請寫清楚 |
| `@permission` | 用到才寫 | 需要的權限，用空白或逗號分開 |
| `@when` | 否 | 什麼時候可以用，見下表 |
| `@hotkey` | 否 | 建議的快速鍵，例如 `Ctrl+Alt+Q`。要不要用由使用者決定 |
| `@button` | 否 | 加一個按鈕，見[按鈕、面板與視窗](#按鈕面板與視窗)。最多 10 個 |
| `@on` | 否 | 自動執行的時機，見[自動執行](#自動執行) |
| `@host` | 連網時 | 會連到的網域，用空白分開，最多 20 個 |
| `@version` | 否 | 版本，最多 20 字 |
| `@author` | 否 | 作者，最多 40 字 |

| `@when` | 可以執行的時候 |
| --- | --- |
| `files` | 有選取項目 |
| `folder` | 在一般資料夾裡，選不選都可以 |
| `any` | 上面任一種。沒寫 `@when` 就是這個 |

ZIP 裡面的項目不能交給插件。

`@name` 和 `@about` 可以加上其他語言，例如 `@name:en`、`@about:ja`。代號有 `zh-TW`、`zh-CN`、`en`、`ja`、`ko`。沒加語言的那一行一定要有。

## 權限與警告

用到需要權限的函式，就要在 `@permission` 寫上對應的權限，不然不能新增。

| 權限 | 可以做什麼 | 使用者會看到什麼 |
| --- | --- | --- |
| 不必寫 | 處理文字、顯示訊息 | 低風險 |
| `read` | 看檔名、大小、日期和文字內容 | 低風險 |
| `clipboard` | 取代剪貼簿的文字 | 低風險 |
| `write` | 改名、複製、移動、新增資料夾和文字檔 | 中風險。執行前會確認，使用者可以選擇以後不再問 |
| `delete` | 丟到資源回收筒 | 中風險。每次都會確認 |
| `web` | 用瀏覽器開啟網址 | 中風險。每次都會列出完整網址 |
| `run` | 開啟檔案、執行程式 | 高風險。每次都會列出程式和參數 |
| `overwrite` | 用新內容取代現有的檔案 | 中風險。每次都會確認，並標明哪些檔案會被取代。舊檔先放進資源回收筒 |
| `network` | 連到 `@host` 寫的網站 | 中風險。啟用時會列出網域 |
| `ui` | 加按鈕、開面板和小視窗 | 低風險。畫面上會標明是哪個插件 |
| `theme` | 暫時改變外觀 | 低風險。隨時可以還原，不會動到使用者自己的設定 |
| `auto` | 不必按就自動執行 | 中風險。啟用時要另外勾選同意 |

出現下面的情形也會標成高風險，使用者要先勾選「我看過上面的內容，也信任這個插件的來源」才能繼續：

- 宣告了權限，程式碼裡卻看不出在哪裡用到，因為可能是藏起來了
- 同時用到 `read` 和 `web`，因為檔案內容可能藏在網址裡送出去
- 同時用到 `read` 和 `network`。啟用時要另外勾選同意，之後每次執行前也會再問，除非使用者選擇不再問
- 同時用到 `auto` 和 `network`、`run`、`delete`、`overwrite` 其中之一
- `open_url`、`http_get`、`http_post` 的網址或 `run` 的程式不是固定的文字，檢查時看不出來
- 用 `Fn(變數)` 決定要呼叫哪個函式
- 文字裡提到常放密碼或系統檔案的位置，例如 `.ssh`、`AppData`、`System32`
- 用了 `run`，又提到 `powershell`、`cmd` 這類能執行任意指令的程式
- 有 200 個位元組以上、中間沒有空白的長字串

另外，產生 `.bat`、`.exe`、`.lnk` 這類雙擊就會執行的檔案（改名、新增、複製或移動都算），或把東西放進「啟動」資料夾（連同會和它合併的資料夾），不論使用者怎麼設定都會先確認。

## 函式

路徑都是文字，可以寫完整路徑，也可以寫相對於目前資料夾的名稱，例如 `"a.txt"`。

### 不需要權限

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `selected()` | 陣列 | 選取項目的完整路徑 | `selected().len()` |
| `folder()` | 文字 | 目前的資料夾；在沒有資料夾的地方是空字串 | `folder()` |
| `name(路徑)` | 文字 | 檔名，含副檔名 | `name("sub/a.txt")` |
| `stem(路徑)` | 文字 | 檔名，不含副檔名 | `stem("a.txt")` |
| `ext(路徑)` | 文字 | 副檔名，不含句點；沒有時是空字串 | `ext("a.txt")` |
| `parent(路徑)` | 文字 | 上一層資料夾 | `parent("sub/a.txt")` |
| `join(資料夾, 名稱)` | 文字 | 接成一個路徑 | `join(folder(), "a.txt")` |
| `today()` | 文字 | 今天的日期，例如 `2026-12-26` | `today()` |
| `language()` | 文字 | 介面語言的代號，例如 `zh-TW` | `language()` |
| `message(內容)` | 無 | 執行完後顯示。可以呼叫很多次，每次一行 | `message("完成")` |
| `ask(標題, 元件陣列)` | 對應表 | 跳出輸入框並等使用者填完；按取消時是 `()` | `ask("名稱？", [input("a", "名稱")])` |
| `save(名稱, 值)` | 無 | 記住一個值，下次執行還在；存 `()` 就是刪除 | `save("last", "abc")` |
| `load(名稱, 預設值)` | 任意 | 取出記住的值，沒有時是預設值 | `load("last", "")` |
| `values()` | 對應表 | 面板或小視窗上目前填的內容 | `values()` |
| `is_auto()` | 是否 | 這次是不是自動執行 | `is_auto()` |
| `encode_url(文字)` | 文字 | 編碼成可以放進網址的樣子 | `encode_url("a b")` |

### 元件

這些函式產生 `ask`、`show_panel`、`show_window` 要用的元件，不需要權限。方括號裡的參數可以省略。
「代號」是之後取值用的名稱；「函式」是按下後要呼叫的函式名稱，要寫成文字。

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `heading(文字)` | 元件 | 小標題 | `heading("設定")` |
| `label(文字)` | 元件 | 說明文字。直接寫 `"文字"` 也一樣 | `label("說明")` |
| `line()` | 元件 | 分隔線 | `line()` |
| `progress(比例[, 文字])` | 元件 | 進度條，比例是 0 到 1 | `progress(0.5, "一半")` |
| `input(代號, 文字[, 初始值])` | 元件 | 單行輸入框，值是文字 | `input("a", "名稱", "abc")` |
| `number(代號, 文字, 初始值[, 最小, 最大])` | 元件 | 數字。填整數就得到整數，填小數就得到小數；一定要整數時用 `.to_int()` | `number("n", "數量", 1, 0, 10)` |
| `checkbox(代號, 文字[, 初始值])` | 元件 | 勾選框，值是 `true` 或 `false` | `checkbox("c", "加上日期", true)` |
| `choice(代號, 文字, 選項陣列[, 初始值])` | 元件 | 下拉選單，值是選到的文字 | `choice("k", "種類", ["甲", "乙"])` |
| `folder_input(代號, 文字[, 初始值])` | 元件 | 讓使用者選資料夾，選好後插件就能使用它 | `folder_input("d", "放到")` |
| `button(文字, 函式[, 值])` | 元件 | 按鈕，按下時把值交給函式 | `button("更新", "refresh")` |
| `primary_button(文字, 函式[, 值])` | 元件 | 有強調色的按鈕 | `primary_button("套用", "apply")` |
| `list_box(項目陣列[, 函式])` | 元件 | 清單。項目是文字，或 `#{ label: "顯示", value: 值 }` | `list_box(["甲", "乙"], "pick")` |
| `table(欄名陣列, 列陣列[, 函式])` | 元件 | 表格。按下時交給函式的是第幾列，從 0 開始 | `table(["名稱"], [["甲"], ["乙"]])` |
| `row(元件陣列)` | 元件 | 排成一橫排 | `row([button("一", "a"), button("二", "b")])` |

圖片也可以直接當元件。`button`、`list_box`、`table` 的函式只能用在面板和小視窗。

### 圖片與檔案內容

讀取和寫入另外需要 `read`、`write` 或 `overwrite`，下面這些不需要。

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `image_from(內容)` | 圖片 | 把檔案內容或下載的內容變成圖片 | `image_from(read_bytes("photo.png"))` |
| `resize(圖片, 寬, 高)` | 圖片 | 改變尺寸，不會自動維持比例 | `resize(image_open("photo.png"), 1, 1)` |
| `crop(圖片, 左, 上, 寬, 高)` | 圖片 | 裁切 | `crop(image_open("photo.png"), 0, 0, 1, 1)` |
| `rotate(圖片, 角度)` | 圖片 | 順時針轉，只能是 90 的倍數 | `rotate(image_open("photo.png"), 90)` |
| `to_png(圖片)` | 內容 | 變成 PNG 檔的內容 | `to_png(image_open("photo.png"))` |
| `to_jpeg(圖片, 品質)` | 內容 | 變成 JPEG 檔的內容，品質是 1 到 100 | `to_jpeg(image_open("photo.png"), 85)` |
| `data(文字)` | 內容 | 把文字變成檔案內容 | `data("abc")` |

### `read`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `list(資料夾)` | 陣列 | 裡面項目的完整路徑，不含更下層的 | `list(folder())` |
| `read_text(檔案)` | 文字 | UTF-8 文字內容，最多 2 MB | `read_text("a.txt")` |
| `size(路徑)` | 整數 | 大小，單位是位元組 | `size("a.txt")` |
| `modified(路徑)` | 文字 | 修改時間，例如 `2026-12-26 19:38`，可以直接比先後 | `modified("a.txt")` |
| `is_dir(路徑)` | 是否 | 是不是資料夾 | `is_dir("sub")` |
| `exists(路徑)` | 是否 | 存不存在 | `exists("b.txt")` |
| `read_bytes(檔案)` | 內容 | 任何檔案的內容，最多 64 MB | `read_bytes("photo.png")` |
| `image_open(檔案)` | 圖片 | 開啟圖片 | `image_open("photo.png")` |

### `write`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `rename(路徑, 新名稱)` | 無 | 改名。只寫名稱，不能寫資料夾 | `rename("a.txt", "b.txt")` |
| `copy_to(路徑, 資料夾)` | 無 | 複製到資料夾裡 | `copy_to("a.txt", "sub")` |
| `move_to(路徑, 資料夾)` | 無 | 移動到資料夾裡 | `move_to("a.txt", "sub")` |
| `new_folder(路徑)` | 無 | 新增資料夾 | `new_folder("新的")` |
| `write_text(路徑, 內容)` | 無 | 新增文字檔；已經存在時會停止，不會覆蓋 | `write_text("b.txt", "內容")` |
| `write_bytes(路徑, 內容)` | 無 | 新增任何種類的檔案，一樣不會覆蓋 | `write_bytes("b.bin", data("abc"))` |

### `clipboard`、`delete`、`web`、`run`

| 函式 | 權限 | 說明 | 例子 |
| --- | --- | --- | --- |
| `copy_text(內容)` | `clipboard` | 放進剪貼簿 | `copy_text("文字")` |
| `recycle(路徑)` | `delete` | 丟到資源回收筒 | `recycle("a.txt")` |
| `open_url(網址)` | `web` | 用瀏覽器開啟，只接受 `http://` 和 `https://` | `open_url("https://example.com/")` |
| `open(路徑)` | `run` | 用預設程式開啟檔案 | `open("a.txt")` |
| `run(程式, 參數陣列)` | `run` | 執行程式，工作資料夾是目前的資料夾 | `run("notepad.exe", ["a.txt"])` |

### `overwrite`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `overwrite_text(路徑, 內容)` | 無 | 用文字取代現有的檔案；檔案不存在時會停止 | `overwrite_text("a.txt", "新內容")` |
| `overwrite_bytes(路徑, 內容)` | 無 | 用任何內容取代現有的檔案 | `overwrite_bytes("a.txt", data("abc"))` |

### `network`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `http_get(網址[, 標頭])` | 對應表 | 下載，只接受 `https://` | `http_get("https://example.com/")` |
| `http_post(網址, 內容, 標頭)` | 對應表 | 送出文字或檔案內容 | `http_post("https://example.com/", "{}", #{ "Content-Type": "application/json" })` |

回傳的對應表有 `ok`（狀態碼是不是 200 到 299）、`status`（狀態碼）、`type`（內容種類）、`body`（內容）。

### `ui`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `show_panel(標題, 元件陣列)` | 無 | 在檔案清單右邊開面板；已經開著就更新 | `show_panel("摘要", ["文字"])` |
| `show_window(標題, 元件陣列)` | 無 | 開可以移動的小視窗；已經開著就更新 | `show_window("設定", ["文字"])` |
| `close_panel()` | 無 | 關閉自己的面板 | `close_panel()` |
| `close_window()` | 無 | 關閉自己的小視窗 | `close_window()` |

### `theme`

| 函式 | 回傳 | 說明 | 例子 |
| --- | --- | --- | --- |
| `set_look(項目, 值)` | 無 | 改變一項外觀，項目見[改變外觀](#改變外觀) | `set_look("scheme", "nord")` |
| `reset_look()` | 無 | 還原這個插件改過的外觀 | `reset_look()` |

### 更動是最後才做的

`write`、`overwrite`、`clipboard`、`delete`、`web`、`run` 的函式只是把動作排進清單。腳本跑完、需要時經過使用者確認，才會開始做，所以：

- `rename` 之後再呼叫 `exists`，看到的還是改名之前的樣子。
- 腳本中途出錯，就什麼都不會做。
- 使用者按「取消」，訊息也不會顯示。

`save`、連網、面板和外觀則是呼叫當下就生效。

### 圖片與內容的欄位

圖片有 `.width` 和 `.height`。檔案內容和下載的 `body` 有這些：

```rhai
let d = data("abc") + data("def");  // 可以用 + 接起來
let bytes = d.size;                 // 位元組數
let t = d.text();                   // 當成 UTF-8 文字，最多 2 MB
let first = d.slice(0, 2);          // 從第 0 個開始取 2 個位元組
let n = first[0];                   // 0 到 255 的整數
```

## 完整例子

[`examples/plugins`](../examples/plugins) 裡還有可以直接新增的檔案。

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

### 快速鍵

`@hotkey` 只是建議。啟用時使用者可以決定要不要用，之後也能在詳細視窗改成別的。按下時等於按「執行」。

- 要有 `Ctrl` 或 `Alt`，或是 `F1` 到 `F12`。
- 程式和 Windows 已經用掉的不能用，例如 `Ctrl+C`；其他插件用掉的也不行。
- 正在打字或有視窗開著時沒有作用。

### 按鈕、面板與視窗

按鈕寫在檔頭：`// @button 位置 函式 文字`。位置有 `toolbar`（工具列）、`status`（狀態列）、`menu`（右鍵選單的「工具」）。
文字最多 30 字。按下時只呼叫那個函式，不會從頭執行整份腳本；空間不夠時，按鈕會收進選單。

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

| 項目 | 可以用的值 |
| --- | --- |
| `mode` | `auto`、`dark`、`light` |
| `scheme` | `black`、`midnight`、`nord`、`grape`、`forest`、`coffee`、`wine`、`solar`、`paper`、`sakura`、`mint`、`sky`，空字串是不使用 |
| `color.部位` | `#rrggbb`。部位有 `accent`、`text`、`content`、`sidebar`、`titlebar`、`navbar`、`status`、`menu`、`selected` |
| `back` | `none`、`gradient`、`image`、`video` |
| `from`、`to`、`angle` | 漸層的兩個顏色和角度（0 到 359） |
| `image`、`video` | 本機磁碟上的檔案路徑 |
| `fit` | `Cover`、`Contain`、`Stretch`、`Tile`、`Center` |
| `blur`、`cover` | 模糊和遮色的程度，0 到 100 |
| `whole` | `true` 是背景延伸到整個視窗 |

外觀的改變是暫時的，停用插件或關閉程式就會還原。開著設定或安全確認時，會先顯示使用者自己的外觀。

### 自動執行

用 `@on` 寫時機，再寫一個對應名稱的函式。可以寫好幾種，用空白分開。

| `@on` | 時機 | 呼叫的函式 |
| --- | --- | --- |
| `start` | 程式啟動時 | `on_start()` |
| `open_folder` | 開啟資料夾時 | `on_open_folder()` |
| `files_added` | 目前的資料夾出現新檔案時 | `on_files_added(檔案陣列)` |
| `selection` | 選取的項目改變時 | `on_selection()` |
| `timer:分鐘` | 每隔幾分鐘，1 到 1440 | `on_timer()` |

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

自動執行時不會打擾使用者：

- 想做的更動先放著，拼圖圖示上會出現數字，等使用者點開確認。使用者可以在詳細視窗開啟「自動執行時，可以復原的更動直接做」。
- 刪除、取代、開啟網址和執行程式，不論設定都要等確認。
- 不能用 `ask`，也不會跳出小視窗。使用者關掉的面板不會再自己打開。
- 插件自己產生的檔案不算新檔案，下載到一半的檔案也不算。
- 連續失敗 3 次，或一分鐘內自動更動超過 10 次，插件會被關閉。執行超過時間又停不下來的也是。

### 連網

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

- 只能用 `https`，連不到 IP 位址、這台電腦和區域網路。
- `*.example.com` 代表所有子網域，但不包含 `example.com` 本身。
- 不會帶瀏覽器的登入資訊，也不能設定 `Cookie`、`Host` 這類標頭。
- API 金鑰寫在腳本裡就等於公開，分享前要拿掉。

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

## 錯誤訊息與解法

新增時：

| 訊息 | 解法 |
| --- | --- |
| 檔頭沒有寫名稱／沒有說明用途 | 在第一行程式碼之前加上 `// @name` 和 `// @about` |
| 用到了「…」卻沒有在檔頭說明 | 把對應的權限加進 `@permission` |
| 要求了不認得的權限 | 檢查拼字，只能用上面表格裡的 |
| 第 N 行讀不懂 | 語法錯誤。常見原因是少了分號、括號，或用了不提供的 `eval`、`curry`，或把 `go` 這類保留字當成函式名稱 |
| 第 N 行的按鈕寫法不對 | 格式是 `// @button 位置 函式 文字`，三項都要有 |
| 找不到檔頭提到的函式 | `@button` 或 `@on` 要的函式沒有寫，或參數超過一個 |
| 要求了「…」，但程式碼裡看不出在哪裡用到 | 不會擋下，但會標成高風險。把多寫的權限刪掉 |
| 會連上網路，卻沒有寫明連到哪些網域 | 加上 `// @host 網域` |
| 第 N 行的網域不能使用 | 只寫網域，例如 `api.example.com`，不要寫路徑、連接埠或 IP 位址。開頭的 `https://` 可有可無 |
| 有會改變文字顯示順序的隱藏字元 | 通常是從網頁複製帶進來的，把那一行刪掉重打 |

執行時：

| 訊息 | 解法 |
| --- | --- |
| 不在目前資料夾或選取的項目裡，已經擋下 | 插件只能碰這兩個範圍，先到那個資料夾再執行 |
| 不能使用…這樣的路徑 | 路徑裡不能有 `..`、多餘的冒號或 `CON`、`NUL` 這類保留名稱，每一層的名稱結尾也不能是點或空白 |
| 不能更動… | 那是系統資料夾，或目前所在的資料夾本身 |
| 已經存在，這個動作不會覆蓋檔案 | 先用 `exists` 檢查或換一個名稱；真的要取代請在 `@permission` 加上 `overwrite`，改用 `overwrite_text` 或 `overwrite_bytes` |
| 不是現有的檔案，不能取代 | `overwrite_text` 只能用在已經有的檔案，新檔案用 `write_text` |
| 不在允許連線的網站裡，已經擋下 | 把網域加進 `@host`。網站轉址到別的網域時，那個網域也要寫 |
| 指向你的電腦或區域網路，已經擋下 | 插件只能連到公開的網站 |
| 自動執行時不能跳出輸入框 | 用 `is_auto()` 檢查，或改用 `load` 取出之前的設定 |
| 看不懂的元件 | `ask` 或 `show_panel` 的陣列裡有不是元件的東西 |
| 不能當檔名 | 新名稱是空白、有檔名不能用的符號，或是 `CON` 這類保留名稱 |
| 插件不能暫停 | 不提供 `sleep`。要定時做事請用 `// @on timer:分鐘` |
| 同時處理的圖片和檔案太大，已經停止 | 一次少處理幾個檔案 |
| 執行太久（或用太多記憶體），已經停止 | 檢查有沒有停不下來的迴圈，或減少一次處理的檔案 |
| 程式參數太長、連網的標頭太長 | 減少 `run` 的參數，或 `http_get`、`http_post` 的標頭 |
| 已經自動關閉：它執行太久，而且停不下來 | 時間到了還有一個動作做不完。檢查是不是一次處理了太大的資料，改好後再打開；仍打不開時先重新啟動程式 |
| 這個插件不能用在這裡 | 不符合 `@when`，先選取檔案或到一般資料夾 |
| `Function not found` | 函式名稱拼錯，或參數的數量、類型不對 |
| `Variable not found` | 變數沒有先用 `let` 宣告，或在 `fn` 裡用了外面的變數 |

## 限制

| 項目 | 上限 |
| --- | --- |
| 插件檔大小 | 256 KB |
| 執行時間 | 15 秒，不含等使用者填輸入框的時間。超過 10 秒還停不下來的會自動關閉 |
| 運算次數 | 5,000 萬次，陣列功能裡呼叫的函式也算 |
| 排進清單的動作 | 10,000 個 |
| 一次開啟的網址、檔案和程式 | 20 個 |
| `list` 一個資料夾 | 20,000 項 |
| `read_text` 一個檔案 | 2 MB |
| 一段文字 | 4 MB，用 `replace` 或轉成文字產生的也一樣 |
| `message` 顯示的內容 | 1,000 則，加起來約 20 萬字；超過會截斷並標明 |
| 一個陣列／對應表 | 100,000 項／20,000 項 |
| 函式呼叫的層數 | 48 層 |
| 一次執行用 `ask` 問幾次 | 20 次 |
| 一次執行更新面板、視窗和外觀 | 加起來 100 次 |
| 檔名 | 255 個字元 |
| 一個畫面的元件／清單的項目 | 400 個／5,000 項 |
| 記住的設定 | 256 KB |
| 一次執行連網 | 100 次，每次回應 10 MB |
| `read_bytes` 一個檔案 | 64 MB |
| 圖片 | 每邊 16,000 像素，總共 5,000 萬像素 |
| 要寫入的內容加起來 | 256 MB |
| 一次執行裡的圖片、檔案內容和顯示過的畫面加起來 | 512 MB |
| 一次執行的變數加起來 | 256 MB，圖片、檔案內容和要寫入的內容另外算 |
| `run` 的參數加起來 | 4 MB |
| 連網的標頭加起來 | 256 KB |
| 同一個插件兩次自動執行 | 至少隔 2 秒 |

這些事做不到：執行期間背景常駐、修改內建的按鈕和選單、自己決定元件的位置和顏色、使用其他 `.rhai` 檔或函式庫、連到區域網路。

## 安全模型

插件要通過三道關卡：

1. **新增前的檢查。** 不執行，只分析程式碼，列出用到的函式和行號，並和檔頭宣告的權限比對。宣告了卻找不到用在哪裡的權限，也會列出來並標成紅色。
2. **執行時的限制。** 每次呼叫都再檢查一次權限、路徑和網域，躲過第一關的呼叫會在這裡被擋下。連結會先解開，不能藉此跑到外面。程式自己的設定和插件資料夾也不能碰。
3. **執行前的確認。** 列出要做的每一件事，並標明會取代、刪除或產生可執行檔的項目。要寫入和複製的文字可以展開來看，程式的參數一行一個，看不見的字元和連續的空白會用代號標出來。

檔案的更動會先做，全部成功後才複製文字、開啟網址、檔案和程式；檔案沒有全部處理完，後面這些就不做。

另外，每次執行前都會比對檔案內容和你同意時是不是一樣。執行插件時如果整個程式意外結束，下次啟動會先停用那個插件。

**擋不住的事：**

- **已經啟動的程式。** `run` 和 `open` 之後的事完全不受限制，和你自己執行它一樣。
- **不是文字的內容。** 圖片這類內容在確認視窗裡只看得到大小。
- **你按了同意的事。** 確認視窗會列出每個動作，但看不出作者的用意。
- **網址裡的內容。** `read` 加 `web` 可以把檔案內容放進網址。視窗會顯示完整網址，要靠你看出來。
- **連網送出的內容。** 只有 `network` 時，資料夾路徑、選取的檔名和你填的內容都可能被送出去；加上 `read` 就包括檔案內容。程式只能限制送到哪些網域。
- **騙人的輸入框。** 視窗會標明是哪個插件在問，但問什麼由插件決定。不要輸入密碼。
- **騙人的說明。** `@name`、`@author`、`@about` 都是作者自己寫的，沒有人查證。
- **資料夾裡的所有內容。** 插件看得到目前資料夾的每一層。在磁碟最上層執行，就等於幾乎整顆磁碟。

只使用你信任的來源提供的插件，看不懂就不要啟用。

## 給 AI 的規格

把下面這段連同你的需求一起貼給 AI：

```text
請寫一個 RustExplorer 檔案總管的插件，只輸出一個 .rhai 檔的完整內容，語言是 Rhai。

檔頭放在最前面，每行一個 // 註解：
// @name 名稱（必填，40 字內）
// @about 用途（必填，如實說明會做什麼，400 字內）
// @permission 用到的權限，空白分隔（沒用到就不要寫）
// @when files（有選取項目）、folder（在資料夾裡）或 any
// @hotkey Ctrl+Alt+Q（建議的快速鍵，可省略）
// @button toolbar|status|menu 函式名 按鈕文字（要 ui 權限）
// @on start open_folder files_added selection timer:分鐘（要 auto 權限）
// @host api.example.com（連網時必填，只寫網域）

可以用的函式只有這些，加上 Rhai 內建的文字、陣列、對應表、數學和 parse_json 功能。方括號是可省略的參數：
不需權限：selected() 陣列、folder()、name(p)、stem(p)、ext(p) 不含句點、parent(p)、join(a, b)、today() 如 2026-12-26、language()、message(內容)、ask(標題, [元件]) 回傳對應表或 ()、save(名稱, 值)、load(名稱, 預設值)、values() 面板上填的內容、is_auto()、encode_url(文字)
元件：heading(文字)、label(文字)、line()、progress(0到1[, 文字])、input(代號, 文字[, 初始值])、number(代號, 文字, 初始值[, 最小, 最大]) 填整數得到整數、填小數得到小數，要整數用 .to_int()、checkbox(代號, 文字[, 初始值])、choice(代號, 文字, [選項][, 初始值])、folder_input(代號, 文字)、button(文字, "函式"[, 值])、primary_button(文字, "函式"[, 值])、list_box([文字或 #{label, value}][, "函式"])、table([欄名], [[格]][, "函式"])、row([元件])
圖片：image_from(內容)、resize(圖, 寬, 高)、crop(圖, 左, 上, 寬, 高)、rotate(圖, 90的倍數)、to_png(圖)、to_jpeg(圖, 品質)、data(文字)；圖片有 .width .height，內容有 .size .text() .slice(起點, 個數)
read：list(資料夾) 完整路徑陣列、read_text(p)、size(p)、modified(p) 如 2026-12-26 19:38、is_dir(p)、exists(p)、read_bytes(p)、image_open(p)
write：rename(p, 新名稱)、copy_to(p, 資料夾)、move_to(p, 資料夾)、new_folder(p)、write_text(p, 內容)、write_bytes(p, 內容) 都不能覆蓋
overwrite：overwrite_text(p, 內容)、overwrite_bytes(p, 內容) 檔案要已經存在
network：http_get(網址[, #{標頭}])、http_post(網址, 內容, #{標頭}) 回傳 #{ok, status, type, body}，文字用 body.text()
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
- 只宣告真的用到的權限，網址和程式名稱盡量寫成固定文字。
- 沒有事情可做時，用 message 告訴使用者原因。
- 15 秒內要跑完，最多 10,000 個動作；訊息加起來約 20 萬字。
```
