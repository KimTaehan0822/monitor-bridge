//! One dedicated thread with a message loop that owns the low-level mouse and keyboard hooks
//! (C# `LowLevelHooks` plus the `CheckHooks` watchdog). Everything that touches the router must run on this
//! thread: use `Hooks::invoke` from elsewhere. Handlers must be fast, must not block and must not panic.

use crate::injector::should_handle_key;
use crate::sys::*;
use mb_core::config::Hotkey;
use mb_core::protocol::messages::MouseButtonKind;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEvent {
    Move { x: i32, y: i32 },
    Button { button: MouseButtonKind, down: bool },
    Wheel { horizontal: bool, delta: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub vk: u32,
    pub scan: u16,
    pub extended: bool,
    pub down: bool,
}

type Job = Box<dyn FnOnce() + Send>;
const MSG_INVOKE: u32 = WM_APP + 1;
/// Hotkey ids, same as the C# build.
pub const LOCK_HOTKEY_ID: i32 = 1;
pub const QUICK_HOTKEY_ID: i32 = 2;
const WM_HOTKEY: u32 = 0x312;
const THREAD_PRIORITY_HIGHEST: i32 = 2;

/// RegisterHotKey modifier mask: MOD_ALT 1, MOD_CONTROL 2, MOD_SHIFT 4, MOD_WIN 8, plus MOD_NOREPEAT 0x4000.
pub fn hotkey_modifiers(h: &Hotkey) -> u32 {
    (if h.ctrl { 2 } else { 0 }) | (if h.alt { 1 } else { 0 }) | (if h.shift { 4 } else { 0 }) | (if h.win { 8 } else { 0 }) | 0x4000
}

const LLMHF_INJECTED: u32 = 0x1;
const LLKHF_EXTENDED: u32 = 0x1;

const WM_KEYDOWN: u32 = 0x100;
const WM_SYSKEYDOWN: u32 = 0x104;
const WM_MOUSEMOVE: u32 = 0x200;
const WM_LBUTTONDOWN: u32 = 0x201;
const WM_LBUTTONUP: u32 = 0x202;
const WM_RBUTTONDOWN: u32 = 0x204;
const WM_RBUTTONUP: u32 = 0x205;
const WM_MBUTTONDOWN: u32 = 0x207;
const WM_MBUTTONUP: u32 = 0x208;
const WM_MOUSEWHEEL: u32 = 0x20A;
const WM_XBUTTONDOWN: u32 = 0x20B;
const WM_XBUTTONUP: u32 = 0x20C;
const WM_MOUSEHWHEEL: u32 = 0x20E;

/// Turns a low-level mouse message into an event; `None` for messages we ignore.
pub fn mouse_event(msg: u32, x: i32, y: i32, mouse_data: u32) -> Option<MouseEvent> {
    let button = |button, down| Some(MouseEvent::Button { button, down });
    let xbutton = if (mouse_data >> 16) == 1 { MouseButtonKind::X1 } else { MouseButtonKind::X2 };
    let delta = (mouse_data >> 16) as u16 as i16 as i32;
    match msg {
        WM_MOUSEMOVE => Some(MouseEvent::Move { x, y }),
        WM_LBUTTONDOWN => button(MouseButtonKind::Left, true),
        WM_LBUTTONUP => button(MouseButtonKind::Left, false),
        WM_RBUTTONDOWN => button(MouseButtonKind::Right, true),
        WM_RBUTTONUP => button(MouseButtonKind::Right, false),
        WM_MBUTTONDOWN => button(MouseButtonKind::Middle, true),
        WM_MBUTTONUP => button(MouseButtonKind::Middle, false),
        WM_XBUTTONDOWN => button(xbutton, true),
        WM_XBUTTONUP => button(xbutton, false),
        WM_MOUSEWHEEL => Some(MouseEvent::Wheel { horizontal: false, delta }),
        WM_MOUSEHWHEEL => Some(MouseEvent::Wheel { horizontal: true, delta }),
        _ => None,
    }
}

/// The watchdog's rule: input happened that the hooks never saw (Windows silently removes hooks that time out).
/// Tick values wrap, so the difference is taken as i32.
pub fn hooks_missed_input(last_input_tick: u32, last_hook_tick: u32) -> Option<i32> {
    if last_input_tick == 0 {
        return None;
    }
    let unseen = last_input_tick.wrapping_sub(last_hook_tick) as i32;
    (unseen >= 1500).then_some(unseen)
}

/// Scan code of `vk` (0xE0xx for extended keys) when the key is down right now. Read-only.
pub fn held_scan(vk: i32) -> Option<u32> {
    if unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000 == 0 {
        return None;
    }
    Some(unsafe { MapVirtualKeyW(vk as u32, 4 /* MAPVK_VK_TO_VSC_EX */) })
}

struct State {
    on_mouse: Box<dyn FnMut(MouseEvent) -> bool>,
    on_key: Box<dyn FnMut(KeyEvent) -> bool>,
    mouse_hook: isize,
    key_hook: isize,
}

thread_local! {
    // Hook callbacks run on the thread that installed the hooks, so their state lives here.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}
static LAST_CALLBACK_TICK: AtomicU32 = AtomicU32::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// Slowest callback since the last install (C# parity): how long after the input it ran, and how long our handler took.
static MAX_LATE_MS: AtomicU32 = AtomicU32::new(0);
static MAX_HANDLER_MS: AtomicU32 = AtomicU32::new(0);

fn record(event_time: u32, started: std::time::Instant) {
    let late = unsafe { GetTickCount() }.wrapping_sub(event_time);
    if late < 60_000 {
        MAX_LATE_MS.fetch_max(late, Relaxed);
    }
    MAX_HANDLER_MS.fetch_max(started.elapsed().as_millis() as u32, Relaxed);
}

fn take_stats() -> String {
    format!(
        "slowest callback since last install: {}ms after the input, handler {}ms",
        MAX_LATE_MS.swap(0, Relaxed),
        MAX_HANDLER_MS.swap(0, Relaxed)
    )
}
/// How many more key events to write to the log (diagnostics for a stuck-keyboard report; 0 = off).
static DIAG_KEYS: AtomicU32 = AtomicU32::new(0);

/// Logs the next `n` key events the hook sees: flags, our tag, whether we forwarded/swallowed it, and which window
/// had the foreground. Temporary diagnostics; nothing is logged for the key's character beyond its virtual-key code.
pub fn diag_keys(n: u32) {
    DIAG_KEYS.store(n, Relaxed);
}

fn diag_key(s: &KBDLLHOOKSTRUCT, wparam: usize, handled: bool, blocked: bool) {
    let left = DIAG_KEYS.load(Relaxed);
    if left == 0 {
        return;
    }
    DIAG_KEYS.store(left - 1, Relaxed);
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: reads the foreground window's class and owner; a stale handle just gives an empty name.
    let (class, own) = unsafe {
        let fg = GetForegroundWindow();
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf);
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (String::from_utf16_lossy(&buf[..n.max(0) as usize]), pid == std::process::id())
    };
    mb_core::log::info(&format!(
        "key diag: vk {:#x} msg {:#x} flags {:#x} extra {:#x} handled {handled} swallowed {blocked} foreground {class} ours {own}",
        s.vk_code, wparam, s.flags, s.extra
    ));
}

/// Runs its closure when dropped (records a callback's timing on every return path).
struct Defer<F: FnMut()>(F);
impl<F: FnMut()> Drop for Defer<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

fn stamp() {
    LAST_CALLBACK_TICK.store(unsafe { GetTickCount() }, Relaxed);
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    stamp();
    if code >= 0 {
        let s = &*(lparam as *const MSLLHOOKSTRUCT);
        let started = std::time::Instant::now();
        let _rec = Defer(move || record(s.time, started));
        if s.flags & LLMHF_INJECTED == 0 {
            if let Some(e) = mouse_event(wparam as u32, s.pt.x, s.pt.y, s.mouse_data) {
                // try_borrow_mut: never panic inside a hook, a re-entrant call just passes the event on.
                let block = STATE.with(|st| match st.try_borrow_mut() {
                    Ok(mut st) => st.as_mut().is_some_and(|st| (st.on_mouse)(e)),
                    Err(_) => false,
                });
                if block {
                    return 1;
                }
            }
        }
    }
    CallNextHookEx(0, code, wparam, lparam)
}

unsafe extern "system" fn key_proc(code: i32, wparam: usize, lparam: isize) -> isize {
    stamp();
    if code >= 0 {
        let s = &*(lparam as *const KBDLLHOOKSTRUCT);
        let started = std::time::Instant::now();
        let _rec = Defer(move || record(s.time, started));
        let handled = should_handle_key(s.flags, s.extra);
        if !handled {
            diag_key(s, wparam, false, false);
        }
        if handled {
            let m = wparam as u32;
            let e = KeyEvent { vk: s.vk_code, scan: s.scan_code as u16, extended: s.flags & LLKHF_EXTENDED != 0, down: m == WM_KEYDOWN || m == WM_SYSKEYDOWN };
            let block = STATE.with(|st| match st.try_borrow_mut() {
                Ok(mut st) => st.as_mut().is_some_and(|st| (st.on_key)(e)),
                Err(_) => {
                    mb_core::log::info("key diag: hook state busy (re-entrant call), key passed on");
                    false
                }
            });
            diag_key(s, wparam, true, block);
            if block {
                return 1;
            }
        }
    }
    CallNextHookEx(0, code, wparam, lparam)
}

/// Hook thread only. Returns what happened to the old hooks: "removed by Windows" means a callback ran past the
/// system timeout; "still installed" means we took them down ourselves.
fn reinstall() -> String {
    let old = uninstall_now();
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        STATE.with(|st| {
            if let Ok(mut st) = st.try_borrow_mut() {
                if let Some(st) = st.as_mut() {
                    st.mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, mouse_proc, module, 0);
                    st.key_hook = SetWindowsHookExW(WH_KEYBOARD_LL, key_proc, module, 0);
                    if st.mouse_hook == 0 || st.key_hook == 0 {
                        mb_core::log::error(&format!(
                            "SetWindowsHookEx failed (mouse {}, keyboard {}): error {}",
                            st.mouse_hook != 0, st.key_hook != 0, GetLastError()
                        ));
                    }
                    INSTALLED.store(st.mouse_hook != 0, Relaxed);
                }
            }
        });
    }
    stamp();
    old
}

