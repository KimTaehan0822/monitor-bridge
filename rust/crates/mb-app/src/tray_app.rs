//! The running app (C# `TrayContext`): the tray icon and its menu, the game PC or stream PC service, clipboard and
//! file sync, the Stream Deck and paste pipes, notices, and applying saved settings. The single owner of the
//! config (ruling R10): services get a copy and report changes back.
//!
//! Threads: everything in `App` lives on the UI thread (the Slint event loop). Service, pipe and clipboard callbacks
//! arrive on their own threads and `post` their work to it. Slint callbacks also `post`, so the app is never borrowed
//! twice.

use crate::clipboard_sync::{ClipboardSync, KeptHere, Link, Opener, SpeedEvent};
use crate::host::{HostService, HostStatus, BUILD};
use crate::receiver::ReceiverService;
use crate::settings_view::{self, n0, Outcome, Saved, SettingsLive, ThemeChoice, MAX_FILE_LIMIT_MB};
use crate::uac_link::UacLink;
use crate::ui::{MenuItem, Theme, TrayMenu};
use crate::windows_view;
use mb_core::config::{AppConfig, Role};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::layout::virtual_layout::VirtualLayout;
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::streamdeck::{BridgeState, Press};
use mb_win::injector::{InputRoute, InputSink, SendInputSink};
use mb_win::pipes::paste::PasteChannel;
use mb_win::pipes::streamdeck::StreamDeckPipe;
use mb_win::streamdeck_install::{self, StreamDeckInstaller};
use mb_win::tray::{icons, Icon, Tray};
use mb_win::uac_setup::UacHelperSetup;
use slint::{ComponentHandle, Model, ModelRc, PhysicalPosition, VecModel};
use std::cell::RefCell;
use std::net::ToSocketAddrs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const TITLE: &str = "Monitor Bridge";
const NOTHING_OFFERED: &str = "상대 PC에서 복사한 파일이 없어요. 상대 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요.";
const FINISHED_SHOWN: Duration = Duration::from_secs(60);

/// Files packed into the exe (Task 15 embeds them).
pub struct Resources {
    /// The .streamDeckPlugin package.
    pub plugin: &'static [u8],
    /// MonitorBridge.UacHelper.exe.
    pub uac_helper: &'static [u8],
}

// ---- pure rules (tested) ----

fn role_name(role: Role) -> &'static str {
    if role == Role::Host {
        "메인컴"
    } else {
        "서브컴퓨터"
    }
}

/// The other PC as people call it (C# `PeerName`).
fn peer_name(role: Role) -> &'static str {
    if role == Role::Host {
        "서브컴퓨터"
    } else {
        "메인컴"
    }
}

/// "PC 3대 중 2대 연결됨" on a game PC with three PCs or more (`pcs`: connected, receiving PCs in the table).
fn pcs_connected(role: Role, s: HostStatus, (connected, total): (usize, usize)) -> Option<String> {
    (role == Role::Host && s == HostStatus::Connected && total >= 2).then(|| format!("PC {total}대 중 {connected}대 연결됨"))
}

/// Tray tooltip status (C# `SetStatus`).
pub fn status_text(role: Role, s: HostStatus, pcs: (usize, usize)) -> String {
    let many = pcs_connected(role, s, pcs);
    let role = role_name(role);
    match s {
        _ if many.is_some() => format!("Monitor Bridge ({role}) - {}", many.unwrap_or_default()),
        HostStatus::Connected => format!("Monitor Bridge ({role}) - 연결됨"),
        HostStatus::Locked => format!("Monitor Bridge ({role}) - 커서 가둠"),
        HostStatus::Disconnected => format!("Monitor Bridge ({role}) - 연결 기다리는 중"),
    }
}

/// The tray tooltip's status line, with the fast-transfer mark while it is on.
pub fn tooltip_status(status: &str, fast: bool) -> String {
    if fast { format!("{status} · 빠른 전송") } else { status.to_string() }
}

/// The menu's top line (UI design doc "트레이 메뉴").
pub fn menu_status(role: Role, s: HostStatus, pcs: (usize, usize)) -> String {
    if let Some(t) = pcs_connected(role, s, pcs) {
        return t;
    }
    match s {
        HostStatus::Connected => if role == Role::Host { "서브컴퓨터와 연결됨" } else { "메인컴과 연결됨" }.into(),
        HostStatus::Locked => "커서 가둠".into(),
        HostStatus::Disconnected => "연결 기다리는 중".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    RestartAsAdmin,
    ShowTransfer,
    CancelTransfer,
    ToggleSpeed,
    Settings,
    Exit,
}

/// (text, enabled, line before, action) for each item, in order (C# menu items; cancel only while running).
pub fn menu_items(admin: bool, progress: Option<&TransferProgress>, fast: bool) -> Vec<(String, bool, bool, Action)> {
    let running = progress.is_some_and(|p| p.state == TransferState::Running);
    let mut v = Vec::new();
    if !admin {
        v.push((mb_win::admin::RESTART_TEXT.to_string(), true, false, Action::RestartAsAdmin));
    }
    v.push(("파일 전송 보기".into(), true, !admin, Action::ShowTransfer));
    v.push(("파일 전송 취소".into(), running, false, Action::CancelTransfer));
    v.push((if fast { "빠른 전송 끄기" } else { "빠른 전송 켜기" }.into(), true, false, Action::ToggleSpeed));
    v.push(("설정".into(), true, true, Action::Settings));
    v.push(("종료".into(), true, false, Action::Exit));
    v
}

/// The info under the status: one short line, then the C# lines for whatever differs between the PCs.
pub fn info_lines(build: &str, peer_build: Option<&str>, limit_mb: i32, peer_limit_mb: Option<i32>, speed: i32, peer_speed: Option<i32>) -> Vec<String> {
    let st = TransferProgress::speed_text;
    let mut v = vec![format!("버전 {build} · 한도 {}MB · 속도 {}", n0(limit_mb), st(speed))];
    if let Some(p) = peer_build.filter(|p| *p != build) {
        v.push(format!("버전: 이 PC {build} · 상대 PC {p} (서로 달라요)"));
    }
    if let Some(p) = peer_limit_mb.filter(|p| *p != limit_mb) {
        v.push(format!("파일 복사 한도: 이 PC {}MB · 상대 PC {}MB (최대 {}MB)", n0(limit_mb), n0(p), n0(MAX_FILE_LIMIT_MB)));
    }
    if let Some(p) = peer_speed.filter(|p| *p != speed) {
        v.push(format!("파일 전송 속도: 이 PC {} · 상대 PC {} → {}", st(speed), st(p), st(TransferProgress::effective_speed(speed, Some(p)))));
    }
    v
}

/// The notice when a PC runs another build; `peer`: its name with three PCs or more.
pub fn build_notice(peer: Option<&str>, build: &str) -> String {
    match peer {
        Some(p) => format!("{p}의 Monitor Bridge 버전이 달라요. 이 PC: {BUILD}, {p}: {build}. 키보드·마우스는 그대로 쓸 수 있지만 일부 기능이 동작하지 않을 수 있어요. 같은 버전으로 맞춰 주세요."),
        None => format!("두 PC의 Monitor Bridge 버전이 달라요. 이 PC: {BUILD}, 상대 PC: {build}. 키보드·마우스는 그대로 쓸 수 있지만 일부 기능이 동작하지 않을 수 있어요. 두 PC를 같은 버전으로 맞춰 주세요."),
    }
}

/// Nothing the link depends on changed (C# `SameConnection`): the services keep running.
pub fn same_connection(a: &AppConfig, b: &AppConfig) -> bool {
    a.role == b.role
        && a.pcs == b.pcs
        && a.port == b.port
        && a.password == b.password
        && a.enhanced_security == b.enhanced_security
        && a.lock_hotkey == b.lock_hotkey
        && a.quick_switch_hotkey == b.quick_switch_hotkey
        && a.pc_name == b.pc_name
        && a.file_port == b.file_port
}

/// The fields a save applies without restarting (C# `ShowSettings` in-place branch, plus the theme).
pub fn apply_in_place(cfg: &mut AppConfig, next: &AppConfig) {
    cfg.file_size_limit_mb = next.file_size_limit_mb;
    cfg.file_speed_limit_mbps = next.file_speed_limit_mbps;
    cfg.file_speed_fast_mbps = next.file_speed_fast_mbps;
    cfg.speed_hotkey = next.speed_hotkey.clone();
    cfg.auto_start = next.auto_start;
    cfg.hide_receiver_cursor = next.hide_receiver_cursor;
    cfg.stream_deck_plugin = next.stream_deck_plugin;
    cfg.start_locked = next.start_locked;
    cfg.edge_assist = next.edge_assist;
    cfg.placements = next.placements.clone();
    cfg.theme = next.theme.clone();
}

/// A speed change from the main PC (or this PC): the new fast state, and whether `cfg` changed and must be saved
/// (the mode never is: it starts as base on every start).
pub fn apply_speed(cfg: &mut AppConfig, fast: bool, e: SpeedEvent) -> (bool, bool) {
    match e {
        SpeedEvent::Mode(f) => (f, false),
        SpeedEvent::Values(base, f) => {
            let changed = (cfg.file_speed_limit_mbps, cfg.file_speed_fast_mbps) != (base, f);
            (cfg.file_speed_limit_mbps, cfg.file_speed_fast_mbps) = (base, f);
            (fast, changed)
        }
    }
}

/// A settings save keeps each speed value as it is now unless it was changed in the window (`opened`: the values
/// when it opened), so a window left open does not undo another PC's change. True when one was changed in it.
pub fn keep_unchanged_speed(next: &mut AppConfig, opened: (i32, i32), now: &AppConfig) -> bool {
    let changed = (next.file_speed_limit_mbps, next.file_speed_fast_mbps) != opened;
    if next.file_speed_limit_mbps == opened.0 {
        next.file_speed_limit_mbps = now.file_speed_limit_mbps;
    }
    if next.file_speed_fast_mbps == opened.1 {
        next.file_speed_fast_mbps = now.file_speed_fast_mbps;
    }
    changed
}

/// The running transfer, or a finished one for a minute so people can see how it ended (C# `VisibleProgress`).
#[derive(Default)]
pub struct VisibleProgress {
    finished_at: Option<Instant>,
}

impl VisibleProgress {
    pub fn pick(&mut self, p: Option<TransferProgress>, now: Instant) -> Option<TransferProgress> {
        match p {
            Some(p) if p.state != TransferState::Running => {
                let at = *self.finished_at.get_or_insert(now);
                (now.duration_since(at) < FINISHED_SHOWN).then_some(p)
            }
            p => {
                self.finished_at = None;
                p
            }
        }
    }
}

/// What each other PC said it runs (`Hello`), tied to the connection it came on. Hello arrives right after connect,
/// before the 1 s tick notices the new connection, so the tick forgets only connections that are gone.
#[derive(Default)]
pub struct PeerBuild {
    /// Connection (its pointer), build, notice shown.
    links: Vec<(usize, String, bool)>,
}

impl PeerBuild {
    /// Hello on connection `conn`; true when the version notice should show (once per connection).
    pub fn hello(&mut self, conn: usize, build: String, own: &str) -> bool {
        let differs = build != own;
        match self.links.iter_mut().find(|l| l.0 == conn) {
            Some(l) => {
                let notice = differs && !l.2;
                l.1 = build;
                l.2 |= differs;
                notice
            }
            None => {
                self.links.push((conn, build, differs));
                differs
            }
        }
    }

    /// The tick's live connections: the others are forgotten.
    pub fn connections(&mut self, live: &[usize]) {
        self.links.retain(|l| live.contains(&l.0));
    }

    // shortcut: with 3+ PCs the tray and settings show the first linked PC's build only; show each PC's in the PC table if people ask.
    pub fn build(&self) -> Option<&str> {
        self.links.first().map(|l| l.1.as_str())
    }
}

fn conn_id(c: &Arc<PeerConnection>) -> usize {
    Arc::as_ptr(c) as usize
}

/// True the first time a release is seen; remembers it in `path` (C# update-seen.txt).
pub fn update_seen(path: &Path, tag: &str) -> bool {
    if std::fs::read_to_string(path).is_ok_and(|s| s.trim() == tag) {
        return false;
    }
    if let Err(e) = std::fs::write(path, tag) {
        log::error(&format!("update-seen: {e}"));
    }
    true
}

/// A context menu's place: right and below the cursor, flipped left or up where it would leave the work area.
pub fn menu_position(at: (i32, i32), size: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32) {
    let (l, t, r, b) = work;
    let x = if at.0 + size.0 > r { at.0 - size.0 } else { at.0 };
    let y = if at.1 + size.1 > b { at.1 - size.1 } else { at.1 };
    (x.min(r - size.0).max(l), y.min(b - size.1).max(t))
}

pub(crate) fn theme_choice(name: &str) -> ThemeChoice {
    match name {
        "Light" => ThemeChoice::Light,
        "System" => ThemeChoice::System,
        _ => ThemeChoice::Dark,
    }
}

pub(crate) fn theme_name(t: ThemeChoice) -> &'static str {
    match t {
        ThemeChoice::Dark => "Dark",
        ThemeChoice::Light => "Light",
        ThemeChoice::System => "System",
    }
}

