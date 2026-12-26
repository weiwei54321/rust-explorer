// @name 依類型分類
// @name:zh-CN 按类型分类
// @name:en Sort into folders by type
// @name:ja 種類ごとに整理
// @name:ko 유형별로 정리
// @version 1.0
// @author RustExplorer
// @about 把目前資料夾裡的檔案依副檔名移到各自的資料夾，例如 PDF、JPG。子資料夾和沒有副檔名的檔案不動。
// @about:zh-CN 把当前文件夹里的文件按扩展名移到各自的文件夹，例如 PDF、JPG。子文件夹和没有扩展名的文件不动。
// @about:en Moves the files in this folder into one folder per extension, such as PDF or JPG. Subfolders and files without an extension stay where they are.
// @about:ja このフォルダーのファイルを拡張子ごとのフォルダー（PDF、JPG など）に移動します。サブフォルダーと拡張子のないファイルは動かしません。
// @about:ko 현재 폴더의 파일을 PDF, JPG처럼 확장자별 폴더로 옮깁니다. 하위 폴더와 확장자가 없는 파일은 그대로 둡니다.
// @permission read write
// @when folder

let made = #{};
let n = 0;
for p in list(folder()) {
    let kind = ext(p).to_upper();
    if kind == "" || is_dir(p) { continue; }
    let dir = join(folder(), kind);
    if !(kind in made) {
        made[kind] = true;
        if !exists(dir) { new_folder(dir); }
    }
    move_to(p, dir);
    n += 1;
}
if n == 0 {
    message(if language() == "en" { "There are no files to sort." } else { "這個資料夾沒有可以分類的檔案。" });
}
