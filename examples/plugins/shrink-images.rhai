// @name 縮小圖片
// @name:zh-CN 缩小图片
// @name:en Shrink pictures
// @name:ja 画像を縮小
// @name:ko 그림 줄이기
// @version 1.0
// @author RustExplorer
// @about 把選取的圖片縮到寬度 1600 以內，另存成 JPEG，原本的檔案不會改變
// @about:zh-CN 把所选图片缩到宽度 1600 以内，另存为 JPEG，原来的文件不会改变
// @about:en Saves JPEG copies of the selected pictures, at most 1600 pixels wide; the originals are not changed
// @about:ja 選択した画像を幅 1600 以内に縮小し、JPEG として別に保存します。元のファイルは変わりません
// @about:ko 선택한 그림을 너비 1600 이하로 줄여 JPEG로 따로 저장합니다. 원본은 바뀌지 않습니다
// @permission read write
// @when files

let n = 0;
for p in selected() {
    if !["jpg", "jpeg", "png", "bmp"].contains(ext(p).to_lower()) { continue; }
    let to = join(parent(p), stem(p) + " 縮小.jpg");
    if exists(to) { continue; }
    let img = image_open(p);
    if img.width > 1600 {
        img = resize(img, 1600, max(1, img.height * 1600 / img.width));
    }
    write_bytes(to, to_jpeg(img, 85));
    n += 1;
}
if n == 0 { message("沒有要處理的圖片。"); }
