//! Received input goes to an `InputSink`: SendInput here, or the UAC helper while a consent prompt is open
//! (C# `InputInjector`, `InputRoute`, `IInputSink`). All Windows calls sit behind `Win32Input` so tests use fakes.

use crate::sys::*;
use mb_core::protocol::messages::MouseButtonKind;
use std::collections::HashSet;
use std::sync::Mutex;

/// Somewhere received input can go.
pub trait InputSink: Send + Sync {
    fn move_to(&self, os_x: i32, os_y: i32);
    fn button(&self, b: MouseButtonKind, down: bool);
    fn wheel(&self, horizontal: bool, delta: i32);
    /// `vk` is for keys a scan code cannot express (0 = use the scan code).
    fn key(&self, scan: u16, extended: bool, down: bool, vk: u16);
    fn release_all(&self);
}

/// The Windows calls the injector needs.
pub trait Win32Input: Send + Sync {
    /// Virtual screen as (x, y, width, height).
    fn virtual_screen(&self) -> (i32, i32, i32, i32);
    fn cursor_pos(&self) -> Option<(i32, i32)>;
    fn set_cursor_pos(&self, x: i32, y: i32);
    fn send_mouse(&self, dx: i32, dy: i32, data: u32, flags: u32);
    fn send_key(&self, vk: u16, scan: u16, flags: u32);
}

/// Marks every input we inject, so our hooks skip it but still see input other programs (Stream Deck) inject.
pub const TAG: usize = 0x4D42_5247; // "MBRG"

const MOUSEEVENTF_MOVE: u32 = 0x1;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x2;
const MOUSEEVENTF_LEFTUP: u32 = 0x4;
const MOUSEEVENTF_RIGHTDOWN: u32 = 0x8;
const MOUSEEVENTF_RIGHTUP: u32 = 0x10;
const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x20;
const MOUSEEVENTF_MIDDLEUP: u32 = 0x40;
const MOUSEEVENTF_XDOWN: u32 = 0x80;
const MOUSEEVENTF_XUP: u32 = 0x100;
const MOUSEEVENTF_WHEEL: u32 = 0x800;
const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
const KEYEVENTF_EXTENDEDKEY: u32 = 0x1;
const KEYEVENTF_KEYUP: u32 = 0x2;
const KEYEVENTF_SCANCODE: u32 = 0x8;
const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

/// The real thing. Never constructed by tests.
pub struct RealWin32Input;

impl Win32Input for RealWin32Input {
    fn virtual_screen(&self) -> (i32, i32, i32, i32) {
        unsafe { (GetSystemMetrics(76), GetSystemMetrics(77), GetSystemMetrics(78), GetSystemMetrics(79)) }
    }
    fn cursor_pos(&self) -> Option<(i32, i32)> {
        let mut p = POINT::default();
        (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
    }
    fn set_cursor_pos(&self, x: i32, y: i32) {
        unsafe { SetCursorPos(x, y) };
    }
    fn send_mouse(&self, dx: i32, dy: i32, data: u32, flags: u32) {
        let input = INPUT { kind: INPUT_MOUSE, u: InputUnion { mi: MOUSEINPUT { dx, dy, mouse_data: data, flags, time: 0, extra: TAG } } };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    }
    fn send_key(&self, vk: u16, scan: u16, flags: u32) {
        let input = INPUT { kind: INPUT_KEYBOARD, u: InputUnion { ki: KEYBDINPUT { vk, scan, flags, time: 0, extra: TAG } } };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    }
}

/// 한/영, 한자, Pause and NumLock cannot be told apart (or typed at all) by scan code alone.
const VK_ONLY: [u16; 4] = [0x15, 0x19, 0x13, 0x90];

/// The game PC's hook flags right Shift as extended, but E0 36 is no key on Windows: send it plain.
pub fn normalize(scan: u16, extended: bool) -> (u16, bool) {
    if scan == 0x36 {
        (scan, false)
    } else {
        (scan, extended)
    }
}

/// Keys we injected ourselves are skipped; keys other programs inject (a Stream Deck pressing the quick-switch
/// key, macro tools) count as typed.
pub fn should_handle_key(flags: u32, extra_info: usize) -> bool {
    const LLKHF_INJECTED: u32 = 0x10;
    flags & LLKHF_INJECTED == 0 || extra_info != TAG
}

#[derive(Default)]
struct Held {
    keys: HashSet<(u16, bool, u16)>,
    buttons: Vec<MouseButtonKind>,
}

/// Injects input with SendInput and remembers what is held so it can all be released.
pub struct SendInputSink {
    win: Box<dyn Win32Input>,
    held: Mutex<Held>,
}

impl SendInputSink {
    pub fn new(win: Box<dyn Win32Input>) -> Self {
        Self { win, held: Mutex::new(Held::default()) }
    }

