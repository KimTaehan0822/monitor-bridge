//! Client end of the pipe to the SYSTEM helper that types into UAC prompts (the pipe part of C# `UacLink`).
//! Anyone could have made a pipe with this name first, so only a pipe owned by the trusted SID gets our keystrokes.
//! Queueing, retries and the prompt state live in the app (Task 11); this is the connection.

use super::io::{err, run_overlapped, sid_to_string, Handle};
use mb_core::uac::command::UacCommand;
use std::io::{Error, ErrorKind, Result};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE, LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::IO::CancelIoEx;

pub const DEFAULT_NAME: &str = "MonitorBridge.Uac";
/// The only owner accepted in real use: LocalSystem.
pub const SYSTEM_SID: &str = "S-1-5-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// An open connection. Reads and writes may run on different threads at the same time (overlapped I/O).
pub struct UacPipe {
    handle: Handle,
    /// Sticky: I/O started after `cancel` is cancelled too.
    cancelled: AtomicBool,
}

impl UacPipe {
    pub fn connect(name: &str, trusted_owner: &str) -> Result<UacPipe> {
        Self::connect_within(name, trusted_owner, CONNECT_TIMEOUT)
    }

    pub fn connect_within(name: &str, trusted_owner: &str, timeout: Duration) -> Result<UacPipe> {
        let full: Vec<u16> = format!(r"\\.\pipe\{name}").encode_utf16().chain(Some(0)).collect();
        let until = Instant::now() + timeout;
        let handle = loop {
            // SAFETY: `full` is NUL-terminated and outlives the call.
            let r = unsafe {
                CreateFileW(
                    PCWSTR(full.as_ptr()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            match r {
                Ok(h) => break Handle(h),
                Err(e) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(err(e));
                    }
                    if e.code() == ERROR_PIPE_BUSY.to_hresult() {
                        // SAFETY: waits for a free instance of the pipe.
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(full.as_ptr()), left.as_millis().min(u32::MAX as u128) as u32);
                        }
                    } else if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() {
                        std::thread::sleep(Duration::from_millis(50)); // the helper is still starting
                    } else {
                        return Err(err(e));
                    }
                }
            }
        };
        match owner_of(handle.0) {
            Ok(owner) if owner.eq_ignore_ascii_case(trusted_owner) => Ok(UacPipe { handle, cancelled: AtomicBool::new(false) }),
            Ok(owner) => {
                handle.close();
                mb_core::log::info(&format!("UAC helper: pipe owner {owner} is not trusted"));
                Err(Error::new(ErrorKind::PermissionDenied, "pipe owner is not trusted"))
            }
            Err(e) => {
                handle.close();
                Err(e)
            }
        }
    }

    pub fn write(&self, c: &UacCommand) -> Result<()> {
        if self.cancelled.load(SeqCst) {
            return Err(Error::new(ErrorKind::Interrupted, "UAC pipe cancelled"));
        }
        let bytes = c.to_bytes();
        // SAFETY: `bytes` and the OVERLAPPED live until `run_overlapped` has waited for the write.
        let n = run_overlapped(self.handle.0, |ov| self.after_start(unsafe { WriteFile(self.handle.0, Some(&bytes), None, Some(ov)) }))?;
        if n as usize == bytes.len() {
            Ok(())
        } else {
            Err(Error::new(ErrorKind::WriteZero, "short write to the UAC helper"))
        }
    }

    /// The helper's next status byte (1 while a prompt is up, else 0); None once the helper is gone or `cancel` ran.
    pub fn read_status(&self) -> Result<Option<u8>> {
        if self.cancelled.load(SeqCst) {
            return Ok(None);
        }
        let mut b = [0u8; 1];
        // SAFETY: `b` and the OVERLAPPED live until `run_overlapped` has waited for the read.
        match run_overlapped(self.handle.0, |ov| self.after_start(unsafe { ReadFile(self.handle.0, Some(&mut b), None, Some(ov)) })) {
            Ok(1) => Ok(Some(b[0])),
            Ok(_) => Ok(None),
            Err(e) if matches!(e.raw_os_error(), Some(109) | Some(995)) => Ok(None), // broken pipe, operation aborted
            Err(e) => Err(e),
        }
    }

    /// Ends a read or write waiting on another thread, and every one started later (they fail at once).
    pub fn cancel(&self) {
        self.cancelled.store(true, SeqCst);
        self.cancel_io();
    }

    fn cancel_io(&self) {
        // SAFETY: cancels our own pending I/O on our own handle.
        unsafe {
            let _ = CancelIoEx(self.handle.0, None);
        }
    }

    /// Checked after the I/O was issued, so a `cancel` racing with the start is never lost.
    fn after_start(&self, r: windows::core::Result<()>) -> windows::core::Result<()> {
        if self.cancelled.load(SeqCst) {
            self.cancel_io();
        }
        r
    }
}

