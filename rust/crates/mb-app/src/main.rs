#![cfg_attr(not(test), windows_subsystem = "windows")]

mod args;
mod clipboard_sync;
mod host;
mod links;
mod receiver;
mod render;
mod settings_view;
mod tray_app;
mod uac_link;
mod windows_view;

mod ui {
    slint::include_modules!();
}

use args::Command;
use mb_core::config::{AppConfig, Role};
use mb_core::log;
use std::path::Path;
use std::time::Duration;

const TITLE: &str = "Monitor Bridge";
const MUTEX: &str = "MonitorBridge.SingleInstance";

static PLUGIN: &[u8] = include_bytes!("../res/monitor-bridge.streamDeckPlugin");
static UAC_HELPER: &[u8] = include_bytes!("../res/MonitorBridge.UacHelper.exe");

/// The steps of C# `Program.Main`, apart so their order can be checked with a fake.
trait Steps {
    fn paste(&mut self, folder: &Path) -> i32;
    fn restore_cursor(&mut self);
    /// Every branch but the paste one and the tray app.
    fn command(&mut self, c: Command) -> i32;
    /// Takes the single-instance mutex (after a restart as admin, waits for the old process to let go).
    fn single_instance(&mut self, wait_for: Option<u32>) -> bool;
    fn already_running(&mut self);
    fn restore_cursor_on_panic(&mut self);
    fn run_tray(&mut self) -> i32;
}

fn run(cmd: Command, s: &mut impl Steps) -> i32 {
    // Right-click menu: hand the folder over and leave, before anything that touches cursors.
    if let Command::Paste(f) = &cmd {
        return s.paste(f);
    }
    // A previous run may have died with the cursor hidden. Not for the picture and preview switches (ruling R18):
    // they hide nothing, and reloading the cursors would disturb a running instance.
    let draws_only = matches!(
        cmd,
        Command::RenderSettings(..)
            | Command::RenderConfirm(_)
            | Command::RenderTransfer(_)
            | Command::RenderIcon(_)
            | Command::RenderRipple(_)
            | Command::RenderTrayMenu(_)
            | Command::PreviewSettings(_)
    );
    if !draws_only {
        s.restore_cursor();
    }
    let Command::Run { wait_for } = cmd else { return s.command(cmd) };
    if !s.single_instance(wait_for) {
        s.already_running();
        return 0;
    }
    s.restore_cursor_on_panic();
    s.run_tray()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(args::parse(&args), &mut Real::default()));
}

#[derive(Default)]
struct Real {
    /// Held until the process ends.
    mutex: Option<mb_win::admin::NamedMutex>,
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn AllowSetForegroundWindow(pid: u32) -> i32;
}

fn message(text: &str) {
    let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (t, c) = (w(text), w(TITLE));
    // SAFETY: NUL-terminated strings that outlive the call.
    unsafe { MessageBoxW(0, t.as_ptr(), c.as_ptr(), 0) };
}

fn done(r: std::io::Result<impl Sized>) -> i32 {
    match r {
        Ok(_) => 0,
        Err(e) => {
            log::error(&format!("{e}"));
            1
        }
    }
}

impl Steps for Real {
    fn paste(&mut self, folder: &Path) -> i32 {
        if !mb_win::admin::exists(MUTEX) {
            message("Monitor Bridge가 실행 중이 아니에요. 먼저 Monitor Bridge를 실행해 주세요.");
            return 1;
        }
        // We got the click; let the running instance bring its question to the front.
        unsafe { AllowSetForegroundWindow(u32::MAX) };
        let dir = mb_win::pipes::paste::PasteChannel::default_dir();
        if mb_win::pipes::paste::send(&dir, &folder.to_string_lossy(), Duration::from_secs(3)) {
            return 0;
        }
        message("Monitor Bridge가 응답하지 않아요. 잠시 뒤 다시 해 보거나, Monitor Bridge를 다시 실행해 주세요.");
        1
    }

