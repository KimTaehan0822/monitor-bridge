//! The small windows (C# `TransferWindow`, `PasteConfirm`, `RippleWindow`). All but `ask_paste` run on the UI
//! thread. Opened only by the person (tray click, notice click, Explorer paste), never by themselves: the game PC's
//! screen is broadcast.

use crate::ui::{PasteConfirmWindow, Theme, TransferWindow};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::files::transfer::FileListOffer;
use slint::{ComponentHandle, PhysicalPosition};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

thread_local! {
    static DARK: Cell<bool> = const { Cell::new(true) };
    static TRANSFER: RefCell<Option<(TransferWindow, slint::Timer)>> = const { RefCell::new(None) };
    static PASTE: RefCell<Option<PasteConfirmWindow>> = const { RefCell::new(None) };
}

/// The window's raw handle once Windows has created it.
pub(crate) fn hwnd(w: &slint::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match w.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// Theme colours and the title bar.
pub(crate) fn apply_theme(theme: &Theme, w: &slint::Window, dark: bool) {
    theme.set_dark(dark);
    if let Some(h) = hwnd(w) {
        mb_win::dark_title::apply(h, dark);
    }
}

/// The theme for the small windows (the tray sets it at start and when settings are saved); open ones follow.
pub fn set_dark(dark: bool) {
    DARK.set(dark);
    TRANSFER.with(|t| {
        if let Some((ui, _)) = t.borrow().as_ref() {
            apply_theme(&ui.global::<Theme>(), ui.window(), dark);
        }
    });
}

pub(crate) fn dark() -> bool {
    DARK.get()
}

/// Moves a shown window to where `at(width, height)` says (physical pixels).
pub(crate) fn place(w: &slint::Window, at: impl FnOnce(i32, i32) -> (i32, i32)) {
    let s = w.size();
    let (x, y) = at(s.width as i32, s.height as i32);
    w.set_position(PhysicalPosition::new(x, y));
}

/// "게임컴" ↔ "송출컴": the PC that is not `peer`.
fn other(peer: &str) -> &'static str {
    if peer == "송출컴" {
        "게임컴"
    } else {
        "송출컴"
    }
}

/// Fills the transfer window from a snapshot (C# `UpdateView`).
pub(crate) fn fill_transfer(ui: &TransferWindow, p: Option<&TransferProgress>) {
    let Some(p) = p else {
        ui.set_has_route(false);
        ui.set_name("전송 중인 파일이 없어요".into());
        ui.set_show_bar(false);
        ui.set_status("상대 PC에서 파일을 복사한 뒤, 탐색기에서 우클릭해 가져오세요.".into());
        ui.set_status_kind(0);
        ui.set_can_cancel(false);
        return;
    };
    let (from, to) = if p.sending { (other(&p.peer_name), p.peer_name.as_str()) } else { (p.peer_name.as_str(), other(&p.peer_name)) };
    ui.set_has_route(true);
    ui.set_from_name(from.into());
    ui.set_from_host(from == "게임컴");
    ui.set_to_name(to.into());
    ui.set_to_host(to == "게임컴");
    ui.set_name(p.name.as_str().into());
    ui.set_show_bar(true);
    ui.set_done(match p.state {
        TransferState::Done => 1.0,
        _ if p.total <= 0 => 0.0,
        _ => (p.done as f64 / p.total as f64).clamp(0.0, 1.0) as f32,
    });
    ui.set_status(p.describe().into());
    ui.set_status_kind(match p.state {
        TransferState::Failed | TransferState::Cancelled => 2,
        TransferState::Done => 1,
        TransferState::Running => 0,
    });
    ui.set_can_cancel(p.state == TransferState::Running);
}

