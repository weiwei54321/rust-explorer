// @name 文字檔統計
// @name:zh-CN 文本文件统计
// @name:en Text file statistics
// @name:ja テキストの統計
// @name:ko 텍스트 파일 통계
// @version 1.0
// @author RustExplorer
// @about 計算選取的文字檔有幾行、幾個字元，只會讀取，不會更動檔案。
// @about:zh-CN 统计所选文本文件有几行、几个字符，只会读取，不会更改文件。
// @about:en Counts the lines and characters in the selected text files. It only reads them.
// @about:ja 選択したテキスト ファイルの行数と文字数を数えます。読み取るだけで、変更はしません。
// @about:ko 선택한 텍스트 파일의 줄 수와 글자 수를 셉니다. 읽기만 하고 파일을 바꾸지 않습니다.
// @permission read
// @when files

let english = language() == "en";
let report = "";
for p in selected() {
    if is_dir(p) { continue; }
    let text = read_text(p);
    let lines = text.split("\n").len();
    // 最後一個換行後面沒有內容，不算一行
    if text == "" || text.ends_with("\n") { lines -= 1; }
    if report != "" { report += "\n"; }
    report += if english {
        `${name(p)}: ${lines} lines, ${text.len()} characters`
    } else {
        `${name(p)}：${lines} 行、${text.len()} 個字元`
    };
}
if report == "" {
    report = if english { "Select one or more text files first." } else { "請先選取文字檔。" };
}
message(report);
