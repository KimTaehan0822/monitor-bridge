use std::fmt;

/// A key plus modifiers. Key names follow System.Windows.Forms.Keys (same text as the C# build's config).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub vk: i32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

const FIXED: &[(&str, i32)] = &[
    ("Scroll", 0x91), ("Pause", 0x13), ("Insert", 0x2D), ("Delete", 0x2E), ("Home", 0x24), ("End", 0x23),
    ("PageUp", 0x21), ("PageDown", 0x22), ("Space", 0x20), ("Tab", 0x09), ("Escape", 0x1B),
    ("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28),
    ("Oem3", 0xC0), ("OemMinus", 0xBD), ("Oemplus", 0xBB), ("Oem5", 0xDC), ("Oemcomma", 0xBC), ("OemPeriod", 0xBE),
];

fn lookup(name: &str) -> Option<i32> {
    if let Some(&(_, v)) = FIXED.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(v);
    }
    let l = name.to_ascii_lowercase();
    let num = |s: &str, max: i32| -> Option<i32> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) { return None; }
        s.parse().ok().filter(|n| *n <= max)
    };
    if l.len() == 1 && l.as_bytes()[0].is_ascii_lowercase() {
        return Some(l.to_ascii_uppercase().as_bytes()[0] as i32);
    }
    if let Some(r) = l.strip_prefix("numpad") {
        return if r.len() == 1 { num(r, 9).map(|n| 0x60 + n) } else { None };
    }
    if let Some(r) = l.strip_prefix('d') {
        return if r.len() == 1 { num(r, 9).map(|n| 0x30 + n) } else { None };
    }
    l.strip_prefix('f').and_then(|r| num(r, 24)).filter(|n| *n >= 1).map(|n| 0x6F + n)
}

impl Hotkey {
    pub fn parse(s: &str) -> Option<Hotkey> {
        let (mut ctrl, mut alt, mut shift, mut win) = (false, false, false, false);
        let mut vk = None;
        for part in s.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_lowercase().as_str() {
                "ctrl" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                "win" => win = true,
                _ => {
                    if vk.is_some() {
                        return None;
                    }
                    vk = Some(lookup(part)?);
                }
            }
        }
        Some(Hotkey { vk: vk?, ctrl, alt, shift, win })
    }

    /// Every physical key that can be down for this hotkey (left and right modifiers), as virtual keys.
    pub fn physical_keys(&self) -> Vec<i32> {
        let mut keys = Vec::new();
        if self.ctrl { keys.extend([0xA2, 0xA3]); }
        if self.alt { keys.extend([0xA4, 0xA5]); }
        if self.shift { keys.extend([0xA0, 0xA1]); }
        if self.win { keys.extend([0x5B, 0x5C]); }
        keys.push(self.vk);
        keys
    }

    pub fn name_of(vk: i32) -> Option<String> {
        if let Some(&(n, _)) = FIXED.iter().find(|(_, v)| *v == vk) {
            return Some(n.to_string());
        }
        match vk {
            0x41..=0x5A => Some(((vk as u8) as char).to_string()),
            0x30..=0x39 => Some(format!("D{}", vk - 0x30)),
            0x60..=0x69 => Some(format!("NumPad{}", vk - 0x60)),
            0x70..=0x87 => Some(format!("F{}", vk - 0x6F)),
            _ => None,
        }
    }
}

impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.ctrl { parts.push("Ctrl".to_string()); }
        if self.alt { parts.push("Alt".to_string()); }
        if self.shift { parts.push("Shift".to_string()); }
        if self.win { parts.push("Win".to_string()); }
        parts.push(Hotkey::name_of(self.vk).unwrap_or_else(|| format!("0x{:02X}", self.vk)));
        f.write_str(&parts.join("+"))
    }
}

/// Feed every low-level key event; returns true on the press (not auto-repeat) of the hotkey with exactly its modifiers.
pub struct HotkeyMatcher {
    hotkey: Hotkey,
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    target_down: bool,
}