/// Fills the tray menu (C# `ContextMenuStrip.Opening`); returns what each item does.
/// The tray menu closes on a mouse click outside it, or when another app's window takes the foreground (Alt+Tab).
/// Windows may refuse the menu the foreground, so "the menu is not in front" alone never closes it: only a change
/// away from what was in front when it opened. Nothing closes it in the first 300 ms (the click that opened it).
pub(crate) fn menu_close_due(foreground_moved: bool, clicked_outside: bool, since_open: Duration) -> bool {
    (foreground_moved || clicked_outside) && since_open >= Duration::from_millis(300)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn fill_menu(ui: &TrayMenu, dark: bool, role: Role, status: HostStatus, pcs: (usize, usize), admin: bool, info: Vec<String>, progress: Option<&TransferProgress>, fast: bool) -> Vec<Action> {
    let theme = ui.global::<Theme>();
    theme.set_dark(dark);
    ui.set_dot(match status {
        HostStatus::Connected => theme.get_ok(),
        HostStatus::Locked => slint::Color::from_rgb_u8(0xC9, 0x8A, 0x00),
        HostStatus::Disconnected => theme.get_muted(),
    });
    ui.set_status(menu_status(role, status, pcs).into());
    ui.set_info(ModelRc::new(VecModel::from(info.into_iter().map(Into::into).collect::<Vec<slint::SharedString>>())));
    ui.set_admin_line(if admin { "" } else { mb_win::admin::TRAY_LINE }.into());
    set_menu_items(ui, menu_items(admin, progress, fast))
}

/// Puts the items in the menu; returns what each one does.
fn set_menu_items(ui: &TrayMenu, items: Vec<(String, bool, bool, Action)>) -> Vec<Action> {
    let actions = items.iter().map(|i| i.3).collect();
    let model: Vec<MenuItem> = items.into_iter().map(|(t, e, l, _)| MenuItem { text: t.into(), enabled: e, line_before: l }).collect();
    ui.set_items(ModelRc::new(VecModel::from(model)));
    actions
}

// ---- the app ----

/// The running service, behind one lock that is only ever held to clone it out.
#[derive(Clone)]
enum Service {
    Host(Arc<HostService>),
    Receiver(Arc<ReceiverService>),
}

impl Service {
    /// Every accepted link (the game PC has one per receiving PC); a receiver calls the game PC "".
    fn connections(&self) -> Vec<Link> {
        match self {
            Service::Host(h) => h.named_links(),
            Service::Receiver(r) => r.connection().into_iter().map(|c| (String::new(), c, false)).collect(),
        }
    }

    /// The first live link: "connected" in the settings window.
    fn connection(&self) -> Option<Arc<PeerConnection>> {
        self.connections().into_iter().map(|(_, c, _)| c).find(|c| !c.is_closed())
    }
}

#[derive(Clone)]
struct Live {
    service: Service,
    clip: Arc<ClipboardSync>,
}

type LiveSlot = Arc<Mutex<Option<Live>>>;

fn live(slot: &LiveSlot) -> Option<Live> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_live(slot: &LiveSlot, l: Option<Live>) -> Option<Live> {
    std::mem::replace(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()), l)
}

/// What clicking the current notice does.
enum Click {
    Nothing,
    Folder(PathBuf),
    Restart,
    Url(String),
}

