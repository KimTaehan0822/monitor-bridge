//! Only the messages the config module needs so far; the protocol task adds the rest.

/// Game PC tells the stream PC which keys lock and quick-switch (empty = not used).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub lock: String,
    pub quick: String,
}

/// Stream PC asks the game PC to lock (`quick == false`) or quick-switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyRequest {
    pub quick: bool,
}
