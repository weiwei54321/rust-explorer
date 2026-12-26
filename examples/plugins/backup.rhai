// @name 備份到資料夾
// @name:zh-CN 备份到文件夹
// @name:en Back up to a folder
// @name:ja フォルダーにバックアップ
// @name:ko 폴더에 백업
// @version 1.0
// @author RustExplorer
// @about 把選取的項目複製到你選的資料夾，放在以今天日期命名的子資料夾裡。已經備份過的會略過，不會覆蓋
// @about:zh-CN 把所选项目复制到你选的文件夹，放在以今天日期命名的子文件夹里。已经备份过的会跳过，不会覆盖
// @about:en Copies the selected items into a dated subfolder of the folder you choose. Items already backed up today are skipped, never replaced
// @about:ja 選択した項目を、選んだフォルダーの中の今日の日付のサブフォルダーにコピーします。バックアップ済みのものは上書きせずに飛ばします
// @about:ko 선택한 항목을 고른 폴더 안의 오늘 날짜 하위 폴더에 복사합니다. 이미 백업한 항목은 덮어쓰지 않고 건너뜁니다
// @permission read write
// @when files

let a = ask("備份到哪裡？", [folder_input("to", "資料夾", load("to", ""))]);
if a != () {
    if a.to == "" {
        message("沒有選資料夾，什麼都沒有做。");
    } else {
        save("to", a.to);
        backup(a.to);
    }
}

fn backup(to) {
    let dir = join(to, "備份 " + today());
    let files = selected();
    let left = files.filter(|p| !exists(join(dir, name(p))));
    if left.len() == 0 {
        message("選取的項目今天都已經備份過了。");
        return;
    }
    if !exists(dir) { new_folder(dir); }
    for p in left {
        copy_to(p, dir);
    }
    let text = `備份了 ${left.len()} 個項目到「${dir}」。`;
    if left.len() < files.len() {
        text += "\n" + `略過 ${files.len() - left.len()} 個今天已經備份過的。`;
    }
    message(text);
}
