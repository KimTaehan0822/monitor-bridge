//! A short expanding ring at a screen point, so the cursor is easy to find (C# `RippleWindow`). A layered window:
//! click-through, never activated, no taskbar button, topmost. Per-pixel alpha, so its edges are smooth.

use crate::paint::{self, Canvas};
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, KillTimer, RegisterClassExW, SetTimer, SetWindowLongPtrW, ShowWindow, UpdateLayeredWindow, GWLP_USERDATA,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WM_NCDESTROY, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

// shortcut: fixed physical size, not scaled per monitor DPI (as C#); scale it if it looks small on high-DPI screens.
const BOX: usize = 160;
const DURATION_MS: f64 = 450.0;
const RING: &str = "#1F8A84";

/// The ring at `progress` (0..1) on a transparent `size`×`size` square.
pub(crate) fn frame(size: usize, progress: f64) -> Canvas {
    let ease = (1.0 - (1.0 - progress).powi(3)) as f32;
    let max = size as f32 / 2.0 - 6.0;
    let r = 10.0 + (max - 10.0) * ease;
    let c = size as f32 / 2.0;
    let mut cv = Canvas::new(size, size);
    cv.fill([255, 255, 255], 1.0, |x, y| (paint::dist(x, y, c, c) - r).abs() <= 4.0);
    cv.fill(paint::hex(RING), 1.0, |x, y| (paint::dist(x, y, c, c) - r).abs() <= 2.0);
    cv
}

/// Check without showing anything (C# `RenderFrames`): frames at 0/33/66/90% on dark and light backgrounds, each
/// faded as on screen. RGB rows, (width, height, pixels).
pub fn preview() -> (u32, u32, Vec<u8>) {
    let at = [0.0, 0.33, 0.66, 0.9];
    let (w, h) = (BOX * at.len(), BOX * 2);
    let mut out = vec![0u8; w * h * 3];
    for (row, bg) in [[30u8, 30, 30], [235, 235, 235]].iter().enumerate() {
        for (i, &p) in at.iter().enumerate() {
            let px = frame(BOX, p).rgba();
            let fade = 1.0 - p as f32;
            for y in 0..BOX {
                for x in 0..BOX {
                    let s = &px[(y * BOX + x) * 4..][..4];
                    let a = s[3] as f32 / 255.0 * fade;
                    let d = &mut out[((row * BOX + y) * w + i * BOX + x) * 3..][..3];
                    for k in 0..3 {
                        d[k] = (s[k] as f32 * a + bg[k] as f32 * (1.0 - a)).round() as u8;
                    }
                }
            }
        }
    }
    (w as u32, h as u32, out)
}

struct State {
    start: Instant,
    x: i32,
    y: i32,
}

fn progress(st: &State) -> f64 {
    (st.start.elapsed().as_secs_f64() * 1000.0 / DURATION_MS).min(1.0)
}

/// Puts the frame for `p` on the window, faded by `1 - p`.
fn update(hwnd: HWND, st: &State, p: f64) {
    let bgra = frame(BOX, p).bgra_premultiplied();
    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: BOX as i32,
            biHeight: -(BOX as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: a BOX² 32-bit DIB filled within its length; every GDI object made here is released here.
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(Some(mem), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::slice::from_raw_parts_mut(bits as *mut u8, bgra.len()).copy_from_slice(&bgra);
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let half = BOX as i32 / 2;
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: ((1.0 - p) * 255.0) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&POINT { x: st.x - half, y: st.y - half }),
                Some(&SIZE { cx: BOX as i32, cy: BOX as i32 }),
                Some(mem),
                Some(&POINT::default()),
                Default::default(),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: GWLP_USERDATA holds the boxed State from `play` until WM_NCDESTROY frees it.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
        match msg {
            WM_TIMER if !ptr.is_null() => {
                let p = progress(&*ptr);
                if p >= 1.0 {
                    let _ = KillTimer(Some(hwnd), 1);
                    let _ = DestroyWindow(hwnd);
                } else {
                    update(hwnd, &*ptr, p);
                }
                return LRESULT(0);
            }
            WM_NCDESTROY if !ptr.is_null() => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Plays the ripple centred on this screen point (physical pixels). Call on a thread that pumps messages.
pub fn play(x: i32, y: i32) {
    // SAFETY: null asks for this exe's own module.
    let inst = HINSTANCE(unsafe { crate::sys::GetModuleHandleW(std::ptr::null()) } as *mut _);
    let class = w!("MonitorBridgeRipple");
    let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: class, ..Default::default() };
    // SAFETY: the window owns the boxed state (freed on WM_NCDESTROY); a second class registration just fails.
    unsafe {
        RegisterClassExW(&wc);
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let half = BOX as i32 / 2;
        let Ok(hwnd) = CreateWindowExW(ex, class, w!(""), WS_POPUP, x - half, y - half, BOX as i32, BOX as i32, None, None, Some(inst), None) else {
            mb_core::log::error("ripple window could not be made");
            return;
        };
        let st = Box::new(State { start: Instant::now(), x, y });
        update(hwnd, &st, 0.0);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(st) as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), 1, 15, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_starts_small_and_grows() {
        let c = BOX / 2;
        let alpha = |p: f64, dx: usize| frame(BOX, p).rgba()[(c * BOX + c + dx) * 4 + 3];
        assert_eq!(alpha(0.0, 0), 0); // the centre stays clear
        assert_eq!(alpha(0.0, 10), 255); // radius 10 at the start
        assert_eq!(alpha(0.0, 60), 0);
        assert_eq!(alpha(0.99, 70), 255); // near the edge at the end (80 - 6 = 74, eased)
        let px = frame(BOX, 0.0).rgba();
        assert_eq!(&px[(c * BOX + c + 10) * 4..][..3], &[0x1F, 0x8A, 0x84]);
    }

    #[test]
    fn preview_has_eight_frames() {
        let (w, h, px) = preview();
        assert_eq!((w, h), (640, 320));
        assert_eq!(px.len(), 640 * 320 * 3);
        assert_eq!(&px[..3], &[30, 30, 30]);
    }
}
