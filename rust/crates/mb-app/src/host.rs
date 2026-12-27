//! Game PC side (C# `Host/HostService.cs`): owns the keyboard and mouse, decides where input goes, keeps
//! one link to each receiving PC (reconnecting each on its own).
//!
//! The router and the rest of the hook-thread state live in a thread-local on the hook thread (`HOOK`), so hook
//! callbacks never wait on a lock. Other threads reach it with `HookSource::invoke`.
//! Nothing reachable from a hook callback may panic (release builds abort).

use mb_core::config::{AppConfig, Hotkey, HotkeyMatcher};
use mb_core::layout::monitor_info::{vp, MonitorInfo, PlacedMonitor, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::net::secure_channel::{AuthError, SecureChannel};
use mb_core::peers::{Peer, Peers};
use mb_core::protocol::messages::{HotkeyConfig, Message, MouseButtonKind, PcEntry};
use mb_core::routing::input_router::{InputRouter, LocalAction, RouterResult};
use mb_core::streamdeck::BridgeState;
use mb_win::hooks::{Hooks, KeyEvent, MouseEvent, LOCK_HOTKEY_ID, QUICK_HOTKEY_ID, SPEED_HOTKEY_ID};
use mb_win::injector::{InputSink, RealWin32Input, SendInputSink, Win32Input};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

mod links;
use links::{HostLink, Named, PcSlot};
pub use links::PcStatus;

/// System hotkey ids for the PC keys while the game PC is locked: this plus the PC's place in the table.
pub const PC_HOTKEY_BASE: i32 = 0x4D10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostStatus {
    Disconnected,
    Connected,
    Locked,
}

/// Sent as `Hello` on connect; the stream PC logs it when it differs from its own.
pub const BUILD: &str = env!("MB_BUILD"); // x.y.z+yyyyMMdd.HHmm, set by build.rs

const RETRY: Duration = Duration::from_secs(3);
/// A PC refused for a name another PC has is tried again this often (the other may have left).
const DUP_RETRY: Duration = if cfg!(test) { Duration::from_secs(8) } else { Duration::from_secs(60) };
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The whole handshake, as C# (SecureChannel's own 10 s is per socket operation).
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(2);
const LINK_TIMEOUT: Duration = Duration::from_secs(6);

/// The low-level hooks (`mb_win::hooks::Hooks`), behind a trait so tests never hook the real keyboard and mouse.
pub trait HookSource: Send + Sync {
    /// Runs `f` on the hook thread.
    fn invoke(&self, f: Box<dyn FnOnce() + Send>);
    fn hook_up(&self);
    fn unhook(&self);
    fn register_hotkey(&self, id: i32, h: &Hotkey) -> bool;
    fn unregister_hotkey(&self, id: i32);
}

impl HookSource for Hooks {
    fn invoke(&self, f: Box<dyn FnOnce() + Send>) {
        Hooks::invoke(self, f);
    }
    fn hook_up(&self) {
        Hooks::hook_up(self);
    }
    fn unhook(&self) {
        Hooks::unhook(self);
    }
    fn register_hotkey(&self, id: i32, h: &Hotkey) -> bool {
        Hooks::register_hotkey(self, id, h)
    }
    fn unregister_hotkey(&self, id: i32) {
        Hooks::unregister_hotkey(self, id);
    }
}

/// The desktop calls the host makes, behind a trait so tests never move or hide the real cursor.
pub trait Desktop: Send + Sync {
    fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo>;
    fn cursor_pos(&self) -> (i32, i32);
    fn set_cursor_pos(&self, x: i32, y: i32);
    fn hide_cursor(&self);
    fn restore_cursor(&self);
    fn release_key(&self, scan: u16, extended: bool);
    fn release_button(&self, b: MouseButtonKind);
    /// Scan code (0xE0xx when extended) of `vk` if it is down right now.
    fn held_scan(&self, vk: i32) -> Option<u32>;
}

struct RealDesktop {
    win: RealWin32Input,
    local: SendInputSink,
}

impl Desktop for RealDesktop {
    fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo> {
        mb_win::monitors::get(pc_id)
    }
    fn cursor_pos(&self) -> (i32, i32) {
        self.win.cursor_pos().unwrap_or((0, 0))
    }
    fn set_cursor_pos(&self, x: i32, y: i32) {
        self.win.set_cursor_pos(x, y);
    }
    fn hide_cursor(&self) {
        mb_win::cursor_hider::hide();
    }
    fn restore_cursor(&self) {
        mb_win::cursor_hider::restore();
    }
    fn release_key(&self, scan: u16, extended: bool) {
        self.local.key(scan, extended, false, 0);
    }
    fn release_button(&self, b: MouseButtonKind) {
        self.local.button(b, false);
    }
    fn held_scan(&self, vk: i32) -> Option<u32> {
        mb_win::hooks::held_scan(vk)
    }
}

/// Builds and installs the hooks; their callbacks are this module's `hook_*` functions.
pub type HookFactory = Box<dyn FnOnce() -> Arc<dyn HookSource> + Send>;

fn real_hooks() -> Arc<dyn HookSource> {
    let hooks = Hooks::install(Box::new(hook_mouse), Box::new(hook_key));
    hooks.set_on_hotkey(Box::new(hook_hotkey));
    hooks.set_after_reinstall(Box::new(|_| hook_reinstalled()));
    Arc::new(hooks)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Callback<T> = OnceLock<Box<dyn Fn(T) + Send + Sync>>;

struct LayoutState {
    /// The current arrangement (`None` before `start`).
    current: Option<VirtualLayout>,
    placements: Vec<Placement>,
    edge_assist: bool,
    /// Each connected receiving PC's monitors, by pc_id.
    remote: BTreeMap<String, Vec<MonitorInfo>>,
    /// The monitors of PCs that left this run, by pc_id: the settings window draws them dashed at their spot.
    away: BTreeMap<String, Vec<MonitorInfo>>,
    missing_notified: HashSet<String>,
}

struct Shared {
    cfg: Arc<AppConfig>,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    desktop: Arc<dyn Desktop>,
    pc_id: String,
    /// For threads other than the hook thread (which keeps its own copy in `HookState`).
    hooks: Mutex<Option<Arc<dyn HookSource>>>,
    links: Mutex<Vec<HostLink>>,
    /// The config's PCs (one per endpoint), in table order; a PC's index here is its place everywhere.
    slots: Mutex<Vec<PcSlot>>,
    /// Sockets mid-handshake, by PC index, so stop() can cut them short.
    handshaking: Mutex<HashMap<usize, TcpStream>>,
    layout: Mutex<LayoutState>,
    locked: AtomicBool,
    stopped: AtomicBool,
    /// Dropping these ends the connect loops' retry waits.
    stop_loops: Mutex<Vec<mpsc::Sender<()>>>,
    on_status: Callback<HostStatus>,
    on_bridge_state: Callback<BridgeState>,
    on_peer_build: Callback<(Arc<PeerConnection>, String)>,
    /// With the sending PC's pc_id.
    on_message: Callback<(String, Message)>,
    on_pc_list: Callback<Vec<PcEntry>>,
    on_ripple: Callback<(i32, i32)>,
    on_placements_changed: Callback<Vec<Placement>>,
    on_speed_key: Callback<()>,
}

fn fire<T>(cb: &Callback<T>, v: T) {
    if let Some(f) = cb.get() {
        f(v);
    }
}

impl Shared {
    fn status(&self, s: HostStatus) {
        fire(&self.on_status, s);
    }

    fn locked(&self) -> bool {
        self.locked.load(SeqCst)
    }

    /// For the tray icon: connected while any PC is (named and accepted: a link before that may still be refused).
    fn host_status(&self) -> HostStatus {
        if self.locked() {
            HostStatus::Locked
        } else if !lock(&self.links).iter().any(|l| l.pc_id.is_some()) {
            HostStatus::Disconnected
        } else {
            HostStatus::Connected
        }
    }

    fn invoke(&self, f: impl FnOnce() + Send + 'static) {
        let hooks = lock(&self.hooks).clone();
        if let Some(h) = hooks {
            h.invoke(Box::new(f));
        }
    }

    fn build_layout(&self, ls: &LayoutState) -> VirtualLayout {
        let monitors = self.desktop.monitors(&self.pc_id).into_iter().chain(ls.remote.values().flatten().cloned()).collect();
        VirtualLayout { edge_assist: ls.edge_assist, ..VirtualLayout::new(monitors, ls.placements.clone()) }
    }

    fn has_host_monitor(&self, layout: &VirtualLayout) -> bool {
        layout.monitors.iter().any(|m| m.info.pc_id == self.pc_id)
    }

    /// Rebuilds the layout from current monitors and saved placements; reports the placements (new monitors
    /// included) so the tray can save them. The host never writes the config itself.
    fn apply_layout(self: &Arc<Self>, placements: Option<Vec<Placement>>) {
        let mut ls = lock(&self.layout);
        if let Some(p) = placements {
            ls.placements = p;
        }
        let layout = self.build_layout(&ls);
        let known: HashSet<String> = layout.monitors.iter().map(|m| m.info.key()).collect();
        let missing: Vec<Placement> = ls.placements.iter().filter(|p| !known.contains(&p.key)).cloned().collect();
        // Monitors that sleep or power off disappear for a while: keep their spot so they come back where they were.
        ls.placements = layout.to_placements().into_iter().chain(missing.iter().cloned()).collect();
        // A PC that is away keeps its spots silently; only connected PCs' monitors count as gone.
        let missing_keys: HashSet<String> = {
            let here = |pc: &str| pc == self.pc_id || ls.remote.contains_key(pc);
            missing.iter().filter(|p| here(p.key.split('/').next().unwrap_or(""))).map(|p| p.key.clone()).collect()
        };
        let (warn, gone) = (!ls.remote.is_empty() && !missing_keys.is_empty() && missing_keys != ls.missing_notified, missing_keys.len());
        ls.missing_notified = missing_keys;
        ls.current = Some(layout.clone());
        let placements = ls.placements.clone();
        // The router needs a monitor of this PC (it expects one); without it keep the old layout.
        // Queued while still locked, so two layout changes reach the router in the order they were made.
        if self.has_host_monitor(&layout) {
            self.invoke(move || {
                with_state(|s| {
                    let r = s.router.on_layout_changed(layout);
                    s.execute(&r);
                })
            });
        }
        drop(ls); // callbacks may call back in (layout(), apply_layout()) or be slow (config save)
        if warn {
            (self.notify)(&format!("모니터 {gone}대가 보이지 않아요. 다시 켜지면 원래 자리로 돌아와요."));
        }
        fire(&self.on_placements_changed, placements);
    }

    fn on_received(self: &Arc<Self>, idx: usize, conn: &Arc<PeerConnection>, m: Message) {
        match m {
            Message::MonitorList(list) => {
                if let Some(first) = list.first() {
                    if self.name_link(idx, conn, &first.pc_id) == Named::Refused {
                        return;
                    }
                }
                let Some(pc) = self.link_pc_id(conn) else { return };
                {
                    let mut ls = lock(&self.layout);
                    ls.away.remove(&pc);
                    ls.remote.insert(pc, list);
                }
                self.apply_layout(None);
            }
            Message::PeerName { pc_id } => self.on_peer_name(idx, conn, &pc_id),
            Message::HotkeyRequest(r) => self.invoke(move || with_state(|s| s.on_hotkey_request(r.quick))),
            Message::SwitchRequest { pc_id } => self.invoke(move || with_state(|s| s.on_switch_request(pc_id))),
            Message::Hello { build } => {
                self.on_hello(idx, conn, &build);
                fire(&self.on_peer_build, (conn.clone(), build));
            }
            // Replies go back by pc_id; a link not named yet has none ("", so nothing can be sent back to it).
            m => fire(&self.on_message, (self.link_pc_id(conn).unwrap_or_default(), m)),
        }
    }
}

enum ConnectFail {
    /// Refused, unreachable, timed out or stopped: retry without telling the user.
    Quiet,
    Auth(AuthError),
}

fn connect(sh: &Shared, idx: usize, host: &str, port: u16) -> Result<SecureChannel, ConnectFail> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut tcp = None;
    for a in (host, port).to_socket_addrs().map_err(|_| ConnectFail::Quiet)? {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Ok(s) = TcpStream::connect_timeout(&a, left) {
            tcp = Some(s);
            break;
        }
    }
    let tcp = tcp.ok_or(ConnectFail::Quiet)?;
    let _ = tcp.set_nodelay(true);
    mb_win::net::set_send_buffer(&tcp, 64 * 1024);
    let guard = tcp.try_clone().map_err(|_| ConnectFail::Quiet)?;
    if let Ok(g) = guard.try_clone() {
        lock(&sh.handshaking).insert(idx, g); // so stop() can cut the handshake short
    }
    if sh.stopped.load(SeqCst) {
        return Err(ConnectFail::Quiet);
    }
    let (done, wait) = mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        let timed_out = matches!(wait.recv_timeout(AUTH_TIMEOUT), Err(RecvTimeoutError::Timeout));
        if timed_out {
            let _ = guard.shutdown(Shutdown::Both);
        }
        timed_out
    });
    let r = SecureChannel::connect(tcp, &sh.cfg.password, sh.cfg.enhanced_security);
    drop(done);
    lock(&sh.handshaking).remove(&idx);
    if timer.join().unwrap_or(true) {
        return Err(ConnectFail::Quiet); // our timeout cut it: not a password problem
    }
    r.map_err(ConnectFail::Auth)
}

