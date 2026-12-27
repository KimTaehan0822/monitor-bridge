use crate::layout::monitor_info::Placement;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

/// Seals and opens the password on disk (DPAPI on Windows, see `mb_win::dpapi`).
pub trait Vault {
    fn protect(&self, text: &str) -> String;
    /// `None` when the text was sealed on another PC or account, or is not sealed text at all.
    fn try_unprotect(&self, sealed: &str) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Role {
    #[default]
    Host,
    Receiver,
}

/// One receiving PC the game PC connects to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct PcConfig {
    pub name: String,
    /// Host name or IP, optionally `:port` (see `Peer::endpoint`).
    pub address: String,
    pub hotkey: String,
}

/// The PC table as saved. `port` is the configured port (an address without `:port` uses it). Each PC is one
/// endpoint ("pc3" and "pc3:24850" are the same PC); its file port is one above, so 65535 cannot be used.
pub fn validate_pcs(pcs: &[PcConfig], port: u16) -> Result<(), String> {
    let mut seen = Vec::new();
    for pc in pcs {
        if pc.address.trim().is_empty() {
            return Err("주소를 넣어 주세요.".into());
        }
        if pc.name.trim().is_empty() {
            return Err("PC 이름을 넣어 주세요.".into());
        }
        let peer = crate::peers::Peer { name: String::new(), address: pc.address.clone(), hotkey: String::new() };
        let (host, p) = peer.endpoint(port);
        if p > AppConfig::MAX_PORT {
            return Err(PORT_TOO_HIGH.into());
        }
        let endpoint = (host.to_lowercase(), p);
        if seen.contains(&endpoint) {
            return Err("같은 주소가 두 번 들어 있어요.".into());
        }
        seen.push(endpoint);
    }
    if pcs.len() > AppConfig::MAX_PCS {
        return Err("PC는 메인컴 말고 3대까지 연결할 수 있어요.".into());
    }
    Ok(())
}

pub const PORT_TOO_HIGH: &str = "포트는 65534까지 쓸 수 있어요. 파일은 그다음 번호를 써요.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppConfig {
    pub role: Role,
    pub password: String,
    /// The first PC's address, kept so a C# build still connects to it. Saving overwrites it from `pcs`.
    pub receiver_address: String,
    /// Receiving PCs, in order.
    pub pcs: Vec<PcConfig>,
    pub port: i32,
    /// Port of the file links between PCs; 0 = the port + 1. Every PC uses the same number.
    pub file_port: i32,
    pub lock_hotkey: String,
    pub quick_switch_hotkey: String,
    #[serde(rename = "FileSizeLimitMB")]
    pub file_size_limit_mb: i32,
    /// Most MB/s this PC sends files at; 0 = no limit.
    #[serde(rename = "FileSpeedLimitMBps")]
    pub file_speed_limit_mbps: i32,
    /// The "fast transfer" speed; `FileSpeedLimitMBps` is the normal one.
    #[serde(rename = "FileSpeedFastMBps")]
    pub file_speed_fast_mbps: i32,
    /// Main PC: switches between the two speeds; empty = not used.
    pub speed_hotkey: String,
    pub auto_start: bool,
    pub placements: Vec<Placement>,
    /// Stream PC: hide its cursor while the game PC's cursor is elsewhere.
    pub hide_receiver_cursor: bool,
    pub stream_deck_plugin: bool,
    /// Game PC: lock the cursor here as soon as the app starts.
    pub start_locked: bool,
    /// Game PC: the cursor also crosses gaps and edges that stick out (C# builds ignore the key).
    pub edge_assist: bool,
    /// Password sealed on disk, 8+ characters, lockout after wrong tries. Both PCs must match.
    pub enhanced_security: bool,
    /// Window theme: "Dark", "Light" or "System" (ruling R13; C# builds ignore the key).
    pub theme: String,
    /// This PC's own name; empty shows the role's word ("메인컴" / "서브컴퓨터").
    pub pc_name: String,
    #[serde(skip)]
    password_unreadable: bool,
    /// The file as read, so keys this build does not know survive a save (a C# build can still read them).
    #[serde(skip)]
    raw: Map<String, Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            role: Role::Host,
            password: String::new(),
            receiver_address: String::new(),
            pcs: Vec::new(),
            port: 24850,
            file_port: 0,
            lock_hotkey: "Scroll".into(),
            quick_switch_hotkey: "Ctrl+Alt+Oem3".into(),
            file_size_limit_mb: 500,
            file_speed_limit_mbps: 30,
            file_speed_fast_mbps: 0,
            speed_hotkey: String::new(),
            auto_start: false,
            placements: Vec::new(),
            hide_receiver_cursor: true,
            stream_deck_plugin: false,
            start_locked: false,
            edge_assist: true,
            enhanced_security: false,
            theme: "Dark".into(),
            pc_name: String::new(),
            password_unreadable: false,
            raw: Map::new(),
        }
    }
}