struct App {
    cfg: AppConfig,
    res: Resources,
    tray: Tray,
    connected_icon: Icon,
    locked_icon: Icon,
    disconnected_icon: Icon,
    status: HostStatus,
    status_text: String,
    /// The service and clipboard sync; read by pipe and clipboard threads.
    live: LiveSlot,
    /// Copy limits for the clipboard sync's threads (the config itself stays on this thread).
    limit_mb: Arc<AtomicI32>,
    /// This PC's speed now: `cfg.speed_for(fast)`, read by transfers.
    speed_mbps: Arc<AtomicI32>,
    /// Fast mode, the same on every PC (the main PC decides); false on every start.
    fast: Arc<AtomicBool>,
    /// The two speed values when the settings window opened.
    settings_speed: (i32, i32),
    pipe: Arc<StreamDeckPipe>,
    stream_deck_work: mpsc::Sender<Box<dyn FnOnce() + Send>>,
    uac: Option<UacLink>,
    uac_setup: Option<Arc<UacHelperSetup>>,
    click: Click,
    admin_notified: bool,
    started: bool,
    peer_build: PeerBuild,
    visible: Rc<RefCell<VisibleProgress>>,
    settings: Option<settings_view::Opened>,
    menu: Option<(TrayMenu, Vec<Action>)>,
    /// Counts menus, so a late "closed" from an old one never closes a newer one.
    menu_id: u64,
    menu_timer: Option<slint::Timer>,
    theme: ThemeChoice,
    paste: Option<PasteChannel>,
    asking: Arc<AtomicBool>,
    tick: slint::Timer,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the app on the UI thread; if the app is busy (never expected), tries again from the event loop.
fn with_app(f: impl FnOnce(&mut App) + Send + 'static) {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut a) => {
            if let Some(a) = a.as_mut() {
                f(a);
            }
        }
        Err(_) => post(f),
    });
}

/// From any thread: run `f` with the app on the UI thread.
fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

fn notify_box() -> Box<dyn Fn(&str) + Send + Sync> {
    Box::new(|t: &str| {
        let t = t.to_string();
        post(move |app| app.notify(&t));
    })
}

/// "이 PC의 IP: …" addresses (C# `LocalAddresses`).
fn local_addresses() -> String {
    let name = mb_win::monitors::computer_name();
    match (name.as_str(), 0).to_socket_addrs() {
        Ok(a) => a.filter(|a| a.is_ipv4() && !a.ip().is_loopback()).map(|a| a.ip().to_string()).collect::<Vec<_>>().join(", "),
        Err(_) => "알 수 없음".into(),
    }
}

fn save(cfg: &AppConfig) -> std::io::Result<()> {
    cfg.save(&AppConfig::default_path(), &mb_win::dpapi::Dpapi)
}

impl App {
    fn new(cfg: AppConfig, res: Resources) -> std::io::Result<App> {
        let disconnected_icon = icons::disconnected();
        let tray = Tray::new(&disconnected_icon)?;
        // Plugin installs, updates and removals run one at a time (a quick on-off-on in settings queues up).
        let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        std::thread::Builder::new().name("MonitorBridge Stream Deck".into()).spawn(move || rx.into_iter().for_each(|job| job()))?;
        let theme = theme_choice(&cfg.theme);
        Ok(App {
            limit_mb: Arc::new(AtomicI32::new(cfg.file_size_limit_mb)),
            speed_mbps: Arc::new(AtomicI32::new(cfg.speed_for(false))),
            fast: Arc::new(AtomicBool::new(false)),
            settings_speed: (0, 0),
            cfg,
            res,
            tray,
            connected_icon: icons::connected(),
            locked_icon: icons::locked(),
            disconnected_icon,
            status: HostStatus::Disconnected,
            status_text: TITLE.into(),
            live: Arc::new(Mutex::new(None)),
            // One for the app's lifetime, so the Stream Deck plugin stays connected when settings restart the services.
            pipe: Arc::new(StreamDeckPipe::new(mb_win::pipes::streamdeck::DEFAULT_NAME)),
            stream_deck_work: tx,
            uac: None,
            uac_setup: None,
            click: Click::Nothing,
            admin_notified: false,
            started: false,
            peer_build: PeerBuild::default(),
            visible: Rc::new(RefCell::new(VisibleProgress::default())),
            settings: None,
            menu: None,
            menu_id: 0,
            menu_timer: None,
            theme,
            paste: None,
            asking: Arc::new(AtomicBool::new(false)),
            tick: slint::Timer::default(),
        })
    }

    /// C# `TrayContext` constructor, after the fields.
    fn start(&mut self) {
        let slot = self.live.clone();
        self.pipe.on_press(move |press| match (live(&slot).map(|l| l.service), press) {
            (_, Press::Speed) => post(|app| app.toggle_speed()),
            (Some(Service::Host(h)), Press::Goto(pc)) => h.switch_from_stream_deck(pc),
            (Some(Service::Host(h)), p) => h.press_from_stream_deck(p == Press::Quick),
            (Some(Service::Receiver(r)), Press::Goto(pc)) => r.request_switch(pc),
            (Some(Service::Receiver(r)), p) => r.request_hotkey(p == Press::Quick),
            (None, _) => {}
        });
        self.pipe.start();
        if self.cfg.stream_deck_plugin {
            self.update_stream_deck(); // a new Monitor Bridge brings a new plugin
        }
        windows_view::set_dark(self.theme.is_dark());
        windows_view::set_speed(false, self.speed_mbps.load(SeqCst));

        self.tray.on_left_click(|| post(|app| app.on_left_click()));
        self.tray.on_double_click(|| post(|app| app.show_settings()));
        self.tray.on_right_click(|x, y| post(move |app| app.open_menu(x, y)));
        self.tray.on_balloon_click(|| post(|app| app.on_balloon_click()));
        self.tray.on_display_changed(|| {
            post(|app| match live(&app.live).map(|l| l.service) {
                Some(Service::Host(h)) => h.on_display_changed(),
                Some(Service::Receiver(r)) => r.on_display_changed(),
                None => {}
            })
        });
        self.tray.on_session_switch(|| {
            post(|app| {
                if let Some(Service::Host(h)) = live(&app.live).map(|l| l.service) {
                    h.on_session_switch();
                }
            })
        });
        // Logoff or shutdown: the process ends without the event loop returning; leave the cursor visible.
        self.tray.on_end_session(mb_win::cursor_hider::restore);

        if let Some(exe) = std::env::current_exe().ok().and_then(|p| p.to_str().map(String::from)) {
            if let Err(e) = mb_win::shell_menu::register(&exe) {
                log::error(&format!("shell menu: {e}")); // the right-click item is a convenience; never block startup
            }
        }
        let (slot, asking) = (self.live.clone(), self.asking.clone());
        match PasteChannel::start(&PasteChannel::default_dir(), move |folder| on_paste(&slot, &asking, folder)) {
            Ok(p) => self.paste = Some(p),
            Err(e) => log::error(&format!("paste channel: {e}")),
        }
        self.tick.start(slint::TimerMode::Repeated, Duration::from_secs(1), || post(|app| app.on_tick()));
        if self.cfg.password_unreadable() {
            self.notify("저장된 비밀번호를 이 PC에서 열 수 없어요(다른 PC나 다른 윈도우 계정에서 옮겨 온 설정). 비밀번호를 다시 입력해 주세요.");
        }
        self.fix_auto_start_path();
        // Ruling R17: not on the game PC (its screen is broadcast); its settings window shows the link.
        if self.cfg.role == Role::Receiver {
            check_update();
        }
        let pw = &self.cfg.password;
        if pw.is_empty() || (self.cfg.enhanced_security && pw.chars().count() < AppConfig::ENHANCED_MIN_PASSWORD) {
            post(|app| app.show_settings());
        } else {
            self.start_services();
        }
    }

    /// A new version unzipped into another folder: point Windows' logon start at this exe, not the old one.
    fn fix_auto_start_path(&mut self) {
        use mb_win::autostart;
        if !autostart::is_enabled() || autostart::points_here() {
            return;
        }
        if mb_win::admin::is_elevated() && autostart::apply_elevated(true) {
            log::info("autostart now runs this exe");
            return;
        }
        self.notify("윈도우가 켜질 때 예전 폴더의 Monitor Bridge가 실행돼요. 설정 창에서 저장을 누르면 지금 이 프로그램으로 바꿔요.");
    }

    /// Restart as admin; this instance exits once the new one is starting.
    fn restart_elevated(&mut self) {
        if mb_win::admin::restart_elevated("") {
            self.exit();
        } else {
            self.notify("관리자 권한으로 다시 켜지 않았어요.");
        }
    }

    fn uac_setup(&mut self) -> Arc<UacHelperSetup> {
        let helper = self.res.uac_helper;
        self.uac_setup.get_or_insert_with(|| Arc::new(UacHelperSetup::for_this_pc(helper.to_vec()))).clone()
    }