    pub fn real() -> Self {
        Self::new(Box::new(RealWin32Input))
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl InputSink for SendInputSink {
    fn move_to(&self, os_x: i32, os_y: i32) {
        let (vx, vy, vw, vh) = self.win.virtual_screen();
        let nx = ((os_x - vx) as f64 * 65535.0 / (vw - 1).max(1) as f64).round_ties_even() as i32;
        let ny = ((os_y - vy) as f64 * 65535.0 / (vh - 1).max(1) as f64).round_ties_even() as i32;
        self.win.send_mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
        // Absolute normalisation can land a pixel off; SendInput keeps apps' drag tracking, SetCursorPos fixes the pixel.
        if let Some((x, y)) = self.win.cursor_pos() {
            if x != os_x || y != os_y {
                self.win.set_cursor_pos(os_x, os_y);
            }
        }
    }

    fn button(&self, b: MouseButtonKind, down: bool) {
        {
            let mut h = self.held();
            h.buttons.retain(|x| *x != b);
            if down {
                h.buttons.push(b);
            }
        }
        let (flags, data) = match (b, down) {
            (MouseButtonKind::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButtonKind::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButtonKind::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButtonKind::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButtonKind::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButtonKind::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButtonKind::X1, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, XBUTTON1),
            (MouseButtonKind::X2, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, XBUTTON2),
        };
        self.win.send_mouse(0, 0, data, flags);
    }

    fn wheel(&self, horizontal: bool, delta: i32) {
        self.win.send_mouse(0, 0, delta as u32, if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL });
    }

    fn key(&self, scan: u16, extended: bool, down: bool, vk: u16) {
        let (scan, extended) = normalize(scan, extended);
        {
            let mut h = self.held();
            if down {
                h.keys.insert((scan, extended, vk));
            } else {
                h.keys.remove(&(scan, extended, vk));
            }
        }
        let by_vk = vk != 0 && (scan == 0 || VK_ONLY.contains(&vk));
        let flags = (if by_vk { 0 } else { KEYEVENTF_SCANCODE }) | (if extended { KEYEVENTF_EXTENDEDKEY } else { 0 }) | (if down { 0 } else { KEYEVENTF_KEYUP });
        self.win.send_key(if by_vk { vk } else { 0 }, scan, flags);
    }

    fn release_all(&self) {
        let (keys, buttons) = {
            let h = self.held();
            (h.keys.iter().copied().collect::<Vec<_>>(), h.buttons.clone())
        };
        for (s, e, v) in keys {
            self.key(s, e, false, v);
        }
        for b in buttons {
            self.button(b, false);
        }
    }
}

struct RouteState {
    prompt: bool,
    pos: Option<(i32, i32)>,
}

/// Sends input to `normal`, or to `uac` while a consent prompt is open (`prompt_active` is asked on every call,
/// so it must be cheap and must not block).
pub struct InputRoute {
    normal: Box<dyn InputSink>,
    uac: Box<dyn InputSink>,
    prompt_active: Box<dyn Fn() -> bool + Send + Sync>,
    state: Mutex<RouteState>,
}

impl InputRoute {
    pub fn new(normal: Box<dyn InputSink>, uac: Box<dyn InputSink>, prompt_active: Box<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self { normal, uac, prompt_active, state: Mutex::new(RouteState { prompt: false, pos: None }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RouteState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn active(&self, s: &RouteState) -> &dyn InputSink {
        if s.prompt {
            &*self.uac
        } else {
            &*self.normal
        }
    }

    fn sync_locked(&self, s: &mut RouteState) {
        let now = (self.prompt_active)();
        if s.prompt == now {
            return;
        }
        s.prompt = now;
        // Buttons held before the prompt got their "up" on the other side: let go of them here.
        if !now {
            self.normal.release_all();
        }
        if let Some((x, y)) = s.pos {
            self.active(s).move_to(x, y);
        }
    }

    /// Follows the prompt state now (also done by every call below).
    pub fn sync(&self) {
        let mut s = self.lock();
        self.sync_locked(&mut s);
    }
}

impl InputSink for InputRoute {
    fn move_to(&self, x: i32, y: i32) {
        let mut s = self.lock();
        self.sync_locked(&mut s);
        s.pos = Some((x, y));
        self.active(&s).move_to(x, y);
    }
    fn button(&self, b: MouseButtonKind, down: bool) {
        let mut s = self.lock();
        self.sync_locked(&mut s);
        self.active(&s).button(b, down);
    }
    fn wheel(&self, horizontal: bool, delta: i32) {
        let mut s = self.lock();
        self.sync_locked(&mut s);
        self.active(&s).wheel(horizontal, delta);
    }
    fn key(&self, scan: u16, extended: bool, down: bool, vk: u16) {
        let mut s = self.lock();
        self.sync_locked(&mut s);
        self.active(&s).key(scan, extended, down, vk);
    }
    fn release_all(&self) {
        let _s = self.lock();
        self.normal.release_all();
        self.uac.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Arc;

    #[test]
    fn right_shift_reported_as_extended_is_sent_plain() {
        assert_eq!(normalize(0x36, true), (0x36, false));
    }

    #[test]
    fn other_keys_unchanged() {
        for (scan, ext) in [(0x1D, true), (0x38, true), (0x2A, false), (0x36, false)] {
            assert_eq!(normalize(scan, ext), (scan, ext));
        }
    }

    #[test]
    fn key_hook_skips_only_our_own_injected_keys() {
        let injected = 0x10;
        assert!(should_handle_key(0, 0));
        assert!(should_handle_key(injected, 0)); // Stream Deck, macro tools
        assert!(!should_handle_key(injected, TAG)); // our own key-ups
    }

    // ---- SendInputSink with a fake Windows ----
    #[derive(Clone, Default)]
    struct Calls(Arc<Mutex<Vec<String>>>);
    impl Calls {
        fn push(&self, s: String) {
            self.0.lock().unwrap().push(s);
        }
        fn all(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }
    struct FakeWin {
        calls: Calls,
        cursor: (i32, i32),
    }
    impl Win32Input for FakeWin {
        fn virtual_screen(&self) -> (i32, i32, i32, i32) {
            (-1920, 0, 3840, 1080)
        }
        fn cursor_pos(&self) -> Option<(i32, i32)> {
            Some(self.cursor)
        }
        fn set_cursor_pos(&self, x: i32, y: i32) {
            self.calls.push(format!("setpos {x},{y}"));
        }
        fn send_mouse(&self, dx: i32, dy: i32, data: u32, flags: u32) {
            self.calls.push(format!("mouse {dx},{dy},{data},{flags:#x}"));
        }
        fn send_key(&self, vk: u16, scan: u16, flags: u32) {
            self.calls.push(format!("key {vk},{scan},{flags:#x}"));
        }
    }
    fn sink_at(cursor: (i32, i32)) -> (SendInputSink, Calls) {
        let calls = Calls::default();
        (SendInputSink::new(Box::new(FakeWin { calls: calls.clone(), cursor })), calls)
    }
    fn sink() -> (SendInputSink, Calls) {
        sink_at((0, 0))
    }

    #[test]
    fn move_normalises_to_the_virtual_desktop() {
        let (s, c) = sink();
        s.move_to(0, 0); // 1920 px right of the virtual left edge, of 3839
        assert_eq!(c.all(), vec!["mouse 32776,0,0,0xc001"]); // cursor already there: no fix
    }

    #[test]
    fn move_fixes_a_pixel_off_cursor() {
        let (s, c) = sink_at((1, 0));
        s.move_to(0, 0);
        assert_eq!(c.all(), vec!["mouse 32776,0,0,0xc001", "setpos 0,0"]);
    }

    #[test]
    fn plain_keys_use_scan_codes_and_vk_only_keys_use_vk() {
        let (s, c) = sink();
        s.key(0x1E, false, true, 0); // A down
        s.key(0x1D, true, false, 0); // right ctrl up
        s.key(0, false, true, 0x15); // 한/영 by vk
        assert_eq!(c.all(), vec!["key 0,30,0x8", "key 0,29,0xb", "key 21,0,0x0"]);
    }

    #[test]
    fn release_all_lets_go_of_everything_held() {
        let (s, c) = sink();
        s.key(0x1E, false, true, 0);
        s.button(MouseButtonKind::Left, true);
        s.button(MouseButtonKind::X2, true);
        s.key(0x2A, false, true, 0);
        s.key(0x2A, false, false, 0);
        let before = c.all().len();
        s.release_all();
        let v = c.all()[before..].to_vec();
        assert_eq!(v.len(), 3);
        assert!(v.contains(&"key 0,30,0xa".to_string()));
        assert!(v.contains(&"mouse 0,0,0,0x4".to_string()));
        assert!(v.contains(&"mouse 0,0,2,0x100".to_string()));
        s.release_all();
        assert_eq!(c.all().len(), before + 3); // already released: nothing more
    }

    // ---- InputRoute with fake sinks (C# InputRouteTests) ----
    struct FakeSink(Calls);
    impl InputSink for FakeSink {
        fn move_to(&self, x: i32, y: i32) {
            self.0.push(format!("move {x},{y}"));
        }
        fn button(&self, b: MouseButtonKind, down: bool) {
            self.0.push(format!("{} {:?}", if down { "down" } else { "up" }, b));
        }
        fn wheel(&self, h: bool, d: i32) {
            self.0.push(format!("wheel {h} {d}"));
        }
        fn key(&self, scan: u16, _e: bool, down: bool, _vk: u16) {
            self.0.push(format!("key {scan} {down}"));
        }
        fn release_all(&self) {
            self.0.push("releaseall".into());
        }
    }
    fn route() -> (InputRoute, Calls, Calls, Arc<AtomicBool>) {
        let (d, h, p) = (Calls::default(), Calls::default(), Arc::new(AtomicBool::new(false)));
        let p2 = p.clone();
        (InputRoute::new(Box::new(FakeSink(d.clone())), Box::new(FakeSink(h.clone())), Box::new(move || p2.load(SeqCst))), d, h, p)
    }

    #[test]
    fn goes_direct_without_prompt() {
        let (r, d, h, _) = route();
        r.move_to(1, 2);
        assert_eq!(d.all(), vec!["move 1,2"]);
        assert!(h.all().is_empty());
    }

    #[test]
    fn prompt_sends_to_helper() {
        let (r, d, h, p) = route();
        r.move_to(5, 6);
        p.store(true, SeqCst);
        r.button(MouseButtonKind::Left, true);
        assert_eq!(h.all(), vec!["move 5,6", "down Left"]);
        assert_eq!(d.all(), vec!["move 5,6"]);
    }

    #[test]
    fn returning_releases_what_direct_held() {
        let (r, d, _h, p) = route();
        r.move_to(7, 8);
        r.button(MouseButtonKind::Left, true);
        p.store(true, SeqCst);
        r.button(MouseButtonKind::Left, false);
        p.store(false, SeqCst);
        r.sync();
        assert_eq!(d.all(), vec!["move 7,8", "down Left", "releaseall", "move 7,8"]);
    }

    #[test]
    fn release_all_reaches_both() {
        let (r, d, h, p) = route();
        p.store(true, SeqCst);
        r.release_all();
        assert!(d.all().contains(&"releaseall".to_string()));
        assert!(h.all().contains(&"releaseall".to_string()));
    }

    #[test]
    fn same_state_twice_does_nothing() {
        let (r, _d, h, p) = route();
        r.move_to(1, 1);
        p.store(true, SeqCst);
        r.sync();
        r.sync();
        assert_eq!(h.all().iter().filter(|c| c.starts_with("move")).count(), 1);
    }

    #[test]
    fn no_move_before_first_position() {
        let (r, _d, h, p) = route();
        p.store(true, SeqCst);
        r.sync();
        assert!(h.all().is_empty());
    }
}