fn uninstall_now() -> String {
    INSTALLED.store(false, Relaxed);
    let unhook = |name: &str, h: isize| {
        if h == 0 {
            format!("{name} none")
        } else if unsafe { UnhookWindowsHookEx(h) } != 0 {
            format!("{name} still installed")
        } else {
            format!("{name} removed by Windows (error {})", unsafe { GetLastError() })
        }
    };
    STATE.with(|st| match st.try_borrow_mut() {
        Ok(mut st) => match st.as_mut() {
            Some(st) => {
                let r = format!("{}, {}", unhook("mouse", st.mouse_hook), unhook("keyboard", st.key_hook));
                st.mouse_hook = 0;
                st.key_hook = 0;
                r
            }
            None => String::new(),
        },
        Err(_) => String::new(),
    })
}

struct Inner {
    thread_id: u32,
    queue: Mutex<VecDeque<Job>>,
    on_hotkey: Mutex<Option<Box<dyn FnMut(i32) + Send>>>,
}

impl Inner {
    fn invoke(&self, f: Job) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(f);
        unsafe { PostThreadMessageW(self.thread_id, MSG_INVOKE, 0, 0) };
    }
}

type ReinstallCallback = Box<dyn FnMut(&str) + Send>;

pub struct Hooks {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<()>>,
    watchdog: Option<JoinHandle<()>>,
    stop_watchdog: Option<mpsc::Sender<()>>,
    watching: Arc<AtomicBool>,
    after_reinstall: Arc<Mutex<Option<ReinstallCallback>>>,
}

