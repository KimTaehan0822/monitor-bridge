//! The small windows (C# `TransferWindow`, `PasteConfirm`, `RippleWindow`). All but `ask_paste` run on the UI
//! thread. Opened only by the person (tray click, notice click, Explorer paste), never by themselves: the game PC's
//! screen is broadcast.

use crate::ui::{PasteConfirmWindow, PendingInfo, PendingRow, Theme, TransferWindow};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::files::transfer::{FileListOffer, ListView};
use mb_core::protocol::messages::Guid16;
use slint::{ComponentHandle, ModelRc, PhysicalPosition, VecModel};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

thread_local! {
    static DARK: Cell<bool> = const { Cell::new(true) };
    /// (fast, this PC's speed now) for the transfer window's switch; the tray sets it on every change.
    static SPEED: Cell<(bool, i32)> = const { Cell::new((false, 0)) };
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
/// The exe's picture for a window's title bar (winit does not take it from the exe).
pub fn app_icon() -> slint::Image {
    use mb_win::tray::icons;
    const S: u32 = 64;
    let px = icons::render(S, icons::TEAL, false);
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&px, S, S))
}

pub fn set_dark(dark: bool) {
    DARK.set(dark);
    TRANSFER.with(|t| {
        if let Some((ui, _)) = t.borrow().as_ref() {
            apply_theme(&ui.global::<Theme>(), ui.window(), dark);
        }
    });
}

/// The speed mode and this PC's speed now; an open transfer window follows.
pub fn set_speed(fast: bool, mbps: i32) {
    SPEED.set((fast, mbps));
    TRANSFER.with(|t| {
        if let Some((ui, _)) = t.borrow().as_ref() {
            fill_speed(ui, fast, mbps);
        }
    });
}

/// The transfer window's `기본 | 빠른 전송` switch and the speed next to it.
pub(crate) fn fill_speed(ui: &TransferWindow, fast: bool, mbps: i32) {
    ui.set_speed_index(fast as i32);
    ui.set_speed_text(TransferProgress::speed_text(mbps).into());
}

pub(crate) fn dark() -> bool {
    DARK.get()
}

/// Moves a shown window to where `at(width, height)` says (physical pixels).
pub(crate) fn fit(w: &slint::Window, hwnd: isize, at: impl FnOnce(i32, i32) -> (i32, i32)) {
    let (l, t, r, b) = mb_win::tray::window_rect(hwnd);
    let (x, y) = at(r - l, b - t);
    if (x, y) != (l, t) {
        w.set_position(PhysicalPosition::new(x, y));
    }
}

/// Runs `f` with the window's handle over the first frames after it exists (30 ms apart, 10 times): the handle,
/// and the size at the monitor's scale, only arrive after `show()` returns. `first` is true on the first call.
pub(crate) fn after_shown<C: ComponentHandle + 'static>(ui: &C, f: impl Fn(&C, isize, bool) + 'static) {
    fn tick<C: ComponentHandle + 'static>(w: slint::Weak<C>, f: std::rc::Rc<dyn Fn(&C, isize, bool)>, tries: u32, calls: u32) {
        slint::Timer::single_shot(Duration::from_millis(30), move || {
            let Some(ui) = w.upgrade() else { return };
            let calls = match hwnd(ui.window()) {
                Some(h) => {
                    f(&ui, h, calls == 0);
                    calls + 1
                }
                None => calls,
            };
            if calls < 10 && tries < 200 {
                tick(w, f, tries + 1, calls);
            }
        });
    }
    tick(ui.as_weak(), std::rc::Rc::new(f), 0, 0);
}

/// "메인컴" ↔ "서브컴퓨터": the PC that is not `peer`.
fn other(peer: &str) -> &'static str {
    if peer == "서브컴퓨터" {
        "메인컴"
    } else {
        "서브컴퓨터"
    }
}