impl Drop for UacPipe {
    fn drop(&mut self) {
        self.handle.close();
    }
}

fn owner_of(h: HANDLE) -> Result<String> {
    // SAFETY: the owner SID points into the descriptor GetSecurityInfo allocated; it is copied out, then the descriptor is freed.
    unsafe {
        let mut owner = PSID::default();
        let mut psd = PSECURITY_DESCRIPTOR::default();
        let rc = GetSecurityInfo(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION, Some(&mut owner), None, None, None, Some(&mut psd));
        if rc.0 != 0 {
            return Err(Error::from_raw_os_error(rc.0 as i32));
        }
        let s = sid_to_string(owner);
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        s
    }
}

/// The SID text of this process's default owner for new objects (what a pipe created by this process is owned by).
#[cfg(test)]
fn my_pipe_owner() -> String {
    // A pipe made by this process is owned by the token's owner: ask a pipe of our own.
    let name = crate::testutil::unique("mb-owner");
    let s = super::io::create_server_instance(&name, &super::io::pipe_sddl(&super::io::current_user_sid().unwrap())).unwrap();
    let o = owner_of(s.0).unwrap();
    s.close();
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{quiet_log, unique};
    use crate::pipes::io::{create_server_instance, current_user_sid, pipe_sddl};
    use mb_core::protocol::messages::MouseButtonKind;
    use std::sync::Arc;
    use windows::Win32::System::Pipes::ConnectNamedPipe;

    /// A stand-in helper: a pipe server this test owns, answering with one status byte after the first command.
    fn fake_helper(name: &str) -> Handle {
        let h = create_server_instance(name, &pipe_sddl(&current_user_sid().unwrap())).unwrap();
        h
    }

    fn accept(h: Handle) {
        std::thread::spawn(move || {
            let hh = h; // the whole handle, which is Send, not its raw pointer field
            let _ = run_overlapped(hh.0, |ov| unsafe { ConnectNamedPipe(hh.0, Some(ov)) });
        });
    }

    #[test]
    fn untrusted_owner_is_rejected() {
        quiet_log();
        let name = unique("mb-uac");
        let h = fake_helper(&name);
        accept(h);
        let e = UacPipe::connect_within(&name, SYSTEM_SID, Duration::from_secs(2)).err().expect("rejected");
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
        h.close();
    }

    #[test]
    fn trusted_owner_connects_and_exchanges_bytes() {
        quiet_log();
        let name = unique("mb-uac");
        let h = fake_helper(&name);
        accept(h);
        let pipe = Arc::new(UacPipe::connect_within(&name, &my_pipe_owner(), Duration::from_secs(2)).unwrap());
        pipe.write(&UacCommand::button(MouseButtonKind::Left, true)).unwrap();
        // the server end reads our 12 bytes and answers 1
        let mut got = [0u8; 12];
        let n = run_overlapped(h.0, |ov| unsafe { ReadFile(h.0, Some(&mut got), None, Some(ov)) }).unwrap();
        assert_eq!(n, 12);
        assert_eq!(got, UacCommand::button(MouseButtonKind::Left, true).to_bytes());
        run_overlapped(h.0, |ov| unsafe { WriteFile(h.0, Some(&[1u8]), None, Some(ov)) }).unwrap();
        assert_eq!(pipe.read_status().unwrap(), Some(1));
        h.close();
        assert_eq!(pipe.read_status().unwrap(), None); // the helper went away
    }

    #[test]
    fn cancel_ends_a_waiting_read() {
        quiet_log();
        let name = unique("mb-uac");
        let h = fake_helper(&name);
        accept(h);
        let pipe = Arc::new(UacPipe::connect_within(&name, &my_pipe_owner(), Duration::from_secs(2)).unwrap());
        let p2 = pipe.clone();
        let t = std::thread::spawn(move || p2.read_status());
        std::thread::sleep(Duration::from_millis(200));
        pipe.cancel();
        assert_eq!(t.join().unwrap().unwrap(), None);
        h.close();
    }

    #[test]
    fn cancel_is_sticky() {
        quiet_log();
        let name = unique("mb-uac");
        let h = fake_helper(&name);
        accept(h);
        let pipe = Arc::new(UacPipe::connect_within(&name, &my_pipe_owner(), Duration::from_secs(2)).unwrap());
        pipe.cancel(); // nothing pending yet
        let p2 = pipe.clone();
        let t = std::thread::spawn(move || p2.read_status());
        std::thread::sleep(Duration::from_millis(500));
        assert!(t.is_finished(), "a read started after cancel still waits");
        assert_eq!(t.join().unwrap().unwrap(), None);
        assert!(pipe.write(&UacCommand::release_all()).is_err());
        h.close();
    }

    #[test]
    fn missing_pipe_times_out() {
        let e = UacPipe::connect_within(&unique("mb-nothing"), SYSTEM_SID, Duration::from_millis(300)).err().expect("no pipe");
        assert_eq!(e.raw_os_error(), Some(2));
    }
}

