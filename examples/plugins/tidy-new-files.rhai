// @name 自動整理新檔案
// @name:zh-CN 自动整理新文件
// @name:en Tidy new files
// @name:ja 新しいファイルを自動整理
// @name:ko 새 파일 자동 정리
// @version 1.0
// @author RustExplorer
// @about 資料夾出現新的圖片或 PDF 時，移到「圖片」或「文件」資料夾
// @about:zh-CN 文件夹出现新的图片或 PDF 时，移到“圖片”或“文件”文件夹
// @about:en Moves new pictures and PDFs in the current folder into the folders 圖片 and 文件
// @about:ja フォルダーに新しい画像や PDF が現れたら「圖片」「文件」フォルダーに移動します
// @about:ko 폴더에 새 그림이나 PDF가 생기면 "圖片" 또는 "文件" 폴더로 옮깁니다
// @permission read write auto
// @on files_added
// @when folder

tidy(list(folder()));

fn on_files_added(files) {
    tidy(files);
}

fn tidy(files) {
    let kinds = #{ jpg: "圖片", jpeg: "圖片", png: "圖片", pdf: "文件" };
    let made = [];
    for p in files {
        let kind = kinds[ext(p).to_lower()];
        if kind == () || is_dir(p) { continue; }
        let dir = join(parent(p), kind);
        if !made.contains(dir) {
            made.push(dir);
            if !exists(dir) { new_folder(dir); }
        }
        move_to(p, dir);
    }
}
