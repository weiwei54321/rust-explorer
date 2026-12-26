// @name 上網搜尋檔名
// @name:zh-CN 上网搜索文件名
// @name:en Search the web for the name
// @name:ja ファイル名を Web で検索
// @name:ko 파일 이름을 웹에서 검색
// @version 1.0
// @author RustExplorer
// @about 用瀏覽器在 Google 搜尋選取項目的名稱，不含副檔名。檔名會送到 Google
// @about:zh-CN 用浏览器在 Google 搜索所选项目的名称，不含扩展名。文件名会发送到 Google
// @about:en Opens the browser and searches Google for the names of the selected items, without extensions. The names are sent to Google
// @about:ja 選択した項目の名前（拡張子なし）をブラウザーを開いて Google で検索します。名前は Google に送信されます
// @about:ko 브라우저를 열어 선택한 항목의 이름(확장자 제외)을 Google에서 검색합니다. 이름은 Google로 전송됩니다
// @permission web ui
// @button menu pictures 只搜尋圖片
// @when files

search("");

fn pictures() {
    search("&tbm=isch");
}

fn search(more) {
    let files = selected();
    if files.len() > 5 {
        message("一次最多搜尋 5 個，請少選一些。");
        return;
    }
    for p in files {
        // 底線和連字號換成空白，比較容易找到
        let words = stem(p);
        words.replace("_", " ");
        words.replace("-", " ");
        open_url("https://www.google.com/search?q=" + encode_url(words) + more);
    }
}