impl AppConfig {
    pub const ENHANCED_MIN_PASSWORD: usize = 8;
    /// Receiving PCs, the game PC not counted.
    pub const MAX_PCS: usize = 3;
    /// A name this long still fits a discovery reply inside the 256-byte request.
    pub const MAX_NAME_CHARS: usize = 32;
    /// The file port is the configured port + 1.
    pub const MAX_PORT: u16 = 65534;

    /// The file link port in use: the one set, or the port + 1.
    pub fn file_port_in_use(&self) -> u16 {
        match u16::try_from(self.file_port) {
            Ok(p) if p > 0 => p,
            _ => u16::try_from(self.port).unwrap_or(24850).saturating_add(1),
        }
    }

    /// This PC's file speed in the given mode.
    pub fn speed_for(&self, fast: bool) -> i32 {
        if fast { self.file_speed_fast_mbps } else { self.file_speed_limit_mbps }
    }

    /// The name this PC shows for itself.
    pub fn own_name(&self) -> String {
        match self.pc_name.trim() {
            "" if self.role == Role::Host => "메인컴".into(),
            "" => "서브컴퓨터".into(),
            n => n.chars().filter(|c| !c.is_control()).take(Self::MAX_NAME_CHARS).collect(),
        }
    }

    /// The sealed password could not be opened here (config copied from another PC or account).
    pub fn password_unreadable(&self) -> bool {
        self.password_unreadable
    }

    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
        base.join("MonitorBridge").join("config.json")
    }

    /// Missing file gives defaults; a corrupt file is moved to .bak and defaults are returned.
    pub fn load(path: &Path, vault: &dyn Vault) -> AppConfig {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return AppConfig::default(),
            Err(e) => {
                note(&format!("설정 파일을 읽지 못했어요: {e}"));
                set_aside(path);
                return AppConfig::default();
            }
        };
        let parsed = String::from_utf8(bytes).ok().and_then(|text| {
            let v = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok()?;
            let cfg = if v.is_null() { AppConfig::default() } else { serde_json::from_value::<AppConfig>(v.clone()).ok()? };
            Some((cfg, v))
        });
        let Some((mut cfg, v)) = parsed else {
            note("설정 파일이 깨져서 .bak으로 옮겼어요");
            set_aside(path);
            return AppConfig::default();
        };
        if let Value::Object(map) = v {
            if let Some(Value::String(s)) = map.get("ProtectedPassword").filter(|s| s.as_str().is_some_and(|s| !s.is_empty())) {
                let plain = vault.try_unprotect(s);
                cfg.password_unreadable = plain.is_none();
                cfg.password = plain.unwrap_or_default();
            }
            if !map.contains_key("Pcs") && !cfg.receiver_address.is_empty() {
                cfg.pcs = vec![PcConfig { name: "서브컴퓨터".into(), address: cfg.receiver_address.clone(), hotkey: String::new() }];
            }
            // Saving mirrors the first PC into ReceiverAddress, so a mismatch means an older build changed it.
            if let Some(first) = cfg.pcs.first_mut().filter(|_| !cfg.receiver_address.is_empty()) {
                first.address = cfg.receiver_address.clone();
            }
            cfg.raw = map;
        }
        cfg
    }

    pub fn save(&self, path: &Path, vault: &dyn Vault) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut map = self.raw.clone();
        let Value::Object(known) = serde_json::to_value(self)? else { unreachable!() };
        map.extend(known);
        map.insert("ReceiverAddress".into(), self.pcs.first().map_or("", |p| &p.address).into());
        map.remove("ProtectedPassword");
        if self.enhanced_security {
            let sealed = vault.protect(&self.password);
            if sealed.is_empty() {
                return Err(io::Error::other("비밀번호를 암호화하지 못했어요"));
            }
            map.insert("Password".into(), "".into()); // older builds read this one; empty makes them ask for the password
            map.insert("ProtectedPassword".into(), sealed.into());
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(&Value::Object(map))?)?;
        std::fs::rename(tmp, path)
    }
}

