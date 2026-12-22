//! The Windows side of clipboard sync (C# `ClipboardSync` minus the network): read what is on the clipboard
//! (files, image as PNG, text, in that order), write text, an image or a file list, and listen for changes.
//! Another app may hold the clipboard open for a moment, so opening is retried.

use std::io::{Error, ErrorKind, Result};
use std::path::PathBuf;
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW, RegisterClassW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT, WNDCLASSW,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

/// Posted to the listener window when the clipboard content changed.
pub const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const CF_UNICODETEXT: u32 = 13;
const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipContent {
    Text(String),
    Png(Vec<u8>),
    Files(Vec<PathBuf>),
}

// ---- pure conversions ----

fn le_i32(b: &[u8], i: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn le_u32(b: &[u8], i: usize) -> Option<u32> {
    Some(le_i32(b, i)? as u32)
}

fn le_u16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

/// A device-independent bitmap (what CF_DIB holds) to PNG. 24 and 32 bits per pixel only; None for anything else.
/// A 32-bit DIB with all-zero alpha is a plain RGB image (most apps leave the 4th byte empty), so it becomes opaque.
pub fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    let header = le_u32(dib, 0)? as usize;
    let (width, height_raw) = (le_i32(dib, 4)?, le_i32(dib, 8)?);
    let (bits, compression, clr_used) = (le_u16(dib, 14)? as usize, le_u32(dib, 16)?, le_u32(dib, 32)? as usize);
    if header < 40 || width <= 0 || height_raw == 0 || !matches!(bits, 24 | 32) || !matches!(compression, 0 | 3) || width > 32_768 || height_raw.unsigned_abs() > 32_768 {
        return None;
    }
    let (w, h, top_down) = (width as usize, height_raw.unsigned_abs() as usize, height_raw < 0);
    // BI_BITFIELDS puts three masks after a 40-byte header; later headers carry them inside. Only the usual BGR(A) order is read.
    let masks = if compression == 3 && header == 40 { 12 } else { 0 };
    let start = header + masks + clr_used * 4;
    let stride = (w * bits).div_ceil(32) * 4;
    let pixels = dib.get(start..start + stride * h)?;
    let bytes_per = bits / 8;
    let any_alpha = bits == 32 && pixels.chunks(stride).any(|row| row[..w * 4].chunks(4).any(|p| p[3] != 0));
    let mut out = Vec::with_capacity(w * h * if any_alpha { 4 } else { 3 });
    for y in 0..h {
        let row_start = (if top_down { y } else { h - 1 - y }) * stride;
        for px in pixels[row_start..row_start + w * bytes_per].chunks(bytes_per) {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
            if any_alpha {
                out.push(px[3]);
            }
        }
    }
    let mut png = Vec::new();
    let mut enc = png::Encoder::new(&mut png, w as u32, h as u32);
    enc.set_color(if any_alpha { png::ColorType::Rgba } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(&out).ok()?;
    Some(png)
}

/// A PNG to a 32-bit bottom-up DIB (BITMAPINFOHEADER, BI_RGB) for CF_DIB.
pub fn png_to_dib(png_bytes: &[u8]) -> Option<Vec<u8>> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let channels = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return None, // normalize_to_color8 expands it, so not reached
    };
    let mut out = Vec::with_capacity(40 + w * h * 4);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // BI_RGB
    out.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]); // resolution, palette counts
    for y in (0..h).rev() {
        for px in buf[y * w * channels..(y + 1) * w * channels].chunks(channels) {
            let (r, g, b, a) = match channels {
                1 => (px[0], px[0], px[0], 255),
                2 => (px[0], px[0], px[0], px[1]),
                3 => (px[0], px[1], px[2], 255),
                _ => (px[0], px[1], px[2], px[3]),
            };
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    Some(out)
}

/// The paths in a CF_HDROP block (DROPFILES followed by NUL-separated names). Empty when it is not valid.
pub fn parse_hdrop(data: &[u8]) -> Vec<PathBuf> {
    let (Some(offset), Some(wide)) = (le_u32(data, 0), le_u32(data, 16)) else { return Vec::new() };
    let Some(list) = data.get(offset as usize..) else { return Vec::new() };
    if wide != 0 {
        let units: Vec<u16> = list.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        units.split(|&u| u == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(String::from_utf16_lossy(s))).collect()
    } else {
        list.split(|&b| b == 0).take_while(|s| !s.is_empty()).map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned())).collect()
    }
}