fn connect_loop(sh: Arc<Shared>, idx: usize, peer: Peer, stop: mpsc::Receiver<()>) {
    let Ok(default_port) = u16::try_from(sh.cfg.port) else { return };
    let (host, port) = peer.endpoint(default_port);
    let (mut auth_warned, mut mode_warned) = (false, false);
    while !sh.stopped.load(SeqCst) {
        match connect(&sh, idx, &host, port) {
            Ok(ch) => {
                auth_warned = false;
                mode_warned = false;
                run_connection(&sh, idx, ch, &format!("{host}:{port}"));
            }
            Err(_) if sh.stopped.load(SeqCst) => return,
            Err(ConnectFail::Auth(e @ AuthError::ModeMismatch { peer_enhanced })) => {
                log::info(&e.to_string());
                sh.set_pc_status(idx, PcStatus::ModeMismatch);
                if !mode_warned {
                    let who = sh.pc_word(idx);
                    (sh.notify)(&if peer_enhanced {
                        format!("{who}에서 향상된 보안 모드를 켰어요. 이 PC 설정에서도 켜 주세요.")
                    } else {
                        format!("{who}에서도 향상된 보안 모드를 켜 주세요. 두 PC 모두 켜야 연결돼요.")
                    });
                }
                mode_warned = true;
            }
            Err(ConnectFail::Auth(e @ (AuthError::WrongPassword | AuthError::Dropped))) => {
                log::info(&e.to_string());
                sh.set_pc_status(idx, PcStatus::WrongPassword);
                if !auth_warned {
                    (sh.notify)(&match sh.pc_name(idx) {
                        Some(n) => format!("{n}: 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요."),
                        None => "서브컴퓨터와 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요.".into(),
                    });
                }
                auth_warned = true;
            }
            Err(_) => sh.set_pc_status(idx, PcStatus::NoAnswer),
        }
        let wait = if sh.pc_status(idx) == Some(PcStatus::DuplicateName) { DUP_RETRY } else { RETRY };
        if !matches!(stop.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            return;
        }
    }
}

fn run_connection(sh: &Arc<Shared>, idx: usize, ch: SecureChannel, address: &str) {
    let conn = PeerConnection::new(ch, PING, LINK_TIMEOUT);
    sh.add_link(idx, conn.clone());
    if sh.stopped.load(SeqCst) {
        conn.close(); // checked after adding: stop() closes the links it finds, this catches the rest
    }
    let keys = HotkeyConfig { lock: sh.cfg.lock_hotkey.clone(), quick: sh.cfg.quick_switch_hotkey.clone() };
    if let Err(e) = conn.send(Message::HotkeyConfig(keys)) {
        log::error(&e.to_string());
    }
    let _ = conn.send(Message::Hello { build: BUILD.into() });
    // The hook thread hears of the link once its pc_id is known (`name_link`): only then can input go there,
    // and only then is the PC "연결됨" in the settings window.
    sh.set_pc_status_unless_duplicate(idx, PcStatus::NoAnswer);
    log::info(&format!("connected to {address}"));
    conn.run(|m| sh.on_received(idx, &conn, m)); // the tray hears of the link once it is named (`name_link`)

    if let Some(pc) = sh.remove_link(&conn) {
        // Its monitors leave the layout; their placements stay, like monitors that went to sleep.
        {
            let mut ls = lock(&sh.layout);
            if let Some(gone) = ls.remote.remove(&pc) {
                ls.away.insert(pc, gone);
            }
        }
        sh.invoke(move || with_state(|s| s.on_link_gone(idx)));
        if !sh.stopped.load(SeqCst) {
            sh.apply_layout(None);
            sh.send_pc_list(); // the others stop offering that PC (files, "PC로 이동")
        }
        sh.status(sh.host_status());
    }
    sh.set_pc_status_unless_duplicate(idx, PcStatus::NoAnswer);
    log::info(&format!("disconnected from {address}"));
}

// ---- hook thread ----

struct HookState {
    sh: Arc<Shared>,
    hooks: Arc<dyn HookSource>,
    router: InputRouter,
    lock: Option<(Hotkey, HotkeyMatcher)>,
    quick: Option<(Hotkey, HotkeyMatcher)>,
    /// The speed mode key (`SpeedHotkey`): only the app acts on it.
    speed: Option<(Hotkey, HotkeyMatcher)>,
    /// (PC index, its key) for each PC with a key of its own.
    pc_keys: Vec<(usize, Hotkey, HotkeyMatcher)>,
    /// (PC index, pc_id, link) of every named link, in table order: this thread's own copy, so input never waits on a lock.
    links: Vec<(usize, String, Arc<PeerConnection>)>,
    /// Off while no PC is connected: then every key and move goes straight to other apps.
    routing: bool,
    remote_lock_shown: bool,
    /// A hotkey box in the settings window is waiting for a key.
    keys_suspended: bool,
    /// Left a game-PC lock with quick switch; lock again once back here. Arriving on another receiver forgets it.
    relock_on_return: bool,
    /// What the Stream Deck and the receiving PCs were last told.
    last_state: Option<BridgeState>,
    last_active: String,
}

