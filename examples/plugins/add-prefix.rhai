// @name 加上前綴
// @name:zh-CN 加上前缀
// @name:en Add prefix
// @name:ja 接頭辞を追加
// @name:ko 접두사 추가
// @version 1.0
// @author RustExplorer
// @about 詢問要加在檔名前面的文字，並記住上次輸入的內容
// @about:zh-CN 询问要加在文件名前面的文字，并记住上次输入的内容
// @about:en Asks for text to put in front of the names and remembers what you typed last time
// @about:ja 名前の先頭に付ける文字を尋ね、前回の入力を覚えておきます
// @about:ko 이름 앞에 붙일 글자를 묻고, 지난번에 입력한 내용을 기억합니다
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