    fn restore_cursor(&mut self) {
        mb_win::cursor_hider::restore();
    }

    fn command(&mut self, c: Command) -> i32 {
        match c {
            Command::SelfTest => done(self_test()),
            Command::AutoStart(on) => i32::from(!mb_win::autostart::apply_elevated(on)),
            Command::UacHelper(on) => i32::from(!mb_win::uac_setup::UacHelperSetup::for_this_pc(UAC_HELPER.to_vec()).apply_elevated(on)),
            Command::RenderSettings(dir, opts) => done(render::render_settings(&dir, opts)),
            Command::RenderConfirm(dir) => done(render::render_confirm(&dir)),
            Command::RenderTransfer(dir) => done(render::render_transfer(&dir)),
            Command::RenderIcon(dir) => done(render::render_icon(&dir)),
            Command::RenderRipple(path) => done(render::render_ripple(&path)),
            Command::RenderTrayMenu(dir) => done(render::render_tray_menu(&dir)),
            Command::PreviewSettings(path) => done(preview_settings(&path)),
            Command::PreviewMenu(path) => done(preview_menu(&path)),
            Command::PreviewWindows(path) => done(preview_windows(&path)),
            Command::Paste(_) | Command::Run { .. } => unreachable!("handled by run"),
        }
    }

    fn single_instance(&mut self, wait_for: Option<u32>) -> bool {
        match mb_win::admin::NamedMutex::create(MUTEX) {
            Ok((m, first)) => {
                // Restarted as admin: the old instance holds the mutex until its process has fully exited.
                let ok = first || (wait_for.is_some() && m.take_over(Duration::from_secs(60)));
                self.mutex = Some(m);
                ok
            }
            Err(e) => {
                log::error(&format!("single instance: {e}"));
                false
            }
        }
    }

    fn already_running(&mut self) {
        message("Monitor Bridge가 이미 실행 중이에요. 작업 표시줄 오른쪽 아이콘을 확인해 주세요.");
    }

    fn restore_cursor_on_panic(&mut self) {
        // Runs before the abort of the release build too.
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            mb_win::cursor_hider::restore();
            log::error(&format!("{info}"));
            next(info);
        }));
    }

    fn run_tray(&mut self) -> i32 {
        clipboard_sync::startup_cleanup();
        let cfg = AppConfig::load(&AppConfig::default_path(), &mb_win::dpapi::Dpapi);
        tray_app::TrayApp::run(cfg, tray_app::Resources { plugin: PLUGIN, uac_helper: UAC_HELPER })
    }
}

/// `--preview-settings`: the settings window on a copy of `path` (in %TEMP%), saving only to that copy. No services,
/// hooks, pipes or mutex. Returns the copy's path.
fn preview_settings(path: &Path) -> std::io::Result<std::path::PathBuf> {
    use settings_view::{Outcome, SettingsLive};
    let copy = std::env::temp_dir().join(format!("MonitorBridge-preview-{}", std::process::id())).join("config.json");
    std::fs::create_dir_all(copy.parent().unwrap())?;
    if path.exists() {
        std::fs::copy(path, &copy)?;
    }
    let vault = mb_win::dpapi::Dpapi;
    let cfg = AppConfig::load(&copy, &vault);
    let pc_id = mb_win::monitors::computer_name();
    let live = SettingsLive {
        is_admin: mb_win::admin::is_elevated(),
        layout: (cfg.role == Role::Host).then(|| mb_core::layout::virtual_layout::VirtualLayout::new(mb_win::monitors::get(&pc_id), cfg.placements.clone())),
        host_pc_id: pc_id,
        theme: tray_app::theme_choice(&cfg.theme),
        version: host::BUILD.into(),
        ..Default::default()
    };
    if let Outcome::Saved(s) = settings_view::show(&cfg, live) {
        let mut next = s.config;
        next.theme = tray_app::theme_name(s.theme).into();
        next.save(&copy, &vault)?;
    }
    Ok(copy)
}

