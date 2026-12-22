//! The Rust codec must produce the same bytes as the C# `MessageCodec` (run through `CompatPeer`).

use mb_core::layout::monitor_info::MonitorInfo;
use mb_core::protocol::codec::{decode, encode};
use mb_core::protocol::messages::{HotkeyConfig, HotkeyRequest, Message, MouseButtonKind};
use std::process::Command;

const ID: [u8; 16] = [0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55];

fn mon(pc: &str, w: i32, h: i32, scale: f64) -> MonitorInfo {
    MonitorInfo { pc_id: pc.into(), device_name: r"\\.\DISPLAY1".into(), width: w, height: h, os_x: 0, os_y: 0, scale }
}

fn samples() -> Vec<(&'static str, Message)> {
    use Message as M;
    vec![
        ("monitor_list", M::MonitorList(vec![mon("stream", 1920, 1080, 1.0), mon("game", 2560, 1440, 1.25)])),
        ("monitor_list_empty", M::MonitorList(vec![])),
        ("cursor_enter", M::CursorEnter { os_x: -5, os_y: 1079 }),
        ("cursor_move", M::CursorMove { os_x: 1920, os_y: 7 }),
        ("cursor_leave", M::CursorLeave),
        ("mouse_button", M::MouseButton { button: MouseButtonKind::X2, down: true }),
        ("mouse_wheel", M::MouseWheel { horizontal: true, delta: -120 }),
        ("key_ext", M::Key { scan_code: 0x1D, extended: true, down: false, vk: 0 }),
        ("key_vk", M::Key { scan_code: 0x72, extended: false, down: true, vk: 0x15 }),
        ("release_all", M::ReleaseAll),
        ("clipboard_text_korean", M::ClipboardText("한글 text 😀".into())),
        ("clipboard_text_127", M::ClipboardText("a".repeat(127))),
        ("clipboard_text_128", M::ClipboardText("a".repeat(128))),
        ("clipboard_text_16384", M::ClipboardText("a".repeat(16384))),
        ("clipboard_image", M::ClipboardImage(vec![0x89, 0x50, 0x4E, 0x47])),
        ("file_offer_start", M::FileOfferStart { id: ID, total_bytes: 123_456_789_012, count: 3 }),
        ("file_entry", M::FileEntry { id: ID, relative_path: "녹화 2026.mkv".into(), is_directory: false, length: 42 }),
        ("file_chunk", M::FileChunk { id: ID, data: vec![1, 2, 3] }),
        ("file_offer_end", M::FileOfferEnd(ID)),
        ("file_cancel", M::FileCancel(ID)),
        ("ping", M::Ping),
        ("highlight", M::Highlight),
        ("peer_settings", M::PeerSettings { file_limit_mb: 500 }),
        ("file_list_offer", M::FileListOffer { id: ID, count: 3, total_bytes: 74_732_929_434, first_name: "녹화 2026.mkv".into() }),
        ("file_request", M::FileRequest(ID)),
        ("hello", M::Hello { build: "0.1.0+202611140030".into() }),
        ("peer_speed", M::PeerSpeed { mbps: 30 }),
        ("hotkey_config", M::HotkeyConfig(HotkeyConfig { lock: "Scroll".into(), quick: "Ctrl+Alt+Oem3".into() })),
        ("hotkey_request", M::HotkeyRequest(HotkeyRequest { quick: true })),
        ("peer_state", M::PeerState { locked: true, remote: false }),
        ("unknown", M::Unknown(200)),
    ]
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn peer_output(args: &[&str]) -> String {
    let project = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compat/CompatPeer");
    let out = Command::new("dotnet")
        .args(["run", "--project", project, "-c", "Release", "--"])
        .args(args)
        .output()
        .expect("dotnet must be installed to run the compat tests");
    assert!(out.status.success(), "CompatPeer failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn matches_csharp_bytes() {
    let theirs = peer_output(&["encode-samples"]);
    let mut seen = 0;
    for line in theirs.lines() {
        let (name, bytes) = line.split_once(' ').unwrap();
        let (_, msg) = samples().into_iter().find(|(n, _)| *n == name).unwrap_or_else(|| panic!("no Rust sample for {name}"));
        assert_eq!(hex(&encode(&msg)), bytes, "{name}: Rust encode differs from C#");
        let raw: Vec<u8> = (0..bytes.len()).step_by(2).map(|i| u8::from_str_radix(&bytes[i..i + 2], 16).unwrap()).collect();
        let back = decode(&raw).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(hex(&encode(&back)), bytes, "{name}: decode then encode differs");
        seen += 1;
    }
    assert_eq!(seen, samples().len(), "C# and Rust sample lists differ");
}
