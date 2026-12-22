//! Windows draws no cursor while no mouse is plugged in, even when we move it. Mouse Keys (accessibility)
//! makes it draw one, so this turns it on while no mouse is present and back off when it was ours
//! (C# `MouseKeysGuard`).

use crate::sys::*;
use std::sync::Mutex;

pub const ON: u32 = 0x1;
pub const AVAILABLE: u32 = 0x2;
pub const REPLACE_NUMBERS: u32 = 0x80;

struct State {
    ours: bool,
    before: u32, // the user's flags, put back when we are done
}

pub struct MouseKeysGuard {
    mouse_present: Box<dyn Fn() -> bool + Send + Sync>,
    get_flags: Box<dyn Fn() -> u32 + Send + Sync>,
    set_flags: Box<dyn Fn(u32) + Send + Sync>,
    state: Mutex<State>,
}

impl MouseKeysGuard {
    pub fn new(
        mouse_present: Box<dyn Fn() -> bool + Send + Sync>,
        get_flags: Box<dyn Fn() -> u32 + Send + Sync>,
        set_flags: Box<dyn Fn(u32) + Send + Sync>,
    ) -> Self {
        Self { mouse_present, get_flags, set_flags, state: Mutex::new(State { ours: false, before: 0 }) }
    }

    pub fn for_this_pc() -> Self {
        Self::new(
            Box::new(|| unsafe { GetSystemMetrics(19 /* SM_MOUSEPRESENT */) } != 0),
            Box::new(|| read().flags),
            Box::new(write_flags),
        )
    }

    /// Cheap; call whenever the cursor arrives here, since a mouse can be unplugged at any time.
    pub fn update(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mouse = (self.mouse_present)();
        if !mouse && !s.ours {
            s.before = (self.get_flags)();
            if s.before & ON == 0 {
                // Without REPLACE_NUMBERS the numpad only moves the cursor while Num Lock is off.
                (self.set_flags)((s.before | ON | AVAILABLE) & !REPLACE_NUMBERS); // keep the user's other choices
                s.ours = true;
                mb_core::log::info("no mouse connected: turned Mouse Keys on so the cursor shows");
            }
        } else if mouse && s.ours {
            self.release_locked(&mut s);
        }
    }

    pub fn release(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.ours {
            self.release_locked(&mut s);
        }
    }

    fn release_locked(&self, s: &mut State) {
        (self.set_flags)(s.before);
        s.ours = false;
        mb_core::log::info("turned Mouse Keys back off");
    }
}

const SPI_GETMOUSEKEYS: u32 = 0x36;
const SPI_SETMOUSEKEYS: u32 = 0x37;

fn read() -> MOUSEKEYS {
    let mut mk = MOUSEKEYS { size: std::mem::size_of::<MOUSEKEYS>() as u32, ..Default::default() };
    unsafe { SystemParametersInfoW(SPI_GETMOUSEKEYS, mk.size, &mut mk as *mut _ as *mut _, 0) };
    mk
}

fn write_flags(flags: u32) {
    let mut mk = read();
    mk.flags = flags;
    if mk.max_speed == 0 {
        mk.max_speed = 80;
        mk.time_to_max_speed = 3000; // Windows' own defaults
    }
    // Not saved to the profile (winIni 0): a crash or reboot leaves the user's setting as it was.
    if unsafe { SystemParametersInfoW(SPI_SETMOUSEKEYS, mk.size, &mut mk as *mut _ as *mut _, 0) } == 0 {
        mb_core::log::info(&format!("Mouse Keys change failed: {}", unsafe { GetLastError() }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    use std::sync::Arc;

    struct Fx {
        mouse: Arc<AtomicBool>,
        flags: Arc<AtomicU32>,
        g: MouseKeysGuard,
    }
    fn fx(initial: u32) -> Fx {
        // Never write to the real %AppData%\MonitorBridge\log.txt from tests.
        mb_core::log::set_path(std::env::temp_dir().join("mb-win-test-log.txt"));
        let mouse = Arc::new(AtomicBool::new(false));
        let flags = Arc::new(AtomicU32::new(initial));
        let (m, f1, f2) = (mouse.clone(), flags.clone(), flags.clone());
        let g = MouseKeysGuard::new(Box::new(move || m.load(SeqCst)), Box::new(move || f1.load(SeqCst)), Box::new(move |v| f2.store(v, SeqCst)));
        Fx { mouse, flags, g }
    }

    #[test]
    fn no_mouse_turns_mouse_keys_on_without_taking_over_the_numpad() {
        let f = fx(0);
        f.g.update();
        assert_eq!(f.flags.load(SeqCst), ON | AVAILABLE);
        assert_eq!(f.flags.load(SeqCst) & REPLACE_NUMBERS, 0);
    }

    #[test]
    fn mouse_back_or_release_undoes_only_what_we_turned_on() {
        let f = fx(0);
        f.g.update();
        f.mouse.store(true, SeqCst);
        f.g.update();
        assert_eq!(f.flags.load(SeqCst), 0);
        f.mouse.store(false, SeqCst);
        f.g.update();
        f.g.release();
        assert_eq!(f.flags.load(SeqCst), 0);
    }

    #[test]
    fn user_already_has_mouse_keys_on_left_alone() {
        let all = ON | AVAILABLE | REPLACE_NUMBERS;
        let f = fx(all);
        f.g.update();
        f.mouse.store(true, SeqCst);
        f.g.update();
        f.g.release();
        assert_eq!(f.flags.load(SeqCst), all);
    }

    #[test]
    fn keeps_the_users_other_choices_and_puts_them_back() {
        let user = 0x3C | REPLACE_NUMBERS;
        let f = fx(user);
        f.g.update();
        assert_eq!(f.flags.load(SeqCst), 0x3C | ON | AVAILABLE);
        f.g.release();
        assert_eq!(f.flags.load(SeqCst), user);
    }

    #[test]
    fn mouse_present_nothing_changes() {
        let f = fx(0);
        f.mouse.store(true, SeqCst);
        f.g.update();
        f.g.release();
        assert_eq!(f.flags.load(SeqCst), 0);
    }
}
