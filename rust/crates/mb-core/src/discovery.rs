//! "네트워크에서 찾기": the request and reply bytes on UDP. The sockets live in the app.
//! The finder broadcasts `REQUEST` once; every receiving PC answers with one JSON line. The game PC never answers.

use serde::{Deserialize, Serialize};

/// UDP port the receiving PCs listen on (same number as the TCP port).
pub const PORT: u16 = 24850;
pub const REQUEST: &[u8] = b"MBFIND1\n";

/// One receiving PC that answered; its address is where the reply came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    #[serde(rename = "pcId")]
    pub pc_id: String,
    pub name: String,
    pub build: String,
}

pub fn is_request(b: &[u8]) -> bool {
    b == REQUEST
}

/// The name starts as the computer name, like the PC table does for a found PC.
pub fn reply_bytes(pc_id: &str, build: &str) -> Vec<u8> {
    let f = Found { pc_id: pc_id.into(), name: pc_id.into(), build: build.into() };
    let mut b = serde_json::to_vec(&f).unwrap_or_default();
    b.push(b'\n');
    b
}

/// None for anything that is not a reply (never panics).
pub fn parse_reply(b: &[u8]) -> Option<Found> {
    let f: Found = serde_json::from_slice(b).ok()?;
    (!f.pc_id.is_empty()).then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_round_trip() {
        assert!(is_request(REQUEST));
        let b = reply_bytes("STREAM-PC", "1.0.0+20261223.0100");
        assert_eq!(b.last(), Some(&b'\n'), "one line");
        assert_eq!(parse_reply(&b), Some(Found { pc_id: "STREAM-PC".into(), name: "STREAM-PC".into(), build: "1.0.0+20261223.0100".into() }));
        let odd = reply_bytes("한글\"PC\\", "b");
        assert_eq!(parse_reply(&odd).map(|f| f.pc_id), Some("한글\"PC\\".into()));
    }

    #[test]
    fn parse_reply_rejects_garbage() {
        for b in [&b""[..], b"MBFIND1\n", b"not json", b"[1]", b"{}", b"{\"pcId\":\"\",\"name\":\"a\",\"build\":\"b\"}", b"{\"pcId\":1,\"name\":\"a\",\"build\":\"b\"}", b"{\"pcId\":\"a\"}", &[0xff, 0xfe]] {
            assert_eq!(parse_reply(b), None, "{:?}", String::from_utf8_lossy(b));
        }
        assert!(!is_request(b"MBFIND2\n"));
        assert!(!is_request(b"{\"pcId\":\"a\"}"));
    }
}