    fn start_services(&mut self) {
        let role = self.cfg.role;
        let peer = peer_name(role);
        let slot = self.live.clone();
        // Called under the file transfer's lock: only clones out of a short lock.
        let conn = Box::new(move || live(&slot).map(|l| l.service.connections()).unwrap_or_default());
        let (l, s) = (self.limit_mb.clone(), self.speed_mbps.clone());
        // A receiver fetches another receiver's files over a file link straight to it (the game PC never relays them).
        let opener: Option<Box<Opener>> = (role == Role::Receiver).then(|| {
            let (port, password, enhanced) = (self.cfg.file_port_in_use(), self.cfg.password.clone(), self.cfg.enhanced_security);
            Box::new(move |address: &str| crate::links::open(address, port, &password, enhanced)) as Box<Opener>
        });
        let clip = Arc::new(ClipboardSync::new(role == Role::Receiver, conn, Box::new(move || l.load(SeqCst).max(0) as u64 * 1024 * 1024), Box::new(move || s.load(SeqCst)), peer, notify_box(), opener));
        clip.on_saved(|(paths, dest)| post(move |app| app.on_saved(&paths, &dest)));
        // The main PC tells joining receivers these; a receiver's own copy is replaced by the main PC's on joining.
        let _ = clip.send_speed_values(self.cfg.file_speed_limit_mbps, self.cfg.file_speed_fast_mbps);
        clip.set_speed_mode(self.fast.load(SeqCst));
        clip.on_speed(|e| post(move |app| app.on_speed(e)));
        let cfg = Arc::new(self.cfg.clone());
        let service = if role == Role::Host {
            self.close_uac_link(); // turned into the game PC: its prompts take its own mouse
            let h = Arc::new(HostService::new(cfg, notify_box()));
            h.on_status(|s| post(move |app| app.set_status(s)));
            let p = self.pipe.clone();
            h.on_bridge_state(move |s| p.publish(&s));
            h.on_peer_build(|(c, b)| post(move |app| app.on_peer_build(conn_id(&c), b)));
            let c = clip.clone();
            h.on_message(move |(pc, m)| c.on_message(&pc, m));
            let c = clip.clone();
            h.on_pc_list(move |list| {
                c.set_pcs(list);
                c.share_speed(); // a new-build receiver named itself: it takes the main PC's speed mode and values
            });
            h.on_ripple(|(x, y)| post(move |_| windows_view::ripple_at(x, y)));
            h.on_placements_changed(|p| post(move |app| app.on_placements(p)));
            h.on_speed_key(|()| post(|app| app.toggle_speed()));
            Service::Host(h)
        } else {
            self.sync_uac_link();
            let sink: Box<dyn InputSink> = match &self.uac {
                Some(u) => Box::new(InputRoute::new(Box::new(SendInputSink::real()), Box::new(u.clone()), u.prompt_active())),
                None => Box::new(SendInputSink::real()),
            };
            let r = Arc::new(ReceiverService::new(cfg, notify_box(), sink));
            r.on_connected(|c| post(move |app| app.set_status(if c { HostStatus::Connected } else { HostStatus::Disconnected })));
            let p = self.pipe.clone();
            r.on_bridge_state(move |s| p.publish(&s));
            r.on_peer_build(|(c, b)| post(move |app| app.on_peer_build(conn_id(&c), b)));
            let c = clip.clone();
            r.on_message(move |m| c.on_message("", m));
            let c = clip.clone();
            r.on_pc_list(move |list| c.on_pc_list(list));
            let c = clip.clone();
            r.on_file_link(move |link| c.on_file_link(link));
            // The game PC already moved the cursor here.
            r.on_highlight(|(x, y)| post(move |_| windows_view::ripple_at(x, y)));
            Service::Receiver(r)
        };
        set_live(&self.live, Some(Live { service: service.clone(), clip }));
        match &service {
            Service::Host(h) => h.start(self.cfg.start_locked && !self.started),
            Service::Receiver(r) => {
                if let Err(e) = r.start() {
                    self.notify(&e);
                }
                self.set_status(HostStatus::Disconnected);
            }
        }
        self.started = true;
        if !mb_win::admin::is_elevated() && !self.admin_notified {
            self.admin_notified = true;
            log::info("not elevated: admin windows (games, installers) will not see our input");
            self.click = Click::Restart;
            self.tray.balloon_warning(TITLE, &mb_win::admin::balloon(role));
        }
    }

    /// The UAC helper link exists only on an elevated stream PC with the setting on.
    fn sync_uac_link(&mut self) {
        let want = self.cfg.role == Role::Receiver && mb_win::admin::is_elevated() && self.uac_setup().is_installed();
        if want && self.uac.is_none() {
            let setup = self.uac_setup();
            let session = mb_win::uac_setup::current_session();
            let link = UacLink::new(
                mb_win::pipes::uac::DEFAULT_NAME,
                Box::new(move || setup.update_and_start(session)),
                mb_win::pipes::uac::SYSTEM_SID,
                notify_box(),
                Duration::from_secs(5),
            );
            link.start();
            self.uac = Some(link);
        } else if !want {
            self.close_uac_link();
        }
    }

    fn close_uac_link(&mut self) {
        if let Some(u) = self.uac.take() {
            u.stop();
        }
    }

    fn stop_services(&mut self) {
        // Clearing the slot also breaks the service → clipboard → slot cycle.
        match set_live(&self.live, None).map(|l| l.service) {
            Some(Service::Host(h)) => h.stop(),
            Some(Service::Receiver(r)) => r.stop(),
            None => {}
        }
        self.pipe.publish(&BridgeState::OFFLINE);
    }

    fn clip(&self) -> Option<Arc<ClipboardSync>> {
        live(&self.live).map(|l| l.clip)
    }

    fn host(&self) -> Option<Arc<HostService>> {
        match live(&self.live)?.service {
            Service::Host(h) => Some(h),
            Service::Receiver(_) => None,
        }
    }

    fn visible_progress(&self) -> Option<TransferProgress> {
        let p = self.clip().and_then(|c| c.progress());
        self.visible.borrow_mut().pick(p, Instant::now())
    }

    /// (connected, receiving PCs in the table) on the game PC; (0, 0) on a receiver.
    fn pc_counts(&self) -> (usize, usize) {
        let statuses = self.host().map(|h| h.pc_statuses()).unwrap_or_default();
        (statuses.iter().filter(|s| s.1 == crate::host::PcStatus::Connected).count(), statuses.len())
    }

    fn refresh_tooltip(&self) {
        let p = self.visible_progress().map(|p| p.describe());
        self.tray.set_tooltip(&TransferProgress::tooltip(&tooltip_status(&self.status_text, self.fast.load(SeqCst)), p.as_deref()));
    }

    fn set_status(&mut self, s: HostStatus) {
        self.status = s;
        self.status_text = status_text(self.cfg.role, s, self.pc_counts());
        let icon = match s {
            HostStatus::Connected => &self.connected_icon,
            HostStatus::Locked => &self.locked_icon,
            HostStatus::Disconnected => &self.disconnected_icon,
        };
        self.tray.set_icon(icon);
        self.refresh_tooltip();
    }

    /// Every second: notice link changes (per PC: a gone link ends its transfers, a new one gets our settings) and
    /// refresh the transfer line in the tray tooltip.
    fn on_tick(&mut self) {
        if let Some(l) = live(&self.live) {
            l.clip.check_links();
            let ids: Vec<usize> = l.service.connections().iter().filter(|(_, c, _)| !c.is_closed()).map(|(_, c, _)| conn_id(c)).collect();
            self.peer_build.connections(&ids);
        }
        if self.status_text != TITLE {
            // A second or third PC coming or going leaves the status as it was; the count changes.
            self.status_text = status_text(self.cfg.role, self.status, self.pc_counts());
        }
        self.refresh_tooltip();
        if self.theme == ThemeChoice::System {
            windows_view::set_dark(self.theme.is_dark());
        }
    }

    /// Applies a speed change (saving new values, never restarting the link) and tells every PC our new speed.
    fn on_speed(&mut self, e: SpeedEvent) {
        let (fast, changed) = apply_speed(&mut self.cfg, self.fast.load(SeqCst), e);
        if self.fast.swap(fast, SeqCst) != fast {
            self.pipe.set_fast(fast);
        }
        if changed {
            if let Err(e) = save(&self.cfg) {
                log::error(&format!("speed values not saved: {e}")); // no notice: the main PC's screen is broadcast
            }
        }
        let speed = self.cfg.speed_for(fast);
        if self.speed_mbps.swap(speed, SeqCst) != speed {
            if let Some(c) = self.clip() {
                c.send_speed();
            }
        }
        // Only windows the person opened follow; nothing opens by itself (the main PC's screen is broadcast).
        windows_view::set_speed(fast, speed);
        self.refresh_tooltip();
        let progress = self.clip().and_then(|c| c.progress());
        if let Some((ui, actions)) = &mut self.menu {
            *actions = set_menu_items(ui, menu_items(mb_win::admin::is_elevated(), progress.as_ref(), fast));
        }
    }

    /// The speed key or the Stream Deck "전송 속도" key: a receiver asks the main PC, which changes every PC.
    fn toggle_speed(&mut self) {
        if let Some(c) = self.clip() {
            c.set_speed_mode(!self.fast.load(SeqCst));
        }
    }

