//! Game PC side (C# `Host/HostService.cs`): owns the keyboard and mouse, decides where input goes, keeps
//! reconnecting to the stream PC.
//!
//! The router and the rest of the hook-thread state live in a thread-local on the hook thread (`HOOK`), so hook
//! callbacks never wait on a lock. Other threads reach it with `HookSource::invoke`.
//! Nothing reachable from a hook callback may panic (release builds abort).

use mb_core::config::{AppConfig, Hotkey, HotkeyMatcher};
use mb_core::layout::monitor_info::{vp, MonitorInfo, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::net::secure_channel::{AuthError, SecureChannel};
use mb_core::peers::{Peer, Peers};
use mb_core::protocol::messages::{HotkeyConfig, Message, MouseButtonKind};
use mb_core::routing::input_router::{InputRouter, LocalAction, RouterResult};
use mb_core::streamdeck::BridgeState;
use mb_win::hooks::{Hooks, KeyEvent, MouseEvent, LOCK_HOTKEY_ID, QUICK_HOTKEY_ID};
use mb_win::injector::{InputSink, RealWin32Input, SendInputSink, Win32Input};
use std::cell::RefCell;
use std::collections::HashSet;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostStatus {
    Disconnected,
    Connected,
    Locked,
}

/// Sent as `Hello` on connect; the stream PC logs it when it differs from its own.
pub const BUILD: &str = env!("MB_BUILD"); // x.y.z+yyyyMMdd.HHmm, set by build.rs

const RETRY: Duration = Duration::from_secs(3);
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
    remote: Vec<MonitorInfo>,
    missing_notified: HashSet<String>,
}

struct Shared {
    cfg: Arc<AppConfig>,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    desktop: Arc<dyn Desktop>,
    pc_id: String,
    /// For threads other than the hook thread (which keeps its own copy in `HookState`).
    hooks: Mutex<Option<Arc<dyn HookSource>>>,
    // shortcut: one peer's connection and handshake socket; make these per peer with multi-PC support.
    conn: Mutex<Option<Arc<PeerConnection>>>,
    handshaking: Mutex<Option<TcpStream>>,
    layout: Mutex<LayoutState>,
    locked: AtomicBool,
    stopped: AtomicBool,
    /// Dropping these ends the connect loops' retry waits.
    stop_loops: Mutex<Vec<mpsc::Sender<()>>>,
    on_status: Callback<HostStatus>,
    on_bridge_state: Callback<BridgeState>,
    on_peer_build: Callback<String>,
    on_message: Callback<Message>,
    on_ripple: Callback<(i32, i32)>,
    on_placements_changed: Callback<Vec<Placement>>,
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

    fn invoke(&self, f: impl FnOnce() + Send + 'static) {
        let hooks = lock(&self.hooks).clone();
        if let Some(h) = hooks {
            h.invoke(Box::new(f));
        }
    }

    fn build_layout(&self, ls: &LayoutState) -> VirtualLayout {
        let monitors = self.desktop.monitors(&self.pc_id).into_iter().chain(ls.remote.iter().cloned()).collect();
        VirtualLayout::new(monitors, ls.placements.clone())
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
        let missing_keys: HashSet<String> = missing.iter().map(|p| p.key.clone()).collect();
        let warn = !ls.remote.is_empty() && !missing.is_empty() && missing_keys != ls.missing_notified;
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
            (self.notify)(&format!("모니터 {}대가 보이지 않아요. 다시 켜지면 원래 자리로 돌아와요.", missing.len()));
        }
        fire(&self.on_placements_changed, placements);
    }

    fn on_received(self: &Arc<Self>, m: Message) {
        match m {
            Message::MonitorList(list) => {
                lock(&self.layout).remote = list;
                self.apply_layout(None);
            }
            Message::HotkeyRequest(r) => self.invoke(move || with_state(|s| s.on_hotkey_request(r.quick))),
            Message::Hello { build } => fire(&self.on_peer_build, build),
            m => fire(&self.on_message, m),
        }
    }
}

enum ConnectFail {
    /// Refused, unreachable, timed out or stopped: retry without telling the user.
    Quiet,
    Auth(AuthError),
}

fn connect(sh: &Shared, host: &str, port: u16) -> Result<SecureChannel, ConnectFail> {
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
    *lock(&sh.handshaking) = guard.try_clone().ok(); // so stop() can cut the handshake short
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
    *lock(&sh.handshaking) = None;
    if timer.join().unwrap_or(true) {
        return Err(ConnectFail::Quiet); // our timeout cut it: not a password problem
    }
    r.map_err(ConnectFail::Auth)
}

