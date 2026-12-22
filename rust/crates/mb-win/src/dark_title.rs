//! Dark title bar for a window (DWM immersive dark mode). Attribute 20 on Windows 10 2004+ and 11,
//! 19 on the first Windows 10 builds that had it.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};

const ATTR_NEW: u32 = 20;
const ATTR_OLD: u32 = 19;

/// Tries 20, then 19 when 20 is refused. True when one took.
fn apply_with(dark: bool, mut set: impl FnMut(u32, i32) -> bool) -> bool {
    let v = dark as i32;
    set(ATTR_NEW, v) || set(ATTR_OLD, v)
}

/// `hwnd` is the raw window handle. Harmless on a build without the attribute (returns false).
pub fn apply(hwnd: isize, dark: bool) -> bool {
    apply_with(dark, |attr, v| {
        // SAFETY: passes a pointer to a live i32 and its size; a bad window handle just fails.
        unsafe { DwmSetWindowAttribute(HWND(hwnd as *mut _), DWMWINDOWATTRIBUTE(attr as i32), &v as *const i32 as *const _, 4).is_ok() }
    })
}

/// Windows "app mode" is dark (Settings > Personalization > Colors). Light when the value is missing.
pub fn system_dark() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut v = 1u32;
    let mut size = 4u32;
    // SAFETY: constant NUL-terminated names; `size` is the byte size of `v`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    rc.is_ok() && v == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_attribute_20_first() {
        let mut calls = Vec::new();
        assert!(apply_with(true, |a, v| {
            calls.push((a, v));
            true
        }));
        assert_eq!(calls, [(20, 1)]);
    }

    #[test]
    fn falls_back_to_19() {
        let mut calls = Vec::new();
        assert!(apply_with(false, |a, v| {
            calls.push((a, v));
            a == 19
        }));
        assert_eq!(calls, [(20, 0), (19, 0)]);
    }

    #[test]
    fn reports_failure_when_neither_works() {
        assert!(!apply_with(true, |_, _| false));
    }

    #[test]
    fn bad_window_is_not_a_crash() {
        assert!(!apply(0, true));
    }
}
