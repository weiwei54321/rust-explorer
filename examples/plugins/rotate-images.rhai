// @name 旋轉圖片
// @name:zh-CN 旋转图片
// @name:en Rotate pictures
// @name:ja 画像を回転
// @name:ko 그림 회전
// @version 1.0
// @author RustExplorer
// @about 把選取的 JPEG 和 PNG 圖片轉向，可以另存一份，或取代原本的檔案。拍攝日期這類資訊不會保留
// @about:zh-CN 把所选的 JPEG 和 PNG 图片转向，可以另存一份，或取代原来的文件。拍摄日期这类信息不会保留
// @about:en Rotates the selected JPEG and PNG pictures, as copies or in place of the originals. Details such as the date taken are not kept
// @about:ja 選択した JPEG と PNG の画像を回転し、別に保存するか元のファイルを置き換えます。撮影日などの情報は残りません
// @about:ko 선택한 JPEG와 PNG 그림을 돌려 따로 저장하거나 원본을 바꿉니다. 찍은 날짜 같은 정보는 남지 않습니다
// @permission read write overwrite
// @when files

let a = ask("旋轉圖片", [
    choice("turn", "方向", ["向右 90 度", "向左 90 度", "180 度"], load("turn", "向右 90 度")),
    checkbox("replace", "取代原本的圖片（舊檔會放進資源回收筒）", false),
]);
if a != () {
    save("turn", a.turn);
    let angle = if a.turn == "向左 90 度" { 270 } else if a.turn == "180 度" { 180 } else { 90 };
    let done = 0;
    let skipped = 0;
    for p in selected() {
        let kind = ext(p).to_lower();
        let to = join(parent(p), stem(p) + " 旋轉." + ext(p));
        if !["jpg", "jpeg", "png"].contains(kind) || is_dir(p) || !a.replace && exists(to) {
            skipped += 1;
            continue;
        }
        let img = rotate(image_open(p), angle);
        let file = if kind == "png" { to_png(img) } else { to_jpeg(img, 95) };
        if a.replace { overwrite_bytes(p, file); } else { write_bytes(to, file); }
        done += 1;
    }
    if done == 0 {
        message("沒有要處理的圖片。只支援 JPEG 和 PNG，已經有同名的「旋轉」檔案時也會略過。");
    } else if skipped > 0 {
        message(`處理了 ${done} 張，略過 ${skipped} 個。`);
    }
}