thread_local! {
    static HOOK: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

/// Runs `f` on the hook-thread state; does nothing (default result) before start, after stop or when re-entered.
fn with_state<R: Default>(f: impl FnOnce(&mut HookState) -> R) -> R {
    HOOK.with(|h| match h.try_borrow_mut() {
        Ok(mut st) => st.as_mut().map(f).unwrap_or_default(),
        Err(_) => R::default(),
    })
}

pub(crate) fn hook_key(e: KeyEvent) -> bool {
    with_state(|s| s.handle_key(e))
}

pub(crate) fn hook_mouse(e: MouseEvent) -> bool {
    with_state(|s| s.handle_mouse(e))
}

fn hook_hotkey(id: i32) {
    with_state(|s| s.on_locked_hotkey(id));
}

/// The watchdog put the hooks back: input was missed, so bring the cursor home.
fn hook_reinstalled() {
    with_state(|s| {
        let r = s.router.on_session_interrupted();
        s.execute(&r);
    });
}

fn reset(k: &mut Option<(Hotkey, HotkeyMatcher)>) {
    if let Some((_, m)) = k {
        m.reset();
    }
}

impl HookState {
    fn reset_keys(&mut self) {
        reset(&mut self.lock);
        reset(&mut self.quick);
        reset(&mut self.speed);
        for (_, _, m) in &mut self.pc_keys {
            m.reset();
        }
    }

    /// A link got its pc_id: input can go there.
    fn on_link(&mut self, idx: usize, pc_id: String, conn: Arc<PeerConnection>) {
        if self.links.is_empty() {
            // Nothing was tracked while disconnected; start from the real cursor and clean hotkey state.
            self.reset_keys();
            let (x, y) = self.sh.desktop.cursor_pos();
            self.router.resync(x, y);
            self.routing = true;
        }
        self.links.retain(|l| l.0 != idx);
        self.links.push((idx, pc_id, conn));
        self.links.sort_by_key(|l| l.0);
        self.last_state = None; // the new PC has not been told anything yet
        self.publish_state();
    }

    /// That PC's link dropped: its monitors leave the router, the cursor comes home if it was there.
    fn on_link_gone(&mut self, idx: usize) {
        let Some(i) = self.links.iter().position(|l| l.0 == idx) else { return };
        let (_, pc, _) = self.links.remove(i);
        self.routing = !self.links.is_empty();
        self.last_state = None; // the PC list changed
        let r = self.router.on_disconnected(&pc);
        self.execute(&r);
    }

    fn pc_of(&self, idx: usize) -> Option<String> {
        self.links.iter().find(|l| l.0 == idx).map(|l| l.1.clone())
    }

    /// The order quick switch goes round: the game PC, then the PC table.
    fn order(&self) -> Vec<String> {
        std::iter::once(self.sh.pc_id.clone()).chain(self.links.iter().map(|l| l.1.clone())).collect()
    }

    fn handle_key(&mut self, e: KeyEvent) -> bool {
        if !self.routing {
            return false;
        }
        let vk = e.vk as i32;
        // While a hotkey box is capturing, our own hotkeys must reach it instead of firing.
        let hit = |k: &mut Option<(Hotkey, HotkeyMatcher)>, suspended: bool| !suspended && k.as_mut().is_some_and(|(_, m)| m.on_key(vk, e.down));
        let lock_hit = hit(&mut self.lock, self.keys_suspended);
        let quick_hit = hit(&mut self.quick, self.keys_suspended);
        let speed_hit = hit(&mut self.speed, self.keys_suspended);
        let mut pc_hit = None;
        if !self.keys_suspended {
            for (i, _, m) in &mut self.pc_keys {
                if m.on_key(vk, e.down) && pc_hit.is_none() {
                    pc_hit = Some(*i);
                }
            }
        }
        if lock_hit {
            self.press_lock();
            return true;
        }
        if quick_hit {
            self.press_quick();
            return true;
        }
        if speed_hit {
            // The app sends the change over the network: after this hook callback returns.
            let sh = self.sh.clone();
            self.hooks.invoke(Box::new(move || fire(&sh.on_speed_key, ())));
            return true;
        }
        if let Some(i) = pc_hit {
            if let Some(pc) = self.pc_of(i) {
                self.press_switch(Some(&pc));
            }
            return true;
        }
        let r = self.router.on_key(e.scan, e.extended, e.down, e.vk as u16);
        self.execute(&r)
    }

    fn handle_mouse(&mut self, e: MouseEvent) -> bool {
        if !self.routing {
            return false;
        }
        let r = match e {
            MouseEvent::Move { x, y } if !self.router.is_remote() => self.router.on_mouse_move(x, y),
            MouseEvent::Move { x, y } => {
                // Measure from where the hidden cursor really is: a game may have moved it with SetCursorPos.
                let cur = self.sh.desktop.cursor_pos();
                let park = self.router.park_point();
                if cur != park {
                    self.sh.desktop.set_cursor_pos(park.0, park.1);
                }
                self.router.on_mouse_move(park.0 + (x - cur.0), park.1 + (y - cur.1))
            }
            MouseEvent::Button { button, down } => self.router.on_button(button, down),
            MouseEvent::Wheel { horizontal, delta } => self.router.on_wheel(horizontal, delta),
        };
        self.execute(&r)
    }

    fn send_to(&self, pc_id: &str, m: Message) {
        if let Some((_, _, c)) = self.links.iter().find(|l| l.1 == pc_id) {
            let _ = c.send(m); // closed links fail quietly; the connect loop notices
        }
    }

    fn execute(&mut self, r: &RouterResult) -> bool {
        for (pc, m) in &r.out {
            self.send_to(pc, m.clone());
        }
        let d = &self.sh.desktop;
        for a in &r.local {
            match *a {
                LocalAction::ReleaseLocalKeys { ref keys, ref buttons } => {
                    for &(scan, ext) in keys {
                        d.release_key(scan, ext);
                    }
                    for &b in buttons {
                        d.release_button(b);
                    }
                }
                // Swapping system cursors is slow (it can read cursor files); run it after the hook callback returns.
                LocalAction::ParkAndHide { os_x, os_y } => {
                    d.set_cursor_pos(os_x, os_y);
                    let d = d.clone();
                    self.hooks.invoke(Box::new(move || d.hide_cursor()));
                }
                LocalAction::UnparkAndShow { os_x, os_y } => {
                    d.set_cursor_pos(os_x, os_y);
                    let d = d.clone();
                    self.hooks.invoke(Box::new(move || d.restore_cursor()));
                }
                LocalAction::Warp { os_x, os_y } => d.set_cursor_pos(os_x, os_y),
            }
        }
        // The stream-PC lock also ends whenever the cursor is sent home (disconnect, lock screen, layout change).
        if self.router.remote_locked() != self.remote_lock_shown {
            self.remote_lock_shown = self.router.remote_locked();
            self.sh.status(if self.remote_lock_shown {
                HostStatus::Locked
            } else if self.links.is_empty() {
                HostStatus::Disconnected
            } else {
                HostStatus::Connected
            });
        }
        // Relocking is for coming back from the PC it was locked on, not from a third one.
        let active = self.router.active_pc_id();
        if active != self.last_active && self.router.is_remote() && self.last_active != self.sh.pc_id {
            self.relock_on_return = false;
        }
        // Back on the game PC by any path (quick switch, pushing an edge, disconnect): lock again for the game.
        if self.relock_on_return && !self.router.is_remote() && !self.sh.locked() {
            self.relock_on_return = false;
            self.lock_now();
        }
        self.publish_state();
        r.block
    }

    /// Tells the Stream Deck and every receiving PC when the lock or the active PC changed.
    fn publish_state(&mut self) {
        let (connected, locked, remote) = (!self.links.is_empty(), self.sh.locked() || self.router.remote_locked(), self.router.is_remote());
        let active = self.router.active_pc_id();
        // Runs on the hook thread for every input event: no lock or allocation unless something changed.
        // A change of the PC list alone is made visible by `on_link` and `on_link_gone` clearing `last_state`.
        if self.last_active == active && self.last_state.as_ref().is_some_and(|s| (s.connected, s.locked, s.remote) == (connected, locked, remote)) {
            return;
        }
        let pcs = {
            let slots = lock(&self.sh.slots);
            let linked = self.links.iter().filter_map(|(i, pc, _)| Some((pc.clone(), slots.get(*i)?.peer.name.clone())));
            std::iter::once((self.sh.pc_id.clone(), self.sh.cfg.own_name())).chain(linked).collect()
        };
        let s = BridgeState { connected, locked, remote, pcs, active_pc_id: active.to_string(), fast: false }; // the pipe adds the mode
        self.last_state = Some(s.clone());
        self.last_active = active.to_string();
        let locked = s.locked;
        fire(&self.sh.on_bridge_state, s);
        for (_, pc, c) in &self.links {
            // `remote` is "the cursor is on you", as with two PCs.
            let _ = c.send(Message::PeerState { locked, remote: *pc == self.last_active });
            let _ = c.send(Message::ActivePc { pc_id: self.last_active.clone() });
        }
    }

    /// Game PC: unhook entirely (games). Stream PC: keep routing but stop at its monitor edges.
    fn press_lock(&mut self) {
        if !self.router.is_remote() {
            self.lock_now();
            return;
        }
        // Unlocking on the stream PC ends the whole lock: coming back no longer relocks the game PC.
        if !self.router.toggle_remote_lock() {
            self.relock_on_return = false;
        }
        self.execute(&RouterResult { block: true, out: vec![], local: vec![] });
    }

    fn press_quick(&mut self) {
        self.press_switch(None);
    }

    /// Quick switch (`None`: the next PC) or a jump to one PC.
    fn press_switch(&mut self, target: Option<&str>) {
        // The lock follows the cursor: leaving a stream-PC lock arrives locked on the game PC.
        if self.router.remote_locked() {
            self.relock_on_return = true;
        }
        let r = self.switch(target);
        self.jump(&r);
    }

    fn switch(&mut self, target: Option<&str>) -> RouterResult {
        match target {
            None => {
                let order = self.order();
                self.router.cycle(&order)
            }
            Some(pc) => self.router.switch_to(pc),
        }
    }

    /// A receiving PC asked to switch (its PC key or Stream Deck): empty is quick switch.
    fn on_switch_request(&mut self, pc_id: String) {
        if !self.routing || self.keys_suspended {
            return;
        }
        let target = (!pc_id.is_empty()).then_some(pc_id);
        if self.sh.locked() {
            self.leave_lock(None, target);
        } else {
            self.press_switch(target.as_deref());
        }
    }

    /// The stream PC saw our lock or quick-switch key (its Stream Deck or keyboard): act as if pressed here.
    fn on_hotkey_request(&mut self, quick: bool) {
        if !self.routing || self.keys_suspended {
            return;
        }
        if self.sh.locked() {
            self.on_locked_hotkey(if quick { QUICK_HOTKEY_ID } else { LOCK_HOTKEY_ID });
        } else if quick {
            self.press_quick();
        } else {
            self.press_lock();
        }
    }

    /// Runs a switch and shows where the cursor landed: a ripple there, on whichever PC.
    fn jump(&mut self, r: &RouterResult) {
        let from = self.last_active.clone();
        self.execute(r);
        let to = self.router.active_pc_id().to_string();
        if to == from {
            return;
        }
        if self.router.is_remote() {
            self.send_to(&to, Message::Highlight); // after CursorEnter, so the PC ripples where the cursor landed
        }
        for a in &r.local {
            if let LocalAction::UnparkAndShow { os_x, os_y } = *a {
                fire(&self.sh.on_ripple, (os_x, os_y));
            }
        }
    }

    fn lock_now(&mut self) {
        let Some((lock_key, _)) = self.lock else { return };
        self.hooks.unhook();
        if !self.hooks.register_hotkey(LOCK_HOTKEY_ID, &lock_key) {
            self.hooks.hook_up();
            (self.sh.notify)("가두기 키를 등록하지 못했어요. 다른 프로그램이 같은 키를 쓰고 있을 수 있어요.");
            return;
        }
        // The hooks are off while locked (games), so quick switch needs its own system hotkey too.
        if let Some((quick_key, _)) = self.quick {
            if !self.hooks.register_hotkey(QUICK_HOTKEY_ID, &quick_key) {
                (self.sh.notify)("가둔 동안 빠른 전환 키를 쓸 수 없어요. 다른 프로그램이 같은 키를 쓰고 있을 수 있어요.");
            }
        }
        for (i, k, _) in &self.pc_keys {
            if !self.hooks.register_hotkey(PC_HOTKEY_BASE + *i as i32, k) {
                log::error(&format!("could not register the key {k} of PC {i} for the lock"));
            }
        }
        self.register_speed_key();
        self.sh.locked.store(true, SeqCst);
        self.sh.status(HostStatus::Locked);
        self.publish_state();
    }

    /// While locked the speed key is a system hotkey too; no notice on failure (the main PC's screen is broadcast).
    fn register_speed_key(&self) {
        if let Some((k, _)) = self.speed {
            if !self.hooks.register_hotkey(SPEED_HOTKEY_ID, &k) {
                log::error(&format!("could not register the speed key {k} for the lock"));
            }
        }
    }

    /// The speed key changed (`set_speed_key`); while locked, its system hotkey follows.
    fn set_speed(&mut self, k: Option<(Hotkey, HotkeyMatcher)>) {
        self.speed = k;
        if self.sh.locked() {
            self.hooks.unregister_hotkey(SPEED_HOTKEY_ID);
            self.register_speed_key();
        }
    }

    /// A system hotkey fired while the game PC is locked.
    fn on_locked_hotkey(&mut self, id: i32) {
        if !self.sh.locked() {
            return;
        }
        if id == SPEED_HOTKEY_ID {
            fire(&self.sh.on_speed_key, ()); // already outside the hook callback; stays locked
            return;
        }
        if id == QUICK_HOTKEY_ID {
            let key = self.quick.as_ref().map(|(k, _)| *k);
            self.leave_lock(key, None);
            return;
        }
        if let Some(&(i, key, _)) = self.pc_keys.iter().find(|(i, _, _)| PC_HOTKEY_BASE + *i as i32 == id) {
            if let Some(pc) = self.pc_of(i) {
                self.leave_lock(Some(key), Some(pc));
            }
            return; // that PC is not connected; stay locked
        }
        self.relock_on_return = false; // unlocked on purpose
        self.unlock();
    }

    /// Quick switch (`target` `None`) or a PC jump while the game PC is locked; `key` is the hotkey that did it.
    fn leave_lock(&mut self, key: Option<Hotkey>, target: Option<String>) {
        // Nowhere to go (no PC, the game PC itself, a PC that is away or unknown): stay locked, so the game keeps the mouse.
        let reachable = self.router.pc_ids();
        let active = self.router.active_pc_id();
        let goes = match &target {
            Some(pc) => pc != active && reachable.contains(pc),
            None => self.order().iter().any(|pc| pc != active && reachable.contains(pc)),
        };
        if self.links.is_empty() || !goes {
            return;
        }
        self.unlock();
        // Ctrl/Alt went down while the hooks were off, so the router never saw them. Tell it, so entering the
        // receiving PC releases them here; otherwise the game keeps them pressed.
        if let Some(key) = key {
            for vk in key.physical_keys() {
                if let Some(sc) = self.sh.desktop.held_scan(vk) {
                    self.router.on_key((sc & 0xFF) as u16, sc & 0xFF00 != 0, true, vk as u16);
                }
            }
        }
        let r = self.switch(target.as_deref());
        self.jump(&r);
        self.relock_on_return = self.router.is_remote();
        // Stay locked on that PC too: only a switch key brings the cursor back, not an edge.
        if self.router.is_remote() {
            self.router.toggle_remote_lock();
            self.execute(&RouterResult { block: true, out: vec![], local: vec![] });
        }
    }

    fn unlock(&mut self) {
        self.hooks.unregister_hotkey(LOCK_HOTKEY_ID);
        self.hooks.unregister_hotkey(QUICK_HOTKEY_ID);
        self.hooks.unregister_hotkey(SPEED_HOTKEY_ID);
        for (i, _, _) in &self.pc_keys {
            self.hooks.unregister_hotkey(PC_HOTKEY_BASE + *i as i32);
        }
        self.reset_keys();
        // The router saw no moves while locked; start from where the cursor is now.
        let (x, y) = self.sh.desktop.cursor_pos();
        self.router.resync(x, y);
        self.hooks.hook_up();
        self.sh.locked.store(false, SeqCst);
        self.sh.status(if self.links.is_empty() { HostStatus::Disconnected } else { HostStatus::Connected });
        self.publish_state();
    }
}

// ---- service ----

pub struct HostService {
    sh: Arc<Shared>,
    factory: Mutex<Option<HookFactory>>,
}

impl HostService {
    /// The real thing: hooks the keyboard and mouse on `start`. Never call from a test.
    pub fn new(cfg: Arc<AppConfig>, notify: Box<dyn Fn(&str) + Send + Sync>) -> HostService {
        let desktop = Arc::new(RealDesktop { win: RealWin32Input, local: SendInputSink::real() });
        Self::with(cfg, notify, desktop, Box::new(real_hooks))
    }

    pub fn with(cfg: Arc<AppConfig>, notify: Box<dyn Fn(&str) + Send + Sync>, desktop: Arc<dyn Desktop>, hooks: HookFactory) -> HostService {
        let (placements, edge_assist) = (cfg.placements.clone(), cfg.edge_assist);
        let port = u16::try_from(cfg.port).unwrap_or_default();
        let slots = links::dedup(Peers::from_config(&cfg).0, port)
            .into_iter()
            .map(|peer| PcSlot { peer, status: PcStatus::NoAnswer, pc_id: None, old_notified: false })
            .collect();
        let sh = Shared {
            cfg,
            notify,
            desktop,
            pc_id: mb_win::monitors::computer_name(),
            hooks: Mutex::new(None),
            links: Mutex::new(Vec::new()),
            slots: Mutex::new(slots),
            handshaking: Mutex::new(HashMap::new()),
            layout: Mutex::new(LayoutState { current: None, placements, edge_assist, remote: BTreeMap::new(), away: BTreeMap::new(), missing_notified: HashSet::new() }),
            locked: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            stop_loops: Mutex::new(Vec::new()),
            on_status: OnceLock::new(),
            on_bridge_state: OnceLock::new(),
            on_peer_build: OnceLock::new(),
            on_message: OnceLock::new(),
            on_pc_list: OnceLock::new(),
            on_ripple: OnceLock::new(),
            on_placements_changed: OnceLock::new(),
            on_speed_key: OnceLock::new(),
        };
        HostService { sh: Arc::new(sh), factory: Mutex::new(Some(hooks)) }
    }

    // Callbacks: set each once, before `start`. Most run on the hook thread or a network thread: keep them short.
    pub fn on_status(&self, cb: impl Fn(HostStatus) + Send + Sync + 'static) {
        let _ = self.sh.on_status.set(Box::new(cb));
    }
    /// Lock or active PC changed, for the Stream Deck buttons.
    pub fn on_bridge_state(&self, cb: impl Fn(BridgeState) + Send + Sync + 'static) {
        let _ = self.sh.on_bridge_state.set(Box::new(cb));
    }
    /// A receiving PC's build (`Hello`), with the link it came on.
    pub fn on_peer_build(&self, cb: impl Fn((Arc<PeerConnection>, String)) + Send + Sync + 'static) {
        let _ = self.sh.on_peer_build.set(Box::new(cb));
    }
    /// Every other message from a receiving PC (clipboard, files, ...), with that PC's pc_id.
    pub fn on_message(&self, cb: impl Fn((String, Message)) + Send + Sync + 'static) {
        let _ = self.sh.on_message.set(Box::new(cb));
    }
    /// The PC list changed (what new-build receivers are told).
    pub fn on_pc_list(&self, cb: impl Fn(Vec<PcEntry>) + Send + Sync + 'static) {
        let _ = self.sh.on_pc_list.set(Box::new(cb));
    }
    /// Show a ripple at this host OS point (quick switch back here).
    pub fn on_ripple(&self, cb: impl Fn((i32, i32)) + Send + Sync + 'static) {
        let _ = self.sh.on_ripple.set(Box::new(cb));
    }
    /// Placements changed (monitors came or went, or `apply_layout`): the tray merges them into its config and saves.
    pub fn on_placements_changed(&self, cb: impl Fn(Vec<Placement>) + Send + Sync + 'static) {
        let _ = self.sh.on_placements_changed.set(Box::new(cb));
    }

    /// The speed mode key was pressed here (runs on the hook thread after the key: keep it short).
    pub fn on_speed_key(&self, cb: impl Fn(()) + Send + Sync + 'static) {
        let _ = self.sh.on_speed_key.set(Box::new(cb));
    }

    /// Installs the hooks and starts one connect loop per peer. Only the first call does anything.
    pub fn start(&self, locked: bool) {
        let Some(factory) = lock(&self.factory).take() else { return };
        let hooks = factory();
        *lock(&self.sh.hooks) = Some(hooks.clone());
        let layout = {
            let mut ls = lock(&self.sh.layout);
            let l = self.sh.build_layout(&ls);
            ls.current = Some(l.clone());
            l
        };
        let (x, y) = self.sh.desktop.cursor_pos();
        let peers: Vec<Peer> = lock(&self.sh.slots).iter().map(|s| s.peer.clone()).collect();
        let pc_keys = peers.iter().enumerate().filter_map(|(i, p)| Hotkey::parse(&p.hotkey).map(|k| (i, k, HotkeyMatcher::new(k)))).collect();
        let (sh, h) = (self.sh.clone(), hooks.clone());
        hooks.invoke(Box::new(move || {
            if !sh.has_host_monitor(&layout) {
                log::error("no monitors found on this PC; input stays here");
                return;
            }
            let key = |s: &str| Hotkey::parse(s).map(|k| (k, HotkeyMatcher::new(k)));
            let st = HookState {
                lock: key(&sh.cfg.lock_hotkey),
                quick: key(&sh.cfg.quick_switch_hotkey),
                speed: key(&sh.cfg.speed_hotkey),
                pc_keys,
                router: InputRouter::new(layout, &sh.pc_id, vp(x, y)),
                last_active: sh.pc_id.clone(),
                sh,
                hooks: h,
                links: Vec::new(),
                routing: false,
                remote_lock_shown: false,
                keys_suspended: false,
                relock_on_return: false,
                last_state: None,
            };
            HOOK.with(|c| {
                if let Ok(mut c) = c.try_borrow_mut() {
                    *c = Some(st);
                }
            });
        }));
        for (idx, peer) in peers.into_iter().enumerate() {
            let (tx, rx) = mpsc::channel();
            lock(&self.sh.stop_loops).push(tx);
            let sh = self.sh.clone();
            if let Err(e) = thread::Builder::new().name("MonitorBridge connect".into()).spawn(move || connect_loop(sh, idx, peer, rx)) {
                log::error(&format!("connect thread: {e}"));
            }
        }
        self.sh.status(HostStatus::Disconnected);
        if locked {
            // After the Disconnected status, so the tray ends up showing the lock.
            hooks.invoke(Box::new(|| with_state(|s| s.lock_now())));
        }
    }

    /// Ends the links and the loops, sends the cursor home and removes the hooks. Safe to call twice.
    pub fn stop(&self) {
        if self.sh.stopped.swap(true, SeqCst) {
            return;
        }
        lock(&self.sh.stop_loops).clear();
        for (_, s) in lock(&self.sh.handshaking).drain() {
            let _ = s.shutdown(Shutdown::Both);
        }
        let conns: Vec<_> = lock(&self.sh.links).iter().map(|l| l.conn.clone()).collect();
        for c in conns {
            c.close();
        }
        let hooks = lock(&self.sh.hooks).take();
        if let Some(h) = hooks {
            // Take the state down on the hook thread and wait, so the hooks are dropped here, not on their own thread.
            let (tx, rx) = mpsc::channel();
            h.invoke(Box::new(move || {
                let st = HOOK.with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.take()));
                if let Some(mut s) = st {
                    let r = disconnect_all(&mut s.router);
                    s.execute(&r);
                }
                let _ = tx.send(());
            }));
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
        self.sh.desktop.restore_cursor();
    }

    /// The current arrangement, receiving PCs' monitors included (C# `Layout`); `None` before `start`.
    /// Takes only the layout lock, which hook callbacks never take.
    pub fn layout(&self) -> Option<VirtualLayout> {
        lock(&self.sh.layout).current.clone()
    }

    /// Every live link, with the receiving PC's pc_id once known (`None`: not accepted yet), in the order they connected.
    #[cfg(test)]
    pub fn connections(&self) -> Vec<(Option<String>, Arc<PeerConnection>)> {
        lock(&self.sh.links).iter().map(|l| (l.pc_id.clone(), l.conn.clone())).collect()
    }

    /// Accepted links (named): pc_id, link, and whether that PC knows the several-PC messages.
    pub fn named_links(&self) -> Vec<(String, Arc<PeerConnection>, bool)> {
        lock(&self.sh.links).iter().filter_map(|l| Some((l.pc_id.clone()?, l.conn.clone(), l.new_build))).collect()
    }


    /// Each PC of the table (one per endpoint): its address, how it is doing, and its pc_id once seen this run
    /// (kept while it is away), for the settings window and the tray.
    pub fn pc_statuses(&self) -> Vec<(String, PcStatus, Option<String>)> {
        lock(&self.sh.slots).iter().map(|s| (s.peer.address.clone(), s.status, s.pc_id.clone())).collect()
    }

    /// Monitors of PCs that left this run, at their kept spot (not in `layout`).
    pub fn away_monitors(&self) -> Vec<PlacedMonitor> {
        let ls = lock(&self.sh.layout);
        let spot = |m: &MonitorInfo| ls.placements.iter().find(|p| p.key == m.key()).map(|p| PlacedMonitor { info: m.clone(), x: p.x, y: p.y });
        ls.away.values().flatten().filter_map(spot).collect()
    }

    /// Takes effect with the next `apply_layout`.
    pub fn set_edge_assist(&self, on: bool) {
        lock(&self.sh.layout).edge_assist = on;
    }

    /// Rebuilds the layout (new placements from the settings window, or `None` to just re-read monitors).
    pub fn apply_layout(&self, placements: Option<Vec<Placement>>) {
        self.sh.apply_layout(placements);
    }

    /// Call on WM_DISPLAYCHANGE (C# `SystemEvents.DisplaySettingsChanged`).
    pub fn on_display_changed(&self) {
        self.sh.apply_layout(None);
    }

    /// Call on WM_WTSSESSION_CHANGE (C# `SystemEvents.SessionSwitch`): key-ups typed on the lock screen never
    /// reach the hooks; start clean on both PCs.
    pub fn on_session_switch(&self) {
        self.sh.invoke(|| {
            with_state(|s| {
                s.reset_keys();
                let r = s.router.on_session_interrupted();
                s.execute(&r);
            })
        });
    }

    /// On while the settings window waits for a new hotkey, so pressing the current one does not fire it.
    pub fn suspend_hotkeys(&self, on: bool) {
        self.sh.invoke(move || {
            with_state(|s| {
                s.keys_suspended = on;
                s.reset_keys(); // key-ups during the capture were not tracked
            })
        });
    }

    /// The speed key changed in a save that keeps the links (`""`: none).
    pub fn set_speed_key(&self, key: &str) {
        let k = Hotkey::parse(key).map(|k| (k, HotkeyMatcher::new(k)));
        self.sh.invoke(move || with_state(|s| s.set_speed(k)));
    }

    /// A Stream Deck button on this PC: same as the stream PC relaying our hotkey.
    pub fn press_from_stream_deck(&self, quick: bool) {
        self.sh.invoke(move || with_state(|s| s.on_hotkey_request(quick)));
    }

    /// A Stream Deck "PC로 이동" button on this PC: same as a receiving PC asking to switch there.
    pub fn switch_from_stream_deck(&self, pc_id: String) {
        self.sh.invoke(move || with_state(|s| s.on_switch_request(pc_id)));
    }
}

