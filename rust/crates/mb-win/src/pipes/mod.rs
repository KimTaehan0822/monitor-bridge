//! Named pipes and the paste hand-off file. `io` holds the small overlapped-I/O helpers they share.

pub mod paste;
pub mod streamdeck;
pub mod uac;

pub(crate) mod io {
    use std::io::{Error, Result};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_IO_PENDING, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT};
    use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, SetEvent};

    pub fn err(e: windows::core::Error) -> Error {
        Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32)
    }

    /// An event handle that closes itself.
    pub struct Event(pub HANDLE);
    // SAFETY: an event handle may be used from any thread.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}

    impl Event {
        pub fn new(manual_reset: bool) -> Result<Event> {
            // SAFETY: plain event creation.
            unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()).map(Event).map_err(err) }
        }
        pub fn set(&self) {
            // SAFETY: the handle is valid for the life of `self`.
            unsafe {
                let _ = SetEvent(self.0);
            }
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: closed once, here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// A pipe or file handle that can cross threads.
    #[derive(Clone, Copy)]
    pub struct Handle(pub HANDLE);
    // SAFETY: handles are plain numbers to the kernel.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}

    impl Handle {
        pub fn close(self) {
            // SAFETY: the caller closes a handle it owns, once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    /// Runs one overlapped read or write to the end. `start` gets the OVERLAPPED to pass to ReadFile/WriteFile.
    pub fn run_overlapped(h: HANDLE, start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>) -> Result<u32> {
        let ev = Event::new(true)?;
        let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
        if let Err(e) = start(&mut ov) {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err(e));
            }
        }
        let mut n = 0u32;
        // SAFETY: `ov` and `n` outlive the call; bWait = true returns only when the operation ended.
        unsafe { GetOverlappedResult(h, &ov, &mut n, true).map_err(err)? };
        Ok(n)
    }

    fn token_user_sid() -> Result<String> {
        // SAFETY: standard two-step TOKEN_USER query; the buffer is aligned for TOKEN_USER by using u64 storage.
        unsafe {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(err)?;
            let mut need = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut need);
            let mut buf = vec![0u64; (need as usize).div_ceil(8).max(1)];
            let r = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), need, &mut need);
            let _ = CloseHandle(token);
            r.map_err(err)?;
            sid_to_string((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid)
        }
    }

    pub fn sid_to_string(sid: windows::Win32::Security::PSID) -> Result<String> {
        // SAFETY: ConvertSidToStringSidW allocates the string; we copy it and free it.
        unsafe {
            let mut p = PWSTR::null();
            ConvertSidToStringSidW(sid, &mut p).map_err(err)?;
            let s = p.to_string().unwrap_or_default();
            let _ = LocalFree(Some(HLOCAL(p.0 as *mut _)));
            Ok(s)
        }
    }

    /// The signed-in user's SID text, as the C# `WindowsIdentity.GetCurrent().User`.
    pub fn current_user_sid() -> Result<String> {
        token_user_sid()
    }

    /// Only this user may open the pipe; network logons are denied outright.
    pub fn pipe_sddl(user_sid: &str) -> String {
        format!("D:(D;;GA;;;NU)(A;;GA;;;{user_sid})")
    }

    /// One server instance of a duplex, overlapped, local-only byte pipe with the given SDDL as its access list.
    pub fn create_server_instance(name: &str, sddl: &str) -> Result<Handle> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let full: Vec<u16> = format!(r"\\.\pipe\{name}").encode_utf16().chain(Some(0)).collect();
        // SAFETY: the descriptor is freed after the pipe copied it; the name buffers outlive the calls.
        unsafe {
            let mut psd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(wide.as_ptr()), SDDL_REVISION_1, &mut psd, None).map_err(err)?;
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: psd.0, bInheritHandle: false.into() };
            let h = CreateNamedPipeW(
                PCWSTR(full.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                4096,
                4096,
                0,
                Some(&sa),
            );
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            if h.is_invalid() {
                return Err(Error::last_os_error());
            }
            Ok(Handle(h))
        }
    }
}