/// A CF_HDROP block (wide names) for these paths.
pub fn build_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&20u32.to_le_bytes()); // names start after the 20-byte DROPFILES
    out.extend_from_slice(&[0; 8]); // drop point
    out.extend_from_slice(&0u32.to_le_bytes()); // not in the non-client area
    out.extend_from_slice(&1u32.to_le_bytes()); // wide characters
    for p in paths {
        for u in p.to_string_lossy().encode_utf16().chain(Some(0)) {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    out.extend_from_slice(&[0, 0]);
    out
}

// ---- the clipboard itself ----

/// The clipboard, open until dropped. Opening is retried because another app may hold it for a moment.
struct Open;

impl Open {
    fn new() -> Result<Open> {
        for i in 0.. {
            // SAFETY: opening without an owner window; closed in Drop.
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Open),
                Err(e) if i >= 4 => return Err(Error::other(e)),
                Err(_) => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        unreachable!()
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: we opened it.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn format_bytes(_open: &Open, format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the global block is locked only while copied.
    unsafe {
        IsClipboardFormatAvailable(format).ok()?;
        let h = GetClipboardData(format).ok()?;
        let g = HGLOBAL(h.0);
        let size = GlobalSize(g);
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, size).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

fn png_format() -> u32 {
    // SAFETY: registers (or looks up) a format by name.
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// What is on the clipboard now: files first, then an image, then text. Err: could not open it; Ok(None): empty or
/// nothing we know.
pub fn read() -> Result<Option<ClipContent>> {
    let open = Open::new().inspect_err(|e| mb_core::log::error(&format!("clipboard: could not open it: {e}")))?;
    if let Some(d) = format_bytes(&open, CF_HDROP) {
        let files = parse_hdrop(&d);
        if !files.is_empty() {
            return Ok(Some(ClipContent::Files(files)));
        }
    }
    if let Some(png) = format_bytes(&open, png_format()) {
        return Ok(Some(ClipContent::Png(png)));
    }
    if let Some(png) = format_bytes(&open, CF_DIB).and_then(|d| dib_to_png(&d)) {
        return Ok(Some(ClipContent::Png(png)));
    }
    let Some(t) = format_bytes(&open, CF_UNICODETEXT) else { return Ok(None) };
    let units: Vec<u16> = t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    Ok((!units.is_empty()).then(|| ClipContent::Text(String::from_utf16_lossy(&units))))
}

/// Puts a copy of `data` on the open clipboard as `format` (the system owns the memory after this).
fn set_bytes(_open: &Open, format: u32, data: &[u8]) -> Result<()> {
    // SAFETY: the block is filled before it is handed over; on failure we still own and free it.
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, data.len()).map_err(Error::other)?;
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return Err(Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        if let Err(e) = SetClipboardData(format, Some(HANDLE(g.0))) {
            let _ = GlobalFree(Some(g));
            return Err(Error::other(e));
        }
    }
    Ok(())
}

pub fn write_text(text: &str) -> Result<()> {
    let open = Open::new()?;
    // SAFETY: clipboard is open.
    unsafe { EmptyClipboard().map_err(Error::other)? };
    let bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(|u| u.to_le_bytes()).collect();
    set_bytes(&open, CF_UNICODETEXT, &bytes)
}

/// Both forms, so any app finds one: the PNG as is, and a DIB for apps that only know bitmaps.
pub fn write_png(png: &[u8]) -> Result<()> {
    let dib = png_to_dib(png).ok_or_else(|| Error::new(ErrorKind::InvalidData, "not a valid PNG"))?;
    let open = Open::new()?;
    // SAFETY: clipboard is open.
    unsafe { EmptyClipboard().map_err(Error::other)? };
    set_bytes(&open, png_format(), png)?;
    set_bytes(&open, CF_DIB, &dib)
}

/// Puts a file list on the clipboard as copied files (paste in Explorer copies them).
pub fn write_files_offer(paths: &[PathBuf]) -> Result<()> {
    let open = Open::new()?;
    // SAFETY: clipboard is open.
    unsafe { EmptyClipboard().map_err(Error::other)? };
    set_bytes(&open, CF_HDROP, &build_hdrop(paths))
}

/// Posts `WM_CLIPBOARDUPDATE` to `hwnd` whenever the clipboard changes.
pub fn listen(hwnd: isize) -> Result<()> {
    // SAFETY: a bad window handle just fails.
    unsafe { AddClipboardFormatListener(HWND(hwnd as *mut _)).map_err(Error::other) }
}

pub fn unlisten(hwnd: isize) {
    // SAFETY: as above.
    unsafe {
        let _ = RemoveClipboardFormatListener(HWND(hwnd as *mut _));
    }
}

/// A hidden message-only window on its own thread that calls `on_change` whenever the clipboard changes
/// (C# `ClipboardSync` was such a window). Dropping it stops listening.
pub struct Watcher {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

thread_local! {
    static ON_CHANGE: std::cell::RefCell<Option<Box<dyn Fn() + Send>>> = const { std::cell::RefCell::new(None) };
}

extern "system" fn watcher_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        ON_CHANGE.with(|f| {
            if let Some(f) = f.borrow().as_ref() {
                f();
            }
        });
        return LRESULT(0);
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub fn watch(on_change: Box<dyn Fn() + Send>) -> Result<Watcher> {
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        ON_CHANGE.with(|f| *f.borrow_mut() = Some(on_change));
        // SAFETY: the window lives and dies on this thread; the class may already exist from an earlier watcher.
        unsafe {
            let class = w!("MonitorBridgeClipboardWatcher");
            let wc = WNDCLASSW { lpfnWndProc: Some(watcher_proc), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = match CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) {
                Ok(h) => h,
                Err(e) => return drop(tx.send(Err(Error::other(e)))),
            };
            if let Err(e) = AddClipboardFormatListener(hwnd) {
                let _ = DestroyWindow(hwnd);
                return drop(tx.send(Err(Error::other(e))));
            }
            let _ = tx.send(Ok(GetCurrentThreadId()));
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
        }
    });
    match rx.recv() {
        Ok(Ok(thread_id)) => Ok(Watcher { thread_id, thread: Some(thread) }),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(Error::other("clipboard watcher thread ended")),
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: ends that thread's message loop.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(png_bytes: &[u8]) -> (u32, u32, png::ColorType, Vec<u8>) {
        let mut r = png::Decoder::new(std::io::Cursor::new(png_bytes)).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let i = r.next_frame(&mut buf).unwrap();
        (i.width, i.height, i.color_type, buf[..i.buffer_size()].to_vec())
    }

    fn header(w: i32, h: i32, bits: u16) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&w.to_le_bytes());
        d.extend_from_slice(&h.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bits.to_le_bytes());
        d.extend_from_slice(&[0; 24]);
        d
    }

    #[test]
    fn dib_24bit_bottom_up_becomes_rgb_png() {
        // 2x2, rows padded to 8 bytes; bottom row first. Pixels are B,G,R.
        let mut d = header(2, 2, 24);
        d.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0]); // bottom: blue, green
        d.extend_from_slice(&[0, 0, 255, 255, 255, 255, 0, 0]); // top: red, white
        let (w, h, ct, px) = decode(&dib_to_png(&d).unwrap());
        assert_eq!((w, h, ct), (2, 2, png::ColorType::Rgb));
        assert_eq!(px, [255, 0, 0, 255, 255, 255, 0, 0, 255, 0, 255, 0]);
    }

    #[test]
    fn dib_32bit_without_alpha_is_opaque() {
        let mut d = header(1, 1, 32);
        d.extend_from_slice(&[10, 20, 30, 0]);
        let (_, _, ct, px) = decode(&dib_to_png(&d).unwrap());
        assert_eq!((ct, px), (png::ColorType::Rgb, vec![30, 20, 10]));
    }

    #[test]
    fn dib_32bit_with_alpha_keeps_it_and_top_down_works() {
        let mut d = header(1, -2, 32); // negative height: top-down
        d.extend_from_slice(&[10, 20, 30, 128, 1, 2, 3, 255]);
        let (_, h, ct, px) = decode(&dib_to_png(&d).unwrap());
        assert_eq!((h, ct), (2, png::ColorType::Rgba));
        assert_eq!(px, [30, 20, 10, 128, 3, 2, 1, 255]);
    }

    #[test]
    fn dib_that_cannot_be_read_gives_none() {
        assert!(dib_to_png(&[]).is_none());
        assert!(dib_to_png(&header(2, 2, 8)).is_none()); // palette bitmaps not supported
        assert!(dib_to_png(&header(2, 2, 24)).is_none()); // no pixel data
        assert!(dib_to_png(&header(0, 2, 24)).is_none());
    }

    #[test]
    fn png_to_dib_round_trips_through_dib_to_png() {
        let mut d = header(2, 2, 32);
        d.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 128]); // bottom: red, green(half alpha)
        d.extend_from_slice(&[255, 0, 0, 255, 255, 255, 255, 255]); // top: blue, white
        let png = dib_to_png(&d).unwrap();
        let dib = png_to_dib(&png).unwrap();
        assert_eq!(dib_to_png(&dib).unwrap(), png);
    }

    #[test]
    fn png_to_dib_rejects_garbage() {
        assert!(png_to_dib(b"nope").is_none());
    }

    /// Only starts and stops listening; nothing is read or written.
    #[test]
    fn watcher_starts_and_stops() {
        let w = watch(Box::new(|| {})).unwrap();
        drop(w);
        drop(watch(Box::new(|| {})).unwrap()); // the window class is already registered the second time
    }

    #[test]
    fn hdrop_round_trips_with_korean_paths() {
        let paths = vec![PathBuf::from(r"C:\Users\김태한\문서\보고서.txt"), PathBuf::from(r"D:\a b\c.png")];
        assert_eq!(parse_hdrop(&build_hdrop(&paths)), paths);
    }

    #[test]
    fn hdrop_ansi_and_bad_data() {
        let mut d = vec![20, 0, 0, 0];
        d.extend_from_slice(&[0; 12]);
        d.extend_from_slice(&0u32.to_le_bytes()); // ANSI
        d.extend_from_slice(b"C:\\a.txt\0C:\\b.txt\0\0");
        assert_eq!(parse_hdrop(&d), [PathBuf::from(r"C:\a.txt"), PathBuf::from(r"C:\b.txt")]);
        assert!(parse_hdrop(&[]).is_empty());
        assert!(parse_hdrop(&[1, 2, 3]).is_empty());
        assert!(parse_hdrop(&build_hdrop(&[])).is_empty());
    }

    /// Opt-in (`cargo test -- --ignored clipboard_live`): touches the real clipboard, so it only runs when the
    /// clipboard is empty or plain text, and puts that text back afterwards.
    #[test]
    #[ignore]
    fn clipboard_live_round_trip() {
        let saved = read().unwrap();
        if !matches!(saved, None | Some(ClipContent::Text(_))) {
            eprintln!("skipped: the clipboard holds something other than text");
            return;
        }
        write_text("미리 보기 text 😀").unwrap();
        assert_eq!(read().unwrap(), Some(ClipContent::Text("미리 보기 text 😀".into())));
        let mut d = header(1, 1, 24);
        d.extend_from_slice(&[1, 2, 3, 0]);
        let png = dib_to_png(&d).unwrap();
        write_png(&png).unwrap();
        assert_eq!(read().unwrap(), Some(ClipContent::Png(png)));
        let files = vec![PathBuf::from(r"C:\Windows\notepad.exe")];
        write_files_offer(&files).unwrap();
        assert_eq!(read().unwrap(), Some(ClipContent::Files(files)));
        match saved {
            Some(ClipContent::Text(t)) => write_text(&t).unwrap(),
            _ => write_text("").unwrap(),
        }
    }
}
