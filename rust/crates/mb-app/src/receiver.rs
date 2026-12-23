//! Stream PC side (C# `Receiver/ReceiverService.cs`): waits for the game PC and replays its cursor and input.
//! The service never saves the config; it reports through callbacks.
//! Nothing reachable from a hook callback or a network thread may panic (release builds abort).

use crate::links::{self, FileLink, LinkListener};
use mb_core::config::{AppConfig, Hotkey, HotkeyMatcher, HotkeyRelay};
use mb_core::discovery;
use mb_core::layout::monitor_info::MonitorInfo;
use mb_core::log;
use mb_core::net::auth_limiter::AuthLimiter;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::net::secure_channel::{AuthError, SecureChannel};
use mb_core::protocol::messages::{HotkeyRequest, Message, PcEntry};
use mb_core::streamdeck::BridgeState;
use mb_win::hooks::{Hooks, KeyEvent, MouseEvent};
use mb_win::injector::{InputSink, RealWin32Input, Win32Input};
use mb_win::mouse_keys::MouseKeysGuard;
use std::any::Any;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;

/// Sent as `Hello` on connect, like the host.
pub const BUILD: &str = env!("MB_BUILD"); // x.y.z+yyyyMMdd.HHmm, set by build.rs

/// The whole handshake, as C# (SecureChannel's own 10 s is per socket operation).
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(2);
const LINK_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(180);

/// The desktop calls the receiver makes, behind a trait so tests never hide the cursor or hook input.
pub trait ReceiverDesktop: Send + Sync {
    fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo>;
    fn cursor_pos(&self) -> (i32, i32);
    fn hide_cursor(&self);
    fn restore_cursor(&self);
    fn cursor_hidden(&self) -> bool;
    /// No mouse plugged in: Windows hides the cursor, so Mouse Keys goes on (`MouseKeysGuard`).
    fn mouse_keys_update(&self);
    fn mouse_keys_release(&self);
    /// Hooks this PC's own keyboard and mouse (injected input is skipped); dropping the result unhooks.
    fn hook_local_input(&self, on_mouse: Box<dyn FnMut(MouseEvent) -> bool + Send>, on_key: Box<dyn FnMut(KeyEvent) -> bool + Send>) -> Box<dyn Any + Send>;
}

struct RealDesktop {
    mouse_keys: MouseKeysGuard,
}

