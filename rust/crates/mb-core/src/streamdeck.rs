//! What the Stream Deck buttons show, and the plugin's button lines (C# `BridgeState`, `PressParser`).

/// Link up, cursor locked on either PC, cursor on the stream PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeState {
    pub connected: bool,
    pub locked: bool,
    pub remote: bool,
}

impl BridgeState {
    pub const OFFLINE: BridgeState = BridgeState { connected: false, locked: false, remote: false };

    /// One JSON line for the plugin: `{"connected":..,"locked":..,"active":"game"|"stream"}` (key order as C#).
    pub fn to_json_line(&self) -> String {
        format!(
            "{{\"connected\":{},\"locked\":{},\"active\":\"{}\"}}\n",
            self.connected,
            self.locked,
            if self.remote { "stream" } else { "game" }
        )
    }
}

/// true for quick switch, false for lock, None for anything else (never panics).
pub fn parse_quick(line: &str) -> Option<bool> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    match v.as_object()?.get("press")?.as_str()? {
        "quick" => Some(true),
        "lock" => Some(false),
        _ => None,
    }
}

/// Mirrors the C# `PressParser` name.
pub struct PressParser;

impl PressParser {
    pub fn parse_quick(line: &str) -> Option<bool> {
        parse_quick(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_line_game() {
        let s = BridgeState { connected: true, locked: false, remote: false };
        assert_eq!(s.to_json_line(), "{\"connected\":true,\"locked\":false,\"active\":\"game\"}\n");
    }

    #[test]
    fn json_line_stream_locked() {
        let s = BridgeState { connected: true, locked: true, remote: true };
        assert_eq!(s.to_json_line(), "{\"connected\":true,\"locked\":true,\"active\":\"stream\"}\n");
    }

    #[test]
    fn offline_is_all_false() {
        assert_eq!(BridgeState::OFFLINE, BridgeState { connected: false, locked: false, remote: false });
    }

    #[test]
    fn parse() {
        for (line, expected) in [
            ("{\"press\":\"quick\"}", Some(true)),
            ("{\"press\":\"lock\"}", Some(false)),
            ("{\"press\":\"x\"}", None),
            ("not json", None),
            ("", None),
            ("{\"other\":1}", None),
            ("{\"press\":1}", None),
            ("[1]", None),
        ] {
            assert_eq!(PressParser::parse_quick(line), expected, "{line}");
        }
    }
}
