//! 網路磁碟機：連線與中斷連線都交給 Windows 自己的對話框，帳號密碼不會經過本程式。

use std::path::Path;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    CONNDLG_RO_PATH, CONNDLG_USE_MRU, CONNECTDLGSTRUCTW, DISC_UPDATE_PROFILE, DISCDLGSTRUCTW, NETRESOURCEW,
    RESOURCETYPE_DISK, WNetConnectionDialog1W, WNetDisconnectDialog, WNetDisconnectDialog1W, WNetGetConnectionW,
};
use windows::core::{HSTRING, PWSTR};

/// 對話框按了取消
const DIALOG_CANCELLED: u32 = u32::MAX;

/// Ok(false) = 使用者取消
fn outcome(r: WIN32_ERROR) -> Result<bool, String> {
    match r {
        NO_ERROR => Ok(true),
        ERROR_CANCELLED | WIN32_ERROR(DIALOG_CANCELLED) => Ok(false),
        e => Err(e.to_hresult().message()),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// 顯示「連線網路磁碟機」並等到關閉；`share` 是預先填好的共用資料夾。回傳新的磁碟機代號，None = 取消。
pub fn connect(hwnd: isize, share: Option<&Path>) -> Result<Option<char>, String> {
    let mut remote = share.map(|p| wide(p.to_string_lossy().trim_end_matches('\\')));
    let mut res = NETRESOURCEW { dwType: RESOURCETYPE_DISK, ..Default::default() };
    if let Some(r) = &mut remote {
        res.lpRemoteName = PWSTR(r.as_mut_ptr());
    }
    let mut dlg = CONNECTDLGSTRUCTW {
        cbStructure: size_of::<CONNECTDLGSTRUCTW>() as u32,
        hwndOwner: HWND(hwnd as _),
        lpConnRes: &mut res,
        dwFlags: if share.is_some() { CONNDLG_RO_PATH } else { CONNDLG_USE_MRU },
        dwDevNum: 0,
    };
    let r = super::ops::sta(|| unsafe { WNetConnectionDialog1W(&mut dlg) });
    outcome(r)
        .map(|ok| if ok { letter(dlg.dwDevNum) } else { None })
        .map_err(|m| format!("無法連線網路磁碟機：{m}"))
}

/// 1 = A:；沒有指定代號時不是 1 到 26
fn letter(dev: u32) -> Option<char> {
    (1..=26).contains(&dev).then(|| (b'A' + dev as u8 - 1) as char)
}

/// 中斷一個網路磁碟機，登入時也不再自動連線；None = 讓使用者從清單挑。有檔案還開著時 Windows 會先詢問。
pub fn disconnect(hwnd: isize, drive: Option<char>) -> Result<bool, String> {
    let owner = HWND(hwnd as _);
    let r = super::ops::sta(|| match drive {
        None => unsafe { WNetDisconnectDialog(Some(owner), RESOURCETYPE_DISK.0) },
        Some(c) => {
            let mut local = wide(&format!("{c}:"));
            let dlg = DISCDLGSTRUCTW {
                cbStructure: size_of::<DISCDLGSTRUCTW>() as u32,
                hwndOwner: owner,
                lpLocalName: PWSTR(local.as_mut_ptr()),
                lpRemoteName: PWSTR::null(),
                dwFlags: DISC_UPDATE_PROFILE,
            };
            unsafe { WNetDisconnectDialog1W(&dlg) }
        }
    });
    outcome(r).map_err(|m| format!("無法中斷網路磁碟機：{m}"))
}

/// 磁碟機連到哪個共用資料夾，寫法同檔案總管：「share (\\server)」
pub fn label(drive: char) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe { WNetGetConnectionW(&HSTRING::from(format!("{drive}:")), Some(PWSTR(buf.as_mut_ptr())), &mut len) };
    let end = buf.iter().position(|&c| c == 0)?;
    (r == NO_ERROR && end > 0).then(|| share_label(&String::from_utf16_lossy(&buf[..end])))
}

fn share_label(remote: &str) -> String {
    let s = remote.trim_end_matches('\\');
    match s.rsplit_once('\\') {
        Some((server, share)) if server.len() > 2 => format!("{share} ({server})"),
        _ => s.to_owned(),
    }
}

/// `\\server\share` 本身（不是更裡面的資料夾，也不是 `\\?\` 這類特殊路徑），才能連成磁碟機
pub fn is_share(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let Some(rest) = s.strip_prefix(r"\\") else { return false };
    let mut parts = rest.trim_end_matches('\\').split('\\');
    let host = parts.next().unwrap_or("").to_ascii_lowercase();
    !matches!(host.as_str(), "" | "?" | "." | "wsl.localhost" | "wsl$")
        && parts.next().is_some_and(|x| !x.is_empty())
        && parts.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_shares() {
        assert_eq!(share_label(r"\\nas\photo"), r"photo (\\nas)");
        assert_eq!(share_label(r"\\nas\photo\2026\"), r"2026 (\\nas\photo)");
        assert_eq!(share_label(r"\\nas"), r"\\nas");
        for (p, ok) in [
            (r"\\nas\photo", true),
            (r"\\nas\photo\", true),
            (r"\\nas\photo\a", false),
            (r"\\nas", false),
            (r"\\?\C:", false),
            (r"\\wsl$\Ubuntu", false),
            (r"C:\a", false),
        ] {
            assert_eq!(is_share(Path::new(p)), ok, "{p}");
        }
    }

    #[test]
    fn dialog_results() {
        assert_eq!((letter(0), letter(1), letter(26), letter(27)), (None, Some('A'), Some('Z'), None));
        assert_eq!(outcome(NO_ERROR), Ok(true));
        assert_eq!(outcome(WIN32_ERROR(DIALOG_CANCELLED)), Ok(false));
        assert!(outcome(WIN32_ERROR(1222)).is_err_and(|m| !m.is_empty()));
    }
}