impl Drop for HostService {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Stopping: every receiving PC's monitors leave the router, and the cursor comes home if it was away.
fn disconnect_all(router: &mut InputRouter) -> RouterResult {
    let mut r = RouterResult { block: false, out: vec![], local: vec![] };
    for pc in router.pc_ids().into_iter().skip(1) {
        let x = router.on_disconnected(&pc);
        r.block |= x.block;
        r.out.extend(x.out);
        r.local.extend(x.local);
    }
    r
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mb_core::config::PcConfig;
    use mb_core::protocol::messages::PcEntry;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Mutex, OnceLock};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    type Job = Box<dyn FnOnce() + Send>;

    /// Runs jobs on its own thread like the real hook thread; events are fed by the test.
    struct FakeHooks {
        tx: Mutex<Sender<Job>>,
        /// Ids of the system hotkeys registered now.
        registered: Mutex<Vec<i32>>,
    }

    impl FakeHooks {
        fn new() -> Arc<FakeHooks> {
            let (tx, rx) = mpsc::channel::<Job>();
            thread::spawn(move || {
                for job in rx {
                    job();
                }
            });
            Arc::new(FakeHooks { tx: Mutex::new(tx), registered: Mutex::new(Vec::new()) })
        }
        /// Runs `f` on the fake hook thread after everything queued so far.
        fn run<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> T {
            let (tx, rx) = mpsc::channel();
            self.invoke(Box::new(move || {
                let _ = tx.send(f());
            }));
            rx.recv_timeout(Duration::from_secs(10)).expect("fake hook thread answered")
        }
        fn key(&self, vk: u32, scan: u16, down: bool) -> bool {
            self.run(move || hook_key(KeyEvent { vk, scan, extended: false, down }))
        }
    }

