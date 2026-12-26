//! 登入 Windows 時自動啟動：目前使用者登錄裡 Run 底下的一個值。
//!
//! 開或關一律看登錄的實際內容。使用者也可以在工作管理員停用，那記在另一個機碼，兩邊都要看。

use std::io;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;

use super::takeover::{QUIET, Raw, Reg, reg_error, same};

const NAME: &str = "RustExplorer";

#[derive(Clone, PartialEq, Debug)]
pub enum Startup {
    Off,
    On,
    /// 指向這個程式，但在工作管理員被停用
    Blocked,
    /// 指向另一個位置的同一套程式
    Other(PathBuf),
}

fn command(exe: &str) -> String {
    format!("\"{exe}\" {QUIET}")
}

fn target(v: &Option<Raw>) -> Option<PathBuf> {
    let s = v.as_ref()?.text()?;
    let exe = s.strip_prefix('"')?.strip_suffix(QUIET)?.strip_suffix("\" ")?;
    (!exe.is_empty() && !exe.contains('"')).then(|| exe.into())
}

/// 第一個位元組是奇數代表停用；沒有這個值就是啟用
fn blocked(v: &Option<Raw>) -> bool {
    v.as_ref().and_then(|v| v.data.first()).is_some_and(|b| b & 1 == 1)
}

pub(super) fn state(reg: &Reg, exe: &Path) -> io::Result<Startup> {
    let Some(p) = target(&Reg::get(&reg.run, NAME)?) else { return Ok(Startup::Off) };
    let off = blocked(&Reg::get(&reg.approved, NAME)?);
    Ok(match (same(&p, exe), off) {
        (true, false) => Startup::On,
        (true, true) => Startup::Blocked,
        // 已經停用的不會執行，不必當成別處的
        (false, true) => Startup::Off,
        (false, false) => Startup::Other(p),
    })
}

/// 兩個值一起改；第二個沒寫成時把第一個放回去，開關才不會和實際不符
fn write(reg: &Reg, new: Option<Raw>) -> Result<(), String> {
    let old = Reg::get(&reg.run, NAME).map_err(reg_error)?;
    reg.put(&reg.run, NAME, new.as_ref()).map_err(reg_error)?;
    // 沒有停用記錄就是啟用
    reg.put(&reg.approved, NAME, None).map_err(|e| {
        let _ = reg.put(&reg.run, NAME, old.as_ref());
        reg_error(e)
    })
}

pub(super) fn turn_on(reg: &Reg, exe: &str) -> Result<(), String> {
    let c = command(exe);
    // Windows 會略過更長的
    if c.encode_utf16().count() > 260 {
        return Err(tr!("程式的路徑太長，Windows 無法自動啟動它。請先放到路徑較短的資料夾").into());
    }
    write(reg, Some(Raw::new(&c)))
}

/// 只移除自己的，或指向已經不在的程式的；別的位置那一份不歸我們管
pub(super) fn turn_off(reg: &Reg, exe: &Path) -> Result<(), String> {
    let now = Reg::get(&reg.run, NAME).map_err(reg_error)?;
    match target(&now) {
        Some(p) if same(&p, exe) || !p.exists() => write(reg, None),
        // 只剩停用記錄
        None if now.is_none() => write(reg, None),
        _ => Ok(()),
    }
}

/// 記下這個程式正在執行，回傳是不是第一個。系統會在程式結束時自動收回。
pub fn first() -> bool {
    unsafe {
        let made = CreateMutexW(None, false, windows::core::w!(r"Local\RustExplorer.Running"));
        made.is_err() || GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(test)]
mod tests {
    use super::super::takeover::Test;
    use super::*;

    const ME: &str = r"C:\Apps\檔案 總管\explorer.exe";

    fn get(t: &Test) -> (Option<String>, bool) {
        (Reg::get(&t.0.run, NAME).unwrap().and_then(|v| v.text()), Reg::get(&t.0.approved, NAME).unwrap().is_some())
    }

    fn block(t: &Test, first: u8) {
        let v = Raw { kind: 3, data: [first, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8].into() };
        t.0.put(&t.0.approved, NAME, Some(&v)).unwrap();
    }

    fn now(t: &Test) -> Startup {
        state(&t.0, Path::new(ME)).unwrap()
    }

    #[test]
    fn on_off_and_task_manager() {
        let t = Test::new("startup");
        assert_eq!(now(&t), Startup::Off);
        turn_on(&t.0, ME).unwrap();
        assert_eq!((now(&t), get(&t)), (Startup::On, (Some(format!(r#""{ME}" --startup"#)), false)));
        for (first, s) in [(2, Startup::On), (3, Startup::Blocked), (6, Startup::On), (7, Startup::Blocked)] {
            block(&t, first);
            assert_eq!(now(&t), s, "{first}");
        }
        turn_on(&t.0, ME).unwrap();
        assert_eq!((now(&t), get(&t).1), (Startup::On, false));
        block(&t, 3);
        turn_off(&t.0, Path::new(ME)).unwrap();
        assert_eq!((now(&t), get(&t)), (Startup::Off, (None, false)));
        block(&t, 3);
        turn_off(&t.0, Path::new(ME)).unwrap();
        assert_eq!(get(&t), (None, false));
        // 別人的命令不當成自己的
        t.0.put(&t.0.run, NAME, Some(&Raw::new(ME))).unwrap();
        assert_eq!(now(&t), Startup::Off);
    }

    #[test]
    fn other_copies() {
        let t = Test::new("copies");
        // 還在的另一份：不動
        let other = std::env::current_exe().unwrap();
        turn_on(&t.0, other.to_str().unwrap()).unwrap();
        assert_eq!(now(&t), Startup::Other(other.clone()));
        turn_off(&t.0, Path::new(ME)).unwrap();
        assert_eq!(now(&t), Startup::Other(other));
        block(&t, 3);
        assert_eq!(now(&t), Startup::Off);
        // 已經不在的：清掉
        turn_on(&t.0, r"C:\沒有\explorer.exe").unwrap();
        turn_off(&t.0, Path::new(ME)).unwrap();
        assert_eq!(get(&t), (None, false));
        assert!(turn_on(&t.0, &format!(r"C:\{}\explorer.exe", "長".repeat(240))).is_err());
        assert_eq!(now(&t), Startup::Off);
    }

    #[test]
    fn failures_change_nothing() {
        let t = Test::new("startup-fail");
        for on in [false, true] {
            if on {
                turn_on(&t.0, ME).unwrap();
            }
            block(&t, 3);
            for n in 0..2 {
                let before = get(&t);
                t.0.room.set(Some((n, true)));
                let r = if on { turn_off(&t.0, Path::new(ME)) } else { turn_on(&t.0, ME) };
                assert!(r.is_err(), "{on} {n}");
                assert_eq!(get(&t), before);
            }
        }
    }
}
