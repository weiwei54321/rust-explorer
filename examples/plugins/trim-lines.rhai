// @name 清除行尾空白
// @name:zh-CN 清除行尾空白
// @name:en Trim line ends
// @name:ja 行末の空白を削除
// @name:ko 줄 끝 공백 지우기
// @version 1.0
// @author RustExplorer
// @about 刪掉選取的文字檔每一行後面多餘的空白，直接取代原本的檔案
// @about:zh-CN 删掉所选文本文件每一行后面多余的空白，直接取代原来的文件
// @about:en Removes extra spaces at the end of every line and replaces the selected text files
// @about:ja 選択したテキストファイルの各行の末尾にある余分な空白を消し、元のファイルを置き換えます
// @about:ko 선택한 텍스트 파일에서 줄 끝의 남는 공백을 지우고 원래 파일을 바꿉니다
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