/// Fills the transfer window from a snapshot (C# `UpdateView`). `me`: this PC's name with three PCs or more (then
/// `peer_name` is the other PC's name); `None` with two.
/// `mine`: who copied the waiting list (None: no list, Some(true): this PC), for the idle hint.
pub(crate) fn fill_transfer(ui: &TransferWindow, p: Option<&TransferProgress>, me: Option<&str>, mine: Option<bool>) {
    let Some(p) = p else {
        ui.set_has_route(false);
        ui.set_name("전송 중인 파일이 없어요".into());
        ui.set_show_bar(false);
        let from = if me.is_some() { "다른 PC" } else { "상대 PC" };
        ui.set_status(match mine {
            None => format!("{from}에서 파일을 복사한 뒤, 탐색기에서 우클릭해 가져오세요."),
            Some(false) => "탐색기에서 우클릭해 가져오세요.".into(),
            Some(true) => "다른 PC의 탐색기에서 우클릭해 가져가세요.".into(),
        }.into());
        ui.set_status_kind(0);
        ui.set_can_cancel(false);
        return;
    };
    let here = me.unwrap_or_else(|| other(&p.peer_name));
    let (from, to) = if p.sending { (here, p.peer_name.as_str()) } else { (p.peer_name.as_str(), here) };
    ui.set_has_route(true);
    ui.set_from_name(from.into());
    ui.set_from_host(from == "메인컴");
    ui.set_to_name(to.into());
    ui.set_to_host(to == "메인컴");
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

/// A list size: under 1MB in KB (rounded up, so only an empty file is 0KB), else as transfers show it.
pub(crate) fn list_size(bytes: i64) -> String {
    if bytes < 1024 * 1024 {
        format!("{}KB", (bytes.max(0) + 1023) / 1024)
    } else {
        TransferProgress::size(bytes)
    }
}

/// The copied-file list as a window shows it; `empty` is the summary when nothing waits ("" hides the list).
pub(crate) fn pending_info(v: Option<&ListView>, empty: &str) -> PendingInfo {
    let Some(v) = v.filter(|v| v.count > 0) else {
        return PendingInfo { summary: empty.into(), ..Default::default() };
    };
    let note = match () {
        _ if !v.known => "예전 버전 PC가 복사해서 목록을 볼 수 없어요. 개수와 크기만 보여요.",
        _ if v.locked => "전송 중이라 뺄 수 없어요",
        _ => "",
    };
    let rows: Vec<PendingRow> = v.items.iter().map(|i| PendingRow { name: i.name.as_str().into(), size: list_size(i.bytes).into(), folder: i.folder }).collect();
    PendingInfo {
        summary: format!("{}에서 복사함 · {}개 · {}", v.from_label, v.count, list_size(v.total_bytes)).into(),
        note: note.into(),
        rows: ModelRc::new(VecModel::from(rows)),
        more: if v.more > 0 { format!("외 {}개", v.more).into() } else { Default::default() },
        can_remove: !v.locked,
    }
}

pub(crate) type ListFn = dyn Fn() -> Option<ListView>;
pub(crate) type RemoveFn = dyn Fn(Option<&str>, Guid16, i32);

/// The list a window last showed, so the 1 s refresh rebuilds rows only when it changed (keeps scroll and hover)
/// and 빼기 names the list the person saw.
#[derive(Default)]
pub(crate) struct PendingShown(RefCell<Option<Option<ListView>>>);

impl PendingShown {
    /// The new contents when the list changed since the last call.
    pub(crate) fn refresh(&self, list: &ListFn, empty: &str) -> Option<PendingInfo> {
        let v = list().filter(|v| v.count > 0);
        if self.0.borrow().as_ref() == Some(&v) {
            return None;
        }
        let info = pending_info(v.as_ref(), empty);
        *self.0.borrow_mut() = Some(v);
        Some(info)
    }

    /// Who copied the shown list: None = no list, Some(true) = this PC.
    pub(crate) fn mine(&self) -> Option<bool> {
        self.0.borrow().clone().flatten().map(|v| v.owner.is_none())
    }

    /// 빼기 on row `i` of the shown list; nothing while it is being sent.
    pub(crate) fn remove(&self, i: i32, remove: &RemoveFn) {
        let shown = self.0.borrow().clone().flatten();
        if let Some(v) = shown.filter(|v| !v.locked) {
            remove(v.owner.as_deref(), v.id, i);
        }
    }
}

/// Fills the transfer window's list and hooks its 빼기; returns the refill the 1 s timer calls, which tells who
/// copied the list (`PendingShown::mine`).
pub(crate) fn wire_pending(ui: &TransferWindow, list: impl Fn() -> Option<ListView> + 'static, remove: impl Fn(Option<&str>, Guid16, i32) + 'static) -> impl Fn(&TransferWindow) -> Option<bool> {
    let shown = std::rc::Rc::new(PendingShown::default());
    let s = shown.clone();
    let fill = std::rc::Rc::new(move |ui: &TransferWindow| {
        if let Some(p) = s.refresh(&list, "") {
            ui.set_pending(p);
        }
        s.mine()
    });
    fill(ui);
    let (w, f) = (ui.as_weak(), fill.clone());
    ui.on_remove_pending(move |i| {
        shown.remove(i, &remove);
        if let Some(ui) = w.upgrade() {
            f(&ui);
        }
    });
    move |ui| fill(ui)
}

/// Opens the transfer window near the tray, or brings the open one forward (C# `TransferWindow.ShowOrFocus`).
pub fn show_transfer(
    progress: impl Fn() -> Option<TransferProgress> + 'static,
    cancel: impl Fn() -> bool + 'static,
    me: Option<String>,
    list: impl Fn() -> Option<ListView> + 'static,
    remove: impl Fn(Option<&str>, Guid16, i32) + 'static,
    speed_mode: impl Fn(bool) + 'static,
) {
    let open = TRANSFER.with(|t| t.borrow().as_ref().and_then(|(ui, _)| hwnd(ui.window())));
    if let Some(h) = open {
        mb_win::tray::bring_to_front(h);
        return;
    }
    let ui = match TransferWindow::new() {
        Ok(ui) => ui,
        Err(e) => return mb_core::log::error(&format!("transfer window: {e}")),
    };
    ui.set_app_icon(app_icon());
    ui.global::<Theme>().set_dark(dark());
    let progress = std::rc::Rc::new(progress);
    let me = std::rc::Rc::new(me);
    let fill_list = std::rc::Rc::new(wire_pending(&ui, list, remove));
    fill_transfer(&ui, progress().as_ref(), me.as_deref(), fill_list(&ui));
    let (fast, mbps) = SPEED.get();
    fill_speed(&ui, fast, mbps);
    ui.on_speed_mode(speed_mode);
    let (w, p, m, l) = (ui.as_weak(), progress.clone(), me.clone(), fill_list.clone());
    ui.on_cancel(move || {
        cancel();
        if let Some(ui) = w.upgrade() {
            fill_transfer(&ui, p().as_ref(), m.as_deref(), l(&ui));
        }
    });
    ui.on_close_window(|| slint::Timer::single_shot(Duration::ZERO, close_transfer));
    ui.window().on_close_requested(|| {
        // After this callback: the window must not be dropped while it runs.
        slint::Timer::single_shot(Duration::ZERO, close_transfer);
        slint::CloseRequestResponse::HideWindow
    });
    let (cx, cy) = mb_win::tray::cursor_pos();
    let (_, _, right, bottom) = mb_win::tray::work_area_at(cx, cy); // near the tray, on the screen in use
    let timer = slint::Timer::default();
    let w = ui.as_weak();
    let height = Cell::new(ui.get_natural_height());
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = w.upgrade() {
            fill_transfer(&ui, progress().as_ref(), me.as_deref(), fill_list(&ui));
            let (fast, mbps) = SPEED.get();
            fill_speed(&ui, fast, mbps); // also undoes a click the main PC never answered
            // A list that appears, grows or locks changes the height: keep the bottom above the taskbar.
            // Not while minimized: the stored height stays, so the refit happens once it is restored.
            if !ui.window().is_minimized() && height.replace(ui.get_natural_height()) != ui.get_natural_height() {
                after_shown(&ui, move |ui, h, _| fit(ui.window(), h, |w, hh| (right - w - 16, bottom - hh - 16)));
            }
        }
    });
    ui.window().set_position(PhysicalPosition::new(right - 420, bottom - 220));
    if let Err(e) = ui.show() {
        return mb_core::log::error(&format!("transfer window: {e}"));
    }
    apply_theme(&ui.global::<Theme>(), ui.window(), dark());
    after_shown(&ui, move |ui, h, first| {
        fit(ui.window(), h, |w, hh| (right - w - 16, bottom - hh - 16));
        if first {
            mb_win::dark_title::apply(h, dark());
        }
    });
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
    ui.set_app_icon(app_icon());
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
    apply_theme(&ui.global::<Theme>(), ui.window(), dark());
    after_shown(&ui, move |ui, h, first| {
        fit(ui.window(), h, |w, hh| ((cx + 12).min(r - w).max(l), (cy + 12).min(b - hh).max(t)));
        if first {
            mb_win::dark_title::apply(h, dark());
            mb_win::tray::as_tool_window(h);
        }
    });
    PASTE.with(|p| {
        if let Some(old) = p.borrow_mut().replace(ui) {
            let _ = old.hide();
        }
    });
}