/// Opens the transfer window near the tray, or brings the open one forward (C# `TransferWindow.ShowOrFocus`).
pub fn show_transfer(progress: impl Fn() -> Option<TransferProgress> + 'static, cancel: impl Fn() -> bool + 'static) {
    let open = TRANSFER.with(|t| t.borrow().as_ref().and_then(|(ui, _)| hwnd(ui.window())));
    if let Some(h) = open {
        mb_win::tray::bring_to_front(h);
        return;
    }
    let ui = match TransferWindow::new() {
        Ok(ui) => ui,
        Err(e) => return mb_core::log::error(&format!("transfer window: {e}")),
    };
    ui.global::<Theme>().set_dark(dark());
    let progress = std::rc::Rc::new(progress);
    fill_transfer(&ui, progress().as_ref());
    let (w, p) = (ui.as_weak(), progress.clone());
    ui.on_cancel(move || {
        cancel();
        if let Some(ui) = w.upgrade() {
            fill_transfer(&ui, p().as_ref());
        }
    });
    ui.on_close_window(|| slint::Timer::single_shot(Duration::ZERO, close_transfer));
    ui.window().on_close_requested(|| {
        // After this callback: the window must not be dropped while it runs.
        slint::Timer::single_shot(Duration::ZERO, close_transfer);
        slint::CloseRequestResponse::HideWindow
    });
    let timer = slint::Timer::default();
    let w = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = w.upgrade() {
            fill_transfer(&ui, progress().as_ref());
        }
    });
    let (cx, cy) = mb_win::tray::cursor_pos();
    let (_, _, right, bottom) = mb_win::tray::work_area_at(cx, cy); // near the tray, on the screen in use
    ui.window().set_position(PhysicalPosition::new(right - 420, bottom - 220));
    if let Err(e) = ui.show() {
        return mb_core::log::error(&format!("transfer window: {e}"));
    }
    place(ui.window(), |w, h| (right - w - 16, bottom - h - 16));
    apply_theme(&ui.global::<Theme>(), ui.window(), dark());
    TRANSFER.with(|t| *t.borrow_mut() = Some((ui, timer)));
}

fn close_transfer() {
    if let Some((ui, _)) = TRANSFER.with(|t| t.borrow_mut().take()) {
        let _ = ui.hide();
    }
}

/// Fills the paste question (C# `PasteConfirm` texts).
pub(crate) fn fill_paste(ui: &PasteConfirmWindow, peer: &str, offer: &FileListOffer, folder: &Path) {
    let name = if offer.count > 1 { format!("{} 외 {}개", offer.first_name, offer.count - 1) } else { offer.first_name.clone() };
    ui.set_question(format!("{peer}에서 복사한 파일을 이 폴더로 가져올까요?").into());
    ui.set_what(name.into());
    ui.set_size(format!("({})", TransferProgress::size(offer.total_bytes)).into());
    ui.set_folder(folder.display().to_string().into());
}

/// "Bring these files here?" next to the cursor; true for 가져오기. Blocks the calling thread until answered, so
/// never call it on the UI thread (it would wait forever). Closing the window is 취소.
pub fn ask_paste(peer: &str, offer: &FileListOffer, folder: &Path) -> bool {
    let (tx, rx) = mpsc::channel();
    let (peer, offer, folder) = (peer.to_string(), offer.clone(), folder.to_path_buf());
    let posted = slint::invoke_from_event_loop(move || open_paste(&peer, &offer, &folder, tx));
    posted.is_ok() && rx.recv().unwrap_or(false)
}

fn open_paste(peer: &str, offer: &FileListOffer, folder: &Path, tx: mpsc::Sender<bool>) {
    let ui = match PasteConfirmWindow::new() {
        Ok(ui) => ui,
        Err(e) => return mb_core::log::error(&format!("paste window: {e}")), // tx dropped: the answer is no
    };
    ui.global::<Theme>().set_dark(dark());
    fill_paste(&ui, peer, offer, folder);
    let tx = std::rc::Rc::new(RefCell::new(Some(tx)));
    let answer = move |yes: bool| {
        if let Some(tx) = tx.borrow_mut().take() {
            let _ = tx.send(yes);
        }
        // Drop the window after this callback has returned.
        slint::Timer::single_shot(Duration::ZERO, || {
            if let Some(ui) = PASTE.with(|p| p.borrow_mut().take()) {
                let _ = ui.hide();
            }
        });
    };
    let a = answer.clone();
    ui.on_answer(move |yes| a(yes));
    ui.window().on_close_requested(move || {
        answer(false);
        slint::CloseRequestResponse::HideWindow
    });
    let (cx, cy) = mb_win::tray::cursor_pos();
    ui.window().set_position(PhysicalPosition::new(cx + 12, cy + 12));
    if let Err(e) = ui.show() {
        return mb_core::log::error(&format!("paste window: {e}"));
    }
    // Next to the cursor, but fully on its screen.
    let (l, t, r, b) = mb_win::tray::work_area_at(cx, cy);
    place(ui.window(), |w, h| ((cx + 12).min(r - w).max(l), (cy + 12).min(b - h).max(t)));
    apply_theme(&ui.global::<Theme>(), ui.window(), dark());
    if let Some(h) = hwnd(ui.window()) {
        mb_win::tray::as_tool_window(h);
    }
    PASTE.with(|p| {
        if let Some(old) = p.borrow_mut().replace(ui) {
            let _ = old.hide();
        }
    });
}

/// The expanding ring at this screen point (C# `RippleWindow.Play`). UI thread.
pub fn ripple_at(x: i32, y: i32) {
    mb_win::ripple::play(x, y);
}