impl ReceiverDesktop for RealDesktop {
    fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo> {
        mb_win::monitors::get(pc_id)
    }
    fn cursor_pos(&self) -> (i32, i32) {
        RealWin32Input.cursor_pos().unwrap_or((0, 0))
    }
    fn hide_cursor(&self) {
        mb_win::cursor_hider::hide();
    }
    fn restore_cursor(&self) {
        mb_win::cursor_hider::restore();
    }
    fn cursor_hidden(&self) -> bool {
        mb_win::cursor_hider::is_hidden()
    }
    fn mouse_keys_update(&self) {
        self.mouse_keys.update();
    }
    fn mouse_keys_release(&self) {
        self.mouse_keys.release();
    }
    fn hook_local_input(&self, on_mouse: Box<dyn FnMut(MouseEvent) -> bool + Send>, on_key: Box<dyn FnMut(KeyEvent) -> bool + Send>) -> Box<dyn Any + Send> {
        Box::new(Hooks::install(on_mouse, on_key))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Callback<T> = OnceLock<Box<dyn Fn(T) + Send + Sync>>;

fn fire<T>(cb: &Callback<T>, v: T) {
    if let Some(f) = cb.get() {
        f(v);
    }
}

/// The game PC's per-PC keys pressed on this PC become `SwitchRequest`s (like `HotkeyRelay` for lock and quick switch).
#[derive(Default)]
struct PcKeys(Mutex<Vec<(String, HotkeyMatcher)>>);

impl PcKeys {
    fn configure(&self, list: &[PcEntry]) {
        *lock(&self.0) = list.iter().filter_map(|p| Hotkey::parse(&p.hotkey).map(|h| (p.pc_id.clone(), HotkeyMatcher::new(h)))).collect();
    }

    /// Every matcher sees every key (they track modifiers); the first hit wins.
    fn on_key(&self, vk: i32, down: bool) -> Option<String> {
        let mut hit = None;
        for (pc, m) in lock(&self.0).iter_mut() {
            if m.on_key(vk, down) && hit.is_none() {
                hit = Some(pc.clone());
            }
        }
        hit
    }
}

struct Shared {
    cfg: Arc<AppConfig>,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    /// SendInput, or a route that hands input to the UAC helper while a prompt is open.
    input: Box<dyn InputSink>,
    desktop: Arc<dyn ReceiverDesktop>,
    pc_id: String,
    bind: IpAddr,
    conn: Mutex<Option<Arc<PeerConnection>>>,
    limiter: Arc<AuthLimiter>, // enhanced security mode only; shared with the file port
    /// The mode mismatch notice is shown once until a connection succeeds.
    mode_warned: AtomicBool,
    relay: HotkeyRelay,
    pc_keys: PcKeys,
    /// What the Stream Deck was last told; `PeerState`, `PcList` and `ActivePc` each change a part.
    state: Mutex<BridgeState>,
    restoring: AtomicBool,
    /// `cfg.hide_receiver_cursor`, changeable while running (C# re-read the shared config on every CursorLeave).
    hide: AtomicBool,
    stopped: AtomicBool,
    on_connected: Callback<bool>,
    on_bridge_state: Callback<BridgeState>,
    on_peer_build: Callback<(Arc<PeerConnection>, String)>,
    on_message: Callback<Message>,
    on_highlight: Callback<(i32, i32)>,
    on_pc_list: Callback<Vec<PcEntry>>,
    on_file_link: Callback<FileLink>,
    /// Accepted file links (other receivers'), closed on `stop`.
    file_links: Mutex<Vec<Arc<PeerConnection>>>,
}

impl Shared {
    fn conn(&self) -> Option<Arc<PeerConnection>> {
        lock(&self.conn).clone()
    }

    fn hide_cursor(&self) {
        if self.hide.load(SeqCst) {
            self.desktop.hide_cursor();
        }
    }

    fn send_monitors(&self, conn: &PeerConnection) {
        let _ = conn.send(Message::MonitorList(self.desktop.monitors(&self.pc_id)));
    }

    /// Input made on this PC (the hook skips what we inject for the game PC). Its own mouse shows the cursor again,
    /// so the stream PC stays usable even when the link misbehaves. The game PC's lock and quick-switch keys pressed
    /// here (a Stream Deck, this keyboard) go to the game PC and are swallowed; everything else passes.
    fn on_local_key(&self, e: KeyEvent) -> bool {
        let req = self.relay.on_key(e.vk as i32, e.down);
        let goto = self.pc_keys.on_key(e.vk as i32, e.down);
        if req.is_none() && goto.is_none() {
            return false;
        }
        let Some(conn) = self.conn() else { return false };
        let _ = match (req, goto) {
            (Some(r), _) => conn.send(Message::HotkeyRequest(r)),
            (None, Some(pc_id)) => conn.send(Message::SwitchRequest { pc_id }),
            (None, None) => return false,
        };
        true
    }

    /// Changes part of the Stream Deck state and reports the whole (under the lock, so reports keep their order).
    fn set_state(&self, f: impl FnOnce(&mut BridgeState)) {
        let mut st = lock(&self.state);
        f(&mut st);
        fire(&self.on_bridge_state, st.clone());
    }

    /// The game PC went away: no state, no PC keys (an older game PC may connect next).
    fn set_offline(&self) {
        self.pc_keys.configure(&[]);
        self.set_state(|s| *s = BridgeState::OFFLINE);
    }

    fn on_local_mouse(self: &Arc<Self>) -> bool {
        // Restore reloads the cursor scheme, too slow for a hook callback: do it off the hook thread.
        if self.desktop.cursor_hidden() && !self.restoring.swap(true, SeqCst) {
            let sh = self.clone();
            let r = thread::Builder::new().spawn(move || {
                sh.desktop.restore_cursor();
                sh.restoring.store(false, SeqCst);
            });
            if r.is_err() {
                self.restoring.store(false, SeqCst);
            }
        }
        false
    }

    fn on_received(&self, m: Message) {
        let input = &*self.input;
        match m {
            Message::CursorEnter { os_x, os_y } => {
                self.desktop.mouse_keys_update();
                self.desktop.restore_cursor();
                input.move_to(os_x, os_y);
            }
            Message::CursorMove { os_x, os_y } => input.move_to(os_x, os_y),
            Message::CursorLeave => self.hide_cursor(),
            Message::MouseButton { button, down } => input.button(button, down),
            Message::MouseWheel { horizontal, delta } => input.wheel(horizontal, delta),
            Message::Key { scan_code, extended, down, vk } => input.key(scan_code, extended, down, vk),
            Message::ReleaseAll => input.release_all(),
            Message::HotkeyConfig(hc) => self.relay.configure(&hc),
            Message::PeerState { locked, remote } => self.set_state(|s| {
                s.connected = true;
                s.locked = locked;
                s.remote = remote;
            }),
            Message::PcList(list) => {
                self.pc_keys.configure(&list);
                self.set_state(|s| s.pcs = list.iter().map(|p| (p.pc_id.clone(), p.name.clone())).collect());
                fire(&self.on_pc_list, list);
            }
            Message::ActivePc { pc_id } => self.set_state(|s| s.active_pc_id = pc_id),
            Message::Hello { build } => {
                if let Some(c) = self.conn() {
                    fire(&self.on_peer_build, (c, build));
                }
            }
            // The game PC already moved the cursor here with CursorEnter: ripple where it is.
            Message::Highlight => fire(&self.on_highlight, self.desktop.cursor_pos()),
            m => fire(&self.on_message, m),
        }
    }
}

fn accept_loop(sh: Arc<Shared>, listener: TcpListener) {
    for tcp in listener.incoming() {
        if sh.stopped.load(SeqCst) {
            return;
        }
        match tcp {
            Ok(tcp) => {
                let sh = sh.clone();
                if let Err(e) = thread::Builder::new().name("MonitorBridge peer".into()).spawn(move || serve(&sh, tcp)) {
                    log::error(&format!("peer thread: {e}"));
                }
            }
            Err(e) => log::error(&format!("accept: {e}")),
        }
    }
}

/// The handshake with the whole-handshake deadline; `None` when our timer cut it (not a password problem).
fn handshake(sh: &Shared, tcp: TcpStream, enhanced: bool) -> Option<Result<SecureChannel, AuthError>> {
    let guard = tcp.try_clone().ok()?;
    let (done, wait) = mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        let timed_out = matches!(wait.recv_timeout(AUTH_TIMEOUT), Err(RecvTimeoutError::Timeout));
        if timed_out {
            let _ = guard.shutdown(Shutdown::Both);
        }
        timed_out
    });
    let r = SecureChannel::accept(tcp, &sh.cfg.password, enhanced);
    drop(done);
    if timer.join().unwrap_or(true) {
        return None;
    }
    Some(r)
}

