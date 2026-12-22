//! Asks GitHub for the latest release over WinHTTP (C# `UpdateCheck`). Any failure (offline, rate limit,
//! no release) gives None.

use std::ffi::c_void;
use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

pub const REPO: &str = "KimTaehan0822/monitor-bridge";
const HOST: &str = "api.github.com";
const TIMEOUT_MS: i32 = 5000;
const MAX_BODY: usize = 1 << 20;

/// (tag, page url) from GitHub's `releases/latest` JSON.
pub fn parse_release(json: &str) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    Some((v.get("tag_name")?.as_str()?.to_string(), v.get("html_url")?.as_str()?.to_string()))
}

pub fn latest() -> Option<(String, String)> {
    parse_release(&get(&format!("/repos/{REPO}/releases/latest"))?)
}

pub fn latest_tag() -> Option<String> {
    latest().map(|(tag, _)| tag)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: closes a handle WinHTTP gave us, once.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn get(path: &str) -> Option<String> {
    let agent = wide(&format!("MonitorBridge/{}", env!("CARGO_PKG_VERSION"))); // GitHub refuses requests without one
    let host = wide(HOST);
    let path = wide(path);
    // SAFETY: every string is NUL-terminated and outlives the calls; each handle is closed by `Handle`.
    unsafe {
        let session = Handle(WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return None;
        }
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS).ok()?;
        let conn = Handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT as u16, 0));
        if conn.0.is_null() {
            return None;
        }
        let req = Handle(WinHttpOpenRequest(conn.0, w!("GET"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE));
        if req.0.is_null() {
            return None;
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json".encode_utf16().collect();
        WinHttpAddRequestHeaders(req.0, &headers, WINHTTP_ADDREQ_FLAG_ADD).ok()?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ok()?;
        let mut status = 0u32;
        let mut size = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as *mut c_void), &mut size, std::ptr::null_mut()).ok()?;
        if status != 200 {
            return None;
        }
        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n).ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > MAX_BODY {
                return None;
            }
        }
        String::from_utf8(body).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tag_and_url() {
        let json = r#"{"url":"x","tag_name":"v0.7.1","name":"v0.7.1","html_url":"https://github.com/KimTaehan0822/monitor-bridge/releases/tag/v0.7.1","draft":false}"#;
        assert_eq!(parse_release(json), Some(("v0.7.1".into(), "https://github.com/KimTaehan0822/monitor-bridge/releases/tag/v0.7.1".into())));
    }

    #[test]
    fn missing_or_bad_fields_give_none() {
        for json in [r#"{"message":"Not Found"}"#, r#"{"tag_name":"v1"}"#, r#"{"tag_name":1,"html_url":"u"}"#, "not json", "", "[]"] {
            assert_eq!(parse_release(json), None, "{json}");
        }
    }
}
