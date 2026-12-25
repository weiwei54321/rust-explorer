# 檔案總管（Rust）

Windows 11 深色風格的檔案總管，以 egui 繪製介面，檔案操作、圖示與縮圖使用 Windows Shell。

## 執行

```powershell
cargo run --release
```

也可以直接開 `target\release\explorer.exe`，後面可接要開啟的資料夾路徑。

## 快速鍵

| 按鍵 | 功能 |
|---|---|
| Ctrl+T / Ctrl+W / Ctrl+Tab | 新增／關閉／切換分頁 |
| Ctrl+N | 新視窗 |
| Alt+← / → / ↑、Backspace | 上一頁／下一頁／上一層、上一頁 |
| Ctrl+L / Ctrl+F | 網址列／搜尋 |
| Ctrl+C / X / V、Ctrl+Z / Y | 複製／剪下／貼上、復原／重做 |
| F2 / Delete / Shift+Delete | 重新命名／資源回收筒／永久刪除 |
| Ctrl+Shift+N | 新增資料夾 |
| Ctrl+Shift+1～8 | 切換檢視 |
| Alt+P / Alt+Enter / F5 | 詳細資料窗格／內容／重新整理 |

## 結構

- `src/model.rs`：共用型別與所有 `Action`
- `src/app.rs`：狀態、快速鍵、執行 `Action`
- `src/backend/`：列目錄與搜尋、快速存取、圖示與縮圖、檔案操作
- `src/ui/`：介面，只讀狀態並送出 `Action`
- `src/dev.rs`：debug 版的自動化截圖工具（`--script`，用法見檔案開頭）

設定存在 `%APPDATA%\RustExplorer\`。

## 測試

```powershell
cargo test
```

標為 `ignored` 的測試會真的操作檔案或顯示系統視窗，並可能改變「最近使用」與快速存取的常用資料夾，需要時才手動執行。
