//! "네트워크에서 찾기": the request and reply bytes on UDP. The sockets live in the app.
//! The finder broadcasts `REQUEST` once; every receiving PC answers with one JSON line. The game PC never answers.

use serde::{Deserialize, Serialize};

// The receiving PCs answer on UDP at the configured port number (24850 by default).
const PREFIX: &[u8] = b"MBFIND1\n";
/// Padded with zeros so a reply is never larger than the request: a forged source address gains nothing.
pub const REQUEST_LEN: usize = 256;
pub const REQUEST: &[u8; REQUEST_LEN] = &{
    let mut b = [0u8; REQUEST_LEN];
    let mut i = 0;
    while i < PREFIX.len() {
        b[i] = PREFIX[i];
        i += 1;
    }
    b
};
/// Longest `pc_id` and name kept from a reply.
const MAX_CHARS: usize = 64;

/// One receiving PC that answered; its address is where the reply came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    #[serde(rename = "pcId")]
    pub pc_id: String,
    pub name: String,
    pub build: String,
}

pub fn is_request(b: &[u8]) -> bool {
    b.len() >= REQUEST_LEN && b.starts_with(PREFIX)
}

/// The name starts as the computer name, like the PC table does for a found PC.
pub fn reply_bytes(pc_id: &str, name: &str, build: &str) -> Vec<u8> {
    let f = Found { pc_id: pc_id.into(), name: name.into(), build: build.into() };
    let mut b = serde_json::to_vec(&f).unwrap_or_default();
    b.push(b'\n');
    b
}

/// None for anything that is not a reply (never panics). The name is cut to 64 characters without control
/// characters, and is the `pc_id` when nothing is left; a `pc_id` longer than 64 or with control characters is refused.
pub fn parse_reply(b: &[u8]) -> Option<Found> {
    let mut f: Found = serde_json::from_slice(b).ok()?;
    if f.pc_id.is_empty() || f.pc_id.chars().count() > MAX_CHARS || f.pc_id.chars().any(char::is_control) {
        return None;
    }
    f.name = f.name.chars().filter(|c| !c.is_control()).take(MAX_CHARS).collect::<String>().trim().to_string();
    if f.name.is_empty() {
        f.name = f.pc_id.clone();
    }
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_round_trip() {
        assert!(is_request(REQUEST));
        let b = reply_bytes("STREAM-PC", "편집컴", "1.0.0+20261223.0100");
        assert_eq!(b.last(), Some(&b'\n'), "one line");
        assert_eq!(parse_reply(&b), Some(Found { pc_id: "STREAM-PC".into(), name: "편집컴".into(), build: "1.0.0+20261223.0100".into() }));
        let odd = reply_bytes("한글\"PC\\", "", "b");
        assert_eq!(parse_reply(&odd).map(|f| f.pc_id), Some("한글\"PC\\".into()));
    }

    #[test]
    fn parse_reply_rejects_garbage() {
        for b in [&b""[..], b"MBFIND1\n", b"not json", b"[1]", b"{}", b"{\"pcId\":\"\",\"name\":\"a\",\"build\":\"b\"}", b"{\"pcId\":1,\"name\":\"a\",\"build\":\"b\"}", b"{\"pcId\":\"a\"}", &[0xff, 0xfe]] {
            assert_eq!(parse_reply(b), None, "{:?}", String::from_utf8_lossy(b));
        }
        assert!(!is_request(b"MBFIND2\n"));
        assert!(!is_request(b"MBFIND1\n"), "unpadded: a reply would be larger");
        assert!(!is_request(b"{\"pcId\":\"a\"}"));
    }

    #[test]
    fn request_is_padded_and_never_smaller_than_a_reply() {
        assert_eq!(REQUEST.len(), 256);
        assert!(REQUEST.starts_with(b"MBFIND1\n") && REQUEST[8..].iter().all(|&b| b == 0));
        assert!(is_request(REQUEST));
        assert!(!is_request(&REQUEST[..255]));
        // A Windows computer name is at most 15 characters; this PC's own name at most MAX_NAME_CHARS.
        let name = "한".repeat(crate::config::AppConfig::MAX_NAME_CHARS);
        assert!(reply_bytes(&"한".repeat(15), &name, "1.0.0+20261223.0100").len() <= REQUEST.len());
    }

    #[test]
    fn parse_reply_cleans_the_name_and_checks_the_pc_id() {
        let reply = |id: &str, name: &str| serde_json::to_vec(&Found { pc_id: id.into(), name: name.into(), build: "b".into() }).unwrap();
        let f = parse_reply(&reply("PC1", &"가".repeat(100))).unwrap();
        assert_eq!(f.name.chars().count(), 64);
        assert_eq!(parse_reply(&reply("PC1", "a\u{0}b\nc\u{1b}")).unwrap().name, "abc");
        assert_eq!(parse_reply(&reply("PC1", "\r\n\t")).unwrap().name, "PC1", "nothing left: the pc_id");
        assert_eq!(parse_reply(&reply("PC1", "")).unwrap().name, "PC1");
        assert!(parse_reply(&reply(&"P".repeat(64), "n")).is_some());
        assert_eq!(parse_reply(&reply(&"P".repeat(65), "n")), None);
        assert_eq!(parse_reply(&reply("P\nC", "n")), None);
        assert_eq!(parse_reply(&reply("P\u{7f}C", "n")), None);
    }
}
