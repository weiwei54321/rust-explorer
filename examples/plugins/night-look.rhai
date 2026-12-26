// @name 夜間配色
// @name:zh-CN 夜间配色
// @name:en Night colors
// @name:ja 夜の配色
// @name:ko 야간 색상
// @version 1.0
// @author RustExplorer
// @about 在狀態列加兩個按鈕，切換夜間配色和原本的外觀
// @about:zh-CN 在状态栏加两个按钮，切换夜间配色和原来的外观
// @about:en Adds two status bar buttons that switch between night colors and your own look
// @about:ja ステータスバーに二つのボタンを追加し、夜の配色と元の外観を切り替えます
// @about:ko 상태 표시줄에 단추 두 개를 추가해 야간 색상과 원래 모양을 바꿉니다
// @permission theme ui
// @button status night 夜間
// @button status day 原本

night();

fn night() {
    set_look("scheme", "midnight");
    set_look("color.accent", "#ffb454");
}

fn day() {
    reset_look();
}
