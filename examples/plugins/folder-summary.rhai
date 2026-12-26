// @name 資料夾摘要
// @name:zh-CN 文件夹摘要
// @name:en Folder summary
// @name:ja フォルダーの概要
// @name:ko 폴더 요약
// @version 1.0
// @author RustExplorer
// @about 在旁邊的面板列出目前資料夾最大的檔案，按一下檔名可以複製路徑
// @about:zh-CN 在旁边的面板列出当前文件夹最大的文件，点一下文件名可以复制路径
// @about:en Lists the largest files of the current folder in a side panel; click a name to copy its path
// @about:ja 現在のフォルダーで大きいファイルを横のパネルに表示します。名前をクリックするとパスをコピーします
// @about:ko 현재 폴더에서 가장 큰 파일을 옆 패널에 보여 줍니다. 이름을 누르면 경로를 복사합니다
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
