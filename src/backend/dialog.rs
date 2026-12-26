//! 系統的「開啟檔案」「另存新檔」對話框。會等使用者選完才返回，所以在背景執行緒呼叫。

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use super::ops::sta;

/// 要使用者選什麼
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Background,
    Video,
    Font,
    Theme,
    SaveTheme,
    Plugin,
    StartFolder,
    /// 插件要使用者選的資料夾
    AddonFolder,
}

impl Pick {
    fn title(self) -> &'static str {
        match self {
            Pick::Background => tr!("選擇背景圖片"),
            Pick::Video => tr!("選擇背景影片"),
            Pick::Font => tr!("選擇字型檔"),
            Pick::Theme => tr!("匯入主題"),
            Pick::SaveTheme => tr!("匯出主題"),
            Pick::Plugin => tr!("選擇插件檔"),
            Pick::StartFolder => tr!("選擇起始資料夾"),
            Pick::AddonFolder => tr!("選擇資料夾"),
        }
    }
    fn filter(self) -> Option<(&'static str, PCWSTR)> {
        Some(match self {
            Pick::Background => (tr!("圖片"), w!("*.jpg;*.jpeg;*.png;*.bmp;*.gif;*.webp;*.tif;*.tiff;*.heic;*.avif")),
            Pick::Video => (tr!("影片"), w!("*.mp4;*.m4v;*.mov;*.webm;*.mkv;*.avi;*.wmv")),
            Pick::Font => (tr!("字型"), w!("*.ttf;*.otf;*.ttc")),
            Pick::Theme | Pick::SaveTheme => (tr!("主題檔"), w!("*.retheme")),
            Pick::Plugin => (tr!("插件檔"), w!("*.rhai")),
            Pick::StartFolder | Pick::AddonFolder => return None,
        })
    }
}

/// None = 使用者取消了，或系統打不開對話框。
pub fn ask(hwnd: isize, what: Pick) -> Option<PathBuf> {
    sta(|| unsafe { show(hwnd, what) }.ok())
}

unsafe fn show(hwnd: isize, what: Pick) -> Result<PathBuf> {
    unsafe {
        let d: IFileDialog = if what == Pick::SaveTheme {
            CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?.cast()?
        } else {
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?.cast()?
        };
        d.SetTitle(&HSTRING::from(what.title()))?;
        let mut o = d.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
        if let Some((name, spec)) = what.filter() {
            let name = HSTRING::from(name);
            d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: spec }])?;
        } else {
            o |= FOS_PICKFOLDERS;
        }
        if what == Pick::SaveTheme {
            d.SetDefaultExtension(w!("retheme"))?;
            d.SetFileName(w!("RustExplorer.retheme"))?;
        }
        d.SetOptions(o)?;
        d.Show((hwnd != 0).then_some(HWND(hwnd as _)))?;
        let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let p = PathBuf::from(name.to_string().unwrap_or_default());
        CoTaskMemFree(Some(name.0 as _));
        Ok(p)
    }
}
