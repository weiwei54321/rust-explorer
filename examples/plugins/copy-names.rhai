// @name 複製檔名清單
// @name:zh-CN 复制文件名列表
// @name:en Copy a list of names
// @name:ja 名前の一覧をコピー
// @name:ko 이름 목록 복사
// @version 1.0
// @author RustExplorer
// @about 把選取項目的檔名放進剪貼簿，一行一個，不含資料夾路徑。
// @about:zh-CN 把所选项目的文件名放进剪贴板，一行一个，不含文件夹路径。
// @about:en Puts the names of the selected items on the clipboard, one per line, without their folders.
// @about:ja 選択した項目の名前を 1 行に 1 つずつクリップボードにコピーします。フォルダーのパスは含みません。
// @about:ko 선택한 항목의 이름을 한 줄에 하나씩 클립보드에 넣습니다. 폴더 경로는 포함하지 않습니다.
// @permission clipboard
// @when files

let text = "";
for p in selected() {
    if text != "" { text += "\r\n"; }
    text += name(p);
}
copy_text(text);