impl Hooks {
    /// Starts the hook thread, installs both hooks and starts the watchdog. A handler returns `true` to swallow
    /// the event. Never call from a test: it hooks the real keyboard and mouse.
    pub fn install(on_mouse: Box<dyn FnMut(MouseEvent) -> bool + Send>, on_key: Box<dyn FnMut(KeyEvent) -> bool + Send>) -> Hooks {
        let (ready_tx, ready_rx) = mpsc::channel::<u32>();
        let inner_slot: Arc<Mutex<Option<Arc<Inner>>>> = Arc::new(Mutex::new(None));
        let slot = inner_slot.clone();
        let thread = std::thread::Builder::new()
            .name("MonitorBridge hooks".into())
            .spawn(move || {
                let thread_id = unsafe { GetCurrentThreadId() };
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                let inner = Arc::new(Inner { thread_id, queue: Mutex::new(VecDeque::new()), on_hotkey: Mutex::new(None) });
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(inner.clone());
                STATE.with(|st| *st.borrow_mut() = Some(State { on_mouse, on_key, mouse_hook: 0, key_hook: 0 }));
                reinstall();
                let _ = ready_tx.send(thread_id);
                message_loop(&inner);
                uninstall_now();
                unsafe {
                    UnregisterHotKey(0, LOCK_HOTKEY_ID);
                    UnregisterHotKey(0, QUICK_HOTKEY_ID);
                }
            })
            .expect("spawn hook thread");
        let _ = ready_rx.recv();
        let inner = inner_slot.lock().unwrap_or_else(|e| e.into_inner()).clone().expect("hook thread started");

        let watching = Arc::new(AtomicBool::new(true));
        let after_reinstall: Arc<Mutex<Option<ReinstallCallback>>> = Arc::new(Mutex::new(None));
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let watchdog = {
            let (inner, watching, after) = (inner.clone(), watching.clone(), after_reinstall.clone());
            std::thread::Builder::new()
                .name("MonitorBridge hook watchdog".into())
                .spawn(move || {
                    // Ends when the sender is dropped (or sent to).
                    while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(Duration::from_secs(2)) {
                        if !watching.load(Relaxed) || !INSTALLED.load(Relaxed) {
                            continue;
                        }
                        let mut li = LASTINPUTINFO { cb_size: std::mem::size_of::<LASTINPUTINFO>() as u32, time: 0 };
                        if unsafe { GetLastInputInfo(&mut li) } == 0 {
                            continue;
                        }
                        if let Some(unseen) = hooks_missed_input(li.time, LAST_CALLBACK_TICK.load(Relaxed)) {
                            let after = after.clone();
                            let posted = std::time::Instant::now();
                            inner.invoke(Box::new(move || {
                                let waited = posted.elapsed().as_millis();
                                let stats = take_stats();
                                let what = reinstall();
                                mb_core::log::info(&format!(
                                    "hooks stopped receiving input ({unseen}ms of input unseen); reinstalling: {what}; {stats}; hook thread answered after {waited}ms"
                                ));
                                if let Some(f) = after.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                                    f(&what);
                                }
                            }));
                        }
                    }
                })
                .expect("spawn watchdog")
        };
        Hooks { inner, thread: Some(thread), watchdog: Some(watchdog), stop_watchdog: Some(stop_tx), watching, after_reinstall }
    }

    /// Runs `f` on the hook thread (where the router lives).
    pub fn invoke(&self, f: Box<dyn FnOnce() + Send>) {
        self.inner.invoke(f);
    }

    /// Called on the hook thread after the watchdog put the hooks back (C# then ran `OnSessionInterrupted`).
    pub fn set_after_reinstall(&self, f: Box<dyn FnMut(&str) + Send>) {
        *self.after_reinstall.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// True while the low-level hooks are up.
    pub fn installed(&self) -> bool {
        INSTALLED.load(Relaxed)
    }

    /// Puts the hooks up if they are not (the thread keeps running either way). C# `Install`.
    /// Named `hook_up` because `install` is the constructor.
    pub fn hook_up(&self) {
        self.invoke(Box::new(|| {
            if !INSTALLED.load(Relaxed) {
                reinstall();
            }
        }));
    }

    /// Takes the hooks down without ending the thread (C# `Uninstall`).
    pub fn unhook(&self) {
        self.invoke(Box::new(|| {
            uninstall_now();
        }));
    }

    /// Called on the hook thread when a registered hotkey fires (its id).
    pub fn set_on_hotkey(&self, f: Box<dyn FnMut(i32) + Send>) {
        *self.inner.on_hotkey.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// Registers a system-wide hotkey on the hook thread; waits for the answer (runs inline when already on it).
    pub fn register_hotkey(&self, id: i32, h: &Hotkey) -> bool {
        let (mods, vk) = (hotkey_modifiers(h), h.vk as u32);
        self.on_hook_thread(move || unsafe { RegisterHotKey(0, id, mods, vk) } != 0).unwrap_or(false)
    }

    pub fn unregister_hotkey(&self, id: i32) {
        self.on_hook_thread(move || unsafe { UnregisterHotKey(0, id) } != 0);
    }

    fn on_hook_thread<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        if unsafe { GetCurrentThreadId() } == self.inner.thread_id {
            return Some(f());
        }
        let (tx, rx) = mpsc::channel();
        self.invoke(Box::new(move || {
            let _ = tx.send(f());
        }));
        rx.recv().ok()
    }

    /// Pause the watchdog (C# skipped `CheckHooks` while locked).
    pub fn set_watching(&self, on: bool) {
        self.watching.store(on, Relaxed);
    }
}

