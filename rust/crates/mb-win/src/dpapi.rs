//! Windows DPAPI: text sealed here opens only on this PC under the same Windows account.
//! Raw calls into crypt32 (same as the C# build) so no extra crate is needed.

use base64::{engine::general_purpose::STANDARD, Engine};
use mb_core::config::Vault;
use std::ffi::c_void;

#[repr(C)]
struct Blob {
    size: u32,
    data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(data_in: *const Blob, description: *const u16, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, data_out: *mut Blob) -> i32;
    fn CryptUnprotectData(data_in: *const Blob, description: *mut *mut u16, entropy: *const Blob, reserved: *const c_void, prompt: *const c_void, flags: u32, data_out: *mut Blob) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;

pub struct Dpapi;

fn run(input: &[u8], protect: bool) -> Option<Vec<u8>> {
    let inp = Blob { size: input.len() as u32, data: input.as_ptr() as *mut u8 };
    let mut out = Blob { size: 0, data: std::ptr::null_mut() };
    let desc: Vec<u16> = "Monitor Bridge\0".encode_utf16().collect();
    let nil = std::ptr::null();
    // SAFETY: blobs outlive the calls; DPAPI only reads `inp`, and `out.data` is freed with LocalFree as documented.
    unsafe {
        let ok = if protect {
            CryptProtectData(&inp, desc.as_ptr(), nil as *const Blob, nil, nil, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&inp, std::ptr::null_mut(), nil as *const Blob, nil, nil, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            return None;
        }
        let v = std::slice::from_raw_parts(out.data, out.size as usize).to_vec();
        LocalFree(out.data as *mut c_void);
        Some(v)
    }
}

impl Vault for Dpapi {
    /// Empty string when sealing failed (`AppConfig::save` turns that into an error).
    fn protect(&self, text: &str) -> String {
        run(text.as_bytes(), true).map(|b| STANDARD.encode(b)).unwrap_or_default()
    }

    fn try_unprotect(&self, sealed: &str) -> Option<String> {
        let data = STANDARD.decode(sealed).ok()?;
        String::from_utf8(run(&data, false)?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let sealed = Dpapi.protect("비밀번호 pw");
        assert!(!sealed.is_empty());
        assert_ne!(sealed, "비밀번호 pw");
        assert_eq!(Dpapi.try_unprotect(&sealed).as_deref(), Some("비밀번호 pw"));
        assert_eq!(Dpapi.try_unprotect("not base64 !!"), None);
        assert_eq!(Dpapi.try_unprotect("aGVsbG8="), None); // valid base64, not sealed
    }

    #[test]
    fn empty_text_roundtrips() {
        let sealed = Dpapi.protect("");
        assert_eq!(Dpapi.try_unprotect(&sealed).as_deref(), Some(""));
    }
}