/// Tests must not write to the real log.
fn note(msg: &str) {
    if !cfg!(test) {
        crate::log::error(msg);
    }
}

/// Keep the unusable file as `.bak` so a later save can never destroy the only copy.
fn set_aside(path: &Path) {
    let mut bak = path.as_os_str().to_owned();
    bak.push(".bak");
    if let Err(e) = std::fs::rename(path, &bak).or_else(|_| std::fs::copy(path, &bak).map(|_| ())) {
        note(&format!("설정 파일을 .bak으로 옮기지 못했어요: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not real encryption: "sealed:" + text, so tests need no Windows.
    struct Fake;
    impl Vault for Fake {
        fn protect(&self, t: &str) -> String { format!("sealed:{t}") }
        fn try_unprotect(&self, s: &str) -> Option<String> { s.strip_prefix("sealed:").map(String::from) }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mb-cfg-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn pc(name: &str, address: &str) -> PcConfig {
        PcConfig { name: name.into(), address: address.into(), hotkey: String::new() }
    }

    #[test]
    fn migrates_receiver_address_to_pcs() {
        let p = dir("mig").join("config.json");
        std::fs::write(&p, r#"{"ReceiverAddress":"192.168.0.5"}"#).unwrap();
        assert_eq!(AppConfig::load(&p, &Fake).pcs, vec![pc("서브컴퓨터", "192.168.0.5")]);
        std::fs::write(&p, r#"{"ReceiverAddress":"192.168.0.5","Pcs":[]}"#).unwrap();
        assert!(AppConfig::load(&p, &Fake).pcs.is_empty()); // a saved empty list stays empty
    }

    #[test]
    fn older_build_address_change_wins() {
        let p = dir("older").join("config.json");
        let load = |address: &str| {
            let text = format!(r#"{{"ReceiverAddress":"{address}","Pcs":[{{"Name":"거실","Address":"192.168.0.5","Hotkey":"F9"}},{{"Address":"b"}}]}}"#);
            std::fs::write(&p, text).unwrap();
            AppConfig::load(&p, &Fake).pcs
        };
        let first = |a: &str| PcConfig { hotkey: "F9".into(), ..pc("거실", a) };
        assert_eq!(load("192.168.0.9"), [first("192.168.0.9"), pc("", "b")]);
        assert_eq!(load(""), [first("192.168.0.5"), pc("", "b")]);
    }

    #[test]
    fn saves_first_pc_as_receiver_address() {
        let p = dir("first").join("config.json");
        let pcs = vec![pc("서브컴퓨터", "10.0.0.1"), PcConfig { hotkey: "F9".into(), ..pc("노트북", "pc3") }];
        AppConfig { pcs: pcs.clone(), receiver_address: "old".into(), ..Default::default() }.save(&p, &Fake).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["ReceiverAddress"], "10.0.0.1");
        assert_eq!(v["Pcs"][1], serde_json::json!({ "Name": "노트북", "Address": "pc3", "Hotkey": "F9" }));
        assert_eq!(AppConfig::load(&p, &Fake).pcs, pcs);
        AppConfig { receiver_address: "old".into(), ..Default::default() }.save(&p, &Fake).unwrap();
        assert_eq!(AppConfig::load(&p, &Fake).receiver_address, "");
    }

    #[test]
    fn validate_rejects_duplicate_and_too_many() {
        let err = |a: &[&str]| validate_pcs(&a.iter().map(|a| pc("x", a)).collect::<Vec<_>>(), 24850).err();
        assert_eq!(err(&[]), None);
        assert_eq!(err(&["a", "b", "c"]), None);
        assert_eq!(err(&["a", " "]).as_deref(), Some("주소를 넣어 주세요."));
        assert_eq!(err(&["PC3", " pc3 "]).as_deref(), Some("같은 주소가 두 번 들어 있어요."));
        assert_eq!(err(&["pc3", "PC3:24850"]).as_deref(), Some("같은 주소가 두 번 들어 있어요.")); // same endpoint
        assert_eq!(err(&["pc3", "pc3:24860"]), None);
        assert_eq!(err(&["pc3:65535"]).as_deref(), Some(PORT_TOO_HIGH));
        assert_eq!(err(&["pc3:65534"]), None);
        assert_eq!(validate_pcs(&[pc("x", "pc3")], 65535).err().as_deref(), Some(PORT_TOO_HIGH));
        assert_eq!(validate_pcs(&[pc(" ", "pc3")], 24850).err().as_deref(), Some("PC 이름을 넣어 주세요."));
        assert_eq!(err(&["a", "b", "c", "d"]).as_deref(), Some("PC는 메인컴 말고 3대까지 연결할 수 있어요."));
    }

    #[test]
    fn theme_defaults_dark_and_round_trips() {
        let p = dir("theme").join("config.json");
        assert_eq!(AppConfig::default().theme, "Dark");
        AppConfig { theme: "Light".into(), ..Default::default() }.save(&p, &Fake).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("\"Theme\": \"Light\""));
        assert_eq!(AppConfig::load(&p, &Fake).theme, "Light");
    }

    #[test]
    fn load_missing_file_returns_defaults() {
        let c = AppConfig::load(&dir("missing").join("none.json"), &Fake);
        assert_eq!(c.port, 24850);
        assert_eq!(c.lock_hotkey, "Scroll");
        assert_eq!(c.quick_switch_hotkey, "Ctrl+Alt+Oem3");
        assert_eq!(c.file_size_limit_mb, 500);
        assert_eq!(c.file_speed_limit_mbps, 30);
        assert_eq!(c.role, Role::Host);
        assert!(c.hide_receiver_cursor);
        assert!(!c.stream_deck_plugin);
        assert!(!c.start_locked); // older configs keep starting unlocked
        assert!(c.edge_assist);
    }

    #[test]
    fn save_load_round_trip() {
        let p = dir("rt").join("sub/config.json");
        let mut c = AppConfig {
            role: Role::Receiver, password: "pw".into(), pcs: vec![pc("서브컴퓨터", "192.168.0.5")],
            auto_start: true, file_speed_limit_mbps: 0, stream_deck_plugin: true, start_locked: true,
            file_speed_fast_mbps: 80, speed_hotkey: "Ctrl+F11".into(), edge_assist: false,
            ..Default::default()
        };
        c.placements.push(Placement { key: "game/X".into(), x: 10, y: -20 });
        c.save(&p, &Fake).unwrap();
        let back = AppConfig::load(&p, &Fake);
        assert_eq!(back.role, Role::Receiver);
        assert_eq!(back.password, "pw");
        assert_eq!(back.receiver_address, "192.168.0.5");
        assert!(back.auto_start && back.stream_deck_plugin && back.start_locked && !back.edge_assist);
        assert_eq!(back.file_speed_limit_mbps, 0); // 0 = no limit, kept as chosen
        assert_eq!((back.file_speed_fast_mbps, back.speed_hotkey.as_str()), (80, "Ctrl+F11"));
        assert_eq!(back.placements, vec![Placement { key: "game/X".into(), x: 10, y: -20 }]);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"Role\": \"Receiver\"") && text.contains("\"FileSizeLimitMB\": 500") && text.contains("\"FileSpeedLimitMBps\": 0"));
        assert!(text.contains("\"FileSpeedFastMBps\": 80") && text.contains("\"SpeedHotkey\": \"Ctrl+F11\""));
        assert!(!text.starts_with('\u{feff}'));
    }

    #[test]
    fn save_load_empty_hotkeys_stay_empty() {
        let p = dir("hk").join("hk.json");
        AppConfig { lock_hotkey: "".into(), quick_switch_hotkey: "".into(), ..Default::default() }.save(&p, &Fake).unwrap();
        let back = AppConfig::load(&p, &Fake);
        assert_eq!(back.lock_hotkey, ""); // "not used", not the default Scroll Lock
        assert_eq!(back.quick_switch_hotkey, "");
    }

    #[test]
    fn speed_for_picks_the_mode_value() {
        let mut c = AppConfig::default();
        assert_eq!((c.speed_for(false), c.speed_for(true), c.speed_hotkey.as_str()), (30, 0, ""));
        c.file_speed_fast_mbps = 90;
        assert_eq!((c.speed_for(false), c.speed_for(true)), (30, 90));
    }

    #[test]
    fn defaults_speed_is_30() {
        assert_eq!(AppConfig::default().file_speed_limit_mbps, 30);
    }

    #[test]
    fn load_old_file_without_speed_uses_30() {
        let p = dir("old").join("old.json");
        std::fs::write(&p, r#"{ "Role": "Receiver", "FileSizeLimitMB": 800 }"#).unwrap();
        let back = AppConfig::load(&p, &Fake);
        assert_eq!(back.file_size_limit_mb, 800);
        assert_eq!(back.file_speed_limit_mbps, 30); // not 0, which would mean no limit
    }

    #[test]
    fn load_reads_file_with_bom() {
        let p = dir("bom").join("c.json");
        std::fs::write(&p, "\u{feff}{ \"Port\": 1234 }").unwrap();
        assert_eq!(AppConfig::load(&p, &Fake).port, 1234);
    }

    #[test]
    fn corrupt_file_moves_to_bak() {
        let p = dir("bad").join("config.json");
        std::fs::write(&p, "{ not json").unwrap();
        let c = AppConfig::load(&p, &Fake);
        assert_eq!(c.port, 24850);
        assert!(p.with_extension("json.bak").exists());
        assert!(!p.exists());
    }

    #[test]
    fn unknown_keys_are_kept() {
        let p = dir("unk").join("config.json");
        std::fs::write(&p, r#"{ "Port": 1, "FutureThing": { "a": [1, 2] }, "Other": "x" }"#).unwrap();
        let mut c = AppConfig::load(&p, &Fake);
        c.port = 2;
        c.save(&p, &Fake).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v["FutureThing"]["a"][1], 2);
        assert_eq!(v["Other"], "x");
        assert_eq!(v["Port"], 2);
    }

    #[test]
    fn korean_path_roundtrip() {
        let p = dir("kr").join("김태한").join("MonitorBridge").join("config.json");
        AppConfig { pcs: vec![pc("서브컴퓨터", "서브컴퓨터")], ..Default::default() }.save(&p, &Fake).unwrap();
        assert_eq!(AppConfig::load(&p, &Fake).receiver_address, "서브컴퓨터");
    }

    #[test]
    fn enhanced_saves_empty_password_and_sealed() {
        let p = dir("enh").join("config.json");
        AppConfig { enhanced_security: true, password: "longpassword".into(), ..Default::default() }.save(&p, &Fake).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"Password\": \"\""));
        assert!(text.contains("\"ProtectedPassword\": \"sealed:longpassword\""));
        let back = AppConfig::load(&p, &Fake);
        assert_eq!(back.password, "longpassword");
        assert!(!back.password_unreadable());
    }

    #[test]
    fn unreadable_sealed_password_is_flagged() {
        let p = dir("unr").join("config.json");
        std::fs::write(&p, r#"{ "EnhancedSecurity": true, "ProtectedPassword": "garbage" }"#).unwrap();
        let back = AppConfig::load(&p, &Fake);
        assert_eq!(back.password, "");
        assert!(back.password_unreadable());
    }

    #[test]
    fn file_port_is_the_one_set_or_the_port_plus_one() {
        let mut c = AppConfig::default();
        assert_eq!(c.file_port_in_use(), 24851);
        c.port = 30000;
        assert_eq!(c.file_port_in_use(), 30001);
        c.file_port = 40000;
        assert_eq!(c.file_port_in_use(), 40000);
        c.file_port = 70000; // not a port: automatic
        assert_eq!(c.file_port_in_use(), 30001);
    }

    #[test]
    fn own_name_falls_back_to_the_role_word() {
        let mut c = AppConfig::default();
        assert_eq!(c.own_name(), "메인컴");
        c.role = Role::Receiver;
        assert_eq!(c.own_name(), "서브컴퓨터");
        c.pc_name = "  편집컴\n ".into();
        assert_eq!(c.own_name(), "편집컴");
    }

    #[test]
    fn turning_enhanced_off_drops_the_sealed_copy() {
        let p = dir("off").join("config.json");
        std::fs::write(&p, r#"{ "ProtectedPassword": "sealed:old" }"#).unwrap();
        let mut c = AppConfig::load(&p, &Fake);
        c.password = "new".into();
        c.save(&p, &Fake).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains("ProtectedPassword"));
        assert!(text.contains("\"Password\": \"new\""));
    }

    #[test]
    fn invalid_utf8_file_is_kept_as_bak() {
        let p = dir("utf8").join("config.json");
        let bytes = [b'{', 0xFF, 0xFE, b'}'];
        std::fs::write(&p, bytes).unwrap();
        assert_eq!(AppConfig::load(&p, &Fake).port, 24850);
        assert_eq!(std::fs::read(p.with_extension("json.bak")).unwrap(), bytes);
    }

    #[test]
    fn failed_bak_move_keeps_the_original() {
        let d = dir("nobak");
        let p = d.join("config.json");
        std::fs::write(&p, "{ not json").unwrap();
        std::fs::create_dir(d.join("config.json.bak")).unwrap(); // makes the move fail
        assert_eq!(AppConfig::load(&p, &Fake).port, 24850);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{ not json");
    }
}
