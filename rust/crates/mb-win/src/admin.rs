//! Running with admin rights, restarting elevated, and the notices for when it is missing (C# `AdminNotice`,
//! `AutoStart.IsAdmin/RestartElevated`). Without admin rights Windows blocks our input from reaching admin windows
//! (games on the game PC, installers and admin OBS on the stream PC).

use mb_core::config::Role;
use std::io::{Error, Result};
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, GetExitCodeProcess, OpenMutexW, OpenProcessToken, ReleaseMutex, WaitForSingleObject, INFINITE, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

pub const TRAY_LINE: &str = "권한: 관리자 아님 (일부 프로그램·게임에서 동작 안 함)";
pub const RESTART_TEXT: &str = "관리자 권한으로 다시 켜기";
const HOST_PROBLEM: &str = "관리자 권한 없이 실행 중이라, 관리자 권한으로 도는 게임·프로그램 화면에서는 단축키와 커서 이동이 동작하지 않아요.";
const RECEIVER_PROBLEM: &str = "관리자 권한 없이 실행 중이라 설치·제거 창, 관리자로 켠 OBS 같은 프로그램은 조작할 수 없어요.";

fn problem(role: Role) -> &'static str {
    if role == Role::Host {
        HOST_PROBLEM
    } else {
        RECEIVER_PROBLEM
    }
}

pub fn balloon(role: Role) -> String {
    format!("{} 이 알림을 누르면 관리자 권한으로 다시 켜요.", problem(role))
}

pub fn settings(role: Role) -> String {
    format!("{}\n아래 버튼을 누르면 관리자 권한으로 다시 켜요. 매번 자동으로 관리자 권한으로 켜려면 위 자동 실행을 켜 두세요.", problem(role))
}

/// The previous instance to wait for after a restart as admin (`--wait-for <pid>`).
pub fn wait_for_pid(args: &[String]) -> Option<u32> {
    let i = args.iter().position(|a| a == "--wait-for")?;
    args.get(i + 1)?.parse().ok()
}

/// Running elevated (the token's elevation flag).
pub fn is_elevated() -> bool {
    // SAFETY: standard token query; the token handle is closed.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        let r = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n);
        let _ = CloseHandle(token);
        r.is_ok() && e.TokenIsElevated != 0
    }
}

/// Starts this exe again with `args` as admin (Windows asks first). With `wait`, returns its exit code once it ends.
/// None if the person said "No" or it could not start.
pub fn run_elevated(args: &str, wait: bool) -> Option<u32> {
    let exe: Vec<u16> = std::env::current_exe().ok()?.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    let params: Vec<u16> = args.encode_utf16().chain(Some(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; hProcess (when given) is ours to wait on and close.
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            mb_core::log::info(&format!("run elevated declined or failed: {e}")); // 1223: the person chose "No"
            return None;
        }
        let h = info.hProcess;
        if h.is_invalid() {
            mb_core::log::info("run elevated: no process handle");
            return None; // C# treats a missing process as failure
        }
        let mut code = 0u32;
        if wait {
            WaitForSingleObject(h, INFINITE);
            let _ = GetExitCodeProcess(h, &mut code);
        }
        let _ = CloseHandle(h);
        Some(code)
    }
}

/// Starts this exe again as admin; it waits for this process to end before its single-instance check.
/// True once the new one is starting: the caller then exits. `extra_args` goes after `--wait-for <pid>`.
pub fn restart_elevated(extra_args: &str) -> bool {
    mb_core::log::info("restart elevated requested");
    run_elevated(format!("--wait-for {} {extra_args}", std::process::id()).trim(), false).is_some()
}

/// The mutex `name` exists (C# `Mutex.TryOpenExisting`); one we may not open belongs to an elevated instance.
pub fn exists(name: &str) -> bool {
    let n: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated name; an opened handle is closed at once.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(n.as_ptr())) } {
        Ok(h) => {
            unsafe {
                let _ = CloseHandle(h);
            }
            true
        }
        Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
    }
}

/// The single-instance mutex.
pub struct NamedMutex(HANDLE);
// SAFETY: a mutex handle may be used from any thread (ownership follows the thread that waited, not the handle).
unsafe impl Send for NamedMutex {}
unsafe impl Sync for NamedMutex {}