/// `--preview-menu`: the tray menu as the tray opens it, at the bottom-right corner of the primary screen (where the
/// tray is), for 3 s. No services. Writes one line per 100 ms: size, position, and whether it has the foreground.
fn preview_menu(log_path: &Path) -> std::io::Result<()> {
    use std::fmt::Write;
    use slint::ComponentHandle;
    use std::{cell::RefCell, rc::Rc};
    tray_app::select_backend().map_err(|e| std::io::Error::other(e.to_string()))?;
    let ui = ui::TrayMenu::new().map_err(|e| std::io::Error::other(e.to_string()))?;
    let info = tray_app::info_lines(host::BUILD, None, 500, None, 0, None);
    tray_app::fill_menu(&ui, true, Role::Host, host::HostStatus::Connected, (1, 1), mb_win::admin::is_elevated(), info, None, false);
    let (_, _, r, b) = mb_win::tray::work_area_at(0, 0);
    let at = (r - 60, b + 20);
    tray_app::show_menu(&ui, at.0, at.1);
    let work = tray_app::menu_work_area(at.0, at.1);
    let first = format!("handle right after show: {:?}\n", windows_view::hwnd(ui.window()));
    let out = Rc::new(RefCell::new(String::new()));
    let (o, w, start) = (out.clone(), ui.as_weak(), std::time::Instant::now());
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(100), move || {
        let Some(ui) = w.upgrade() else { return };
        let (s, p) = (ui.window().size(), ui.window().position());
        let hwnd = windows_view::hwnd(ui.window()).unwrap_or(0);
        if hwnd != 0 {
            tray_app::fit_menu(&ui, hwnd, at, work);
        }
        let fg = mb_win::tray::foreground();
        let _ = writeln!(o.borrow_mut(), "{:>4}ms size {}x{} at {},{} natural {} foreground ours {}", start.elapsed().as_millis(), s.width, s.height, p.x, p.y, ui.get_natural_height(), fg == hwnd);
        if start.elapsed() >= std::time::Duration::from_secs(3) {
            let _ = slint::quit_event_loop();
        }
    });
    slint::run_event_loop_until_quit().map_err(|e| std::io::Error::other(e.to_string()))?;
    let text = first + &out.borrow();
    std::fs::write(log_path, text)
}

/// `--preview-windows`: the transfer window and the paste question as the app opens them, for 3 s. No services.
/// Writes where each window ended up and the work area.
fn preview_windows(log_path: &Path) -> std::io::Result<()> {
    use mb_core::files::transfer::FileListOffer;
    tray_app::select_backend().map_err(|e| std::io::Error::other(e.to_string()))?;
    let offer = FileListOffer { first_name: "MonitorBridge.exe".into(), count: 1, total_bytes: 11_981_312, id: Default::default() };
    windows_view::preview(&offer, Path::new(r"C:\Users\Example\Downloads"));
    slint::Timer::single_shot(std::time::Duration::from_secs(3), || {
        let _ = slint::quit_event_loop();
    });
    let (cx, cy) = mb_win::tray::cursor_pos();
    let work = mb_win::tray::work_area_at(cx, cy);
    slint::run_event_loop_until_quit().map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::write(log_path, format!("cursor {cx},{cy} work {work:?}\n"))
}

