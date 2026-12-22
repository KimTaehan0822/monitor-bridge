use super::hotkey::{Hotkey, HotkeyMatcher};
use crate::protocol::messages::{HotkeyConfig, HotkeyRequest};
use std::sync::Mutex;

/// Stream PC side: watches its own key events for the game PC's lock and quick-switch keys and turns a press
/// into a request for the game PC. `configure` and `on_key` may run on different threads.
#[derive(Default)]
pub struct HotkeyRelay {
    matchers: Mutex<(Option<HotkeyMatcher>, Option<HotkeyMatcher>)>,
}

impl HotkeyRelay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn configure(&self, c: &HotkeyConfig) {
        let make = |s: &str| Hotkey::parse(s).map(HotkeyMatcher::new);
        *self.matchers.lock().unwrap() = (make(&c.lock), make(&c.quick));
    }

    /// Feed every key event; returns the request to send when a hotkey was pressed, otherwise `None`.
    pub fn on_key(&self, vk: i32, down: bool) -> Option<HotkeyRequest> {
        let mut m = self.matchers.lock().unwrap();
        let lock_hit = m.0.as_mut().is_some_and(|x| x.on_key(vk, down));
        let quick_hit = m.1.as_mut().is_some_and(|x| x.on_key(vk, down));
        if lock_hit {
            Some(HotkeyRequest { quick: false })
        } else if quick_hit {
            Some(HotkeyRequest { quick: true })
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(lock: &str, quick: &str) -> HotkeyConfig {
        HotkeyConfig { lock: lock.into(), quick: quick.into() }
    }

    #[test]
    fn before_the_game_pc_sends_its_keys_nothing_fires() {
        assert_eq!(HotkeyRelay::new().on_key(0x91, true), None);
    }

    #[test]
    fn lock_key_asks_for_lock() {
        let r = HotkeyRelay::new();
        r.configure(&cfg("Scroll", "Ctrl+Alt+Oem3"));
        assert_eq!(r.on_key(0x91, true), Some(HotkeyRequest { quick: false }));
        assert_eq!(r.on_key(0x91, false), None);
    }

    #[test]
    fn quick_key_asks_for_quick_switch_only_with_its_modifiers() {
        let r = HotkeyRelay::new();
        r.configure(&cfg("Scroll", "Ctrl+Alt+Oem3"));
        assert_eq!(r.on_key(0xC0, true), None); // ` alone
        assert_eq!(r.on_key(0xC0, false), None);
        assert_eq!(r.on_key(0x11, true), None); // Ctrl (generic, as Stream Deck sends it)
        assert_eq!(r.on_key(0x12, true), None); // Alt
        assert_eq!(r.on_key(0xC0, true), Some(HotkeyRequest { quick: true }));
    }

    #[test]
    fn an_empty_quick_key_is_off() {
        let r = HotkeyRelay::new();
        r.configure(&cfg("Scroll", ""));
        assert_eq!(r.on_key(0x91, true), Some(HotkeyRequest { quick: false }));
        assert_eq!(r.on_key(0xC0, true), None);
    }
}
