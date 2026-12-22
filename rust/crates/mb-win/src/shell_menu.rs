//! The Explorer right-click item that pulls files copied on the other PC into a folder (C# `ShellMenu`, `PasteArgs`).
//! Classic verbs only: on Windows 11 they live under "더 많은 옵션 표시" or Shift+right-click (the new menu needs a signed package).

use std::io::{Error, Result};
use std::path::PathBuf;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ};

pub const TEXT: &str = "Monitor Bridge: 상대 PC에서 복사한 파일 여기에 붙여넣기";
const VERB: &str = "MonitorBridge.Paste";
/// Folder background, a folder icon, and the desktop.
const PLACES: [&str; 3] = [r"Directory\Background", "Directory", "DesktopBackground"];
const CLASSES: &str = r"Software\Classes";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Sets a string value (the default value when `name` is None) on `HKCU\path`, creating the key.
fn set_str(path: &str, name: Option<&str>, value: &str) -> Result<()> {
    let p = wide(path);
    let n = name.map(wide);
    let v: Vec<u8> = wide(value).iter().flat_map(|c| c.to_le_bytes()).collect();
    // SAFETY: all buffers are NUL-terminated and outlive the calls; the key is closed below.
    unsafe {
        let mut key = HKEY::default();
        let rc = RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None);
        if rc != ERROR_SUCCESS {
            return Err(Error::from_raw_os_error(rc.0 as i32));
        }
        let rc = RegSetValueExW(key, n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())), None, REG_SZ, Some(&v));
        let _ = RegCloseKey(key);
        if rc != ERROR_SUCCESS {
            return Err(Error::from_raw_os_error(rc.0 as i32));
        }
    }
    Ok(())
}

/// Deletes `HKCU\path` and everything under it; a missing key is fine.
pub(crate) fn delete_tree(path: &str) -> Result<()> {
    let p = wide(path);
    // SAFETY: NUL-terminated path.
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(p.as_ptr())) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(Error::from_raw_os_error(rc.0 as i32))
    }
}

#[cfg(test)]
pub(crate) fn get_str(path: &str, name: Option<&str>) -> Option<String> {
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};
    let p = wide(path);
    let n = name.map(wide);
    let mut buf = [0u16; 512];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: NUL-terminated names; `size` is the byte size of `buf`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(p.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    (rc == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

/// Per-user, no admin needed; run at every start so a moved exe stays right.
pub fn register(exe: &str) -> Result<()> {
    register_in(CLASSES, exe)
}

pub fn unregister() -> Result<()> {
    unregister_in(CLASSES)
}

/// `classes_root` is a path under HKCU that holds the `Directory`, `DesktopBackground` keys (tests use a temp one).
pub fn register_in(classes_root: &str, exe: &str) -> Result<()> {
    for place in PLACES {
        let verb = format!(r"{classes_root}\{place}\shell\{VERB}");
        set_str(&verb, None, TEXT)?;
        set_str(&verb, Some("Icon"), &format!("\"{exe}\",0"))?;
        set_str(&format!(r"{verb}\command"), None, &format!("\"{exe}\" --paste \"%V\""))?;
    }
    Ok(())
}

pub fn unregister_in(classes_root: &str) -> Result<()> {
    PLACES.iter().try_for_each(|place| delete_tree(&format!(r"{classes_root}\{place}\shell\{VERB}")))
}

/// The folder after `--paste`. Explorer passes a drive root as `D:\` and the backslash escapes the closing
/// quote, so it arrives as `D:"`: strip the quote and put the root backslash back.
pub fn paste_args(args: &[String]) -> Option<PathBuf> {
    let i = args.iter().position(|a| a == "--paste")?;
    let raw = args.get(i + 1)?;
    let mut f = raw.trim().trim_end_matches('"').trim().to_string();
    if f.chars().count() == 2 && f.ends_with(':') {
        f.push('\\');
    }
    (!f.is_empty()).then(|| PathBuf::from(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    /// A temp key under HKCU that is deleted at the end, whatever happens.
    struct TempKey(String);
    impl TempKey {
        fn new() -> Self {
            TempKey(format!(r"Software\MonitorBridgeTest-{}", crate::testutil::unique("sm")))
        }
    }
    impl Drop for TempKey {
        fn drop(&mut self) {
            let _ = delete_tree(&self.0);
        }
    }

    #[test]
    fn register_writes_three_verbs_and_unregister_removes_them() {
        let k = TempKey::new();
        register_in(&k.0, r"C:\MB\MonitorBridge.exe").unwrap();
        for place in [r"Directory\Background", "Directory", "DesktopBackground"] {
            let verb = format!(r"{}\{place}\shell\MonitorBridge.Paste", k.0);
            assert_eq!(get_str(&verb, None).as_deref(), Some("Monitor Bridge: 상대 PC에서 복사한 파일 여기에 붙여넣기"));
            assert_eq!(get_str(&verb, Some("Icon")).as_deref(), Some("\"C:\\MB\\MonitorBridge.exe\",0"));
            assert_eq!(get_str(&format!(r"{verb}\command"), None).as_deref(), Some("\"C:\\MB\\MonitorBridge.exe\" --paste \"%V\""));
        }
        unregister_in(&k.0).unwrap();
        assert_eq!(get_str(&format!(r"{}\Directory\shell\MonitorBridge.Paste", k.0), None), None);
        unregister_in(&k.0).unwrap(); // nothing left: no error
    }

    #[test]
    fn register_keeps_a_korean_exe_path() {
        let k = TempKey::new();
        register_in(&k.0, r"C:\Users\김태한\MonitorBridge.exe").unwrap();
        let cmd = get_str(&format!(r"{}\Directory\shell\MonitorBridge.Paste\command", k.0), None).unwrap();
        assert_eq!(cmd, "\"C:\\Users\\김태한\\MonitorBridge.exe\" --paste \"%V\"");
    }

    #[test]
    fn paste_args_drive_root() {
        assert_eq!(paste_args(&args(&["--paste", "D:\""])), Some(PathBuf::from(r"D:\")));
    }

    #[test]
    fn paste_args_normal() {
        assert_eq!(paste_args(&args(&["--paste", r"C:\a b"])), Some(PathBuf::from(r"C:\a b")));
    }

    #[test]
    fn paste_args_missing() {
        assert_eq!(paste_args(&args(&["--selftest"])), None);
        assert_eq!(paste_args(&args(&["--paste"])), None);
        assert_eq!(paste_args(&args(&["--paste", "  "])), None);
    }

    #[test]
    fn paste_args_korean_folder() {
        assert_eq!(paste_args(&args(&["--paste", r"C:\Users\김태한\바탕 화면"])), Some(PathBuf::from(r"C:\Users\김태한\바탕 화면")));
        assert_eq!(paste_args(&args(&["--paste", "드"])), Some(PathBuf::from("드")));
    }
}
