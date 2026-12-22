//! Hides the mouse pointer everywhere (including OBS captures) by swapping every system cursor for a
//! transparent one; `restore` reloads the user's cursor scheme (C# `CursorHider`).
//! No tests: both calls change the real system cursor.

use crate::sys::*;
use std::sync::Mutex;

const IDS: [u32; 14] = [32512, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651];
const SPI_SETCURSORS: u32 = 0x57;
static HIDDEN: Mutex<bool> = Mutex::new(false);

pub fn is_hidden() -> bool {
    *HIDDEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn hide() {
    let mut hidden = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
    if *hidden {
        return;
    }
    let and = [0xFFu8; 32 * 32 / 8];
    let xor = [0u8; 32 * 32 / 8];
    for id in IDS {
        // SetSystemCursor takes ownership and destroys the handle, so every id needs its own cursor.
        let c = unsafe { CreateCursor(0, 0, 0, 32, 32, and.as_ptr(), xor.as_ptr()) };
        if c != 0 {
            unsafe { SetSystemCursor(c, id) };
        }
    }
    *hidden = true;
}

/// Always safe to call; also run at startup in case a previous run died while hidden.
pub fn restore() {
    let mut hidden = HIDDEN.lock().unwrap_or_else(|e| e.into_inner());
    unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, std::ptr::null_mut(), 0) };
    *hidden = false;
}
