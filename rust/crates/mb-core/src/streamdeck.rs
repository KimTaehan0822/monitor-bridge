//! What the Stream Deck buttons show, and the plugin's button lines (C# `BridgeState`, `PressParser`).

/// Link up, cursor locked on either PC, cursor on the stream PC; with a new game PC also every PC and which has the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeState {
    pub connected: bool,
    pub locked: bool,
    /// The cursor is on this receiving PC (on the game PC: on any receiving PC).
    pub remote: bool,
    /// (pc_id, name) from `PcList`, the game PC first; empty with an older game PC.
    pub pcs: Vec<(String, String)>,
    /// From `ActivePc`; empty with an older game PC.
    pub active_pc_id: String,
    /// The file transfer speed mode is fast (the same on every PC).
    pub fast: bool,
}

impl BridgeState {
    pub const OFFLINE: BridgeState = BridgeState { connected: false, locked: false, remote: false, pcs: Vec::new(), active_pc_id: String::new(), fast: false };

    /// One JSON line for the plugin. The first three keys are the old ones, unchanged (older plugins read only them):
    /// `{"connected":..,"locked":..,"active":"game"|"stream","pcs":[{"id":..,"name":..}],"activeId":..,"activeName":..,"fast":..}`.
    pub fn to_json_line(&self) -> String {
        let q = |s: &str| serde_json::Value::from(s).to_string();
        // "stream" = the cursor is not on the game PC (the list's first PC); without a list, as before.
        let stream = match self.pcs.first() {
            Some((game, _)) if !self.active_pc_id.is_empty() => *game != self.active_pc_id,
            _ => self.remote,
        };
        let pcs: Vec<String> = self.pcs.iter().map(|(id, name)| format!("{{\"id\":{},\"name\":{}}}", q(id), q(name))).collect();
        let active_name = self.pcs.iter().find(|p| p.0 == self.active_pc_id).map_or("", |p| p.1.as_str());
        format!(
            "{{\"connected\":{},\"locked\":{},\"active\":\"{}\",\"pcs\":[{}],\"activeId\":{},\"activeName\":{},\"fast\":{}}}\n",
            self.connected,
            self.locked,
            if stream { "stream" } else { "game" },
            pcs.join(","),
            q(&self.active_pc_id),
            q(active_name),
            self.fast
        )
    }
}

/// A Stream Deck button: lock, quick switch, "PC로 이동" to one PC, or "전송 속도".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Press {
    Lock,
    Quick,
    Goto(String),
    Speed,
}

/// `{"press":"lock"|"quick"|"speed"}` or `{"press":"goto","pc":"<pc_id>"}`; None for anything else (never panics).
pub fn parse_press(line: &str) -> Option<Press> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let o = v.as_object()?;
    match o.get("press")?.as_str()? {
        "quick" => Some(Press::Quick),
        "lock" => Some(Press::Lock),
        "speed" => Some(Press::Speed),
        "goto" => o.get("pc")?.as_str().filter(|p| !p.is_empty()).map(|p| Press::Goto(p.into())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_line_game() {
        let s = BridgeState { connected: true, locked: false, remote: false, ..BridgeState::OFFLINE };
        assert!(s.to_json_line().starts_with("{\"connected\":true,\"locked\":false,\"active\":\"game\","));
    }

    #[test]
    fn json_line_stream_locked() {
        let s = BridgeState { connected: true, locked: true, remote: true, ..BridgeState::OFFLINE };
        assert!(s.to_json_line().starts_with("{\"connected\":true,\"locked\":true,\"active\":\"stream\","));
    }

    #[test]
    fn offline_is_all_false() {
        assert_eq!(BridgeState::OFFLINE, BridgeState { connected: false, locked: false, remote: false, pcs: vec![], active_pc_id: String::new(), fast: false });
    }

    #[test]
    fn bridge_state_json_keeps_old_keys() {
        let pcs = vec![("GAME".to_string(), "메인컴".to_string()), ("RX1".to_string(), "송출 \"1\"".to_string()), ("RX2".to_string(), "편집".to_string())];
        // Cursor on another receiver: this PC's PeerState says not here, but it is not on the game PC either.
        let s = BridgeState { connected: true, locked: true, remote: false, pcs: pcs.clone(), active_pc_id: "RX2".into(), fast: false };
        let line = s.to_json_line();
        assert!(line.starts_with("{\"connected\":true,\"locked\":true,\"active\":\"stream\","), "{line}");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["pcs"], serde_json::json!([{"id":"GAME","name":"메인컴"},{"id":"RX1","name":"송출 \"1\""},{"id":"RX2","name":"편집"}]));
        assert_eq!(v["activeId"], "RX2");
        assert_eq!(v["activeName"], "편집");
        assert!(line.ends_with("}\n") && line.matches('\n').count() == 1, "{line}");
        let home = BridgeState { active_pc_id: "GAME".into(), remote: false, ..s.clone() };
        assert!(home.to_json_line().contains("\"active\":\"game\""));
        // An older game PC sends no list: the old keys keep their old values.
        for (st, old) in [
            (BridgeState { connected: true, locked: false, remote: false, ..BridgeState::OFFLINE }, "{\"connected\":true,\"locked\":false,\"active\":\"game\""),
            (BridgeState { connected: true, locked: true, remote: true, ..BridgeState::OFFLINE }, "{\"connected\":true,\"locked\":true,\"active\":\"stream\""),
            (BridgeState::OFFLINE, "{\"connected\":false,\"locked\":false,\"active\":\"game\""),
        ] {
            let l = st.to_json_line();
            assert!(l.starts_with(old), "{l}");
            assert!(l.contains("\"pcs\":[]") && l.contains("\"activeId\":\"\"") && l.contains("\"activeName\":\"\""), "{l}");
        }
    }

    #[test]
    fn json_line_ends_with_fast() {
        let pcs = vec![("GAME".to_string(), "메인컴".to_string())];
        let s = BridgeState { connected: true, locked: false, remote: false, pcs, active_pc_id: "GAME".into(), fast: true };
        assert_eq!(
            s.to_json_line(),
            "{\"connected\":true,\"locked\":false,\"active\":\"game\",\"pcs\":[{\"id\":\"GAME\",\"name\":\"메인컴\"}],\"activeId\":\"GAME\",\"activeName\":\"메인컴\",\"fast\":true}\n"
        );
        assert!(BridgeState::OFFLINE.to_json_line().ends_with(",\"fast\":false}\n"));
    }

    #[test]
    fn parse_press_goto() {
        assert_eq!(parse_press("{\"press\":\"goto\",\"pc\":\"RX1\"}"), Some(Press::Goto("RX1".into())));
        assert_eq!(parse_press("{\"press\":\"goto\"}"), None);
        assert_eq!(parse_press("{\"press\":\"goto\",\"pc\":\"\"}"), None);
        assert_eq!(parse_press("{\"press\":\"goto\",\"pc\":3}"), None);
    }

    #[test]
    fn parse() {
        for (line, expected) in [
            ("{\"press\":\"quick\"}", Some(Press::Quick)),
            ("{\"press\":\"lock\"}", Some(Press::Lock)),
            ("{\"press\":\"speed\"}", Some(Press::Speed)),
            ("{\"press\":\"x\"}", None),
            ("not json", None),
            ("", None),
            ("{\"other\":1}", None),
            ("{\"press\":1}", None),
            ("[1]", None),
        ] {
            assert_eq!(parse_press(line), expected, "{line}");
        }
    }
}
