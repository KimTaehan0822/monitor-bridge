//! The notification-area icon (C# `NotifyIcon` in `TrayContext`), its pictures (C# `Icons`), and the hidden
//! window that also hears display, session and logoff changes for the app. Everything here runs on the thread
//! that made the `Tray`; that thread must pump messages (the Slint event loop does).

use crate::paint::{self, Canvas};
use std::cell::RefCell;
use std::io::{Error, Result};
use std::rc::Rc;
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, RegisterClassExW, RegisterWindowMessageW, SetWindowLongPtrW, GWLP_USERDATA, WM_APP,
    WM_DISPLAYCHANGE, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_POPUP,
};

pub use icons::Icon;

const WM_TRAY: u32 = WM_APP + 1;

type Slot<T> = RefCell<Option<Rc<dyn Fn(T)>>>;

fn fire<T>(slot: &Slot<T>, v: T) {
    let f = slot.borrow().clone();
    if let Some(f) = f {
        f(v);
    }
}

#[derive(Default)]
struct Callbacks {
    left: Slot<()>,
    double: Slot<()>,
    right: Slot<(i32, i32)>,
    balloon: Slot<()>,
    display: Slot<()>,
    session: Slot<()>,
    end_session: Slot<()>,
}

struct State {
    hwnd: HWND,
    icon: RefCell<Icon>,
    tip: RefCell<String>,
    taskbar_created: u32,
    cb: Callbacks,
}

/// The tray icon. Not `Send`: keep it on the thread that made it.
pub struct Tray {
    st: Box<State>,
}

/// `s` as a NUL-terminated fixed buffer, cut to fit (Windows rejects longer tray texts).
fn fixed<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (o, c) in out.iter_mut().take(N - 1).zip(s.encode_utf16()) {
        *o = c;
    }
    out
}

impl State {
    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon.borrow().handle(),
            szTip: fixed(&self.tip.borrow()),
            ..Default::default()
        }
    }

    fn notify(&self, op: windows::Win32::UI::Shell::NOTIFY_ICON_MESSAGE, d: &NOTIFYICONDATAW) -> bool {
        // SAFETY: `d` is a fully initialised NOTIFYICONDATAW for our own window.
        unsafe { Shell_NotifyIconW(op, d).as_bool() }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA holds the boxed State while the Tray lives; it is cleared before the box is freed.
    let st = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() };
    if let Some(st) = st {
        match msg {
            WM_TRAY => match lp.0 as u32 & 0xFFFF {
                WM_LBUTTONUP => fire(&st.cb.left, ()),
                WM_LBUTTONDBLCLK => fire(&st.cb.double, ()),
                WM_RBUTTONUP => {
                    // The click gives this process the right to take the foreground only now; keep it so the menu
                    // window can come to the front (the classic tray-menu rule).
                    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd) };
                    fire(&st.cb.right, cursor_pos())
                }
                NIN_BALLOONUSERCLICK => fire(&st.cb.balloon, ()),
                _ => {}
            },
            WM_DISPLAYCHANGE => fire(&st.cb.display, ()),
            WM_WTSSESSION_CHANGE => fire(&st.cb.session, ()),
            WM_ENDSESSION if wp.0 != 0 => fire(&st.cb.end_session, ()),
            m if m == st.taskbar_created && m != 0 => {
                // Explorer restarted: the icon is gone until added again (NotifyIcon did this too).
                st.notify(NIM_ADD, &st.data());
            }
            _ => {}
        }
    }
    // SAFETY: plain default handling.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn instance() -> HINSTANCE {
    // SAFETY: null asks for this exe's own module.
    HINSTANCE(unsafe { crate::sys::GetModuleHandleW(std::ptr::null()) } as *mut _)
}