/// `--preview-windows`: the transfer window and a paste question (answer ignored), as the tray opens them.
pub(crate) fn preview(offer: &FileListOffer, folder: &Path) {
    show_transfer(|| None, || false, None, || None, |_, _, _| {}, |_| {});
    let (tx, _rx) = mpsc::channel();
    open_paste("서브컴퓨터", offer, folder, tx);
}

/// The expanding ring at this screen point (C# `RippleWindow.Play`). UI thread.
pub fn ripple_at(x: i32, y: i32) {
    mb_win::ripple::play(x, y);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_core::files::progress::TransferState;
    use slint::Model;

    #[test]
    fn windows_get_the_app_icon() {
        let i = app_icon();
        assert_eq!((i.size().width, i.size().height), (64, 64));
        let ui = TransferWindow::new().unwrap();
        ui.set_app_icon(i);
        assert_eq!(ui.get_app_icon().size().width, 64);
    }

    fn route(p: &TransferProgress, me: Option<&str>) -> (String, String, bool) {
        crate::render::offscreen().unwrap();
        let ui = TransferWindow::new().unwrap();
        fill_transfer(&ui, Some(p), me, None);
        (ui.get_from_name().into(), ui.get_to_name().into(), ui.get_from_host())
    }

    #[test]
    fn transfer_route_names_this_pc_with_three_or_more() {
        let p = |sending, peer: &str| TransferProgress { sending, peer_name: peer.into(), name: "a".into(), total: 1, done: 0, elapsed_ms: 0, state: TransferState::Running };
        // Two PCs: as before.
        assert_eq!(route(&p(true, "서브컴퓨터"), None), ("메인컴".into(), "서브컴퓨터".into(), true));
        assert_eq!(route(&p(false, "메인컴"), None), ("메인컴".into(), "서브컴퓨터".into(), true));
        // Three: the other PC's name and this PC's.
        assert_eq!(route(&p(false, "편집 PC"), Some("채팅 PC")), ("편집 PC".into(), "채팅 PC".into(), false));
        assert_eq!(route(&p(true, "편집 PC"), Some("메인컴")), ("메인컴".into(), "편집 PC".into(), true));
    }

    #[test]
    fn transfer_window_lists_pending_files_and_removes() {
        crate::render::offscreen().unwrap();
        let ui = TransferWindow::new().unwrap();
        let got = std::rc::Rc::new(RefCell::new(Vec::new()));
        let g = got.clone();
        let shown = std::rc::Rc::new(RefCell::new(Some(crate::render::sample_list(3, false))));
        let s = shown.clone();
        let fill = wire_pending(&ui, move || s.borrow().clone(), move |owner, id, i| g.borrow_mut().push((owner.map(String::from), id, i)));
        let p = ui.get_pending();
        assert_eq!(p.rows.row_count(), 3);
        assert_eq!(p.rows.row_data(0).unwrap().name, "방송_오프닝_2026.mp4");
        assert!(p.rows.row_data(2).unwrap().folder);
        ui.invoke_remove_pending(2);
        assert_eq!(*got.borrow(), [(Some("EDIT".to_string()), [7u8; 16], 2)]);
        // Being sent: no 빼기, and a click that slipped through is ignored.
        shown.borrow_mut().as_mut().unwrap().locked = true;
        fill(&ui);
        assert!(!ui.get_pending().can_remove);
        assert_eq!(ui.get_pending().note, "전송 중이라 뺄 수 없어요");
        ui.invoke_remove_pending(0);
        assert_eq!(got.borrow().len(), 1);
        // An old build copied: counts only.
        *shown.borrow_mut() = Some(ListView { known: false, items: Vec::new(), ..crate::render::sample_list(3, false) });
        fill(&ui);
        assert_eq!(ui.get_pending().note, "예전 버전 PC가 복사해서 목록을 볼 수 없어요. 개수와 크기만 보여요.");
        assert_eq!(ui.get_pending().rows.row_count(), 0);
        // Nothing copied: the list is hidden and the status line stays as it was.
        *shown.borrow_mut() = None;
        fill(&ui);
        assert_eq!(ui.get_pending().summary, "");
    }

    #[test]
    fn pending_sizes_under_a_megabyte_in_kb() {
        assert_eq!(list_size(0), "0KB");
        assert_eq!(list_size(1), "1KB");
        assert_eq!(list_size(300 * 1024), "300KB");
        assert_eq!(list_size(150 * 1024 * 1024), "150MB");
        assert_eq!(list_size(1_073_741_824), "1.0GB");
    }

    #[test]
    fn idle_hint_follows_who_copied() {
        crate::render::offscreen().unwrap();
        let ui = TransferWindow::new().unwrap();
        let hint = |mine| {
            fill_transfer(&ui, None, None, mine);
            ui.get_status().to_string()
        };
        assert_eq!(hint(None), "상대 PC에서 파일을 복사한 뒤, 탐색기에서 우클릭해 가져오세요.");
        assert_eq!(hint(Some(false)), "탐색기에서 우클릭해 가져오세요.");
        assert_eq!(hint(Some(true)), "다른 PC의 탐색기에서 우클릭해 가져가세요.");
        // The list's owner as the transfer window sees it.
        let fill = wire_pending(&ui, || Some(crate::render::sample_list(1, false)), |_, _, _| {});
        assert_eq!(fill(&ui), Some(false));
        let fill = wire_pending(&ui, || Some(ListView { owner: None, ..crate::render::sample_list(1, false) }), |_, _, _| {});
        assert_eq!(fill(&ui), Some(true));
    }

    #[test]
    fn speed_switch_shows_the_mode_and_its_value() {
        crate::render::offscreen().unwrap();
        let ui = TransferWindow::new().unwrap();
        fill_speed(&ui, false, 30);
        assert_eq!((ui.get_speed_index(), ui.get_speed_text().as_str()), (0, "30MB/s"));
        fill_speed(&ui, true, 0);
        assert_eq!((ui.get_speed_index(), ui.get_speed_text().as_str()), (1, "제한 없음"));
        let asked = std::rc::Rc::new(Cell::new(None));
        let a = asked.clone();
        ui.on_speed_mode(move |fast| a.set(Some(fast)));
        ui.invoke_speed_mode(false);
        assert_eq!(asked.get(), Some(false));
    }
}