    impl HookSource for FakeHooks {
        fn invoke(&self, f: Box<dyn FnOnce() + Send>) {
            let _ = self.tx.lock().unwrap().send(f);
        }
        fn hook_up(&self) {}
        fn unhook(&self) {}
        fn register_hotkey(&self, id: i32, _h: &Hotkey) -> bool {
            self.registered.lock().unwrap().push(id);
            true
        }
        fn unregister_hotkey(&self, id: i32) {
            self.registered.lock().unwrap().retain(|x| *x != id);
        }
    }

    /// One 1920x1080 monitor at 0,0; records cursor calls instead of making them.
    struct FakeDesktop {
        calls: Mutex<Vec<String>>,
    }

    impl FakeDesktop {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn push(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
    }

    impl Desktop for FakeDesktop {
        fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo> {
            vec![MonitorInfo { pc_id: pc_id.into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 }]
        }
        fn cursor_pos(&self) -> (i32, i32) {
            (100, 100)
        }
        fn set_cursor_pos(&self, x: i32, y: i32) {
            self.push(format!("set {x},{y}"));
        }
        fn hide_cursor(&self) {
            self.push("hide".into());
        }
        fn restore_cursor(&self) {
            self.push("restore".into());
        }
        fn release_key(&self, scan: u16, _extended: bool) {
            self.push(format!("release {scan:#x}"));
        }
        fn release_button(&self, b: MouseButtonKind) {
            self.push(format!("release {b:?}"));
        }
        fn held_scan(&self, _vk: i32) -> Option<u32> {
            None
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Ev {
        Status(HostStatus),
        Notify(String),
        Msg(Message),
        Build(String),
        Placements(Vec<Placement>),
    }

    struct Fx {
        host: Arc<HostService>,
        hooks: Arc<FakeHooks>,
        desktop: Arc<FakeDesktop>,
        events: Receiver<Ev>,
    }

    pub(crate) fn quiet_log() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| mb_core::log::set_path(std::env::temp_dir().join(format!("mb-app-test-{}.log", std::process::id()))));
    }

    fn pc(name: &str, port: u16, hotkey: &str) -> PcConfig {
        PcConfig { name: name.into(), address: format!("127.0.0.1:{port}"), hotkey: hotkey.into() }
    }

    fn start_host(port: u16, password: &str, enhanced: bool) -> Fx {
        // The port is in the address, so this also covers `Peer::endpoint`; `cfg.port` stays the default.
        start_host_pcs(vec![pc("서브컴퓨터", port, "")], password, enhanced)
    }

    fn start_host_pcs(pcs: Vec<PcConfig>, password: &str, enhanced: bool) -> Fx {
        quiet_log();
        let mut cfg = AppConfig::default();
        cfg.pcs = pcs;
        cfg.password = password.into();
        cfg.enhanced_security = enhanced;
        let (tx, events) = mpsc::channel::<Ev>();
        let tx = Arc::new(Mutex::new(tx));
        let send = move |tx: &Arc<Mutex<Sender<Ev>>>, e: Ev| {
            let _ = tx.lock().unwrap().send(e);
        };
        let hooks = FakeHooks::new();
        let desktop = Arc::new(FakeDesktop { calls: Mutex::new(Vec::new()) });
        let (t, h) = (tx.clone(), hooks.clone());
        let host = HostService::with(
            Arc::new(cfg),
            Box::new(move |s| send(&t, Ev::Notify(s.into()))),
            desktop.clone(),
            Box::new(move || h as Arc<dyn HookSource>),
        );
        let t = tx.clone();
        host.on_status(move |s| send(&t, Ev::Status(s)));
        let t = tx.clone();
        host.on_message(move |(_, m)| send(&t, Ev::Msg(m)));
        let t = tx.clone();
        host.on_peer_build(move |(_, b)| send(&t, Ev::Build(b)));
        let t = tx.clone();
        // Like the tray, the callback reads the layout back: it must not deadlock.
        let me: Arc<OnceLock<std::sync::Weak<HostService>>> = Arc::new(OnceLock::new());
        let m = me.clone();
        host.on_placements_changed(move |p| {
            if let Some(h) = m.get().and_then(|w| w.upgrade()) {
                assert!(h.layout().is_some());
            }
            send(&t, Ev::Placements(p));
        });
        let host = Arc::new(host);
        let _ = me.set(Arc::downgrade(&host));
        host.start(false);
        Fx { host, hooks, desktop, events }
    }