fn connect_loop(sh: Arc<Shared>, peer: Peer, stop: mpsc::Receiver<()>) {
    let Ok(default_port) = u16::try_from(sh.cfg.port) else { return };
    let (host, port) = peer.endpoint(default_port);
    let (mut auth_warned, mut mode_warned) = (false, false);
    while !sh.stopped.load(SeqCst) {
        match connect(&sh, &host, port) {
            Ok(ch) => {
                auth_warned = false;
                mode_warned = false;
                run_connection(&sh, ch, &format!("{host}:{port}"));
            }
            Err(_) if sh.stopped.load(SeqCst) => return,
            Err(ConnectFail::Auth(e @ AuthError::ModeMismatch { peer_enhanced })) => {
                log::info(&e.to_string());
                if !mode_warned {
                    (sh.notify)(if peer_enhanced {
                        "송출컴에서 향상된 보안 모드를 켰어요. 이 PC 설정에서도 켜 주세요."
                    } else {
                        "송출컴에서도 향상된 보안 모드를 켜 주세요. 두 PC 모두 켜야 연결돼요."
                    });
                }
                mode_warned = true;
            }
            Err(ConnectFail::Auth(e @ (AuthError::WrongPassword | AuthError::Dropped))) => {
                log::info(&e.to_string());
                if !auth_warned {
                    (sh.notify)("송출컴과 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요.");
                }
                auth_warned = true;
            }
            Err(_) => {}
        }
        if !matches!(stop.recv_timeout(RETRY), Err(RecvTimeoutError::Timeout)) {
            return;
        }
    }
}

fn run_connection(sh: &Arc<Shared>, ch: SecureChannel, address: &str) {
    let conn = PeerConnection::new(ch, PING, LINK_TIMEOUT);
    *lock(&sh.conn) = Some(conn.clone());
    if sh.stopped.load(SeqCst) {
        conn.close();
    }
    let keys = HotkeyConfig { lock: sh.cfg.lock_hotkey.clone(), quick: sh.cfg.quick_switch_hotkey.clone() };
    if let Err(e) = conn.send(Message::HotkeyConfig(keys)) {
        log::error(&e.to_string());
    }
    let _ = conn.send(Message::Hello { build: BUILD.into() });
    let c = conn.clone();
    sh.invoke(move || with_state(|s| s.on_connected(c)));
    log::info(&format!("connected to {address}"));
    sh.status(if sh.locked() { HostStatus::Locked } else { HostStatus::Connected });
    conn.run(|m| sh.on_received(m));

    *lock(&sh.conn) = None;
    lock(&sh.layout).remote.clear();
    sh.invoke(|| with_state(|s| s.on_disconnected()));
    log::info("disconnected");
    sh.status(if sh.locked() { HostStatus::Locked } else { HostStatus::Disconnected });
}

// ---- hook thread ----