fn serve(sh: &Arc<Shared>, tcp: TcpStream) {
    let _ = tcp.set_nodelay(true);
    mb_win::net::set_send_buffer(&tcp, 64 * 1024);
    let Ok(peer) = tcp.peer_addr() else { return };
    let ip = peer.ip();
    let enhanced = sh.cfg.enhanced_security;
    if enhanced && sh.limiter.is_blocked(ip) {
        // Hang up before the password check, so repeated tries cost this PC nothing.
        log::info(&format!("blocked {ip}: too many wrong passwords"));
        return;
    }
    let ch = match handshake(sh, tcp, enhanced) {
        None => {
            log::info(&format!("rejected {ip}: handshake timed out"));
            return;
        }
        Some(Ok(ch)) => ch,
        Some(Err(e @ AuthError::ModeMismatch { peer_enhanced })) => {
            // The password was right: not a failed try.
            log::info(&format!("rejected {ip}: {e}"));
            if !sh.mode_warned.swap(true, SeqCst) {
                (sh.notify)(if peer_enhanced {
                    "메인컴에서 향상된 보안 모드를 켰어요. 이 PC 설정에서도 켜 주세요."
                } else {
                    "메인컴에서도 향상된 보안 모드를 켜 주세요. 두 PC 모두 켜야 연결돼요."
                });
            }
            return;
        }
        Some(Err(AuthError::WrongPassword)) => {
            log::info(&format!("rejected {ip}: {}", AuthError::WrongPassword));
            if !enhanced {
                (sh.notify)("다른 비밀번호로 연결하려는 시도가 있었어요. 메인컴 설정을 확인해 주세요.");
            } else if sh.limiter.fail(ip) {
                log::info(&format!("blocking {ip} for 3 minutes"));
                (sh.notify)(&format!("{ip}에서 비밀번호가 5번 틀려서 3분 동안 연결을 막았어요. 3분 뒤에 다시 받아요. 메인컴이라면 비밀번호를 확인해 주세요."));
            }
            return;
        }
        // A dropped handshake (port scanner, network blip) is not a password problem.
        Some(Err(e)) => {
            log::info(&format!("rejected {ip}: {e}"));
            return;
        }
    };
    if enhanced {
        sh.limiter.succeed(ip);
    }
    sh.mode_warned.store(false, SeqCst);

    // A new game PC connection replaces the old one.
    let conn = PeerConnection::new(ch, PING, LINK_TIMEOUT);
    let old = {
        let mut slot = lock(&sh.conn);
        // Checked under the lock `stop` takes the connection with, so a connection made during stop is closed.
        if sh.stopped.load(SeqCst) {
            return;
        }
        slot.replace(conn.clone())
    };
    if let Some(old) = old {
        old.close();
    }
    sh.hide_cursor(); // the game PC holds the cursor until it sends CursorEnter
    log::info(&format!("host connected from {peer}"));
    fire(&sh.on_connected, true);
    // An older game PC never sends PeerState or the PC list.
    sh.pc_keys.configure(&[]);
    sh.set_state(|s| *s = BridgeState { connected: true, ..BridgeState::OFFLINE });
    // PeerName before Hello tells the game PC this build knows the PC list.
    let _ = conn.send(Message::PeerName { pc_id: sh.pc_id.clone() });
    sh.send_monitors(&conn);
    let _ = conn.send(Message::Hello { build: BUILD.into() });
    conn.run(|m| sh.on_received(m));

    let mine = {
        let mut slot = lock(&sh.conn);
        let mine = slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, &conn));
        if mine {
            *slot = None;
        }
        mine
    };
    if mine {
        sh.input.release_all();
        sh.desktop.restore_cursor();
        log::info("host disconnected");
        fire(&sh.on_connected, false);
        sh.set_offline();
    }
}