impl Tray {
    /// Makes the hidden window and shows `icon` in the notification area with the tooltip "Monitor Bridge".
    pub fn new(icon: &Icon) -> Result<Tray> {
        let class = w!("MonitorBridgeTray");
        let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: instance(), lpszClassName: class, ..Default::default() };
        // SAFETY: the class struct lives across the call; a second registration just fails, which is fine.
        unsafe { RegisterClassExW(&wc) };
        // A hidden top-level window (not message-only): only those hear WM_DISPLAYCHANGE and TaskbarCreated.
        // SAFETY: registered class above, no parent, never shown.
        let hwnd = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW, class, w!("Monitor Bridge"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance()), None) }.map_err(Error::other)?;
        // SAFETY: constant NUL-terminated name.
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let st = Box::new(State { hwnd, icon: RefCell::new(icon.clone()), tip: RefCell::new("Monitor Bridge".into()), taskbar_created, cb: Callbacks::default() });
        // SAFETY: the box outlives the window (Drop clears the pointer before freeing).
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*st as *const State as isize) };
        // SAFETY: our window; failure only means no lock/unlock notices.
        if let Err(e) = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) } {
            mb_core::log::error(&format!("session notifications: {e}"));
        }
        if !st.notify(NIM_ADD, &st.data()) {
            mb_core::log::error("tray icon could not be added");
        }
        Ok(Tray { st })
    }

    /// The hidden message window that owns the icon.
    pub fn hwnd(&self) -> isize {
        self.st.hwnd.0 as isize
    }

    pub fn set_icon(&self, icon: &Icon) {
        *self.st.icon.borrow_mut() = icon.clone();
        self.st.notify(NIM_MODIFY, &self.st.data());
    }

    /// Cut to 127 characters (C# `TransferProgress.Tooltip` already does).
    pub fn set_tooltip(&self, text: &str) {
        if *self.st.tip.borrow() == text {
            return;
        }
        *self.st.tip.borrow_mut() = text.to_string();
        self.st.notify(NIM_MODIFY, &self.st.data());
    }

    /// A Windows notification from the icon (C# `ShowBalloonTip(..., ToolTipIcon.Info)`).
    pub fn balloon(&self, title: &str, text: &str) {
        self.show_balloon(title, text, false);
    }

    /// The same with the warning sign (C# `ToolTipIcon.Warning`).
    pub fn balloon_warning(&self, title: &str, text: &str) {
        self.show_balloon(title, text, true);
    }

    fn show_balloon(&self, title: &str, text: &str, warning: bool) {
        let mut d = self.st.data();
        d.uFlags = NIF_INFO;
        d.szInfo = fixed(text);
        d.szInfoTitle = fixed(title);
        d.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
        d.Anonymous.uTimeout = 5000;
        self.st.notify(NIM_MODIFY, &d);
    }

    // Callbacks run on this thread, inside the message loop: keep them short.
    pub fn on_left_click(&self, cb: impl Fn() + 'static) {
        *self.st.cb.left.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
    pub fn on_double_click(&self, cb: impl Fn() + 'static) {
        *self.st.cb.double.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
    /// With the cursor position (physical pixels), where the menu opens.
    pub fn on_right_click(&self, cb: impl Fn(i32, i32) + 'static) {
        *self.st.cb.right.borrow_mut() = Some(Rc::new(move |(x, y)| cb(x, y)));
    }
    pub fn on_balloon_click(&self, cb: impl Fn() + 'static) {
        *self.st.cb.balloon.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
    /// WM_DISPLAYCHANGE: monitors were added, removed or changed.
    pub fn on_display_changed(&self, cb: impl Fn() + 'static) {
        *self.st.cb.display.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
    /// WM_WTSSESSION_CHANGE: locked, unlocked, switched user (C# `SystemEvents.SessionSwitch`).
    pub fn on_session_switch(&self, cb: impl Fn() + 'static) {
        *self.st.cb.session.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
    /// Windows is logging off or shutting down; the process ends right after.
    pub fn on_end_session(&self, cb: impl Fn() + 'static) {
        *self.st.cb.end_session.borrow_mut() = Some(Rc::new(move |()| cb()));
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let st = &self.st;
        st.notify(NIM_DELETE, &st.data());
        // SAFETY: our own window; the pointer is cleared before the State box is freed.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(st.hwnd);
            SetWindowLongPtrW(st.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(st.hwnd);
        }
    }
}

/// The cursor in physical screen pixels.
pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: writes one POINT.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The work area (screen minus taskbar) of the monitor at this point: (left, top, right, bottom).
pub fn work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: MonitorFromPoint never fails with DEFAULTTONEAREST; writes one MONITORINFO.
    let _ = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut mi) };
    let r = mi.rcWork;
    (r.left, r.top, r.right, r.bottom)
}

/// Gives an already shown window no taskbar button and brings it to the front (menus and the paste question).
/// Never hides it meanwhile: a menu closes when it loses activation.
pub fn as_tool_window(hwnd: isize) {
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, SetForegroundWindow, GWL_EXSTYLE, WS_EX_APPWINDOW};
    let h = HWND(hwnd as *mut _);
    // SAFETY: style bits on a window of this process; COM is (already) initialised on this UI thread.
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize));
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        match CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER) {
            Ok(t) => {
                if t.HrInit().is_ok() {
                    let _ = t.DeleteTab(h);
                }
            }
            Err(e) => mb_core::log::error(&format!("taskbar list: {e}")),
        }
        let _ = SetForegroundWindow(h);
    }
}