impl NamedMutex {
    /// Opens or creates `name`, owning it when this call created it. The bool is true when this call created it.
    pub fn create(name: &str) -> Result<(NamedMutex, bool)> {
        let n: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: NUL-terminated name.
        unsafe {
            let h = CreateMutexW(None, true, PCWSTR(n.as_ptr())).map_err(|e| Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32))?;
            let first = GetLastError() != ERROR_ALREADY_EXISTS;
            Ok((NamedMutex(h), first))
        }
    }

    /// After a restart as admin: wait for the old instance to let go of the mutex (it does when its process ends).
    /// True once this instance owns it.
    pub fn take_over(&self, timeout: Duration) -> bool {
        // SAFETY: waits on our own handle. WAIT_ABANDONED: the old process ended without releasing, ours now.
        let r = unsafe { WaitForSingleObject(self.0, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) };
        r == WAIT_OBJECT_0 || r == WAIT_ABANDONED
    }

    pub fn release(&self) {
        // SAFETY: only valid on the owning thread; a failure is harmless.
        unsafe {
            let _ = ReleaseMutex(self.0);
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        // SAFETY: closed once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique;
    use std::sync::mpsc;

    const BUTTON_HINT: &str = "아래 버튼을 누르면 관리자 권한으로 다시 켜요. 매번 자동으로 관리자 권한으로 켜려면 위 자동 실행을 켜 두세요.";

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn balloon_host_talks_about_games() {
        assert_eq!(balloon(Role::Host), "관리자 권한 없이 실행 중이라, 관리자 권한으로 도는 게임·프로그램 화면에서는 단축키와 커서 이동이 동작하지 않아요. 이 알림을 누르면 관리자 권한으로 다시 켜요.");
    }

    #[test]
    fn balloon_receiver_talks_about_installers() {
        assert_eq!(balloon(Role::Receiver), "관리자 권한 없이 실행 중이라 설치·제거 창, 관리자로 켠 OBS 같은 프로그램은 조작할 수 없어요. 이 알림을 누르면 관리자 권한으로 다시 켜요.");
    }

    #[test]
    fn settings_ends_with_button_hint() {
        for role in [Role::Host, Role::Receiver] {
            let s = settings(role);
            assert!(s.ends_with(BUTTON_HINT));
            assert!(!s.contains("이 알림을 누르면"));
        }
    }

    #[test]
    fn tray_texts_are_the_csharp_ones() {
        assert_eq!(TRAY_LINE, "권한: 관리자 아님 (일부 프로그램·게임에서 동작 안 함)");
        assert_eq!(RESTART_TEXT, "관리자 권한으로 다시 켜기");
    }

    #[test]
    fn wait_for_pid_reads() {
        assert_eq!(wait_for_pid(&args(&["--wait-for", "1234"])), Some(1234));
        assert_eq!(wait_for_pid(&args(&["--selftest"])), None);
        assert_eq!(wait_for_pid(&args(&["--wait-for", "abc"])), None);
        assert_eq!(wait_for_pid(&args(&["--wait-for"])), None);
    }

    #[test]
    fn exists_sees_a_mutex_without_taking_it() {
        let name = unique("MonitorBridge.Test");
        assert!(!exists(&name));
        let (_m, first) = NamedMutex::create(&name).unwrap();
        assert!(first);
        assert!(exists(&name));
    }

    #[test]
    fn is_elevated_does_not_crash() {
        let _ = is_elevated();
    }

    #[test]
    fn take_over_waits_past_an_old_instance_that_ends_late() {
        let name = unique("MonitorBridge.Test");
        let (tx, rx) = mpsc::channel();
        let n2 = name.clone();
        let old = std::thread::spawn(move || {
            let (m, first) = NamedMutex::create(&n2).unwrap();
            assert!(first);
            std::mem::forget(m); // ends without releasing, like a process exit
            tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
        });
        rx.recv().unwrap();
        let (mutex, first) = NamedMutex::create(&name).unwrap();
        assert!(!first);
        assert!(mutex.take_over(Duration::from_secs(5)));
        old.join().unwrap();
    }

    #[test]
    fn take_over_gives_up_while_the_old_instance_still_runs() {
        let name = unique("MonitorBridge.Test");
        let (held_tx, held_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let n2 = name.clone();
        let old = std::thread::spawn(move || {
            let (m, _) = NamedMutex::create(&n2).unwrap();
            held_tx.send(()).unwrap();
            done_rx.recv().unwrap();
            m.release();
        });
        held_rx.recv().unwrap();
        let (mutex, first) = NamedMutex::create(&name).unwrap();
        assert!(!first);
        assert!(!mutex.take_over(Duration::from_millis(200)));
        done_tx.send(()).unwrap();
        old.join().unwrap();
    }
}