/// Hardware checks that unit tests cannot do (C# `SelfTest`). Writes %TEMP%\MonitorBridge-selftest.txt.
/// Moves and hides the real cursor: never on the live stream PC.
fn self_test() -> std::io::Result<()> {
    use mb_win::injector::{InputSink, SendInputSink};
    use std::fmt::Write;
    let mut out = String::new();
    let monitors = mb_win::monitors::get(&mb_win::monitors::computer_name());
    for m in &monitors {
        let _ = writeln!(out, "monitor {} {}x{} at {},{} scale {}", m.key(), m.width, m.height, m.os_x, m.os_y, m.scale);
    }
    let start = mb_win::tray::cursor_pos();
    let inj = SendInputSink::real();
    for m in &monitors {
        let (x, y) = (m.os_x + m.width / 2, m.os_y + m.height / 2);
        inj.move_to(x, y);
        let p = mb_win::tray::cursor_pos();
        let _ = writeln!(out, "moveto {x},{y} -> {},{} {}", p.0, p.1, if p == (x, y) { "OK" } else { "FAIL" });
    }
    inj.move_to(start.0, start.1);
    // shortcut: the C# key-typing check (a focused text box receiving 'ab') is left out; add it if key injection breaks.
    mb_win::cursor_hider::hide();
    let _ = writeln!(out, "cursor hidden {}", if mb_win::cursor_hider::is_hidden() { "True" } else { "False" });
    std::thread::sleep(Duration::from_secs(1));
    mb_win::cursor_hider::restore();
    let _ = writeln!(out, "cursor restored {}", if mb_win::cursor_hider::is_hidden() { "False" } else { "True" });
    std::fs::write(std::env::temp_dir().join("MonitorBridge-selftest.txt"), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records the steps; `first` says whether the mutex was free.
    struct Fake {
        log: Vec<&'static str>,
        first: bool,
    }

    impl Steps for Fake {
        fn paste(&mut self, _: &Path) -> i32 {
            self.log.push("paste");
            0
        }
        fn restore_cursor(&mut self) {
            self.log.push("restore");
        }
        fn command(&mut self, _: Command) -> i32 {
            self.log.push("command");
            0
        }
        fn single_instance(&mut self, wait_for: Option<u32>) -> bool {
            self.log.push(if wait_for.is_some() { "mutex+wait" } else { "mutex" });
            self.first
        }
        fn already_running(&mut self) {
            self.log.push("already running");
        }
        fn restore_cursor_on_panic(&mut self) {
            self.log.push("panic hook");
        }
        fn run_tray(&mut self) -> i32 {
            self.log.push("tray");
            0
        }
    }

    fn steps(c: Command, first: bool) -> Vec<&'static str> {
        let mut f = Fake { log: Vec::new(), first };
        run(c, &mut f);
        f.log
    }

    #[test]
    fn main_restores_cursor_first() {
        // The paste branch leaves before anything touches cursors (C# order).
        assert_eq!(steps(Command::Paste("C:\\a".into()), true), ["paste"]);
        assert_eq!(steps(Command::SelfTest, true), ["restore", "command"]);
        assert_eq!(steps(Command::AutoStart(true), true), ["restore", "command"]);
        assert_eq!(steps(Command::UacHelper(false), true), ["restore", "command"]);
        // Pictures and the settings preview leave the cursors alone (ruling R18).
        assert_eq!(steps(Command::RenderIcon("o".into()), true), ["command"]);
        assert_eq!(steps(Command::RenderSettings("o".into(), Default::default()), true), ["command"]);
        assert_eq!(steps(Command::PreviewSettings("c.json".into()), true), ["command"]);
        assert_eq!(steps(Command::Run { wait_for: None }, true), ["restore", "mutex", "panic hook", "tray"]);
        assert_eq!(steps(Command::Run { wait_for: Some(7) }, true), ["restore", "mutex+wait", "panic hook", "tray"]);
        assert_eq!(steps(Command::Run { wait_for: None }, false), ["restore", "mutex", "already running"]);
    }

    #[test]
    fn uac_helper_is_embedded_as_an_exe() {
        // C# UacHelperResourceTests
        assert_eq!(&UAC_HELPER[..2], b"MZ");
        assert_eq!(&PLUGIN[..2], b"PK", "the .streamDeckPlugin is a zip");
    }

    #[test]
    fn build_stamp_like_csharp_informational_version() {
        let (v, stamp) = host::BUILD.split_once('+').unwrap();
        assert_eq!(v, env!("CARGO_PKG_VERSION"));
        assert_eq!(stamp.len(), 13);
        assert_eq!(&stamp[8..9], ".");
        assert!(stamp.chars().filter(|c| *c != '.').all(|c| c.is_ascii_digit()));
    }
}
