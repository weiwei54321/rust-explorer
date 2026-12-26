// @name 選取摘要
// @name:zh-CN 选择摘要
// @name:en Selection summary
// @name:ja 選択項目の概要
// @name:ko 선택 요약
// @version 1.0
// @author RustExplorer
// @about 選取的項目改變時，在旁邊的面板顯示數量、總大小和各種檔案佔的比例。不計算資料夾裡面的內容
// @about:zh-CN 所选项目改变时，在旁边的面板显示数量、总大小和各种文件所占的比例。不计算文件夹里面的内容
// @about:en Shows the number, total size and share of each file type in a side panel whenever the selection changes. The contents of folders are not counted
// @about:ja 選択が変わるたびに、数、合計サイズ、種類ごとの割合を横のパネルに表示します。フォルダーの中身は数えません
// @about:ko 선택이 바뀔 때마다 개수, 전체 크기, 파일 종류별 비율을 옆 패널에 보여 줍니다. 폴더 안의 내용은 세지 않습니다
// @permission read ui auto
// @button status update 選取摘要
// @on selection

update();

fn on_selection() {
    update();
}

fn update() {
    let folders = 0;
    let total = 0;
    let kinds = #{};
    for p in selected() {
        if is_dir(p) {
            folders += 1;
            continue;
        }
        let kind = if ext(p) == "" { "沒有副檔名" } else { ext(p).to_upper() };
        let bytes = size(p);
        total += bytes;
        kinds[kind] = bytes + if kind in kinds { kinds[kind] } else { 0 };
    }
    let items = [
        heading(`選取 ${selected().len()} 個項目`),
        label(`檔案 ${selected().len() - folders} 個，共 ${readable(total)}；資料夾 ${folders} 個`),
    ];
    if total > 0 {
        items.push(line());
        let names = kinds.keys();
        names.sort(|a, b| kinds[b] - kinds[a]);
        for (kind, i) in names {
            if i >= 8 {
                items.push(label(`還有 ${names.len() - 8} 種`));
                break;
            }
            items.push(progress(kinds[kind].to_float() / total, `${kind}　${readable(kinds[kind])}`));
        }
    }
    show_panel("選取摘要", items);
}

fn readable(n) {
    if n < 1048576 { return `${(n + 1023) / 1024} KB`; }
    let unit = if n < 1073741824 { 1048576 } else { 1073741824 };
    let tenths = n * 10 / unit;
    `${tenths / 10}.${tenths % 10} ` + if unit == 1048576 { "MB" } else { "GB" }
}