    /// Collects events until one matches; panics after `secs`.
    fn wait_for(rx: &Receiver<Ev>, secs: u64, pred: impl Fn(&Ev) -> bool) -> Vec<Ev> {
        let end = Instant::now() + Duration::from_secs(secs);
        let mut seen = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(e) => {
                    let hit = pred(&e);
                    seen.push(e);
                    if hit {
                        return seen;
                    }
                }
                Err(_) => panic!("timed out; saw {seen:?}"),
            }
        }
    }

    fn drain(rx: &Receiver<Ev>, ms: u64) -> Vec<Ev> {
        let mut seen = Vec::new();
        while let Ok(e) = rx.recv_timeout(Duration::from_millis(ms)) {
            seen.push(e);
        }
        seen
    }

    /// Builds CompatPeer once (parallel `dotnet run`s would fight over the build output).
    pub(crate) fn peer_dll() -> &'static str {
        static DLL: OnceLock<String> = OnceLock::new();
        DLL.get_or_init(|| {
            let project = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compat/CompatPeer");
            let out = Command::new("dotnet").args(["build", project, "-c", "Release"]).output().expect("dotnet must be installed to run the compat tests");
            assert!(out.status.success(), "CompatPeer build failed: {}", String::from_utf8_lossy(&out.stdout));
            format!("{project}/bin/Release/net8.0/CompatPeer.dll")
        })
    }

    /// C# `CompatPeer serve` on a fixed port, started again whenever it exits (it serves one connection),
    /// so the host can retry. Kills the child on drop.
    struct Server {
        port: u16,
        stop: Arc<AtomicBool>,
        child: Arc<Mutex<Option<Child>>>,
        lines: Arc<Mutex<Vec<String>>>,
        thread: Option<JoinHandle<()>>,
    }

    impl Server {
        fn start(password: &str, enhanced: bool) -> Server {
            let dll = peer_dll();
            let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let (stop, child, lines) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None::<Child>)), Arc::new(Mutex::new(Vec::new())));
            let (s, c, l, pw) = (stop.clone(), child.clone(), lines.clone(), password.to_string());
            let (ready_tx, ready_rx) = mpsc::channel();
            let thread = thread::spawn(move || loop {
                let out = {
                    let mut slot = c.lock().unwrap();
                    if s.load(SeqCst) {
                        return;
                    }
                    let mut cmd = Command::new("dotnet");
                    cmd.arg(dll).args(["serve", &port.to_string(), &pw]);
                    if enhanced {
                        cmd.arg("--enhanced");
                    }
                    let mut ch = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().unwrap();
                    let out = ch.stdout.take().unwrap();
                    *slot = Some(ch);
                    out
                };
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if line.starts_with("READY") {
                        let _ = ready_tx.send(());
                    }
                    l.lock().unwrap().push(line);
                }
                if let Some(mut ch) = c.lock().unwrap().take() {
                    let _ = ch.wait();
                }
            });
            ready_rx.recv_timeout(Duration::from_secs(60)).expect("serve is listening");
            Server { port, stop, child, lines, thread: Some(thread) }
        }

        /// Kills the running peer; the loop starts a fresh one on the same port.
        fn restart(&self) {
            if let Some(ch) = self.child.lock().unwrap().as_mut() {
                let _ = ch.kill();
            }
        }

        fn count(&self, prefix: &str) -> usize {
            self.lines.lock().unwrap().iter().filter(|l| l.starts_with(prefix)).count()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            {
                let mut slot = self.child.lock().unwrap();
                self.stop.store(true, SeqCst);
                if let Some(ch) = slot.as_mut() {
                    let _ = ch.kill();
                }
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// The echo peer never names itself: send it a monitor list, which comes back and names the link (a link
    /// counts as connected only then). Returns that link.
    fn name_echo(fx: &Fx) -> Arc<PeerConnection> {
        let end = Instant::now() + Duration::from_secs(30);
        let conn = loop {
            if let Some((_, c)) = fx.host.connections().into_iter().find(|(_, c)| !c.is_closed()) {
                break c;
            }
            assert!(Instant::now() < end, "no link to the echo peer");
            thread::sleep(Duration::from_millis(20));
        };
        let stream = MonitorInfo { pc_id: "STREAM-TEST".into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 };
        conn.send(Message::MonitorList(vec![stream])).unwrap();
        conn
    }

    const WRONG_PASSWORD: &str = "서브컴퓨터와 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요.";
    const PEER_ENHANCED: &str = "서브컴퓨터에서 향상된 보안 모드를 켰어요. 이 PC 설정에서도 켜 주세요.";

    #[test]
    fn connects_and_sends_hotkey_config() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "pw", false);
        name_echo(&fx);
        let mut seen = wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        assert_eq!(fx.host.connections().len(), 1);
        // CompatPeer echoes every message: the first two back are the first two we sent.
        if !seen.iter().any(|e| matches!(e, Ev::Build(_))) {
            seen.extend(wait_for(&fx.events, 10, |e| matches!(e, Ev::Build(_))));
        }
        let first: Vec<_> = seen.into_iter().filter(|e| matches!(e, Ev::Msg(_) | Ev::Build(_))).take(2).collect();
        assert_eq!(
            first,
            vec![
                Ev::Msg(Message::HotkeyConfig(mb_core::protocol::messages::HotkeyConfig { lock: "Scroll".into(), quick: "Ctrl+Alt+Oem3".into() })),
                Ev::Build(BUILD.into()),
            ]
        );
        fx.host.stop();
    }

    #[test]
    fn wrong_password_notifies_once() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "wrong", false);
        let end = Instant::now() + Duration::from_secs(30);
        while server.count("AUTH_FAIL") < 2 {
            assert!(Instant::now() < end, "host did not retry: {:?}", server.lines.lock().unwrap());
            thread::sleep(Duration::from_millis(100));
        }
        let notes: Vec<_> = drain(&fx.events, 300).into_iter().filter_map(|e| if let Ev::Notify(n) = e { Some(n) } else { None }).collect();
        assert_eq!(notes, vec![WRONG_PASSWORD.to_string()]);
        fx.host.stop();
    }

    #[test]
    fn mode_mismatch_notifies_once() {
        let server = Server::start("pw", true);
        let fx = start_host(server.port, "pw", false);
        let end = Instant::now() + Duration::from_secs(30);
        while server.count("MODE_MISMATCH") < 2 {
            assert!(Instant::now() < end, "host did not retry: {:?}", server.lines.lock().unwrap());
            thread::sleep(Duration::from_millis(100));
        }
        let notes: Vec<_> = drain(&fx.events, 300).into_iter().filter_map(|e| if let Ev::Notify(n) = e { Some(n) } else { None }).collect();
        assert_eq!(notes, vec![PEER_ENHANCED.to_string()]);
        fx.host.stop();
    }

    #[test]
    fn disconnect_returns_cursor_home() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "pw", false);
        // The echo peer sends our own monitor list back: a stream PC monitor appears right of ours.
        let conn = name_echo(&fx);
        wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        conn.send(Message::Highlight).unwrap(); // echoed after the list, so the layout is queued by then
        wait_for(&fx.events, 10, |e| *e == Ev::Msg(Message::Highlight));
        // Quick switch (Ctrl+Alt+Oem3) moves the cursor to the stream PC: parked at our centre and hidden.
        fx.hooks.key(0x11, 0x1D, true);
        fx.hooks.key(0x12, 0x38, true);
        assert!(fx.hooks.key(0xC0, 0x29, true), "quick switch key is swallowed");
        fx.hooks.run(|| ());
        let calls = fx.desktop.calls();
        assert!(calls.ends_with(&["set 960,540".to_string(), "hide".to_string()]), "{calls:?}");

        server.restart();
        wait_for(&fx.events, 15, |e| *e == Ev::Status(HostStatus::Disconnected));
        fx.hooks.run(|| ());
        fx.hooks.run(|| ());
        let calls = fx.desktop.calls();
        assert!(calls.ends_with(&["set 100,100".to_string(), "restore".to_string()]), "{calls:?}");
        fx.host.stop();
    }

    #[test]
    fn placements_go_to_the_callback_and_layout() {
        // No server: the port is closed, so the host only retries quietly.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let fx = start_host(port, "pw", false);
        let key = format!(r"{}/\\.\DISPLAY1", mb_win::monitors::computer_name());
        let moved = vec![Placement { key: key.clone(), x: 5, y: 7 }];
        let (h, m) = (fx.host.clone(), moved.clone());
        thread::spawn(move || h.apply_layout(Some(m))); // a deadlock shows up as the timeout below
        wait_for(&fx.events, 5, |e| *e == Ev::Placements(moved.clone()));
        let l = fx.host.layout().expect("layout after start");
        assert_eq!(l.monitors.iter().map(|m| (m.info.key(), m.x, m.y)).collect::<Vec<_>>(), vec![(key, 5, 7)]);
        assert!(l.edge_assist);
        fx.host.set_edge_assist(false);
        fx.host.apply_layout(None);
        assert!(!fx.host.layout().unwrap().edge_assist);
        fx.host.stop();
    }

    #[test]
    fn reconnects_after_peer_restart() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "pw", false);
        name_echo(&fx);
        wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        server.restart();
        wait_for(&fx.events, 15, |e| *e == Ev::Status(HostStatus::Disconnected));
        name_echo(&fx);
        wait_for(&fx.events, 20, |e| *e == Ev::Status(HostStatus::Connected));
        assert_eq!(fx.host.connections().len(), 1);
        fx.host.stop();
    }

    // ---- several receiving PCs ----

    fn rx_monitor(pc_id: &str) -> MonitorInfo {
        MonitorInfo { pc_id: pc_id.into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 }
    }

    /// A receiving PC on its own 127.0.0.1 port: sends its monitor list (then `PeerName` when it is a new build),
    /// then `Hello`, and records what it gets. `hang_up` drops the link and refuses later handshakes.
    struct FakeRx {
        port: u16,
        dead: Arc<AtomicBool>,
        conn: Arc<Mutex<Option<Arc<PeerConnection>>>>,
        got: Arc<Mutex<Vec<Message>>>,
        handshakes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FakeRx {
        fn start(pc_id: &str, new_build: bool) -> FakeRx {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let rx = FakeRx { port, dead: Arc::default(), conn: Arc::default(), got: Arc::default(), handshakes: Arc::default() };
            let (dead, slot, got, n, pc_id) = (rx.dead.clone(), rx.conn.clone(), rx.got.clone(), rx.handshakes.clone(), pc_id.to_string());
            thread::spawn(move || {
                for tcp in l.incoming() {
                    let Ok(tcp) = tcp else { continue };
                    if dead.load(SeqCst) {
                        continue; // hung up: the handshake fails, like a PC that is off
                    }
                    let Ok(ch) = SecureChannel::accept(tcp, "pw", false) else { continue };
                    n.fetch_add(1, SeqCst);
                    let c = PeerConnection::new(ch, PING, LINK_TIMEOUT);
                    *slot.lock().unwrap() = Some(c.clone());
                    let _ = c.send(Message::MonitorList(vec![rx_monitor(&pc_id)]));
                    if new_build {
                        let _ = c.send(Message::PeerName { pc_id: pc_id.clone() });
                    }
                    let _ = c.send(Message::Hello { build: "0.8.0+old".into() });
                    let got = got.clone();
                    thread::spawn(move || c.run(|m| got.lock().unwrap().push(m)));
                }
            });
            rx
        }

        fn hang_up(&self) {
            self.dead.store(true, SeqCst);
            if let Some(c) = self.conn.lock().unwrap().take() {
                c.close();
            }
        }

        fn send(&self, m: Message) {
            self.conn.lock().unwrap().as_ref().expect("connected").send(m).unwrap();
        }

        fn has(&self, pred: impl Fn(&Message) -> bool) -> bool {
            self.got.lock().unwrap().iter().any(pred)
        }

        fn wait(&self, what: &str, pred: impl Fn(&Message) -> bool) {
            let end = Instant::now() + Duration::from_secs(15);
            while !self.has(&pred) {
                assert!(Instant::now() < end, "{what}: got {:?}", self.got.lock().unwrap());
                thread::sleep(Duration::from_millis(20));
            }
        }

        fn clear(&self) {
            self.got.lock().unwrap().clear();
        }
    }

    impl Drop for FakeRx {
        fn drop(&mut self) {
            self.hang_up();
        }
    }

    fn wait_until(what: &str, secs: u64, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn statuses(fx: &Fx) -> Vec<PcStatus> {
        fx.host.pc_statuses().into_iter().map(|(_, s, _)| s).collect()
    }

    /// Waits until every PC is connected and its monitor is in the layout (and so in the router: same queue).
    fn wait_all_in_layout(fx: &Fx, ids: &[&str]) {
        wait_until("every PC connected and in the layout", 20, || {
            let in_layout = fx.host.layout().is_some_and(|l| ids.iter().all(|id| l.monitors.iter().any(|m| m.info.pc_id == *id)));
            in_layout && statuses(fx).iter().all(|s| *s == PcStatus::Connected)
        });
        fx.hooks.run(|| ());
    }

    fn quick(fx: &Fx) {
        fx.hooks.key(0x11, 0x1D, true);
        fx.hooks.key(0x12, 0x38, true);
        assert!(fx.hooks.key(0xC0, 0x29, true), "quick switch key is swallowed");
        fx.hooks.key(0xC0, 0x29, false);
        fx.hooks.key(0x12, 0x38, false);
        fx.hooks.key(0x11, 0x1D, false);
    }

    fn enter(m: &Message) -> bool {
        matches!(m, Message::CursorEnter { .. })
    }

    fn three() -> (FakeRx, FakeRx, FakeRx, Fx) {
        let (r1, r2, r3) = (FakeRx::start("RX1", true), FakeRx::start("RX2", true), FakeRx::start("RX3", true));
        let fx = start_host_pcs(vec![pc("하나", r1.port, ""), pc("둘", r2.port, "Ctrl+Alt+D2"), pc("셋", r3.port, "")], "pw", false);
        wait_all_in_layout(&fx, &["RX1", "RX2", "RX3"]);
        (r1, r2, r3, fx)
    }

    #[test]
    fn game_pc_bridge_state_has_the_pc_list() {
        let (_r1, r2, _r3, fx) = three();
        let states = Arc::new(Mutex::new(Vec::<BridgeState>::new()));
        let s = states.clone();
        fx.host.on_bridge_state(move |st| s.lock().unwrap().push(st));
        let game = mb_win::monitors::computer_name();
        let list = |ids: &[(&str, &str)]| -> Vec<(String, String)> {
            std::iter::once((game.clone(), "메인컴".to_string())).chain(ids.iter().map(|(i, n)| (i.to_string(), n.to_string()))).collect()
        };
        let last = || states.lock().unwrap().last().cloned();
        quick(&fx);
        let all = list(&[("RX1", "하나"), ("RX2", "둘"), ("RX3", "셋")]);
        wait_until("the list and RX1 active", 5, || last().is_some_and(|s| s.pcs == all && s.active_pc_id == "RX1" && s.remote));
        // A PC that is not the active one drops: the buttons must still hear about it.
        r2.hang_up();
        let two = list(&[("RX1", "하나"), ("RX3", "셋")]);
        wait_until("RX2 gone from the list", 15, || last().is_some_and(|s| s.pcs == two && s.active_pc_id == "RX1"));
        fx.host.stop();
    }

    #[test]
    fn speed_key_calls_the_app_and_stays_here() {
        let (r1, _r2, _r3, fx) = three();
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = n.clone();
        fx.host.on_speed_key(move |()| {
            c.fetch_add(1, SeqCst);
        });
        fx.host.set_speed_key("F9");
        quick(&fx); // the cursor (and so the keys) on RX1
        assert!(fx.hooks.key(0x78, 0x43, true), "speed key is swallowed");
        fx.hooks.key(0x78, 0x43, false);
        fx.hooks.run(|| ()); // the callback runs after the hook returns
        assert_eq!(n.load(SeqCst), 1);
        fx.hooks.key(0x41, 0x1E, true);
        fx.hooks.key(0x41, 0x1E, false);
        r1.wait("the A key", |m| matches!(m, Message::Key { vk: 0x41, down: false, .. }));
        assert!(!r1.has(|m| matches!(m, Message::Key { vk: 0x78, .. })), "speed key leaked to RX1");
        // Cleared: F9 is an ordinary key again.
        fx.host.set_speed_key("");
        fx.hooks.key(0x78, 0x43, true);
        fx.hooks.key(0x78, 0x43, false);
        r1.wait("F9 as a key", |m| matches!(m, Message::Key { vk: 0x78, down: false, .. }));
        assert_eq!(n.load(SeqCst), 1);
        fx.host.stop();
    }

    #[test]
    fn speed_key_works_while_locked() {
        let (_r1, _r2, _r3, fx) = three();
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = n.clone();
        fx.host.on_speed_key(move |()| {
            c.fetch_add(1, SeqCst);
        });
        fx.host.set_speed_key("F9");
        let has = |id: i32| fx.hooks.registered.lock().unwrap().contains(&id);
        assert!(fx.hooks.key(0x91, 0x46, true), "lock key");
        fx.hooks.key(0x91, 0x46, false);
        fx.hooks.run(|| ());
        assert!(has(LOCK_HOTKEY_ID) && has(SPEED_HOTKEY_ID), "speed key registered while locked");
        fx.hooks.run(|| hook_hotkey(SPEED_HOTKEY_ID));
        fx.hooks.run(|| ());
        assert_eq!(n.load(SeqCst), 1);
        assert!(has(LOCK_HOTKEY_ID), "still locked");
        // Changed while locked: the new key is registered at once; cleared: gone.
        fx.host.set_speed_key("F10");
        fx.hooks.run(|| ());
        assert!(has(SPEED_HOTKEY_ID));
        fx.host.set_speed_key("");
        fx.hooks.run(|| ());
        assert!(!has(SPEED_HOTKEY_ID));
        fx.host.set_speed_key("F9");
        fx.hooks.run(|| ());
        fx.hooks.run(|| hook_hotkey(LOCK_HOTKEY_ID));
        fx.hooks.run(|| ());
        assert!(!has(LOCK_HOTKEY_ID) && !has(SPEED_HOTKEY_ID), "unlock unregisters it");
        fx.host.stop();
    }

    #[test]
    fn unchanged_input_takes_no_slots_lock() {
        let (_r1, _r2, _r3, fx) = three();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = count.clone();
        fx.host.on_bridge_state(move |_| {
            c.fetch_add(1, SeqCst);
        });
        fx.hooks.run(|| ());
        // Held like a link thread or the settings window would: input must not wait for it.
        let slots = lock(&fx.host.sh.slots);
        for _ in 0..10 {
            fx.hooks.run(|| hook_mouse(MouseEvent::Move { x: 200, y: 200 }));
        }
        fx.hooks.key(0x41, 0x1E, true);
        fx.hooks.key(0x41, 0x1E, false);
        drop(slots);
        assert_eq!(count.load(SeqCst), 0, "nothing changed, nothing republished");
        fx.host.stop();
    }

    #[test]
    fn connects_to_three_receivers() {
        let (r1, r2, r3, fx) = three();
        let addrs: Vec<String> = fx.host.pc_statuses().into_iter().map(|(a, _, _)| a).collect();
        assert_eq!(addrs, [&r1, &r2, &r3].map(|r| format!("127.0.0.1:{}", r.port)));
        let l = fx.host.layout().unwrap();
        assert_eq!(l.monitors.len(), 4, "{:?}", l.monitors);
        assert_eq!(fx.host.connections().len(), 3);
        assert!(fx.host.connections().iter().all(|(id, _)| id.is_some()));
        let (_, rx2, _) = fx.host.named_links().into_iter().find(|(id, _, _)| id == "RX2").expect("RX2 is named");
        rx2.send(Message::Highlight).unwrap();
        r2.wait("RX2's link reaches that PC only", |m| *m == Message::Highlight);
        assert!(!r1.has(|m| *m == Message::Highlight) && !r3.has(|m| *m == Message::Highlight));
        let seen = drain(&fx.events, 200);
        assert!(seen.contains(&Ev::Status(HostStatus::Connected)), "{seen:?}");
        fx.host.stop();
    }

    #[test]
    fn one_receiver_drops_others_stay() {
        let (r1, r2, r3, fx) = three();
        drain(&fx.events, 100);
        r2.hang_up();
        wait_until("only the middle PC stops answering", 15, || statuses(&fx) == [PcStatus::Connected, PcStatus::NoAnswer, PcStatus::Connected]);
        // Its monitor leaves the layout but keeps its spot in the placements.
        let seen = wait_for(&fx.events, 10, |e| matches!(e, Ev::Placements(_)));
        let Some(Ev::Placements(p)) = seen.last() else { unreachable!() };
        assert!(p.iter().any(|p| p.key == r"RX2/\\.\DISPLAY1"), "{p:?}");
        assert!(!fx.host.layout().unwrap().monitors.iter().any(|m| m.info.pc_id == "RX2"));
        // The settings window draws it dashed at that spot.
        let away = fx.host.away_monitors();
        assert_eq!(away.iter().map(|m| m.info.key()).collect::<Vec<_>>(), [r"RX2/\\.\DISPLAY1"]);
        let spot = p.iter().find(|p| p.key == r"RX2/\\.\DISPLAY1").unwrap();
        assert_eq!((away[0].x, away[0].y), (spot.x, spot.y));
        assert_eq!(fx.host.pc_statuses()[1].2.as_deref(), Some("RX2")); // its pc_id stays known while away
        assert!(!seen.contains(&Ev::Status(HostStatus::Disconnected)), "{seen:?}");
        fx.hooks.run(|| ());
        // Quick switch still goes round the PCs that are left: game -> RX1 -> RX3.
        quick(&fx);
        r1.wait("RX1 entered", enter);
        quick(&fx);
        r3.wait("RX3 entered, skipping RX2", enter);
        assert!(!r2.has(enter));
        fx.host.stop();
    }

    #[test]
    fn offline_pc_leaves_the_pc_list() {
        let (r1, r2, _r3, fx) = three();
        r1.wait("the list with RX2", |m| matches!(m, Message::PcList(l) if l.iter().any(|p| p.pc_id == "RX2")));
        r1.clear();
        r2.hang_up();
        r1.wait("a list without RX2", |m| matches!(m, Message::PcList(l) if l.len() == 3 && !l.iter().any(|p| p.pc_id == "RX2")));
        fx.host.stop();
    }

    #[test]
    fn duplicate_pc_id_is_refused() {
        let (r1, r2) = (FakeRx::start("SAME", true), FakeRx::start("SAME", true));
        let fx = start_host_pcs(vec![pc("하나", r1.port, ""), pc("둘", r2.port, "")], "pw", false);
        wait_until("one PC connected, the other refused", 20, || {
            let mut s = statuses(&fx);
            s.sort_by_key(|s| *s as u8);
            s == [PcStatus::Connected, PcStatus::DuplicateName]
        });
        thread::sleep(Duration::from_millis(300));
        let l = fx.host.layout().unwrap();
        assert_eq!(l.monitors.iter().filter(|m| m.info.pc_id == "SAME").count(), 1);
        assert_eq!(fx.host.connections().len(), 1);
        // The refused PC is not dialled again at the usual 3 s, only after DUP_RETRY (60 s, 8 s in tests).
        thread::sleep(Duration::from_secs(5));
        assert_eq!(r1.handshakes.load(SeqCst) + r2.handshakes.load(SeqCst), 2);
        assert_eq!(fx.host.connections().len(), 1);
        // The other PC leaves: the refused one gets in on its next try, without a settings change.
        let stay = if statuses(&fx)[0] == PcStatus::Connected { 1 } else { 0 };
        [&r1, &r2][1 - stay].hang_up();
        wait_until("the refused PC connected", 25, || statuses(&fx)[stay] == PcStatus::Connected);
        assert_eq!([&r1, &r2][stay].handshakes.load(SeqCst), 2);
        fx.host.stop();
    }

    #[test]
    fn pc_shows_connected_only_once_named() {
        quiet_log();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (tcp, _) = l.accept().unwrap();
            let ch = SecureChannel::accept(tcp, "pw", false).unwrap();
            tx.send(()).unwrap();
            thread::sleep(Duration::from_secs(3)); // says nothing: no monitor list, no name
            drop(ch);
        });
        let fx = start_host_pcs(vec![pc("말없는PC", port, "")], "pw", false);
        rx.recv_timeout(Duration::from_secs(10)).expect("handshake");
        for _ in 0..30 {
            assert_eq!(statuses(&fx), [PcStatus::NoAnswer]);
            thread::sleep(Duration::from_millis(50));
        }
        fx.host.stop();
    }

    #[test]
    fn switch_request_that_goes_nowhere_keeps_the_lock() {
        let (_r1, _r2, r3, fx) = three();
        r3.hang_up();
        wait_until("RX3 away", 15, || statuses(&fx)[2] == PcStatus::NoAnswer);
        fx.hooks.run(|| ());
        assert!(fx.hooks.key(0x91, 0x46, true), "lock key");
        fx.hooks.key(0x91, 0x46, false);
        fx.hooks.run(|| ());
        let locked = || fx.hooks.registered.lock().unwrap().contains(&LOCK_HOTKEY_ID);
        assert!(locked());
        let game = mb_win::monitors::computer_name();
        for target in [game.as_str(), "RX3", "NOPE"] {
            let t = target.to_string();
            fx.hooks.run(move || with_state(|s| s.on_switch_request(t))); // what a SwitchRequest from a PC runs
            fx.hooks.run(move || with_state(|s| assert!(!s.relock_on_return)));
            assert!(locked(), "{target} unlocked the game PC");
        }
        fx.host.stop();
    }

    #[test]
    fn same_endpoint_is_connected_once() {
        let r = FakeRx::start("RX1", true);
        let fx = start_host_pcs(vec![pc("하나", r.port, ""), pc("둘", r.port, "")], "pw", false);
        wait_all_in_layout(&fx, &["RX1"]);
        thread::sleep(Duration::from_millis(500));
        assert_eq!(r.handshakes.load(SeqCst), 1);
        assert_eq!(fx.host.pc_statuses().len(), 1);
        fx.host.stop();
    }

    #[test]
    fn pc_list_only_to_new_builds() {
        let (old, new) = (FakeRx::start("OLD", false), FakeRx::start("NEW", true));
        let fx = start_host_pcs(vec![pc("옛PC", old.port, ""), pc("새PC", new.port, "Ctrl+Alt+D2")], "pw", false);
        wait_all_in_layout(&fx, &["OLD", "NEW"]);
        let game = mb_win::monitors::computer_name();
        // Each PC with the host part of the address the game PC dials (receivers link to each other there).
        let entry = |id: &str, name: &str, hotkey: &str, address: &str| PcEntry { pc_id: id.into(), name: name.into(), hotkey: hotkey.into(), address: address.into() };
        let full = vec![entry(&game, "메인컴", "", ""), entry("OLD", "옛PC", "", "127.0.0.1"), entry("NEW", "새PC", "Ctrl+Alt+D2", "127.0.0.1")];
        new.wait("the full PC list", |m| *m == Message::PcList(full.clone()));
        thread::sleep(Duration::from_millis(300));
        assert!(!old.has(|m| matches!(m, Message::PcList(_))));
        let notes: Vec<_> = drain(&fx.events, 300).into_iter().filter_map(|e| if let Ev::Notify(n) = e { Some(n) } else { None }).collect();
        assert_eq!(notes, vec!["옛PC: 예전 버전이라 PC 이름 표시와 다른 PC와의 파일 직접 전송이 안 돼요. 키보드·마우스와 복사는 돼요.".to_string()]);
        // Both hear which PC is active, and PeerState says remote only to the PC the cursor is on.
        old.wait("ActivePc", |m| *m == Message::ActivePc { pc_id: game.clone() });
        new.wait("ActivePc", |m| *m == Message::ActivePc { pc_id: game.clone() });
        old.clear();
        new.clear();
        quick(&fx);
        new.wait("NEW told it is not active", |m| *m == Message::PeerState { locked: false, remote: false });
        old.wait("OLD told it is active", |m| *m == Message::PeerState { locked: false, remote: true });
        new.wait("ActivePc OLD", |m| *m == Message::ActivePc { pc_id: "OLD".into() });
        fx.host.stop();
    }

    #[test]
    fn one_old_receiver_gets_no_old_build_notice() {
        let old = FakeRx::start("OLD", false);
        let fx = start_host_pcs(vec![pc("서브컴퓨터", old.port, "")], "pw", false);
        wait_all_in_layout(&fx, &["OLD"]);
        old.wait("Hello reached the game PC (it answers with ActivePc)", |m| matches!(m, Message::ActivePc { .. }));
        thread::sleep(Duration::from_millis(300));
        let notes: Vec<_> = drain(&fx.events, 300).into_iter().filter(|e| matches!(e, Ev::Notify(_))).collect();
        assert!(notes.is_empty(), "two PCs see what 0.8.0 showed: {notes:?}");
        fx.host.stop();
    }

    #[test]
    fn wrong_password_with_named_pcs_names_them_without_a_particle() {
        let (r1, r2) = (Server::start("pw", false), Server::start("pw", false));
        let fx = start_host_pcs(vec![pc("하나", r1.port, ""), pc("편집 PC", r2.port, "")], "다른 비번", false);
        let note = |n: &str| Ev::Notify(format!("{n}: 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요."));
        let mut seen = Vec::new();
        for _ in 0..2 {
            seen.extend(wait_for(&fx.events, 15, |e| *e == note("하나") || *e == note("편집 PC"))); // either order
        }
        assert!(seen.contains(&note("하나")) && seen.contains(&note("편집 PC")), "{seen:?}");
        fx.host.stop();
    }

    #[test]
    fn switch_request_jumps() {
        let (r1, r2, r3, fx) = three();
        r3.send(Message::SwitchRequest { pc_id: "RX2".into() });
        r2.wait("RX2 entered", enter);
        assert!(!r1.has(enter));
        // Receiver to receiver: the arriving PC ripples too.
        r3.send(Message::SwitchRequest { pc_id: "RX1".into() });
        r1.wait("RX1 entered", enter);
        r1.wait("RX1 highlights", |m| *m == Message::Highlight);
        r2.wait("RX2 left", |m| *m == Message::CursorLeave);
        r2.clear();
        // Empty: the next PC in table order.
        r3.send(Message::SwitchRequest { pc_id: String::new() });
        r2.wait("RX2 entered again", enter);
        fx.host.stop();
    }

    #[test]
    fn pc_hotkey_jumps() {
        let (r1, r2, _r3, fx) = three();
        fx.hooks.key(0x11, 0x1D, true);
        fx.hooks.key(0x12, 0x38, true);
        assert!(fx.hooks.key(0x32, 0x03, true), "the PC key is swallowed");
        fx.hooks.key(0x32, 0x03, false);
        fx.hooks.key(0x12, 0x38, false);
        fx.hooks.key(0x11, 0x1D, false);
        r2.wait("RX2 entered", enter);
        assert!(!r1.has(enter));
        // Back home, lock the game PC: the hooks are off, so the PC keys become system hotkeys.
        quick(&fx); // RX2 -> RX3
        quick(&fx); // RX3 -> game
        r2.clear();
        assert!(fx.hooks.key(0x91, 0x46, true), "lock key");
        fx.hooks.run(|| ());
        let id = PC_HOTKEY_BASE + 1;
        assert!(fx.hooks.registered.lock().unwrap().contains(&id), "{:?}", fx.hooks.registered.lock().unwrap());
        fx.hooks.run(move || hook_hotkey(id));
        r2.wait("RX2 entered from the lock", enter);
        assert!(!fx.hooks.registered.lock().unwrap().contains(&id));
        // Locked on RX2; going on to RX3 and then home does not lock the game PC again (that is only for coming back from RX2).
        quick(&fx);
        quick(&fx);
        fx.hooks.run(|| ());
        assert!(!fx.hooks.registered.lock().unwrap().contains(&LOCK_HOTKEY_ID));
        fx.host.stop();
    }
}
