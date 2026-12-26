//! 設定檔的讀寫。好幾個視窗會同時改同一個檔案，所以「讀取、修改、寫回」整段要排隊，
//! 而且一次換上整個檔案；別人不會讀到寫了一半的內容，中途當掉也不會弄丟原本的。

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::HSTRING;

/// 在 UI 執行緒呼叫，最多只等這麼久
const LOCK_WAIT: u32 = 1000;
/// 檔案不完整時，等舊版的視窗寫完；舊版是先清空再寫
const SETTLE: Duration = Duration::from_millis(300);

struct Lock(HANDLE);

impl Lock {
    fn new(file: &Path, wait: u32) -> io::Result<Self> {
        let key = file.to_string_lossy().to_lowercase().replace('/', "\\");
        // 名稱長度有限，也不能有「\」
        let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        unsafe {
            let h = CreateMutexW(None, false, &HSTRING::from(format!("Local\\RustExplorer-{hash:016x}")))?;
            // 別的視窗當掉時沒有放開的（ABANDONED）也算拿到
            match WaitForSingleObject(h, wait) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Lock(h)),
                _ => {
                    let _ = CloseHandle(h);
                    Err(io::ErrorKind::TimedOut.into())
                }
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// 每次都寫完整的好幾行；空白、斷電後留下的 NUL、最後一行沒有換行，都是沒寫完。
fn whole(t: &str) -> bool {
    t.ends_with('\n') && !t.contains('\0')
}

/// 檔案的內容；None = 沒有這個檔案。沒寫完的稍等再讀，等不到就照現況。
pub fn read(file: &Path) -> io::Result<Option<String>> {
    let start = Instant::now();
    loop {
        match fs::read_to_string(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            // 編碼不對，等再久也一樣
            Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(e),
            Ok(t) if whole(&t) || start.elapsed() > SETTLE => return Ok(Some(t)),
            // 防毒或同步軟體暫時鎖住的，通常馬上就放開
            Err(e) if start.elapsed() > SETTLE => return Err(e),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// 整個換掉。先寫到旁邊再改名，失敗時原本的檔案不變。
pub fn write(file: &Path, text: &[u8]) -> io::Result<()> {
    // 使用者把設定檔做成連結時，要換的是它指到的檔案
    let link = fs::symlink_metadata(file).is_ok_and(|m| m.is_symlink());
    let real = if link { fs::canonicalize(file)? } else { file.to_path_buf() };
    if fs::metadata(&real).is_ok_and(|m| m.permissions().readonly()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if let Some(d) = real.parent() {
        fs::create_dir_all(d)?;
    }
    let mut name = real.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}-{:?}.tmp", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
    let tmp = real.with_file_name(name);
    let put = || {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text)?;
        f.sync_all()?;
        drop(f);
        let start = Instant::now();
        loop {
            match fs::rename(&tmp, &real) {
                // 剛好有人開著來讀
                Err(_) if start.elapsed() < SETTLE => std::thread::sleep(Duration::from_millis(10)),
                r => return r,
            }
        }
    };
    put().inspect_err(|_| _ = fs::remove_file(&tmp))
}

/// 讀取、修改、寫回，期間其他視窗的 `change` 會等著。`f` 收到 None 表示還沒有這個檔案。
/// 讀不到、等太久或寫不進去時回傳錯誤，檔案不變。
pub fn change(file: &Path, f: impl FnOnce(Option<&str>) -> String) -> io::Result<()> {
    change_within(file, LOCK_WAIT, f)
}

fn change_within(file: &Path, wait: u32, f: impl FnOnce(Option<&str>) -> String) -> io::Result<()> {
    let _lock = Lock::new(file, wait)?;
    let old = read(file)?;
    let new = f(old.as_deref());
    if old.as_deref() == Some(&new) { Ok(()) } else { write(file, new.as_bytes()) }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 測試用的檔案，結束時刪掉
    pub struct Temp(pub PathBuf);
    impl Temp {
        pub fn new(name: &str) -> Self {
            let d = std::env::temp_dir().join(format!("explorer-store-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            Temp(d.join("settings.txt"))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    #[test]
    fn failures_leave_the_file_alone() {
        let t = Temp::new("fail");
        fs::write(&t.0, "a=1\n").unwrap();
        // 別人開著、不給讀但可以寫（2 = FILE_SHARE_WRITE）：讀不到就不能寫
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _hold = fs::OpenOptions::new().read(true).share_mode(2).open(&t.0).unwrap();
            assert!(change(&t.0, |_| panic!("讀不到還是改了")).is_err());
        }
        // 別的視窗佔著：等一下就放棄，不會卡住
        let lock = Lock::new(&t.0, 1000).unwrap();
        let p = t.0.clone();
        let start = Instant::now();
        let r = std::thread::spawn(move || change_within(&p, 50, |_| String::new()).map_err(|e| e.kind())).join().unwrap();
        assert_eq!(r, Err(io::ErrorKind::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(lock);
        assert_eq!(fs::read_to_string(&t.0).unwrap(), "a=1\n");
        // 沒有留下暫存檔
        assert_eq!(fs::read_dir(t.0.parent().unwrap()).unwrap().count(), 1);
    }

    /// 舊版的視窗先清空再寫；要等它寫完
    /// 一定不會成功的不必等，畫面會跟著停住
    #[test]
    fn hopeless_files_fail_at_once() {
        let t = Temp::new("hopeless");
        fs::write(&t.0, [b'a', 0xff, 0xfe, b'\n']).unwrap();
        let start = Instant::now();
        assert!(change(&t.0, |_| "x\n".into()).is_err());
        fs::write(&t.0, "a\n").unwrap();
        let mut p = fs::metadata(&t.0).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&t.0, p.clone()).unwrap();
        assert!(change(&t.0, |_| "x\n".into()).is_err());
        assert!(start.elapsed() < SETTLE / 2, "{:?}", start.elapsed());
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        fs::set_permissions(&t.0, p).unwrap();
        assert_eq!(fs::read_to_string(&t.0).unwrap(), "a\n");
    }

    #[test]
    fn waits_for_a_half_written_file() {
        let t = Temp::new("half");
        fs::write(&t.0, "").unwrap();
        let p = t.0.clone();
        let old = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            fs::write(p, "a=1\n").unwrap();
        });
        assert_eq!(read(&t.0).unwrap().as_deref(), Some("a=1\n"));
        old.join().unwrap();
    }
}
