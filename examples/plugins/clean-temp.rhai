// @name 清理暫存檔
// @name:zh-CN 清理临时文件
// @name:en Clean up temporary files
// @name:ja 一時ファイルを片付ける
// @name:ko 임시 파일 정리
// @version 1.0
// @author RustExplorer
// @about 列出目前資料夾裡的 .tmp、.temp 和 .bak 檔，按下按鈕後丟到資源回收筒。不含子資料夾
// @about:zh-CN 列出当前文件夹里的 .tmp、.temp 和 .bak 文件，按下按钮后放入回收站。不含子文件夹
// @about:en Lists the .tmp, .temp and .bak files in the current folder and moves them to the Recycle Bin when you press the button. Subfolders are not included
// @about:ja 現在のフォルダーにある .tmp、.temp、.bak ファイルを一覧表示し、ボタンを押すとごみ箱に移動します。サブフォルダーは対象外です
// @about:ko 현재 폴더의 .tmp, .temp, .bak 파일을 보여 주고 단추를 누르면 휴지통으로 옮깁니다. 하위 폴더는 제외합니다
// @permission read delete ui
// @when folder

let files = list(folder()).filter(|p| ["tmp", "temp", "bak"].contains(ext(p).to_lower()) && !is_dir(p));
if files.len() == 0 {
    message("這個資料夾沒有暫存檔。");
} else {
    let total = 0;
    let rows = [];
    for p in files {
        total += size(p);
        rows.push([name(p), `${(size(p) + 1023) / 1024} KB`, modified(p)]);
    }
    show_window("清理暫存檔", [
        label(`找到 ${files.len()} 個檔案，共 ${(total + 1023) / 1024} KB`),
        table(["名稱", "大小", "修改時間"], rows),
        // 把清單交給按鈕，丟掉的就一定是上面列出來的這些
        row([primary_button("丟到資源回收筒", "clean", files), button("取消", "cancel")]),
    ]);
}

fn clean(files) {
    for p in files {
        // 開著視窗的時候可能已經被刪掉了
        if exists(p) { recycle(p); }
    }
    close_window();
}

fn cancel() {
    close_window();
}