    /// Different builds keep working for mouse and keyboard (unknown messages are skipped); say so once.
    fn on_peer_build(&mut self, conn: usize, build: String) {
        if build != BUILD {
            log::info(&format!("peer runs {build}, this PC runs {BUILD}"));
        }
        if !self.peer_build.hello(conn, build.clone(), BUILD) {
            return;
        }
        let name = live(&self.live).and_then(|l| {
            let pc = l.service.connections().into_iter().find(|(_, c, _)| conn_id(c) == conn)?.0;
            l.clip.pc_name(&pc)
        });
        self.notify(&build_notice(name.as_deref(), &build));
    }

    /// The game PC's service saw monitors change: keep its arrangement (ruling R10, the tray saves).
    fn on_placements(&mut self, p: Vec<mb_core::layout::monitor_info::Placement>) {
        if self.cfg.placements == p {
            return;
        }
        self.cfg.placements = p;
        if let Err(e) = save(&self.cfg) {
            log::error(&format!("config save: {e}"));
        }
    }

    fn on_saved(&mut self, paths: &[PathBuf], dest: &Path) {
        let Some(first) = paths.first() else { return };
        let mut name = first.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if paths.len() > 1 {
            name += &format!(" 외 {}개", paths.len() - 1);
        }
        self.click = Click::Folder(first.clone());
        self.tray.balloon(TITLE, &format!("다 받았어요: {name} → {}. 누르면 폴더를 열어요.", dest.display()));
    }

    fn notify(&mut self, text: &str) {
        self.click = Click::Nothing;
        self.tray.balloon(TITLE, text);
    }

    fn on_left_click(&mut self) {
        // One click shows the transfer window, but only while there is a transfer to look at.
        if self.visible_progress().is_some() {
            self.show_transfer();
        }
    }

    fn on_balloon_click(&mut self) {
        match std::mem::replace(&mut self.click, Click::Nothing) {
            Click::Restart => self.restart_elevated(),
            Click::Folder(p) => {
                self.click = Click::Folder(p.clone());
                if let Err(e) = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn() {
                    log::error(&format!("explorer: {e}"));
                }
            }
            Click::Url(u) => {
                // explorer gives the browser the user's normal rights even when this app runs as admin.
                if let Err(e) = std::process::Command::new("explorer.exe").arg(&u).spawn() {
                    log::error(&format!("explorer: {e}"));
                }
            }
            Click::Nothing => {
                if self.visible_progress().is_some() {
                    self.show_transfer();
                }
            }
        }
    }

    fn show_transfer(&mut self) {
        let (slot, cancel_slot, list_slot, remove_slot) = (self.live.clone(), self.live.clone(), self.live.clone(), self.live.clone());
        // Unfiltered (C# `_clipboard?.Progress`): a finished or failed result stays while the window is open.
        let me = self.clip().and_then(|c| c.own_label(&mb_win::monitors::computer_name()));
        windows_view::show_transfer(
            move || live(&slot).and_then(|l| l.clip.progress()),
            move || live(&cancel_slot).is_some_and(|l| l.clip.cancel_all()),
            me,
            move || live(&list_slot).and_then(|l| l.clip.list_view()),
            move |owner, id, i| {
                if let Some(l) = live(&remove_slot) {
                    l.clip.remove_item(owner, id, i);
                }
            },
            // The switch shows the change once it comes back through on_speed (a receiver asks the main PC).
            |fast| post(move |app| {
                if let Some(c) = app.clip() {
                    c.set_speed_mode(fast);
                }
            }),
        );
    }

    // ---- menu ----

    fn open_menu(&mut self, x: i32, y: i32) {
        self.close_menu();
        let ui = match TrayMenu::new() {
            Ok(ui) => ui,
            Err(e) => return log::error(&format!("tray menu: {e}")),
        };
        let admin = mb_win::admin::is_elevated();
        let clip = self.clip();
        let info = info_lines(
            BUILD,
            self.peer_build.build(),
            self.cfg.file_size_limit_mb,
            clip.as_ref().and_then(|c| c.peer_limit_mb()),
            self.speed_mbps.load(SeqCst),
            clip.as_ref().and_then(|c| c.peer_speed_mbps()),
        );
        let progress = clip.and_then(|c| c.progress());
        let actions = fill_menu(&ui, self.theme.is_dark(), self.cfg.role, self.status, self.pc_counts(), admin, info, progress.as_ref(), self.fast.load(SeqCst));
        ui.on_activate(|i| post(move |app| app.menu_action(i as usize)));
        self.menu_id += 1;
        let id = self.menu_id;
        ui.on_dismiss(move || {
            post(move |app| {
                if app.menu_id == id {
                    app.close_menu();
                }
            })
        });
        let w = ui.as_weak();
        ui.on_step(move |d| {
            let Some(ui) = w.upgrade() else { return };
            let items = ui.get_items();
            let n = items.row_count() as i32;
            let mut i = ui.get_current();
            for _ in 0..n {
                i = if i < 0 && d < 0 { n - 1 } else { (i + d).rem_euclid(n) };
                if items.row_data(i as usize).is_some_and(|it| it.enabled) {
                    ui.set_current(i);
                    return;
                }
            }
        });
        if !show_menu(&ui, x, y) {
            return;
        }
        self.menu = Some((ui, actions));
        self.watch_menu(id, (x, y));
    }