fn message_loop(inner: &Inner) {
    let mut msg = MSG { hwnd: 0, message: 0, wparam: 0, lparam: 0, time: 0, pt: POINT::default() };
    while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {
        if msg.message == WM_HOTKEY {
            if let Some(f) = inner.on_hotkey.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                f(msg.wparam as i32);
            }
        } else if msg.message == MSG_INVOKE {
            loop {
                let job = inner.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                match job {
                    Some(j) => j(),
                    None => break,
                }
            }
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        self.stop_watchdog.take();
        if let Some(w) = self.watchdog.take() {
            let _ = w.join();
        }
        unsafe { PostThreadMessageW(self.inner.thread_id, WM_QUIT, 0, 0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_messages_map_to_events() {
        use MouseButtonKind::*;
        assert_eq!(mouse_event(WM_MOUSEMOVE, 3, 4, 0), Some(MouseEvent::Move { x: 3, y: 4 }));
        assert_eq!(mouse_event(WM_LBUTTONUP, 0, 0, 0), Some(MouseEvent::Button { button: Left, down: false }));
        assert_eq!(mouse_event(WM_MBUTTONDOWN, 0, 0, 0), Some(MouseEvent::Button { button: Middle, down: true }));
        assert_eq!(mouse_event(WM_XBUTTONDOWN, 0, 0, 1 << 16), Some(MouseEvent::Button { button: X1, down: true }));
        assert_eq!(mouse_event(WM_XBUTTONUP, 0, 0, 2 << 16), Some(MouseEvent::Button { button: X2, down: false }));
        assert_eq!(mouse_event(0x9999, 0, 0, 0), None);
    }

    #[test]
    fn wheel_delta_is_signed() {
        let down = (-120i16 as u16 as u32) << 16;
        assert_eq!(mouse_event(WM_MOUSEWHEEL, 0, 0, down), Some(MouseEvent::Wheel { horizontal: false, delta: -120 }));
        assert_eq!(mouse_event(WM_MOUSEHWHEEL, 0, 0, 120 << 16), Some(MouseEvent::Wheel { horizontal: true, delta: 120 }));
    }

    #[test]
    fn hotkey_modifier_mask() {
        let k = |ctrl, alt, shift, win| Hotkey { vk: 0x91, ctrl, alt, shift, win };
        assert_eq!(hotkey_modifiers(&k(false, false, false, false)), 0x4000);
        assert_eq!(hotkey_modifiers(&k(true, false, false, false)), 0x4002);
        assert_eq!(hotkey_modifiers(&k(true, true, true, true)), 0x400F);
        assert_eq!(hotkey_modifiers(&k(false, true, false, true)), 0x4009);
    }

    #[test]
    fn watchdog_rule() {
        assert_eq!(hooks_missed_input(0, 100), None); // no input info
        assert_eq!(hooks_missed_input(1000, 900), None); // hooks saw it
        assert_eq!(hooks_missed_input(5000, 3000), Some(2000));
        assert_eq!(hooks_missed_input(100, u32::MAX - 1899), Some(2000)); // tick counter wrapped
    }
}
