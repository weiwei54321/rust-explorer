// @name 檔名加上日期
// @name:zh-CN 为文件名加上日期
// @name:en Add date to names
// @name:ja 名前に日付を追加
// @name:ko 이름에 날짜 추가
// @version 1.0
// @author RustExplorer
// @about 在選取項目的檔名前面加上今天的日期，例如「2026-12-26 報告.docx」。已經加過的會略過。
// @about:zh-CN 在所选项目的文件名前面加上今天的日期，例如“2026-12-26 报告.docx”。已经加过的会跳过。
// @about:en Puts today's date in front of the selected names, for example "2026-12-26 Report.docx". Names that already have it are skipped.
// @about:ja 選択した項目の名前の先頭に今日の日付を付けます。例：「2026-12-26 報告書.docx」。すでに付いているものはそのままにします。
// @about:ko 선택한 항목의 이름 앞에 오늘 날짜를 붙입니다. 예: "2026-12-26 보고서.docx". 이미 붙어 있으면 건너뜁니다.
// @permission write
// @when files

let prefix = today() + " ";
let n = 0;
for p in selected() {
    if !name(p).starts_with(prefix) {
        rename(p, prefix + name(p));
        n += 1;
    }
}
if n == 0 {
    message(if language() == "en" { "Nothing to rename." } else { "選取的項目都已經有今天的日期了。" });
}