struct HookState {
    sh: Arc<Shared>,
    hooks: Arc<dyn HookSource>,
    router: InputRouter,
    lock: Option<(Hotkey, HotkeyMatcher)>,
    quick: Option<(Hotkey, HotkeyMatcher)>,
    conn: Option<Arc<PeerConnection>>,
    /// Off while disconnected: then every key and move goes straight to other apps.
    routing: bool,
    remote_lock_shown: bool,
    /// A hotkey box in the settings window is waiting for a key.
    keys_suspended: bool,
    /// Left a game-PC lock with quick switch; lock again once back here.
    relock_on_return: bool,
    /// What the Stream Deck and the stream PC were last told.
    last_state: Option<BridgeState>,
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
    }

    fn on_connected(&mut self, conn: Arc<PeerConnection>) {
        // Nothing was tracked while disconnected; start from the real cursor and clean hotkey state.
        self.conn = Some(conn);
        self.reset_keys();
        let (x, y) = self.sh.desktop.cursor_pos();
        self.router.resync(x, y);
        self.routing = true;
        self.last_state = None; // a new stream PC has not been told anything yet
        self.publish_state();
    }

    fn on_disconnected(&mut self) {
        self.conn = None;
        self.routing = false;
        let r = disconnect_all(&mut self.router);
        self.execute(&r);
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
        if lock_hit {
            self.press_lock();
            return true;
        }
        if quick_hit {
            self.press_quick();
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

    fn send(&self, m: Message) {
        if let Some(c) = &self.conn {
            let _ = c.send(m); // closed links fail quietly; the connect loop notices
        }
    }

    fn execute(&mut self, r: &RouterResult) -> bool {
        for (_, m) in &r.out {
            self.send(m.clone()); // shortcut: one link, so every PC's messages go to it; per-PC links come with the host rewrite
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
            } else if self.conn.is_none() {
                HostStatus::Disconnected
            } else {
                HostStatus::Connected
            });
        }
        // Back on the game PC by any path (quick switch, pushing an edge, disconnect): lock again for the game.
        if self.relock_on_return && !self.router.is_remote() && !self.sh.locked() {
            self.relock_on_return = false;
            self.lock_now();
        }
        self.publish_state();
        r.block
    }

    /// Tells the Stream Deck and the stream PC when the lock or the active PC changed.
    fn publish_state(&mut self) {
        let s = BridgeState { connected: self.conn.is_some(), locked: self.sh.locked() || self.router.remote_locked(), remote: self.router.is_remote() };
        if self.last_state == Some(s) {
            return;
        }
        self.last_state = Some(s);
        fire(&self.sh.on_bridge_state, s);
        self.send(Message::PeerState { locked: s.locked, remote: s.remote });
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
        // The lock follows the cursor: leaving a stream-PC lock arrives locked on the game PC.
        if self.router.remote_locked() {
            self.relock_on_return = true;
        }
        self.quick_switch();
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

    fn quick_switch(&mut self) {
        let order = self.router.pc_ids();
        let r = self.router.cycle(&order);
        self.execute(&r);
        for a in &r.local {
            match *a {
                LocalAction::ParkAndHide { .. } => self.send(Message::Highlight), // after CursorEnter, so the stream PC ripples where the cursor landed
                LocalAction::UnparkAndShow { os_x, os_y } => fire(&self.sh.on_ripple, (os_x, os_y)),
                _ => {}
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
        self.sh.locked.store(true, SeqCst);
        self.sh.status(HostStatus::Locked);
        self.publish_state();
    }

    /// A system hotkey fired while the game PC is locked.
    fn on_locked_hotkey(&mut self, id: i32) {
        if !self.sh.locked() {
            return;
        }
        if id == QUICK_HOTKEY_ID {
            if self.conn.is_none() {
                return; // nowhere to go; stay locked
            }
            self.unlock();
            // Ctrl/Alt went down while the hooks were off, so the router never saw them. Tell it, so entering the
            // stream PC releases them here; otherwise the game keeps them pressed.
            if let Some((quick_key, _)) = self.quick {
                for vk in quick_key.physical_keys() {
                    if let Some(sc) = self.sh.desktop.held_scan(vk) {
                        self.router.on_key((sc & 0xFF) as u16, sc & 0xFF00 != 0, true, vk as u16);
                    }
                }
            }
            self.quick_switch();
            self.relock_on_return = self.router.is_remote();
            // Stay locked on the stream PC too: only the quick-switch key brings the cursor back, not an edge.
            if self.router.is_remote() {
                self.router.toggle_remote_lock();
                self.execute(&RouterResult { block: true, out: vec![], local: vec![] });
            }
            return;
        }
        self.relock_on_return = false; // unlocked on purpose
        self.unlock();
    }

    fn unlock(&mut self) {
        self.hooks.unregister_hotkey(LOCK_HOTKEY_ID);
        self.hooks.unregister_hotkey(QUICK_HOTKEY_ID);
        self.reset_keys();
        // The router saw no moves while locked; start from where the cursor is now.
        let (x, y) = self.sh.desktop.cursor_pos();
        self.router.resync(x, y);
        self.hooks.hook_up();
        self.sh.locked.store(false, SeqCst);
        self.sh.status(if self.conn.is_none() { HostStatus::Disconnected } else { HostStatus::Connected });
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
        let placements = cfg.placements.clone();
        let sh = Shared {
            cfg,
            notify,
            desktop,
            pc_id: mb_win::monitors::computer_name(),
            hooks: Mutex::new(None),
            conn: Mutex::new(None),
            handshaking: Mutex::new(None),
            layout: Mutex::new(LayoutState { current: None, placements, remote: Vec::new(), missing_notified: HashSet::new() }),
            locked: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            stop_loops: Mutex::new(Vec::new()),
            on_status: OnceLock::new(),
            on_bridge_state: OnceLock::new(),
            on_peer_build: OnceLock::new(),
            on_message: OnceLock::new(),
            on_ripple: OnceLock::new(),
            on_placements_changed: OnceLock::new(),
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
    /// The stream PC's build (`Hello`).
    pub fn on_peer_build(&self, cb: impl Fn(String) + Send + Sync + 'static) {
        let _ = self.sh.on_peer_build.set(Box::new(cb));
    }
    /// Every other message from the stream PC (clipboard, files, ...).
    pub fn on_message(&self, cb: impl Fn(Message) + Send + Sync + 'static) {
        let _ = self.sh.on_message.set(Box::new(cb));
    }
    /// Show a ripple at this host OS point (quick switch back here).
    pub fn on_ripple(&self, cb: impl Fn((i32, i32)) + Send + Sync + 'static) {
        let _ = self.sh.on_ripple.set(Box::new(cb));
    }
    /// Placements changed (monitors came or went, or `apply_layout`): the tray merges them into its config and saves.
    pub fn on_placements_changed(&self, cb: impl Fn(Vec<Placement>) + Send + Sync + 'static) {
        let _ = self.sh.on_placements_changed.set(Box::new(cb));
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
                router: InputRouter::new(layout, &sh.pc_id, vp(x, y)),
                sh,
                hooks: h,
                conn: None,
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
        for peer in Peers::from_config(&self.sh.cfg).0 {
            let (tx, rx) = mpsc::channel();
            lock(&self.sh.stop_loops).push(tx);
            let sh = self.sh.clone();
            if let Err(e) = thread::Builder::new().name("MonitorBridge connect".into()).spawn(move || connect_loop(sh, peer, rx)) {
                log::error(&format!("connect thread: {e}"));
            }
        }
        self.sh.status(HostStatus::Disconnected);
        if locked {
            // After the Disconnected status, so the tray ends up showing the lock.
            hooks.invoke(Box::new(|| with_state(|s| s.lock_now())));
        }
    }

    /// Ends the connection and the loops, sends the cursor home and removes the hooks. Safe to call twice.
    pub fn stop(&self) {
        if self.sh.stopped.swap(true, SeqCst) {
            return;
        }
        lock(&self.sh.stop_loops).clear();
        if let Some(s) = lock(&self.sh.handshaking).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        if let Some(c) = lock(&self.sh.conn).clone() {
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

    /// The current arrangement, stream PC monitors included (C# `Layout`); `None` before `start`.
    /// Takes only the layout lock, which hook callbacks never take.
    pub fn layout(&self) -> Option<VirtualLayout> {
        lock(&self.sh.layout).current.clone()
    }

    pub fn connection(&self) -> Option<Arc<PeerConnection>> {
        lock(&self.sh.conn).clone()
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

    /// A Stream Deck button on this PC: same as the stream PC relaying our hotkey.
    pub fn press_from_stream_deck(&self, quick: bool) {
        self.sh.invoke(move || with_state(|s| s.on_hotkey_request(quick)));
    }
}

impl Drop for HostService {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The one link is gone: every remote PC's monitors leave the layout, and the cursor comes home if it was away.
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
    }

    impl FakeHooks {
        fn new() -> Arc<FakeHooks> {
            let (tx, rx) = mpsc::channel::<Job>();
            thread::spawn(move || {
                for job in rx {
                    job();
                }
            });
            Arc::new(FakeHooks { tx: Mutex::new(tx) })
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
        fn register_hotkey(&self, _id: i32, _h: &Hotkey) -> bool {
            true
        }
        fn unregister_hotkey(&self, _id: i32) {}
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

    fn start_host(port: u16, password: &str, enhanced: bool) -> Fx {
        quiet_log();
        let mut cfg = AppConfig::default();
        // The port is in the address, so this also covers `Peer::endpoint`; `cfg.port` stays the default.
        cfg.pcs = vec![mb_core::config::PcConfig { name: "송출컴".into(), address: format!("127.0.0.1:{port}"), hotkey: String::new() }];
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
        host.on_message(move |m| send(&t, Ev::Msg(m)));
        let t = tx.clone();
        host.on_peer_build(move |b| send(&t, Ev::Build(b)));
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

    const WRONG_PASSWORD: &str = "송출컴과 비밀번호가 달라서 연결하지 못했어요. 설정을 확인해 주세요.";
    const PEER_ENHANCED: &str = "송출컴에서 향상된 보안 모드를 켰어요. 이 PC 설정에서도 켜 주세요.";

    #[test]
    fn connects_and_sends_hotkey_config() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "pw", false);
        wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        assert!(fx.host.connection().is_some());
        // CompatPeer echoes every message: the first two back are the first two we sent.
        let seen = wait_for(&fx.events, 10, |e| matches!(e, Ev::Build(_)));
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
        wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        // The echo peer sends our own monitor list back: a stream PC monitor appears right of ours.
        let stream = MonitorInfo { pc_id: "STREAM-TEST".into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 };
        let conn = fx.host.connection().unwrap();
        conn.send(Message::MonitorList(vec![stream])).unwrap();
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
        fx.host.stop();
    }

    #[test]
    fn reconnects_after_peer_restart() {
        let server = Server::start("pw", false);
        let fx = start_host(server.port, "pw", false);
        wait_for(&fx.events, 30, |e| *e == Ev::Status(HostStatus::Connected));
        server.restart();
        wait_for(&fx.events, 15, |e| *e == Ev::Status(HostStatus::Disconnected));
        wait_for(&fx.events, 20, |e| *e == Ev::Status(HostStatus::Connected));
        assert!(fx.host.connection().is_some());
        fx.host.stop();
    }
}
