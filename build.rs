//! 把圖示與名稱嵌進執行檔（檔案總管、工作列與工作管理員都從這裡讀）。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico").set("FileDescription", "檔案總管").set("ProductName", "檔案總管");
    // 沒裝 Windows SDK 也要能編譯，只是沒有圖示
    if let Err(e) = res.compile() {
        println!("cargo:warning=沒有嵌入圖示：{e}");
    }
}
