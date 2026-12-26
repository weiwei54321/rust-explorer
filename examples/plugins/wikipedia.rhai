// @name 查維基百科
// @name:zh-CN 查维基百科
// @name:en Look up in Wikipedia
// @name:ja ウィキペディアで調べる
// @name:ko 위키백과 찾기
// @version 1.0
// @author RustExplorer
// @about 輸入一個詞，到中文維基百科查摘要並顯示
// @about:zh-CN 输入一个词，到中文维基百科查摘要并显示
// @about:en Type a word to see its summary from the Chinese Wikipedia
// @about:ja 言葉を入力すると、中国語版ウィキペディアの要約を表示します
// @about:ko 낱말을 입력하면 중국어 위키백과의 요약을 보여 줍니다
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
