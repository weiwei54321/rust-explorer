// @name 批次編號
// @name:zh-CN 批量编号
// @name:en Number files
// @name:ja 連番を付ける
// @name:ko 번호 매기기
// @version 1.0
// @author RustExplorer
// @about 開一個小視窗設定名稱和起始號碼，再把選取的檔案依序編號
// @about:zh-CN 打开一个小窗口设置名称和起始号码，再把所选文件依次编号
// @about:en Opens a small window for a name and first number, then numbers the selected files in order
// @about:ja 名前と開始番号を決める小さなウィンドウを開き、選択したファイルに順番に番号を付けます
// @about:ko 이름과 시작 번호를 정하는 작은 창을 열고, 선택한 파일에 차례로 번호를 붙입니다
// @permission write ui
// @when files

show_window("批次編號", [
    input("base", "名稱", "照片"),
    number("start", "從幾號開始", 1, 0, 900),
    primary_button("套用到選取的檔案", "apply"),
]);

fn apply() {
    let v = values();
    let n = v.start.to_int();
    for p in selected() {
        let digits = "000" + n;
        let digits = digits.sub_string(digits.len() - 3);
        let end = if ext(p) == "" { "" } else { "." + ext(p) };
        rename(p, `${v.base} ${digits}${end}`);
        n += 1;
    }
}
