//! 電源狀態：是不是在用電池，Windows 的省電模式有沒有開。狀態改變時 Windows 會通知主視窗（window.rs）。

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{GetSystemPowerStatus, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, SYSTEM_POWER_STATUS};
use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE;
use windows::core::GUID;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// 沒有接電源；桌上型電腦和不知道的時候是 false
    pub battery: bool,
    /// Windows 的省電模式（Windows 11 的「節能模式」或舊版的「省電模式」）開著
    pub saver: bool,
}

/// Windows 11 24H2 起的節能模式（winnt.h 的 GUID_ENERGY_SAVER_STATUS）；值是 0 關、1 標準、2 最省電
const ENERGY_SAVER: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);
/// 更早的省電模式（GUID_POWER_SAVING_STATUS）；值是 0 關、1 開
const POWER_SAVING: GUID = GUID::from_u128(0xe00958c0_c213_4ace_ac77_fecced2eeea5);

const UNKNOWN: u8 = 2;
/// 通知說的省電模式；還沒收到時是 UNKNOWN
static SAVER: AtomicU8 = AtomicU8::new(UNKNOWN);
static CHANGED: AtomicBool = AtomicBool::new(true);

/// 請 Windows 在省電模式切換時通知這個視窗。舊版 Windows 不認得的那個會失敗，沒關係。
pub fn register(hwnd: isize) {
    for g in [ENERGY_SAVER, POWER_SAVING] {
        // 程式結束前都要收，不必取消
        unsafe { _ = RegisterPowerSettingNotification(HANDLE(hwnd as *mut _), &g, DEVICE_NOTIFY_WINDOW_HANDLE) };
    }
}

/// 視窗收到 WM_POWERBROADCAST。`setting` 是 PBT_POWERSETTINGCHANGE 帶來的資料，其他種類是 null。
/// 回傳要不要重畫。
///
/// # Safety
/// `setting` 必須是 null，或指向 Windows 傳來的 POWERBROADCAST_SETTING。
pub unsafe fn notified(setting: *const POWERBROADCAST_SETTING) -> bool {
    if let Some(s) = unsafe { setting.as_ref() } {
        if s.PowerSetting != ENERGY_SAVER && s.PowerSetting != POWER_SAVING {
            return false;
        }
        // 資料接在結構後面，比宣告的 1 個位元組長，所以從原本的指標算位置
        if s.DataLength >= 4 {
            let at = unsafe { setting.cast::<u8>().add(std::mem::offset_of!(POWERBROADCAST_SETTING, Data)) };
            let v = unsafe { std::ptr::read_unaligned(at.cast::<u32>()) };
            SAVER.store(u8::from(v != 0), Relaxed);
        }
    }
    CHANGED.store(true, Relaxed);
    true
}

/// 上次讀取之後狀態可能變了
pub fn take_changed() -> bool {
    CHANGED.swap(false, Relaxed)
}

pub fn read() -> Status {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return Status::default();
    }
    from(&s, SAVER.load(Relaxed))
}

fn from(s: &SYSTEM_POWER_STATUS, told: u8) -> Status {
    // ACLineStatus：0 沒接電源、1 接著、255 不知道
    let battery = s.ACLineStatus == 0;
    // 有通知就照通知；SystemStatusFlag 在新版 Windows 不一定跟著節能模式變
    let saver = if told == UNKNOWN { s.SystemStatusFlag == 1 } else { told == 1 };
    Status { battery, saver }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_status() {
        let s = |ac, flag| SYSTEM_POWER_STATUS { ACLineStatus: ac, SystemStatusFlag: flag, ..Default::default() };
        assert_eq!(from(&s(0, 0), UNKNOWN), Status { battery: true, saver: false });
        assert_eq!(from(&s(1, 1), UNKNOWN), Status { battery: false, saver: true });
        // 桌上型電腦常回答不知道
        assert_eq!(from(&s(255, 0), UNKNOWN), Status::default());
        // 收到通知之後以通知為準
        assert_eq!(from(&s(1, 0), 1), Status { battery: false, saver: true });
        assert_eq!(from(&s(1, 1), 0), Status::default());
        // 真的讀一次不會失敗
        let _ = read();
    }

    #[test]
    fn notifications_update_the_saver() {
        // 照 Windows 的排法：GUID、資料長度、4 個位元組的值
        let packet = |g: GUID, v: u32| {
            let mut buf = [0u32; 6];
            let p = buf.as_mut_ptr().cast::<u8>();
            unsafe {
                std::ptr::write_unaligned(p.cast::<GUID>(), g);
                std::ptr::write_unaligned(p.add(16).cast::<u32>(), 4);
                std::ptr::write_unaligned(p.add(20).cast::<u32>(), v);
            }
            buf
        };
        let at = |b: &[u32; 6]| b.as_ptr().cast::<POWERBROADCAST_SETTING>();
        unsafe {
            assert!(!notified(at(&packet(GUID::zeroed(), 1))));
            assert!(notified(at(&packet(POWER_SAVING, 1))));
            assert_eq!(SAVER.load(Relaxed), 1);
            assert!(notified(at(&packet(ENERGY_SAVER, 0))));
            assert_eq!(SAVER.load(Relaxed), 0);
            // 接上或拔掉電源的通知沒有資料
            assert!(notified(std::ptr::null()));
        }
        assert!(take_changed());
    }
}