/// A stand-in for the SYSTEM helper: a one-instance pipe server owned by this process (for the app's `UacLink` tests).
#[cfg(any(test, feature = "test-util"))]
pub mod fake_helper {
    use super::super::io::{create_server_instance, current_user_sid, pipe_sddl, run_overlapped, Handle};
    use std::io::Result;
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};

    pub struct FakeHelper {
        h: Handle,
    }

    impl FakeHelper {
        pub fn new(name: &str) -> Result<FakeHelper> {
            Ok(FakeHelper { h: create_server_instance(name, &pipe_sddl(&current_user_sid()?))? })
        }

        /// The SID a client sees as this pipe's owner (pass it as `trusted_owner` to be trusted).
        pub fn owner(&self) -> Result<String> {
            super::owner_of(self.h.0)
        }

        /// Waits for a client.
        pub fn accept(&self) -> Result<()> {
            let h = self.h;
            // SAFETY: the OVERLAPPED lives until `run_overlapped` has waited for the connect.
            match run_overlapped(h.0, |ov| unsafe { ConnectNamedPipe(h.0, Some(ov)) }) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED.0 as i32) => Ok(()),
                r => r.map(|_| ()),
            }
        }

        pub fn write(&self, b: &[u8]) -> Result<u32> {
            let h = self.h;
            // SAFETY: `b` and the OVERLAPPED live until the write ended.
            run_overlapped(h.0, |ov| unsafe { WriteFile(h.0, Some(b), None, Some(ov)) })
        }

        /// Bytes read; 0 or an error once the client is gone.
        pub fn read(&self, b: &mut [u8]) -> Result<u32> {
            let h = self.h;
            // SAFETY: `b` and the OVERLAPPED live until the read ended.
            run_overlapped(h.0, |ov| unsafe { ReadFile(h.0, Some(b), None, Some(ov)) })
        }

        /// Drops the client, as the helper going away.
        pub fn disconnect(&self) {
            // SAFETY: our own server handle.
            unsafe {
                let _ = DisconnectNamedPipe(self.h.0);
            }
        }
    }

    impl Drop for FakeHelper {
        fn drop(&mut self) {
            self.h.close();
        }
    }
}