    /// Closes the menu once something else takes the foreground (a click outside, Alt+Tab). Slint's focus-lost is
    /// not used: setting the tool-window style and the taskbar change deactivate the window once right after it
    /// opens, which closed the menu before it was ever seen.
    /// Also finishes showing it: the window handle may only exist after `show()` returns, and the window gets its
    /// real size only once Windows tells it the monitor's scale, so the style and the placement happen here.
    fn watch_menu(&mut self, id: u64, at: (i32, i32)) {
        let tray_hwnd = self.tray.hwnd();
        let work = menu_work_area(at.0, at.1);
        let styled = Arc::new(AtomicBool::new(false));
        let opened = Instant::now();
        let at_open = mb_win::tray::foreground();
        mb_win::tray::mouse_pressed(); // forget the click that opened it
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
            let styled = styled.clone();
            post(move |app| {
                if app.menu_id != id || app.menu.is_none() {
                    app.menu_timer = None;
                    return;
                }
                let Some((ui, _)) = &app.menu else { return };
                let Some(menu_hwnd) = windows_view::hwnd(ui.window()) else { return };
                if !styled.swap(true, SeqCst) {
                    mb_win::tray::as_tool_window(menu_hwnd); // no taskbar button, and keys go to it
                }
                let (l, t, r, b) = fit_menu(ui, menu_hwnd, at, work);
                let fg = mb_win::tray::foreground();
                let moved = fg != 0 && fg != at_open && fg != menu_hwnd && fg != tray_hwnd && !mb_win::tray::is_shell_tray(fg);
                let (cx, cy) = mb_win::tray::cursor_pos();
                let outside = mb_win::tray::mouse_pressed() && !(cx >= l && cx < r && cy >= t && cy < b);
                if menu_close_due(moved, outside, opened.elapsed()) {
                    app.close_menu();
                }
            })
        });
        self.menu_timer = Some(timer);
    }

    fn close_menu(&mut self) {
        self.menu_timer = None;
        if let Some((ui, _)) = self.menu.take() {
            let _ = ui.hide();
        }
    }

    fn menu_action(&mut self, i: usize) {
        let action = self.menu.as_ref().and_then(|(_, a)| a.get(i).copied());
        self.close_menu();
        match action {
            Some(Action::RestartAsAdmin) => self.restart_elevated(),
            Some(Action::ShowTransfer) => self.show_transfer(),
            Some(Action::CancelTransfer) => {
                if let Some(c) = self.clip() {
                    c.cancel_all();
                }
            }
            Some(Action::ToggleSpeed) => self.toggle_speed(),
            Some(Action::Settings) => self.show_settings(),
            Some(Action::Exit) => self.exit(),
            None => {}
        }
    }

    // ---- settings ----

    fn show_settings(&mut self) {
        if let Some(s) = &self.settings {
            s.focus();
            return;
        }
        self.settings_speed = (self.cfg.file_speed_limit_mbps, self.cfg.file_speed_fast_mbps);
        let host = self.host();
        let receiver_running = matches!(live(&self.live).map(|l| l.service), Some(Service::Receiver(_)));
        let pc_id = mb_win::monitors::computer_name();
        let layout = host.as_ref().and_then(|h| h.layout()).or_else(|| {
            (self.cfg.role == Role::Host || !receiver_running).then(|| VirtualLayout::new(mb_win::monitors::get(&pc_id), self.cfg.placements.clone()))
        });
        let clip = self.clip();
        let main_name = clip.as_ref().and_then(|c| c.main_name()).unwrap_or_else(|| "메인컴".into());
        let (c1, c2, c3, c4, c5) = (clip.clone(), clip.clone(), clip.clone(), clip.clone(), clip);
        let (vis, slot, fast) = (self.visible.clone(), self.live.clone(), self.fast.clone());
        let (h, h2) = (host.clone(), host.clone());
        let live_view = SettingsLive {
            peer_limit_mb: Box::new(move || c1.as_ref().and_then(|c| c.peer_limit_mb())),
            peer_speed_mbps: Box::new(move || c2.as_ref().and_then(|c| c.peer_speed_mbps())),
            fast: Box::new(move || fast.load(SeqCst)),
            progress: Box::new(move || vis.borrow_mut().pick(c3.as_ref().and_then(|c| c.progress()), Instant::now())),
            connected: Box::new(move || live(&slot).and_then(|l| l.service.connection()).is_some()),
            capturing: Box::new(move |on| {
                if let Some(h) = &h {
                    h.suspend_hotkeys(on);
                }
            }),
            is_admin: mb_win::admin::is_elevated(),
            layout,
            host_pc_id: pc_id,
            pc_statuses: Box::new(move || h2.as_ref().map(|h| h.pc_statuses()).unwrap_or_default()),
            away: host.as_ref().map(|h| h.away_monitors()).unwrap_or_default(),
            find: Arc::new(settings_view::find_pcs),
            uac_helper: self.uac_setup().is_installed(),
            stream_deck_present: StreamDeckInstaller::new(StreamDeckInstaller::default_root(), Vec::new()).stream_deck_present(),
            theme: self.theme,
            local_addresses: if self.cfg.role == Role::Receiver || self.cfg.password.is_empty() {
                format!("이 PC의 IP: {} (메인컴 설정의 '연결할 PC'에 넣으세요)", local_addresses())
            } else {
                String::new()
            },
            version: BUILD.into(),
            main_name,
            list: Box::new(move || c4.as_ref().and_then(|c| c.list_view())),
            remove: Box::new(move |owner, id, i| {
                if let Some(c) = &c5 {
                    c.remove_item(owner, id, i);
                }
            }),
        };
        self.settings = settings_view::open(&self.cfg, live_view, |o| post(move |app| app.on_settings_closed(o)));
    }

    fn on_settings_closed(&mut self, o: Outcome) {
        // Drop the window after its callbacks are done.
        if let Some(s) = self.settings.take() {
            slint::Timer::single_shot(Duration::ZERO, move || drop(s));
        }
        if let Some(h) = self.host() {
            h.suspend_hotkeys(false); // never leave hotkeys paused, however the window closed
        }
        match o {
            Outcome::Cancelled => {}
            Outcome::RestartAsAdmin => self.restart_elevated(), // nothing saved
            Outcome::Exit => self.exit(),
            Outcome::Saved(s) => self.apply_saved(s),
        }
    }

    fn apply_saved(&mut self, s: Saved) {
        let mut next = s.config;
        next.theme = theme_name(s.theme).into();
        if !mb_win::autostart::set(next.auto_start) {
            // also moves an existing logon start to this exe
            next.auto_start = mb_win::autostart::is_enabled();
            self.notify("자동 실행 설정을 바꾸지 못했어요. 관리자 권한 확인 창에서 '예'를 눌러야 해요.");
        }
        if next.stream_deck_plugin != self.cfg.stream_deck_plugin {
            self.set_stream_deck(next.stream_deck_plugin);
        }
        let setup = self.uac_setup();
        let uac_changed = next.role == Role::Receiver && s.uac_helper != setup.is_installed();
        if uac_changed {
            if !s.uac_helper {
                self.close_uac_link(); // the helper ends with its pipe; then its files can go
            }
            if !setup.set(s.uac_helper) {
                self.notify("사용자 계정 컨트롤 창 설정을 바꾸지 못했어요. 관리자 권한 확인 창에서 '예'를 눌러야 해요.");
            }
        }
        self.theme = s.theme;
        windows_view::set_dark(self.theme.is_dark());
        self.limit_mb.store(next.file_size_limit_mb, SeqCst);
        let values_changed = keep_unchanged_speed(&mut next, self.settings_speed, &self.cfg);
        let values = (next.file_speed_limit_mbps, next.file_speed_fast_mbps);
        self.speed_mbps.store(next.speed_for(self.fast.load(SeqCst)), SeqCst);
        windows_view::set_speed(self.fast.load(SeqCst), next.speed_for(self.fast.load(SeqCst)));
        if let Some(l) = live(&self.live).filter(|_| same_connection(&self.cfg, &next) && !uac_changed) {
            // Nothing the link depends on changed: apply in place and keep the connection.
            apply_in_place(&mut self.cfg, &next);
            if !next.hide_receiver_cursor {
                mb_win::cursor_hider::restore(); // turned off while hidden: show it now
            }
            match &l.service {
                Service::Host(h) => {
                    h.set_edge_assist(next.edge_assist);
                    h.apply_layout(Some(next.placements.clone()));
                    h.set_speed_key(&next.speed_hotkey);
                }
                Service::Receiver(r) => r.set_hide_cursor(next.hide_receiver_cursor),
            }
            if let Err(e) = save(&self.cfg) {
                self.notify(&format!("설정을 저장하지 못했어요: {e}"));
            }
            l.clip.send_settings();
            match values_changed.then(|| l.clip.send_speed_values(values.0, values.1)) {
                Some(Err(KeptHere::NoMain)) => self.notify("메인컴과 연결되어 있지 않아서 이 PC에만 적용돼요. 연결되면 메인컴 값으로 맞춰져요."),
                Some(Err(KeptHere::OldMain)) => self.notify("메인컴이 예전 버전이라 이 PC에만 적용돼요."),
                _ => {}
            }
            return;
        }
        if let Err(e) = save(&next) {
            return self.notify(&format!("설정을 저장하지 못했어요: {e}"));
        }
        self.stop_services();
        self.cfg = next;
        self.start_services();
        if let Some(c) = self.clip().filter(|_| values_changed) {
            c.queue_speed_values(values.0, values.1); // a receiver's go to the main PC once it links
        }
    }

    // ---- Stream Deck plugin ----

    fn queue_stream_deck(&self, work: impl FnOnce() -> std::io::Result<()> + Send + 'static, failure: &'static str) {
        let job = Box::new(move || {
            if let Err(e) = work() {
                log::error(&format!("{failure}{e}"));
                let t = format!("{failure}{e}");
                post(move |app| app.notify(&t));
            }
        });
        let _ = self.stream_deck_work.send(job);
    }

    fn installer(&self) -> StreamDeckInstaller {
        StreamDeckInstaller::new(StreamDeckInstaller::default_root(), self.res.plugin.to_vec())
    }

    /// Setting on: a new Monitor Bridge (or a failed first install) brings the plugin up to date.
    fn update_stream_deck(&self) {
        let sd = self.installer();
        self.queue_stream_deck(
            move || {
                if sd.installed_version() != Some(sd.packaged_version()?) {
                    streamdeck_install::with_stream_deck_closed(|| sd.ensure_current())?;
                }
                Ok(())
            },
            "스트림덱 플러그인을 설치하지 못했어요: ",
        );
    }

    /// The settings switch changed: install or remove the plugin with the Stream Deck app closed.
    fn set_stream_deck(&self, on: bool) {
        let sd = self.installer();
        let failure = if on { "스트림덱 플러그인을 설치하지 못했어요: " } else { "스트림덱 플러그인을 지우지 못했어요: " };
        self.queue_stream_deck(move || streamdeck_install::with_stream_deck_closed(|| if on { sd.install() } else { sd.uninstall() }), failure);
    }

    fn exit(&mut self) {
        self.tick.stop();
        self.close_menu();
        self.paste = None;
        self.stop_services();
        self.close_uac_link();
        mb_win::cursor_hider::restore();
        let _ = slint::quit_event_loop();
    }
}

/// Right-click "붙여넣기" in Explorer landed here with the folder it was used on (C# `OnPaste`). On the paste pipe's
/// thread: the question is asked from a thread of its own, one at a time (several selected folders send several).
fn on_paste(slot: &LiveSlot, asking: &Arc<AtomicBool>, folder: PathBuf) {
    if asking.swap(true, SeqCst) {
        return;
    }
    let (slot, flag) = (slot.clone(), asking.clone());
    let spawned = std::thread::Builder::new().name("MonitorBridge paste".into()).spawn(move || {
        match live(&slot) {
            Some(l) => l.clip.paste_into(&folder, |peer, offer| windows_view::ask_paste(peer, offer, &folder)),
            None if !folder.is_dir() => post(|app| app.notify("이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.")),
            None => post(|app| app.notify(NOTHING_OFFERED)),
        }
        flag.store(false, SeqCst);
    });
    if let Err(e) = spawned {
        log::error(&format!("paste thread: {e}"));
        asking.store(false, SeqCst);
    }
}