/// The display scale (1.0 = 100 %) of the monitor at a screen point.
pub fn scale_at(x: i32, y: i32) -> f32 {
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: MonitorFromPoint never fails with DEFAULTTONEAREST; writes two numbers.
    let m = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    if unsafe { crate::sys::GetDpiForMonitor(m.0 as isize, 0, &mut dx, &mut dy) } != 0 {
        return 1.0;
    }
    dx as f32 / 96.0
}

/// A window's rectangle on screen (left, top, right, bottom).
pub fn window_rect(hwnd: isize) -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    // SAFETY: writes one RECT; a stale handle leaves it empty.
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(HWND(hwnd as *mut _), &mut r) };
    (r.left, r.top, r.right, r.bottom)
}

/// A mouse button is down now, or went down since the last call. Read-only.
pub fn mouse_pressed() -> bool {
    // SAFETY: reads key state only (left, right, middle button).
    [0x01, 0x02, 0x04].iter().any(|&v| unsafe { crate::sys::GetAsyncKeyState(v) } as u16 & 0x8001 != 0)
}

/// The window that has the keyboard and the user's attention now.
pub fn foreground() -> isize {
    // SAFETY: no arguments; only reads the current foreground window.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize
}

/// The taskbar and the tray overflow area: clicking the icon can hand the foreground back to them for a moment,
/// which must not count as "clicked elsewhere".
pub fn is_shell_tray(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetClassNameW, GA_ROOT};
    // SAFETY: reads a class name; a stale handle just gives an empty name.
    let class = unsafe {
        let root = GetAncestor(HWND(hwnd as *mut _), GA_ROOT);
        let mut buf = [0u16; 64];
        let n = GetClassNameW(root, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    };
    matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" | "TopLevelWindowForOverflowXamlIsland")
}

/// Brings a window to the front (C# `Form.Activate`).
pub fn bring_to_front(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_RESTORE};
    // SAFETY: a window of this process.
    unsafe {
        let _ = ShowWindow(HWND(hwnd as *mut _), SW_RESTORE);
        let _ = SetForegroundWindow(HWND(hwnd as *mut _));
    }
}