impl HotkeyMatcher {
    pub fn new(hotkey: Hotkey) -> Self {
        Self { hotkey, ctrl: false, alt: false, shift: false, win: false, target_down: false }
    }

    /// Forget key state, e.g. after a lock screen hid the key-ups from the hook.
    pub fn reset(&mut self) {
        self.ctrl = false;
        self.alt = false;
        self.shift = false;
        self.win = false;
        self.target_down = false;
    }

    pub fn on_key(&mut self, vk: i32, down: bool) -> bool {
        match vk {
            0x11 | 0xA2 | 0xA3 => { self.ctrl = down; return false; }
            0x12 | 0xA4 | 0xA5 => { self.alt = down; return false; }
            0x10 | 0xA0 | 0xA1 => { self.shift = down; return false; }
            0x5B | 0x5C => { self.win = down; return false; }
            _ => {}
        }
        if vk != self.hotkey.vk { return false; }
        if !down { self.target_down = false; return false; }
        if self.target_down { return false; }
        self.target_down = true;
        let h = &self.hotkey;
        self.ctrl == h.ctrl && self.alt == h.alt && self.shift == h.shift && self.win == h.win
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Hotkey { Hotkey::parse(s).unwrap() }

    #[test]
    fn parse_ctrl_alt_backtick() {
        let h = p("Ctrl+Alt+Oem3");
        assert_eq!(h, Hotkey { vk: 0xC0, ctrl: true, alt: true, shift: false, win: false });
        assert_eq!(h.to_string(), "Ctrl+Alt+Oem3");
    }

    #[test]
    fn parse_scroll_lock() {
        assert_eq!(p("Scroll").vk, 0x91);
    }

    #[test]
    fn parse_invalid_is_none() {
        for s in ["Ctrl+Nope", "", "Ctrl+Alt", "A+B", "F25", "F0", "NumPad10", "D10"] {
            assert!(Hotkey::parse(s).is_none(), "{s}");
        }
    }

    #[test]
    fn parse_letters_digits_function_keys_case_insensitive() {
        assert_eq!(p("a").vk, 0x41);
        assert_eq!(p("d5").vk, 0x35);
        assert_eq!(p("numpad3").vk, 0x63);
        assert_eq!(p("f24").vk, 0x87);
        assert_eq!(p("CTRL + shift + f9").to_string(), "Ctrl+Shift+F9");
        assert_eq!(p("Z").to_string(), "Z");
        assert_eq!(Hotkey { vk: 0xFF, ctrl: false, alt: false, shift: false, win: false }.to_string(), "0xFF");
    }

    #[test]
    fn matcher_reset_forgets_stuck_modifiers() {
        // After Ctrl+Alt+Del the key-ups never reach the hook; plain ` must not fire the quick switch.
        let mut m = HotkeyMatcher::new(p("Ctrl+Alt+Oem3"));
        m.on_key(0xA2, true);
        m.on_key(0xA4, true);
        m.reset();
        assert!(!m.on_key(0xC0, true));
    }

    #[test]
    fn matcher_fires_only_with_modifiers() {
        let mut m = HotkeyMatcher::new(p("Ctrl+Alt+Oem3"));
        assert!(!m.on_key(0xC0, true)); // no modifiers
        m.on_key(0xC0, false);
        m.on_key(0xA2, true); // LCtrl
        m.on_key(0xA5, true); // RAlt
        assert!(m.on_key(0xC0, true));
        assert!(!m.on_key(0xC0, true)); // auto-repeat does not fire again
        m.on_key(0xC0, false);
        m.on_key(0xA0, true); // + Shift: extra modifier
        assert!(!m.on_key(0xC0, true));
    }

    #[test]
    fn physical_keys_lists_both_sides_of_each_modifier_and_the_key() {
        assert_eq!(p("Ctrl+Alt+Oem3").physical_keys(), vec![0xA2, 0xA3, 0xA4, 0xA5, 0xC0]);
        assert_eq!(p("Shift+Win+F9").physical_keys(), vec![0xA0, 0xA1, 0x5B, 0x5C, 0x78]);
    }
}
