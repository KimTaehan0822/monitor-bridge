//! Raw user32/kernel32/shcore declarations used by this crate (same style as dpapi.rs, no extra crate).
#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
pub struct MONITORINFOEXW {
    pub cb_size: u32,
    pub rc_monitor: RECT,
    pub rc_work: RECT,
    pub flags: u32,
    pub device: [u16; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MOUSEINPUT {
    pub dx: i32,
    pub dy: i32,
    pub mouse_data: u32,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KEYBDINPUT {
    pub vk: u16,
    pub scan: u16,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union InputUnion {
    pub mi: MOUSEINPUT,
    pub ki: KEYBDINPUT,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct INPUT {
    pub kind: u32,
    pub u: InputUnion,
}

#[repr(C)]
pub struct MSLLHOOKSTRUCT {
    pub pt: POINT,
    pub mouse_data: u32,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

#[repr(C)]
pub struct KBDLLHOOKSTRUCT {
    pub vk_code: u32,
    pub scan_code: u32,
    pub flags: u32,
    pub time: u32,
    pub extra: usize,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: isize,
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
    pub time: u32,
    pub pt: POINT,
}

#[repr(C)]
pub struct LASTINPUTINFO {
    pub cb_size: u32,
    pub time: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct MOUSEKEYS {
    pub size: u32,
    pub flags: u32,
    pub max_speed: u32,
    pub time_to_max_speed: u32,
    pub ctrl_speed: u32,
    pub reserved1: u32,
    pub reserved2: u32,
}

pub type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;
pub type MonitorEnumProc = unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32;

pub const INPUT_MOUSE: u32 = 0;
pub const INPUT_KEYBOARD: u32 = 1;
pub const WH_KEYBOARD_LL: i32 = 13;
pub const WH_MOUSE_LL: i32 = 14;
pub const WM_QUIT: u32 = 0x12;
pub const WM_APP: u32 = 0x8000;

#[link(name = "user32")]
extern "system" {
    pub fn EnumDisplayMonitors(hdc: isize, clip: *const RECT, proc_: MonitorEnumProc, data: isize) -> i32;
    pub fn GetMonitorInfoW(monitor: isize, info: *mut MONITORINFOEXW) -> i32;
    pub fn SendInput(count: u32, inputs: *const INPUT, size: i32) -> u32;
    pub fn GetSystemMetrics(index: i32) -> i32;
    pub fn GetCursorPos(p: *mut POINT) -> i32;
    pub fn SetCursorPos(x: i32, y: i32) -> i32;
    pub fn SetWindowsHookExW(id: i32, proc_: HookProc, module: isize, thread: u32) -> isize;
    pub fn UnhookWindowsHookEx(hook: isize) -> i32;
    pub fn CallNextHookEx(hook: isize, code: i32, wparam: usize, lparam: isize) -> isize;
    pub fn GetMessageW(msg: *mut MSG, hwnd: isize, min: u32, max: u32) -> i32;
    pub fn PostThreadMessageW(thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
    pub fn RegisterHotKey(hwnd: isize, id: i32, modifiers: u32, vk: u32) -> i32;
    pub fn UnregisterHotKey(hwnd: isize, id: i32) -> i32;
    pub fn GetLastInputInfo(info: *mut LASTINPUTINFO) -> i32;
    pub fn CreateCursor(inst: isize, xhot: i32, yhot: i32, w: i32, h: i32, and_mask: *const u8, xor_mask: *const u8) -> isize;
    pub fn SetSystemCursor(cursor: isize, id: u32) -> i32;
    pub fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
    pub fn GetAsyncKeyState(vk: i32) -> i16;
    pub fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
}

#[link(name = "ws2_32")]
extern "system" {
    pub fn setsockopt(s: usize, level: i32, name: i32, value: *const u8, len: i32) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    pub fn GetModuleHandleW(name: *const u16) -> isize;
    pub fn GetCurrentThreadId() -> u32;
    pub fn GetCurrentThread() -> isize;
    pub fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    pub fn GetTickCount() -> u32;
    pub fn GetLastError() -> u32;
    pub fn GetComputerNameW(buf: *mut u16, size: *mut u32) -> i32;
}

#[link(name = "shcore")]
extern "system" {
    pub fn GetDpiForMonitor(monitor: isize, kind: u32, dpi_x: *mut u32, dpi_y: *mut u32) -> i32;
}