/// The tray pictures (C# `Icons`): a cursor crossing between two monitors, a padlock badge when locked.
pub mod icons {
    use super::*;
    use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, GetSystemMetrics, HICON, ICONINFO, SM_CXSMICON};

    /// Sizes in the exe icon (Explorer, taskbar, Alt+Tab at any display scale).
    pub const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
    pub const TEAL: &str = "#1F8A84";
    pub const AMBER: &str = "#C98A00";
    pub const GRAY: &str = "#808080";

    // Drawn on a 32x32 grid: a mouse cursor crossing between two monitors.
    const CURSOR: [(f32, f32); 7] = [(13.0, 9.0), (13.0, 24.0), (16.6, 20.6), (19.3, 26.4), (21.6, 25.3), (18.9, 19.6), (23.6, 19.4)];
    const WHITE: [u8; 3] = [255, 255, 255];

    /// The picture at `size`×`size` in `color` ("#RRGGBB") as straight-alpha RGBA rows, top first.
    pub fn render(size: u32, color: &str, locked: bool) -> Vec<u8> {
        let c = paint::hex(color);
        let k = 32.0 / size as f32;
        let mut cv = Canvas::new(size as usize, size as usize);
        // Every shape is tested on the 32-grid.
        let mut fill = |rgb: [u8; 3], inside: &dyn Fn(f32, f32) -> bool| cv.fill(rgb, 1.0, |x, y| inside(x * k, y * k));
        for sx in [1.5f32, 18.5] {
            fill(c, &|x, y| paint::round_rect(x, y, sx, 8.0, 12.0, 11.0, 1.8).abs() <= 1.2);
            fill(c, &|x, y| x >= sx + 4.0 && x <= sx + 8.0 && (21.0..=24.0).contains(&y));
        }
        fill(c, &|x, y| paint::in_polygon(x, y, &CURSOR));
        fill(WHITE, &|x, y| paint::polygon_edge(x, y, &CURSOR) <= 0.6);
        if locked {
            fill(c, &|x, y| paint::dist(x, y, 25.0, 25.0) <= 6.5);
            fill(WHITE, &|x, y| (paint::dist(x, y, 25.0, 25.0) - 6.5).abs() <= 0.75);
            fill(WHITE, &|x, y| (22.0..=28.0).contains(&x) && (24.0..=28.5).contains(&y));
            fill(WHITE, &|x, y| y <= 22.9 && (paint::dist(x, y, 25.0, 22.9) - 1.7).abs() <= 0.6);
            fill(WHITE, &|x, y| paint::segment(x, y, (23.3, 22.9), (23.3, 24.0)) <= 0.6 || paint::segment(x, y, (26.7, 22.9), (26.7, 24.0)) <= 0.6);
        }
        cv.rgba()
    }

    /// A multi-size .ico: 256 as PNG, smaller sizes as 32-bit bitmaps (what every reader understands).
    pub fn ico(color: &str) -> Vec<u8> {
        let images: Vec<Vec<u8>> = ICO_SIZES.iter().map(|&s| if s >= 256 { png(s, &render(s, color, false)) } else { dib(s, &render(s, color, false)) }).collect();
        let mut out = Vec::new();
        out.extend_from_slice(&[0, 0, 1, 0]);
        out.extend_from_slice(&(images.len() as u16).to_le_bytes());
        let mut offset = 6 + 16 * images.len() as u32;
        for (i, img) in images.iter().enumerate() {
            let dim = if ICO_SIZES[i] >= 256 { 0 } else { ICO_SIZES[i] as u8 }; // 0 means 256
            out.extend_from_slice(&[dim, dim, 0, 0]);
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&(img.len() as u32).to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            offset += img.len() as u32;
        }
        for img in &images {
            out.extend_from_slice(img);
        }
        out
    }

    fn png(size: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, size, size);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        if let Ok(mut w) = enc.write_header() {
            let _ = w.write_image_data(rgba);
        }
        out
    }

    /// Icon bitmap: header with doubled height, BGRA rows bottom-up, then an all-clear AND mask (alpha does the work).
    fn dib(s: u32, rgba: &[u8]) -> Vec<u8> {
        let mask_row = s.div_ceil(32) * 4;
        let mut w = Vec::new();
        for v in [40u32, s, s * 2] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&32u16.to_le_bytes());
        for v in [0u32, s * s * 4 + mask_row * s, 0, 0, 0, 0] {
            w.extend_from_slice(&v.to_le_bytes());
        }
        for y in (0..s as usize).rev() {
            for p in rgba[y * s as usize * 4..(y + 1) * s as usize * 4].chunks(4) {
                w.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        w.resize(w.len() + (mask_row * s) as usize, 0);
        w
    }

    /// A Windows icon handle; cheap to clone, destroyed with the last clone.
    #[derive(Clone)]
    pub struct Icon(Rc<Handle>);
    struct Handle(HICON);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: an icon this module created.
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }

    impl Icon {
        pub(crate) fn handle(&self) -> HICON {
            self.0 .0
        }

        /// From straight-alpha RGBA rows.
        pub fn from_rgba(size: u32, rgba: &[u8]) -> Result<Icon> {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: size as i32,
                    biHeight: -(size as i32), // top row first
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            // SAFETY: a 32-bit top-down DIB of size², filled below within its length; both bitmaps are deleted
            // after CreateIconIndirect copied them.
            unsafe {
                let color = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(Error::other)?;
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (size * size * 4) as usize);
                for (d, s) in px.chunks_mut(4).zip(rgba.chunks(4)) {
                    d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                }
                let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
                let info = ICONINFO { fIcon: true.into(), hbmColor: color, hbmMask: mask, ..Default::default() };
                let icon = CreateIconIndirect(&info);
                let _ = DeleteObject(HGDIOBJ(color.0));
                let _ = DeleteObject(HGDIOBJ(mask.0));
                Ok(Icon(Rc::new(Handle(icon.map_err(Error::other)?))))
            }
        }

        fn make(color: &str, locked: bool) -> Icon {
            // The small-icon size at this display scale (the tray's size).
            // SAFETY: plain metric query.
            let size = (unsafe { GetSystemMetrics(SM_CXSMICON) }).clamp(16, 64) as u32;
            Icon::from_rgba(size, &render(size, color, locked)).unwrap_or_else(|e| {
                mb_core::log::error(&format!("tray icon: {e}"));
                Icon(Rc::new(Handle(HICON::default())))
            })
        }
    }

    pub fn connected() -> Icon {
        Icon::make(TEAL, false)
    }
    pub fn locked() -> Icon {
        Icon::make(AMBER, true)
    }
    pub fn disconnected() -> Icon {
        Icon::make(GRAY, false)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, GetIconInfo, LR_DEFAULTCOLOR};

        fn u16_at(b: &[u8], i: usize) -> u16 {
            u16::from_le_bytes([b[i], b[i + 1]])
        }
        fn u32_at(b: &[u8], i: usize) -> u32 {
            u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
        }

        // C# IconsTests.WriteIco_HoldsEverySize
        #[test]
        fn ico_holds_every_size() {
            let bytes = ico(TEAL);
            assert_eq!(&bytes[..4], &[0, 0, 1, 0]);
            assert_eq!(u16_at(&bytes, 4) as usize, ICO_SIZES.len());
            for (i, &size) in ICO_SIZES.iter().enumerate().filter(|(_, &s)| s < 256) {
                let e = 6 + 16 * i;
                let (len, off) = (u32_at(&bytes, e + 8) as usize, u32_at(&bytes, e + 12) as usize);
                // Windows itself reads the entry at its size.
                // SAFETY: the slice is one icon image; the handle is destroyed after reading its size.
                unsafe {
                    let h = CreateIconFromResourceEx(&bytes[off..off + len], true, 0x0003_0000, size as i32, size as i32, LR_DEFAULTCOLOR).unwrap();
                    let mut info = ICONINFO::default();
                    GetIconInfo(h, &mut info).unwrap();
                    let mut bm = windows::Win32::Graphics::Gdi::BITMAP::default();
                    windows::Win32::Graphics::Gdi::GetObjectW(HGDIOBJ(info.hbmColor.0), std::mem::size_of_val(&bm) as i32, Some(&mut bm as *mut _ as *mut _));
                    assert_eq!(bm.bmWidth as u32, size);
                    let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
                    let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
                    let _ = DestroyIcon(h);
                }
            }
            let last = 6 + 16 * (ICO_SIZES.len() - 1);
            assert_eq!(bytes[last], 0); // 0 = 256 wide
            let off = u32_at(&bytes, last + 12) as usize;
            assert_eq!(&bytes[off..off + 4], &[0x89, b'P', b'N', b'G']);
        }

        // C# IconsTests.Render_DrawsInTheGivenColor
        #[test]
        fn render_draws_in_the_given_color() {
            let px = render(32, TEAL, false);
            let at = |x: usize, y: usize| &px[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
            assert_eq!(at(15, 16), &[0x1F, 0x8A, 0x84, 255]); // inside the cursor
            assert_eq!(at(0, 0)[3], 0); // transparent corner
        }

        #[test]
        fn locked_has_a_white_padlock() {
            let px = render(32, AMBER, true);
            let at = |x: usize, y: usize| &px[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
            assert_eq!(at(25, 26), &[255, 255, 255, 255]); // padlock body
            assert_eq!(at(25, 29), &[0xC9, 0x8A, 0x00, 255]); // badge under it
        }

        #[test]
        fn icon_handles_are_made() {
            assert!(!Icon::from_rgba(16, &render(16, GRAY, false)).unwrap().handle().is_invalid());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_are_cut_to_fit_with_a_terminator() {
        let t: [u16; 4] = fixed("가나다라마");
        assert_eq!(t, [0xAC00, 0xB098, 0xB2E4, 0]);
        let short: [u16; 4] = fixed("a");
        assert_eq!(short, [b'a' as u16, 0, 0, 0]);
    }
}
