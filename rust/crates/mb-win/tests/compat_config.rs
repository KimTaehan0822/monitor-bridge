//! A config saved by Rust (real DPAPI) must be read the same way by the C# `AppConfig` (through `CompatPeer`).

use mb_core::config::{AppConfig, PcConfig, Role};
use mb_core::layout::monitor_info::Placement;
use mb_win::dpapi::Dpapi;
use std::process::Command;

#[test]
fn csharp_reads_rust_config() {
    let dir = std::env::temp_dir().join(format!("mb-compat-config-{}", std::process::id()));
    let path = dir.join("config.json");
    let mut c = AppConfig::default();
    c.role = Role::Receiver;
    c.password = "pässword-한글-123".into();
    // C# reads only ReceiverAddress (the first PC) and must not choke on the Pcs list.
    let pc = |name: &str, address: &str| PcConfig { name: name.into(), address: address.into(), hotkey: "F9".into() };
    c.pcs = vec![pc("송출컴", "172.30.1.5"), pc("노트북", "172.30.1.9")];
    c.port = 31337;
    c.lock_hotkey = "Pause".into();
    c.quick_switch_hotkey = "Ctrl+F12".into();
    c.file_size_limit_mb = 123;
    c.file_speed_limit_mbps = 7;
    c.auto_start = true;
    c.placements = vec![Placement { key: "game/X".into(), x: 10, y: -20 }, Placement { key: "stream/Y".into(), x: 0, y: 1080 }];
    c.hide_receiver_cursor = false;
    c.stream_deck_plugin = true;
    c.start_locked = true;
    c.edge_assist = false; // unknown to C#
    c.enhanced_security = true;
    c.save(&path, &Dpapi).unwrap();

    let project = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compat/CompatPeer");
    let out = Command::new("dotnet")
        .args(["run", "--project", project, "-c", "Release", "--", "config-read"])
        .arg(&path)
        .output()
        .expect("dotnet must be installed to run the compat tests");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(out.status.success(), "CompatPeer failed: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8(out.stdout).unwrap();
    let expected = "Role=Receiver\nPassword=pässword-한글-123\nReceiverAddress=172.30.1.5\nPort=31337\nLockHotkey=Pause\n\
QuickSwitchHotkey=Ctrl+F12\nFileSizeLimitMB=123\nFileSpeedLimitMBps=7\nAutoStart=True\nPlacements=game/X,10,-20|stream/Y,0,1080\n\
HideReceiverCursor=False\nStreamDeckPlugin=True\nStartLocked=True\nEnhancedSecurity=True\nPasswordUnreadable=False\n";
    assert_eq!(text.replace("\r\n", "\n"), expected);
}