/// Answers "네트워크에서 찾기" on UDP. Blocks in `recv_from`; `stop` wakes it with a datagram.
fn answer_finders(sh: Arc<Shared>, sock: UdpSocket) {
    let reply = discovery::reply_bytes(&sh.pc_id, &sh.cfg.own_name(), BUILD);
    // Windows fails a datagram larger than the buffer (WSAEMSGSIZE) instead of cutting it: keep room.
    let mut buf = [0u8; 2048];
    loop {
        let r = sock.recv_from(&mut buf);
        if sh.stopped.load(SeqCst) {
            return;
        }
        match r {
            // Never more bytes out than in: no use for reflecting traffic at a forged address.
            Ok((n, from)) if discovery::is_request(&buf[..n]) && reply.len() <= n => {
                let _ = sock.send_to(&reply, from);
            }
            Ok(_) => {}
            // Windows reports an earlier reply's ICMP "port unreachable" here: harmless.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
            // One bad datagram (too large, ...) must not end the answers; only `stop` does. The pause keeps a
            // socket that keeps failing from spinning.
            Err(e) => {
                log::info(&format!("discovery: {e}"));
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

pub struct ReceiverService {
    sh: Arc<Shared>,
    hooks: Mutex<Option<Box<dyn Any + Send>>>,
    local: Mutex<Option<SocketAddr>>,
    accept: Mutex<Option<thread::JoinHandle<()>>>,
    /// File port and discovery port; the bound ones after `start`.
    side_ports: Mutex<(u16, u16)>,
    files: Mutex<Option<LinkListener>>,
    finder: Mutex<Option<(SocketAddr, thread::JoinHandle<()>)>>,
}

impl ReceiverService {
    /// The real thing: listens on every address and hooks this PC's input on `start`. Never call from a test.
    /// `sink` is SendInput, or an `InputRoute` with the `UacLink` (owned by the caller).
    pub fn new(cfg: Arc<AppConfig>, notify: Box<dyn Fn(&str) + Send + Sync>, sink: Box<dyn InputSink>) -> ReceiverService {
        let desktop = Arc::new(RealDesktop { mouse_keys: MouseKeysGuard::for_this_pc() });
        Self::with(cfg, notify, sink, desktop, IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    pub fn with(cfg: Arc<AppConfig>, notify: Box<dyn Fn(&str) + Send + Sync>, sink: Box<dyn InputSink>, desktop: Arc<dyn ReceiverDesktop>, bind: IpAddr) -> ReceiverService {
        let hide = cfg.hide_receiver_cursor;
        let port = u16::try_from(cfg.port).unwrap_or(0); // an invalid port already fails `start`
        let file_port = cfg.file_port_in_use();
        let sh = Shared {
            cfg,
            notify,
            input: sink,
            desktop,
            pc_id: mb_win::monitors::computer_name(),
            bind,
            conn: Mutex::new(None),
            limiter: Arc::new(AuthLimiter::new(MAX_FAILURES, LOCKOUT)),
            mode_warned: AtomicBool::new(false),
            relay: HotkeyRelay::new(),
            pc_keys: PcKeys::default(),
            state: Mutex::new(BridgeState::OFFLINE),
            restoring: AtomicBool::new(false),
            hide: AtomicBool::new(hide),
            stopped: AtomicBool::new(false),
            on_connected: OnceLock::new(),
            on_bridge_state: OnceLock::new(),
            on_peer_build: OnceLock::new(),
            on_message: OnceLock::new(),
            on_highlight: OnceLock::new(),
            on_pc_list: OnceLock::new(),
            on_file_link: OnceLock::new(),
            file_links: Mutex::new(Vec::new()),
        };
        ReceiverService {
            sh: Arc::new(sh),
            hooks: Mutex::new(None),
            local: Mutex::new(None),
            accept: Mutex::new(None),
            side_ports: Mutex::new((file_port, port)),
            files: Mutex::new(None),
            finder: Mutex::new(None),
        }
    }

    // Callbacks: set each once, before `start`. They run on network threads: keep them short.
    pub fn on_connected(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        let _ = self.sh.on_connected.set(Box::new(cb));
    }
    /// What the Stream Deck buttons should show.
    pub fn on_bridge_state(&self, cb: impl Fn(BridgeState) + Send + Sync + 'static) {
        let _ = self.sh.on_bridge_state.set(Box::new(cb));
    }
    /// The game PC's build (`Hello`).
    pub fn on_peer_build(&self, cb: impl Fn((Arc<PeerConnection>, String)) + Send + Sync + 'static) {
        let _ = self.sh.on_peer_build.set(Box::new(cb));
    }
    /// Every other message from the game PC (clipboard, files, ...).
    pub fn on_message(&self, cb: impl Fn(Message) + Send + Sync + 'static) {
        let _ = self.sh.on_message.set(Box::new(cb));
    }
    /// Show a ripple at this OS point (the game PC quick-switched here).
    pub fn on_highlight(&self, cb: impl Fn((i32, i32)) + Send + Sync + 'static) {
        let _ = self.sh.on_highlight.set(Box::new(cb));
    }
    /// The game PC's PC list (the game PC first); only a new game PC sends it.
    pub fn on_pc_list(&self, cb: impl Fn(Vec<PcEntry>) + Send + Sync + 'static) {
        let _ = self.sh.on_pc_list.set(Box::new(cb));
    }
    /// Another receiving PC opened a file-only link; runs on that link's thread. Without a callback the link closes.
    pub fn on_file_link(&self, cb: impl Fn(FileLink) + Send + Sync + 'static) {
        let _ = self.sh.on_file_link.set(Box::new(cb));
    }

    /// Listens for the game PC and hooks this PC's own input. The cursor stays visible until a game PC connects,
    /// so a local mouse works during setup.
    pub fn start(&self) -> Result<(), String> {
        let port = u16::try_from(self.sh.cfg.port).ok();
        let listener = port.and_then(|p| TcpListener::bind((self.sh.bind, p)).ok());
        let Some(listener) = listener else {
            log::error(&format!("listen on port {} failed", self.sh.cfg.port));
            return Err(format!("포트 {}을(를) 열지 못했어요. 다른 프로그램이 쓰고 있는지 확인하거나 설정에서 포트를 바꿔 주세요.", self.sh.cfg.port));
        };
        *lock(&self.local) = listener.local_addr().ok();
        let sh = self.sh.clone();
        match thread::Builder::new().name("MonitorBridge accept".into()).spawn(move || accept_loop(sh, listener)) {
            Ok(t) => *lock(&self.accept) = Some(t),
            Err(e) => return Err(e.to_string()),
        }
        let (m, k) = (self.sh.clone(), self.sh.clone());
        let hooks = self.sh.desktop.hook_local_input(Box::new(move |_| m.on_local_mouse()), Box::new(move |e| k.on_local_key(e)));
        *lock(&self.hooks) = Some(hooks);
        self.start_side_ports();
        Ok(())
    }

    /// The file port and the discovery answer. Either failing only costs that feature: logged, not fatal.
    fn start_side_ports(&self) {
        let (file_port, find_port) = *lock(&self.side_ports);
        let sh = self.sh.clone();
        let on_link = move |link: FileLink| {
            {
                // Checked under the same lock `stop` empties, so no link slips past it.
                let mut owned = lock(&sh.file_links);
                if sh.stopped.load(SeqCst) || sh.on_file_link.get().is_none() {
                    return link.close();
                }
                owned.retain(|c| !c.is_closed());
                owned.push(link.conn.clone());
            }
            fire(&sh.on_file_link, link);
        };
        match links::listen(self.sh.bind, file_port, &self.sh.cfg.password, self.sh.cfg.enhanced_security, self.sh.limiter.clone(), on_link) {
            Ok(l) => {
                lock(&self.side_ports).0 = l.port();
                *lock(&self.files) = Some(l);
            }
            Err(e) => {
                log::error(&format!("file port {file_port}: {e}"));
                (self.sh.notify)(&format!(
                    "파일 전송 포트 {file_port}번을 열지 못했어요. 다른 프로그램이 쓰고 있을 수 있어요. 설정의 '연결'에서 파일 전송 포트를 바꿔 주세요."
                ));
            }
        }
        let sock = UdpSocket::bind((self.sh.bind, find_port)).and_then(|s| Ok((s.local_addr()?, s)));
        match sock {
            Ok((local, sock)) => {
                let sh = self.sh.clone();
                match thread::Builder::new().name("MonitorBridge discovery".into()).spawn(move || answer_finders(sh, sock)) {
                    Ok(t) => {
                        lock(&self.side_ports).1 = local.port();
                        *lock(&self.finder) = Some((local, t));
                    }
                    Err(e) => log::error(&format!("discovery thread: {e}")),
                }
            }
            Err(e) => log::error(&format!("discovery port {find_port}: {e}")),
        }
    }

    fn stop_side_ports(&self) {
        lock(&self.files).take(); // dropping it stops it
        if let Some((mut a, t)) = lock(&self.finder).take() {
            if a.ip().is_unspecified() {
                a.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
            }
            // `stopped` is set: one datagram wakes the blocking receive. Wait only if it went out (never hang).
            let woke = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.send_to(b"", a)).is_ok();
            if woke {
                let _ = t.join();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn use_free_side_ports(&self) {
        *lock(&self.side_ports) = (0, 0);
    }

    #[cfg(test)]
    pub(crate) fn side_ports(&self) -> (u16, u16) {
        *lock(&self.side_ports)
    }

    /// Ends the connection, unhooks, lets go of every key and shows the cursor again. Safe to call twice.
    pub fn stop(&self) {
        if self.sh.stopped.swap(true, SeqCst) {
            return;
        }
        // Wake the blocking accept; it sees `stopped` and drops the listener. Wait for that, so the port is free
        // when stop returns (only if the wake got through: never hang here).
        if let Some(mut a) = *lock(&self.local) {
            if a.ip().is_unspecified() {
                a.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
            }
            let woke = TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_ok();
            let t = lock(&self.accept).take();
            if let (true, Some(t)) = (woke, t) {
                let _ = t.join();
            }
        }
        let conn = lock(&self.sh.conn).take();
        if let Some(c) = conn {
            c.close();
            // The serve thread no longer owns the slot, so it stays quiet: report the end here (C# Dispose did).
            log::info("host disconnected");
            fire(&self.sh.on_connected, false);
            self.sh.set_offline();
        }
        self.stop_side_ports();
        let owned: Vec<_> = lock(&self.sh.file_links).drain(..).collect();
        for c in owned {
            c.close();
        }
        lock(&self.hooks).take();
        self.sh.input.release_all();
        self.sh.desktop.restore_cursor();
        self.sh.desktop.mouse_keys_release();
    }

    pub fn connection(&self) -> Option<Arc<PeerConnection>> {
        self.sh.conn()
    }

    /// The "커서 숨기기" setting was saved: applies from the next time the cursor leaves (the caller shows a hidden
    /// cursor again when it is turned off).
    pub fn set_hide_cursor(&self, on: bool) {
        self.sh.hide.store(on, SeqCst);
    }

    /// A Stream Deck button on this PC: the game PC acts as if its hotkey was pressed.
    pub fn request_hotkey(&self, quick: bool) {
        if let Some(c) = self.sh.conn() {
            let _ = c.send(Message::HotkeyRequest(HotkeyRequest { quick }));
        }
    }

    /// A Stream Deck "PC로 이동" button on this PC: the game PC moves the cursor to that PC.
    pub fn request_switch(&self, pc_id: String) {
        if let Some(c) = self.sh.conn() {
            let _ = c.send(Message::SwitchRequest { pc_id });
        }
    }

    /// Call on WM_DISPLAYCHANGE (C# `SystemEvents.DisplaySettingsChanged`).
    pub fn on_display_changed(&self) {
        if let Some(c) = self.sh.conn() {
            self.sh.send_monitors(&c);
        }
    }
}

impl Drop for ReceiverService {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{peer_dll, quiet_log};
    use mb_core::protocol::codec::{decode, encode};
    use mb_core::protocol::messages::{MouseButtonKind, PcEntry};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    type Calls = Arc<Mutex<Vec<String>>>;

    fn push(c: &Calls, s: String) {
        c.lock().unwrap().push(s);
    }

    struct FakeSink(Calls);

    impl InputSink for FakeSink {
        fn move_to(&self, x: i32, y: i32) {
            push(&self.0, format!("move {x},{y}"));
        }
        fn button(&self, b: MouseButtonKind, down: bool) {
            push(&self.0, format!("button {b:?} {down}"));
        }
        fn wheel(&self, h: bool, d: i32) {
            push(&self.0, format!("wheel {h} {d}"));
        }
        fn key(&self, scan: u16, _e: bool, down: bool, _vk: u16) {
            push(&self.0, format!("key {scan:#x} {down}"));
        }
        fn release_all(&self) {
            push(&self.0, "release_all".into());
        }
    }

    type KeyHook = Arc<Mutex<Option<Box<dyn FnMut(KeyEvent) -> bool + Send>>>>;

    /// Records the cursor and hook calls instead of making them; keeps the key hook so a test can press keys.
    struct FakeDesktop(Calls, KeyHook);

    impl ReceiverDesktop for FakeDesktop {
        fn monitors(&self, pc_id: &str) -> Vec<MonitorInfo> {
            vec![MonitorInfo { pc_id: pc_id.into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 }]
        }
        fn cursor_pos(&self) -> (i32, i32) {
            (5, 6)
        }
        fn hide_cursor(&self) {
            push(&self.0, "hide".into());
        }
        fn restore_cursor(&self) {
            push(&self.0, "restore".into());
        }
        fn cursor_hidden(&self) -> bool {
            false
        }
        fn mouse_keys_update(&self) {
            push(&self.0, "mouse_keys_update".into());
        }
        fn mouse_keys_release(&self) {
            push(&self.0, "mouse_keys_release".into());
        }
        fn hook_local_input(&self, _m: Box<dyn FnMut(MouseEvent) -> bool + Send>, k: Box<dyn FnMut(KeyEvent) -> bool + Send>) -> Box<dyn Any + Send> {
            push(&self.0, "hooked".into());
            *self.1.lock().unwrap() = Some(k);
            Box::new(())
        }
    }

    struct Fx {
        rx: ReceiverService,
        port: u16,
        sink: Calls,
        desktop: Calls,
        notes: mpsc::Receiver<String>,
        connected: mpsc::Receiver<bool>,
        keys: KeyHook,
    }

    impl Fx {
        /// A key on this PC's own keyboard; true when the receiver swallowed it.
        fn key(&self, vk: u32, down: bool) -> bool {
            (self.keys.lock().unwrap().as_mut().unwrap())(KeyEvent { vk, scan: 0, extended: false, down })
        }
    }

    /// The game PC side of a link, keeping everything it got.
    fn game_pc(port: u16) -> (Arc<PeerConnection>, Arc<Mutex<Vec<Message>>>) {
        let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let conn = PeerConnection::new(SecureChannel::connect(tcp, "pw", false).unwrap(), PING, LINK_TIMEOUT);
        let got = Arc::new(Mutex::new(Vec::new()));
        let (c, g) = (conn.clone(), got.clone());
        thread::spawn(move || c.run(|m| g.lock().unwrap().push(m)));
        (conn, got)
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    fn start(password: &str, enhanced: bool) -> Fx {
        start_on(free_port(), password, enhanced)
    }

    fn start_on(port: u16, password: &str, enhanced: bool) -> Fx {
        quiet_log();
        let mut cfg = AppConfig::default();
        cfg.port = port as i32;
        cfg.password = password.into();
        cfg.enhanced_security = enhanced;
        let (sink, desktop, keys) = (Calls::default(), Calls::default(), KeyHook::default());
        let (ntx, notes) = mpsc::channel();
        let ntx = Mutex::new(ntx);
        let rx = ReceiverService::with(
            Arc::new(cfg),
            Box::new(move |s| {
                let _ = ntx.lock().unwrap().send(s.to_string());
            }),
            Box::new(FakeSink(sink.clone())),
            Arc::new(FakeDesktop(desktop.clone(), keys.clone())),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        );
        rx.use_free_side_ports();
        let (ctx, connected) = mpsc::channel();
        let ctx = Mutex::new(ctx);
        rx.on_connected(move |c| {
            let _ = ctx.lock().unwrap().send(c);
        });
        rx.start().expect("port opens");
        Fx { rx, port, sink, desktop, notes, connected, keys }
    }

    fn wait_until(what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kills the dotnet child when a test ends, even by a failed assert.
    struct Peer(Child);

    impl Drop for Peer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn accepts_csharp_host() {
        let fx = start("pw", false);
        let mut peer = Peer(
            Command::new("dotnet")
                .arg(peer_dll())
                .args(["connect", "127.0.0.1", &fx.port.to_string(), "pw"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut out = BufReader::new(peer.0.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "AUTH_OK");
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        let hex: String = encode(&Message::CursorMove { os_x: 123, os_y: -45 }).iter().map(|b| format!("{b:02x}")).collect();
        writeln!(peer.0.stdin.as_mut().unwrap(), "{hex}").unwrap();
        // CompatPeer prints the first message it got from us: the monitor list.
        line.clear();
        out.read_line(&mut line).unwrap();
        let bytes: Vec<u8> = (0..line.trim().len()).step_by(2).map(|i| u8::from_str_radix(&line.trim()[i..i + 2], 16).unwrap()).collect();
        assert!(matches!(decode(&bytes), Ok(Message::MonitorList(l)) if l.len() == 1), "{line}");
        wait_until("CursorMove", || fx.sink.lock().unwrap().contains(&"move 123,-45".to_string()));
        assert!(fx.desktop.lock().unwrap().contains(&"hide".to_string()), "cursor hidden while the game PC holds it");

        drop(peer); // the game PC goes away: keys let go, cursor back
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(15)), Ok(false));
        assert!(fx.rx.connection().is_none());
        assert_eq!(fx.sink.lock().unwrap().last().map(String::as_str), Some("release_all"));
        assert_eq!(fx.desktop.lock().unwrap().last().map(String::as_str), Some("restore"));
    }

    const BLOCKED: &str = "127.0.0.1에서 비밀번호가 5번 틀려서 3분 동안 연결을 막았어요. 3분 뒤에 다시 받아요. 메인컴이라면 비밀번호를 확인해 주세요.";

    #[test]
    fn blocked_ip_hangs_up() {
        let fx = start("pw", true);
        for _ in 0..MAX_FAILURES {
            let tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
            assert!(SecureChannel::connect(tcp, "wrong", true).is_err());
        }
        assert_eq!(fx.notes.recv_timeout(Duration::from_secs(5)).as_deref(), Ok(BLOCKED));
        // Blocked: hung up before the handshake, so not even the 16-byte nonce comes.
        let mut tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut b = [0u8; 16];
        let n = tcp.read(&mut b).unwrap_or(0);
        assert_eq!(n, 0, "blocked address got a handshake");
        // The right password is refused too while blocked.
        let tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
        assert!(SecureChannel::connect(tcp, "pw", true).is_err());
        assert!(fx.notes.recv_timeout(Duration::from_millis(300)).is_err(), "notified only once");
    }

    #[test]
    fn port_is_free_right_after_stop() {
        for _ in 0..20 {
            let fx = start("pw", false);
            fx.rx.stop();
            let again = start_on(fx.port, "pw", false);
            again.rx.stop();
        }
    }

    #[test]
    fn stop_reports_offline_once() {
        let fx = start("pw", false);
        let states = Calls::default();
        let st = states.clone();
        fx.rx.on_bridge_state(move |s| push(&st, format!("{s:?}")));
        let tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
        let conn = PeerConnection::new(SecureChannel::connect(tcp, "pw", false).unwrap(), PING, LINK_TIMEOUT);
        let c = conn.clone();
        thread::spawn(move || c.run(|_| {}));
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        fx.rx.stop();
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(2)), Ok(false));
        thread::sleep(Duration::from_millis(300)); // the serve thread must not report it again
        assert!(fx.connected.try_recv().is_err(), "on_connected(false) fired twice");
        let offline = format!("{:?}", BridgeState::OFFLINE);
        assert_eq!(states.lock().unwrap().iter().filter(|s| **s == offline).count(), 1, "{:?}", states.lock().unwrap());
    }

    #[test]
    fn cursor_restored_on_stop() {
        let fx = start("pw", false);
        let tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
        let conn = PeerConnection::new(SecureChannel::connect(tcp, "pw", false).unwrap(), PING, LINK_TIMEOUT);
        let c = conn.clone();
        thread::spawn(move || c.run(|_| {}));
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        conn.send(Message::CursorLeave).unwrap();
        wait_until("hide", || fx.desktop.lock().unwrap().iter().filter(|c| *c == "hide").count() >= 2);
        fx.rx.stop();
        let calls = fx.desktop.lock().unwrap().clone();
        assert!(calls.ends_with(&["restore".to_string(), "mouse_keys_release".to_string()]), "{calls:?}");
        assert!(fx.sink.lock().unwrap().contains(&"release_all".to_string()));
    }

    #[test]
    fn hide_cursor_setting_applies_while_running() {
        let fx = start("pw", false);
        fx.rx.set_hide_cursor(false); // saved in settings while running (C# read the shared config each time)
        let tcp = TcpStream::connect(("127.0.0.1", fx.port)).unwrap();
        let conn = PeerConnection::new(SecureChannel::connect(tcp, "pw", false).unwrap(), PING, LINK_TIMEOUT);
        let c = conn.clone();
        thread::spawn(move || c.run(|_| {}));
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        conn.send(Message::CursorLeave).unwrap();
        conn.send(Message::CursorMove { os_x: 7, os_y: 8 }).unwrap(); // handled after the leave
        wait_until("CursorMove", || fx.sink.lock().unwrap().contains(&"move 7,8".to_string()));
        assert!(!fx.desktop.lock().unwrap().contains(&"hide".to_string()));
        fx.rx.stop();
    }

    #[test]
    fn sends_peer_name_before_hello() {
        let fx = start("pw", false);
        let (_conn, got) = game_pc(fx.port);
        wait_until("Hello", || got.lock().unwrap().iter().any(|m| matches!(m, Message::Hello { .. })));
        let got = got.lock().unwrap();
        let me = mb_win::monitors::computer_name();
        assert_eq!(got.first(), Some(&Message::PeerName { pc_id: me }), "{got:?}");
        fx.rx.stop();
    }

    #[test]
    fn pc_hotkey_sends_switch_request() {
        let fx = start("pw", false);
        let lists = Arc::new(Mutex::new(Vec::new()));
        let l = lists.clone();
        fx.rx.on_pc_list(move |list| l.lock().unwrap().push(list));
        let states = Arc::new(Mutex::new(Vec::new()));
        let st = states.clone();
        fx.rx.on_bridge_state(move |s| st.lock().unwrap().push(s));
        let (conn, got) = game_pc(fx.port);
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        assert!(!fx.key(0x70, true), "F1 is not a PC key yet");
        fx.key(0x70, false);
        let list = vec![
            PcEntry { pc_id: "GAME".into(), name: "메인컴".into(), hotkey: "Ctrl+Alt+F1".into(), address: String::new() },
            PcEntry { pc_id: "RX1".into(), name: "서브컴퓨터".into(), hotkey: String::new(), address: "10.0.0.7".into() },
            PcEntry { pc_id: "RX2".into(), name: "편집".into(), hotkey: "F2".into(), address: "10.0.0.8".into() },
        ];
        conn.send(Message::PcList(list.clone())).unwrap();
        conn.send(Message::ActivePc { pc_id: "RX2".into() }).unwrap();
        wait_until("PcList", || lists.lock().unwrap().len() == 1);
        assert_eq!(lists.lock().unwrap()[0], list);
        wait_until("ActivePc", || states.lock().unwrap().last().is_some_and(|s| s.active_pc_id == "RX2"));
        let last = states.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.pcs[2], ("RX2".to_string(), "편집".to_string()));
        assert!(last.connected);

        assert!(fx.key(0x71, true), "F2 swallowed");
        fx.key(0x71, false);
        wait_until("SwitchRequest RX2", || got.lock().unwrap().contains(&Message::SwitchRequest { pc_id: "RX2".into() }));
        fx.key(0x11, true);
        fx.key(0x12, true);
        assert!(fx.key(0x70, true), "Ctrl+Alt+F1 swallowed");
        wait_until("SwitchRequest GAME", || got.lock().unwrap().contains(&Message::SwitchRequest { pc_id: "GAME".into() }));
        fx.rx.request_switch("RX1".into()); // a Stream Deck "PC로 이동" button
        wait_until("SwitchRequest RX1", || got.lock().unwrap().contains(&Message::SwitchRequest { pc_id: "RX1".into() }));
        fx.rx.stop();
    }

    #[test]
    fn file_link_does_not_replace_host_link() {
        let fx = start("pw", false);
        let (links_tx, links_rx) = mpsc::channel();
        let links_tx = Mutex::new(links_tx);
        fx.rx.on_file_link(move |l| drop(links_tx.lock().unwrap().send(l)));
        let (conn, _got) = game_pc(fx.port);
        assert_eq!(fx.connected.recv_timeout(Duration::from_secs(10)), Ok(true));
        let host = fx.rx.connection().unwrap();
        let link = crate::links::open("127.0.0.1", fx.rx.side_ports().0, "pw", false).expect("file port answers");
        let theirs = links_rx.recv_timeout(Duration::from_secs(10)).expect("handed to the app");
        assert_eq!(theirs.pc_id, mb_win::monitors::computer_name());
        drop(link);
        thread::sleep(Duration::from_millis(300));
        assert!(fx.connected.try_recv().is_err(), "the game PC link went down");
        assert!(fx.rx.connection().is_some_and(|c| Arc::ptr_eq(&c, &host) && !c.is_closed()));
        // The game PC link still carries input after the file link came and went.
        conn.send(Message::CursorMove { os_x: 31, os_y: 41 }).unwrap();
        wait_until("CursorMove after the file link", || fx.sink.lock().unwrap().contains(&"move 31,41".to_string()));
        fx.rx.stop();
    }

    #[test]
    fn stop_closes_accepted_file_links() {
        let fx = start("pw", false);
        let (links_tx, links_rx) = mpsc::channel();
        let links_tx = Mutex::new(links_tx);
        // The app runs each link on the thread that hands it over, as ClipboardSync::on_file_link does.
        fx.rx.on_file_link(move |l| {
            let l = Arc::new(l);
            drop(links_tx.lock().unwrap().send(l.clone()));
            l.run(|_| {});
        });
        let mine = crate::links::open("127.0.0.1", fx.rx.side_ports().0, "pw", false).expect("file port answers");
        let theirs = links_rx.recv_timeout(Duration::from_secs(10)).expect("handed to the app");
        assert!(!theirs.conn.is_closed());
        fx.rx.stop(); // a password change restarts the service: no file link may outlive it
        assert!(theirs.conn.is_closed());
        drop(mine);
    }

    #[test]
    fn answers_discovery() {
        let fx = start("pw", false);
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.send_to(b"hello?", ("127.0.0.1", fx.rx.side_ports().1)).unwrap(); // not a request: no answer, still running
        s.send_to(b"MBFIND1\n", ("127.0.0.1", fx.rx.side_ports().1)).unwrap(); // unpadded: no answer
        s.send_to(mb_core::discovery::REQUEST, ("127.0.0.1", fx.rx.side_ports().1)).unwrap();
        let mut b = [0u8; 512];
        let (n, _) = s.recv_from(&mut b).unwrap();
        let f = mb_core::discovery::parse_reply(&b[..n]).expect("a reply");
        assert_eq!((f.pc_id, f.build), (mb_win::monitors::computer_name(), BUILD.to_string()));
        fx.rx.stop();
    }

    #[test]
    fn oversized_datagram_does_not_stop_discovery() {
        let fx = start("pw", false);
        let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let to = ("127.0.0.1", fx.rx.side_ports().1);
        s.send_to(&[b'x'; 1500], to).unwrap();
        s.send_to(&[b'y'; 9000], to).unwrap(); // larger than any receive buffer
        s.send_to(mb_core::discovery::REQUEST, to).unwrap();
        let mut b = [0u8; 512];
        let (n, _) = s.recv_from(&mut b).expect("still answers");
        assert!(mb_core::discovery::parse_reply(&b[..n]).is_some());
        fx.rx.stop();
    }

    #[test]
    fn side_ports_follow_the_configured_port() {
        quiet_log();
        let mut cfg = AppConfig::default();
        cfg.port = 30000;
        let rx = ReceiverService::with(Arc::new(cfg), Box::new(|_| {}), Box::new(FakeSink(Calls::default())), Arc::new(FakeDesktop(Calls::default(), KeyHook::default())), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(rx.side_ports(), (30001, 30000), "file link port + 1, discovery on the same number (UDP)");
        let mut cfg = AppConfig::default();
        cfg.file_port = 40000;
        let rx = ReceiverService::with(Arc::new(cfg), Box::new(|_| {}), Box::new(FakeSink(Calls::default())), Arc::new(FakeDesktop(Calls::default(), KeyHook::default())), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(rx.side_ports().0, 40000, "a file port set by hand");
    }
}