/// A new release on GitHub: one tray notice per release (ruling R14; C# showed a popup from the settings window).
fn check_update() {
    let spawned = std::thread::Builder::new().name("MonitorBridge update check".into()).spawn(|| {
        let Some((tag, url)) = mb_win::update_check::latest() else { return };
        if !mb_core::updates::is_newer(&tag, BUILD) {
            return;
        }
        let seen = AppConfig::default_path().with_file_name("update-seen.txt");
        if !update_seen(&seen, &tag) {
            return;
        }
        post(move |app| {
            app.tray.balloon(TITLE, &format!("새 버전 {tag}이 나왔어요. 이 알림을 누르면 릴리즈 페이지를 열어요."));
            app.click = Click::Url(url);
        });
    });
    if let Err(e) = spawned {
        log::error(&format!("update check thread: {e}"));
    }
}

/// Turns off winit's raw-input registration. While a window of ours had the focus, it stopped Windows from calling
/// our own low-level keyboard and mouse hooks (keys typed with the settings window selected never reached the
/// stream PC). We use no device events.
struct NoDeviceEvents;

impl slint::winit_030::CustomApplicationHandler for NoDeviceEvents {
    fn new_events(&mut self, el: &slint::winit_030::winit::event_loop::ActiveEventLoop, cause: slint::winit_030::winit::event::StartCause) -> slint::winit_030::EventResult {
        if cause == slint::winit_030::winit::event::StartCause::Init {
            el.listen_device_events(slint::winit_030::winit::event_loop::DeviceEvents::Never);
        }
        slint::winit_030::EventResult::Propagate
    }
}

/// Shows the menu next to the tray click at (x, y). The tray's watch timer then gives it the tool-window style and
/// keeps it inside the work area (`watch_menu`). False when it could not be shown.
pub(crate) fn show_menu(ui: &TrayMenu, x: i32, y: i32) -> bool {
    let work = menu_work_area(x, y);
    let scale = mb_win::tray::scale_at(x, y);
    let size = ((300.0 * scale) as i32, (ui.get_natural_height() * scale) as i32);
    let (px, py) = menu_position((x, y), size, work);
    ui.window().set_position(PhysicalPosition::new(px, py));
    ui.window().set_size(slint::LogicalSize::new(300.0, ui.get_natural_height()));
    if let Err(e) = ui.show() {
        log::error(&format!("tray menu: {e}"));
        return false;
    }
    true
}

/// The work area at the tray click, less a gap so the menu sits clear of the taskbar like Windows' own flyouts.
pub(crate) fn menu_work_area(x: i32, y: i32) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = mb_win::tray::work_area_at(x, y);
    let gap = (12.0 * mb_win::tray::scale_at(x, y)) as i32;
    (l, t, r - gap, b - gap)
}

/// Moves the open menu back inside the work area once its real size is known. Returns its rectangle.
pub(crate) fn fit_menu(ui: &TrayMenu, hwnd: isize, at: (i32, i32), work: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = mb_win::tray::window_rect(hwnd);
    let (x, y) = menu_position(at, (r - l, b - t), work);
    if (x, y) != (l, t) {
        ui.window().set_position(PhysicalPosition::new(x, y));
    }
    (x, y, x + r - l, y + b - t)
}

/// Picks the winit backend with device events off (see `NoDeviceEvents`). Every run that shows windows uses it.
pub(crate) fn select_backend() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new().with_winit_custom_application_handler(NoDeviceEvents).select()
}

/// The tray app (C# `TrayContext`).
pub struct TrayApp;

impl TrayApp {
    /// Runs the app on this thread until 종료 (C# `Application.Run(new TrayContext(cfg))`), then ends the process.
    pub fn run(cfg: AppConfig, res: Resources) -> ! {
        // The event loop must exist before anything posts to it.
        if let Err(e) = select_backend() {
            log::error(&format!("UI: {e}"));
            std::process::exit(1);
        }
        match App::new(cfg, res) {
            Ok(app) => APP.with(|a| *a.borrow_mut() = Some(app)),
            Err(e) => {
                log::error(&format!("tray: {e}"));
                std::process::exit(1);
            }
        }
        with_app(|app| app.start());
        if let Err(e) = slint::run_event_loop_until_quit() {
            log::error(&format!("UI: {e}"));
        }
        // Drops the tray icon, the pipes and the windows.
        let app = APP.with(|a| a.borrow_mut().take());
        drop(app);
        mb_win::cursor_hider::restore();
        std::process::exit(0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn menu_stays_open_until_another_window_takes_the_foreground() {
        let ms = Duration::from_millis;
        assert!(!menu_close_due(false, false, ms(5000))); // nothing happened, even if Windows kept the menu behind
        assert!(!menu_close_due(true, true, ms(100))); // the opening click is still settling
        assert!(menu_close_due(true, false, ms(300))); // another app took the foreground
        assert!(menu_close_due(false, true, ms(300))); // clicked outside the menu
    }

    use super::*;

    fn p(state: TransferState) -> TransferProgress {
        TransferProgress { sending: true, peer_name: "서브컴퓨터".into(), name: "a.mkv".into(), total: 100, done: 50, elapsed_ms: 1000, state }
    }

    #[test]
    fn status_text_like_csharp() {
        assert_eq!(status_text(Role::Host, HostStatus::Connected, (1, 1)), "Monitor Bridge (메인컴) - 연결됨");
        assert_eq!(status_text(Role::Host, HostStatus::Locked, (1, 1)), "Monitor Bridge (메인컴) - 커서 가둠");
        assert_eq!(status_text(Role::Receiver, HostStatus::Disconnected, (0, 0)), "Monitor Bridge (서브컴퓨터) - 연결 기다리는 중");
        assert_eq!(menu_status(Role::Host, HostStatus::Connected, (1, 1)), "서브컴퓨터와 연결됨");
        assert_eq!(menu_status(Role::Receiver, HostStatus::Connected, (0, 0)), "메인컴과 연결됨");
    }

    #[test]
    fn three_pcs_or_more_say_how_many_are_connected() {
        // (connected, receiving PCs in the table)
        assert_eq!(menu_status(Role::Host, HostStatus::Connected, (2, 3)), "PC 3대 중 2대 연결됨");
        assert_eq!(status_text(Role::Host, HostStatus::Connected, (1, 2)), "Monitor Bridge (메인컴) - PC 2대 중 1대 연결됨");
        assert_eq!(menu_status(Role::Host, HostStatus::Locked, (2, 3)), "커서 가둠");
        assert_eq!(menu_status(Role::Host, HostStatus::Disconnected, (0, 3)), "연결 기다리는 중");
        assert_eq!(menu_status(Role::Receiver, HostStatus::Connected, (0, 0)), "메인컴과 연결됨");
    }

    #[test]
    fn build_notice_names_the_pc_with_three_or_more() {
        assert_eq!(
            build_notice(None, "0.8.0"),
            format!("두 PC의 Monitor Bridge 버전이 달라요. 이 PC: {BUILD}, 상대 PC: 0.8.0. 키보드·마우스는 그대로 쓸 수 있지만 일부 기능이 동작하지 않을 수 있어요. 두 PC를 같은 버전으로 맞춰 주세요.")
        );
        assert_eq!(
            build_notice(Some("편집컴"), "0.8.0"),
            format!("편집컴의 Monitor Bridge 버전이 달라요. 이 PC: {BUILD}, 편집컴: 0.8.0. 키보드·마우스는 그대로 쓸 수 있지만 일부 기능이 동작하지 않을 수 있어요. 같은 버전으로 맞춰 주세요.")
        );
        assert_eq!(menu_status(Role::Host, HostStatus::Locked, (1, 1)), "커서 가둠");
        assert_eq!(menu_status(Role::Receiver, HostStatus::Disconnected, (0, 0)), "연결 기다리는 중");
    }

    #[test]
    fn menu_items_enabled_like_csharp() {
        let texts = |admin, p: Option<&TransferProgress>| menu_items(admin, p, false).into_iter().map(|(t, e, _, _)| (t, e)).collect::<Vec<_>>();
        let on = |t: &str| (t.to_string(), true);
        // Cancel only while a transfer runs; viewing always works.
        assert_eq!(texts(true, None), vec![on("파일 전송 보기"), ("파일 전송 취소".into(), false), on("빠른 전송 켜기"), on("설정"), on("종료")]);
        assert_eq!(texts(true, Some(&p(TransferState::Running))), vec![on("파일 전송 보기"), on("파일 전송 취소"), on("빠른 전송 켜기"), on("설정"), on("종료")]);
        for s in [TransferState::Done, TransferState::Failed, TransferState::Cancelled] {
            assert!(!texts(true, Some(&p(s)))[1].1);
        }
        // Without admin rights the restart item comes first (C# adminRestart).
        let items = menu_items(false, None, false);
        assert_eq!((items[0].0.as_str(), items[0].1, items[0].3), ("관리자 권한으로 다시 켜기", true, Action::RestartAsAdmin));
        assert_eq!(items.iter().map(|i| i.3).collect::<Vec<_>>(), [Action::RestartAsAdmin, Action::ShowTransfer, Action::CancelTransfer, Action::ToggleSpeed, Action::Settings, Action::Exit]);
        assert!(items[4].2, "a line before 설정, like the C# separator");
    }

    #[test]
    fn speed_item_and_tooltip_follow_the_mode() {
        let item = |fast| menu_items(true, None, fast).into_iter().find(|i| i.3 == Action::ToggleSpeed).map(|i| (i.0, i.1));
        assert_eq!(item(false), Some(("빠른 전송 켜기".into(), true)));
        assert_eq!(item(true), Some(("빠른 전송 끄기".into(), true)));
        assert_eq!(tooltip_status("Monitor Bridge (메인컴) - 연결됨", true), "Monitor Bridge (메인컴) - 연결됨 · 빠른 전송");
        assert_eq!(tooltip_status("Monitor Bridge (메인컴) - 연결됨", false), "Monitor Bridge (메인컴) - 연결됨");
    }

    #[test]
    fn info_lines_say_what_differs_like_csharp() {
        assert_eq!(info_lines("0.8.0", None, 500, None, 30, None), ["버전 0.8.0 · 한도 500MB · 속도 30MB/s"]);
        assert_eq!(info_lines("0.8.0", Some("0.8.0"), 80000, Some(80000), 0, Some(0)), ["버전 0.8.0 · 한도 80,000MB · 속도 제한 없음"]);
        assert_eq!(
            info_lines("0.8.0", Some("0.7.0"), 500, Some(80000), 30, Some(10)),
            [
                "버전 0.8.0 · 한도 500MB · 속도 30MB/s",
                "버전: 이 PC 0.8.0 · 상대 PC 0.7.0 (서로 달라요)",
                "파일 복사 한도: 이 PC 500MB · 상대 PC 80,000MB (최대 100,000MB)",
                "파일 전송 속도: 이 PC 30MB/s · 상대 PC 10MB/s → 10MB/s",
            ]
        );
    }

    fn pc(address: &str) -> mb_core::config::PcConfig {
        mb_core::config::PcConfig { name: "서브컴퓨터".into(), address: address.into(), hotkey: String::new() }
    }

    #[test]
    fn speed_events_change_the_mode_or_the_saved_values() {
        let mut c = AppConfig::default();
        c.file_speed_limit_mbps = 30;
        assert_eq!(apply_speed(&mut c, false, SpeedEvent::Mode(true)), (true, false), "the mode is never saved");
        assert_eq!(apply_speed(&mut c, true, SpeedEvent::Values(10, 90)), (true, true));
        assert_eq!((c.file_speed_limit_mbps, c.file_speed_fast_mbps, c.speed_for(true)), (10, 90, 90));
        assert_eq!(apply_speed(&mut c, true, SpeedEvent::Values(10, 90)), (true, false), "same values: no save");
    }

    #[test]
    fn a_settings_save_sends_speed_values_only_when_they_were_changed_in_it() {
        let mut now = AppConfig::default();
        (now.file_speed_limit_mbps, now.file_speed_fast_mbps) = (20, 200); // another PC changed them meanwhile
        let mut next = AppConfig::default();
        (next.file_speed_limit_mbps, next.file_speed_fast_mbps) = (10, 100); // the window still shows these
        assert!(!keep_unchanged_speed(&mut next, (10, 100), &now), "not changed in the window");
        assert_eq!((next.file_speed_limit_mbps, next.file_speed_fast_mbps), (20, 200), "the current values stay");
        next.file_speed_fast_mbps = 150;
        assert!(keep_unchanged_speed(&mut next, (10, 100), &now));
        assert_eq!((next.file_speed_limit_mbps, next.file_speed_fast_mbps), (20, 150));
    }

    #[test]
    fn settings_save_keeps_the_link_like_csharp() {
        let mut a = AppConfig::default();
        a.password = "pw".into();
        a.pcs = vec![pc("1.2.3.4")];
        let mut b = a.clone();
        b.file_size_limit_mb = 900;
        b.file_speed_limit_mbps = 0;
        b.file_speed_fast_mbps = 77;
        b.speed_hotkey = "F9".into();
        b.auto_start = true;
        b.stream_deck_plugin = true;
        b.start_locked = true;
        b.edge_assist = false;
        b.theme = "Light".into();
        b.placements = vec![mb_core::layout::monitor_info::Placement { key: "a/b".into(), x: 1, y: 2 }];
        assert!(same_connection(&a, &b));
        let mut cfg = a.clone();
        apply_in_place(&mut cfg, &b);
        assert_eq!(cfg, b);
        for change in [
            |c: &mut AppConfig| c.role = Role::Receiver,
            |c: &mut AppConfig| c.pcs = vec![pc("x")],
            |c: &mut AppConfig| c.port = 1,
            |c: &mut AppConfig| c.password = "x".into(),
            |c: &mut AppConfig| c.enhanced_security = true,
            |c: &mut AppConfig| c.lock_hotkey = "F1".into(),
            |c: &mut AppConfig| c.quick_switch_hotkey = "F2".into(),
            // the name goes out in the PC list and discovery replies, the file port is a listener: restart for both
            |c: &mut AppConfig| c.pc_name = "게임컴".into(),
            |c: &mut AppConfig| c.file_port = 40000,
        ] {
            let mut c = a.clone();
            change(&mut c);
            assert!(!same_connection(&a, &c));
        }
        // The cursor setting applies in place on both roles (ReceiverService::set_hide_cursor), as C#.
        let shown = |c: &AppConfig| {
            let mut c = c.clone();
            c.hide_receiver_cursor = false;
            c
        };
        let mut r = a.clone();
        r.role = Role::Receiver;
        assert!(same_connection(&r, &shown(&r)));
        assert!(same_connection(&a, &shown(&a)));
    }

    #[test]
    fn finished_transfer_stays_visible_for_a_minute() {
        let mut v = VisibleProgress::default();
        let t = Instant::now();
        assert!(v.pick(None, t).is_none());
        assert!(v.pick(Some(p(TransferState::Running)), t).is_some());
        assert!(v.pick(Some(p(TransferState::Done)), t + Duration::from_secs(1)).is_some());
        assert!(v.pick(Some(p(TransferState::Done)), t + Duration::from_secs(60)).is_some());
        assert!(v.pick(Some(p(TransferState::Done)), t + Duration::from_secs(62)).is_none());
        // A new transfer starts the minute again.
        assert!(v.pick(Some(p(TransferState::Running)), t + Duration::from_secs(70)).is_some());
        assert!(v.pick(Some(p(TransferState::Failed)), t + Duration::from_secs(80)).is_some());
    }

    #[test]
    fn update_notice_once_per_release() {
        let dir = std::env::temp_dir().join(format!("mb-update-seen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("update-seen.txt");
        assert!(update_seen(&f, "v0.9.0"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v0.9.0");
        assert!(!update_seen(&f, "v0.9.0"));
        assert!(update_seen(&f, "v0.9.1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn menu_opens_beside_the_cursor_inside_the_work_area() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(menu_position((1800, 1060), (300, 200), work), (1500, 840)); // tray at the bottom right
        assert_eq!(menu_position((100, 100), (300, 200), work), (100, 100));
        assert_eq!(menu_position((1900, 10), (300, 2000), work), (1600, 0));
    }

    #[test]
    fn peer_build_survives_the_first_tick_of_its_connection() {
        let mut pb = PeerBuild::default();
        pb.connections(&[]);
        // connect → Hello (before the tick saw the link) → tick
        assert!(pb.hello(7, "0.7.0".into(), "0.8.0"), "notice once");
        pb.connections(&[7]);
        assert_eq!(pb.build(), Some("0.7.0"));
        assert!(!pb.hello(7, "0.7.0".into(), "0.8.0"), "not twice on one connection");
        // another PC's link: its own notice, the first one's stays shown once
        assert!(pb.hello(8, "0.7.0".into(), "0.8.0"), "per link");
        pb.connections(&[7, 8]);
        // link dropped and a new one: forgotten, the notice may show again
        pb.connections(&[8]);
        assert_eq!(pb.build(), Some("0.7.0"));
        pb.connections(&[]);
        assert_eq!(pb.build(), None);
        assert!(pb.hello(9, "0.7.0".into(), "0.8.0"));
        assert!(!PeerBuild::default().hello(3, "0.8.0".into(), "0.8.0"), "same build: no notice");
    }
}
