//! File-only links between receiving PCs (port 24851). They never touch the game PC link on the main port.
//! The handshake follows the main port's rules (password, enhanced security mode and its lockout, 10 s limit); then
//! each side sends `LinkHello` first. A link with no file message for 30 s closes.

use crate::receiver::BUILD;
use mb_core::log;
use mb_core::net::auth_limiter::AuthLimiter;
use mb_core::net::peer_connection::{receive_first, send_first, PeerConnection, SendError};
use mb_core::net::secure_channel::{AuthError, SecureChannel};
use mb_core::protocol::messages::Message;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The file port is the configured port + 1 (24851 by default).
pub fn file_port(port: u16) -> u16 {
    port.saturating_add(1)
}
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(30);
const PING: Duration = Duration::from_secs(2);
const LINK_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Debug)]
pub enum LinkError {
    /// Nothing answered within 3 s (off, wrong address, firewall), or the handshake stalled.
    Unreachable,
    Auth(AuthError),
    /// The other end is not a Monitor Bridge file port (no `LinkHello`).
    BadHello,
}

impl From<AuthError> for LinkError {
    fn from(e: AuthError) -> Self {
        LinkError::Auth(e)
    }
}

/// A file-only link to another receiving PC. Send through `send`/`send_bulk` and read with `run`, so the idle timer
/// sees file traffic (pings do not count).
pub struct FileLink {
    pub pc_id: String,
    pub conn: Arc<PeerConnection>,
    last: Mutex<Instant>,
    idle: Duration,
}

impl FileLink {
    fn new(pc_id: String, ch: SecureChannel) -> FileLink {
        FileLink { pc_id, conn: PeerConnection::new(ch, PING, LINK_TIMEOUT), last: Mutex::new(Instant::now()), idle: IDLE }
    }

    fn touch(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// A transfer still runs or waits on this link: restart the idle clock.
    pub fn keep_alive(&self) {
        self.touch();
    }

    pub fn send(&self, m: Message) -> Result<(), SendError> {
        self.touch();
        self.conn.send(m)
    }

    pub fn send_bulk(&self, m: Message) -> Result<(), SendError> {
        self.touch();
        let r = self.conn.send_bulk(m);
        self.touch();
        r
    }

    /// Runs the link until it drops, `close`, or 30 s without a file message either way.
    pub fn run(&self, mut on_message: impl FnMut(Message)) {
        let (done, wait) = mpsc::channel::<()>();
        thread::scope(|s| {
            s.spawn(move || loop {
                let left = self.idle.saturating_sub(self.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed());
                if left.is_zero() {
                    log::info(&format!("file link to {} idle: closed", self.pc_id));
                    self.conn.close();
                    return;
                }
                if !matches!(wait.recv_timeout(left), Err(RecvTimeoutError::Timeout)) {
                    return; // run ended
                }
            });
            self.conn.run(|m| {
                self.touch();
                on_message(m);
            });
            drop(done);
        });
    }

    pub fn close(&self) {
        self.conn.close();
    }
}

/// Runs `f`, shutting `tcp` down if it takes longer than `limit`; None when the timer cut it.
fn with_deadline<R>(tcp: &TcpStream, limit: Duration, f: impl FnOnce() -> R) -> Option<R> {
    let guard = tcp.try_clone().ok()?;
    let (done, wait) = mpsc::channel::<()>();
    let timer = thread::spawn(move || {
        let timed_out = matches!(wait.recv_timeout(limit), Err(RecvTimeoutError::Timeout));
        if timed_out {
            let _ = guard.shutdown(Shutdown::Both);
        }
        timed_out
    });
    let r = f();
    drop(done);
    if timer.join().unwrap_or(true) {
        return None;
    }
    Some(r)
}

fn hello(ch: SecureChannel) -> Result<FileLink, LinkError> {
    let me = Message::LinkHello { pc_id: mb_win::monitors::computer_name(), build: BUILD.into() };
    send_first(&ch, &me).map_err(|e| LinkError::Auth(AuthError::Io(e)))?;
    match receive_first(&ch) {
        Some(Message::LinkHello { pc_id, build }) if !pc_id.is_empty() => {
            log::info(&format!("file link with {pc_id} ({build})"));
            Ok(FileLink::new(pc_id, ch))
        }
        _ => Err(LinkError::BadHello),
    }
}

fn tune(tcp: &TcpStream) {
    let _ = tcp.set_nodelay(true);
    mb_win::net::set_send_buffer(tcp, 64 * 1024);
}

/// Connects to another receiving PC's file port. `LinkError::Unreachable` when nothing answers within 3 s.
pub fn open(address: &str, port: u16, password: &str, enhanced: bool) -> Result<FileLink, LinkError> {
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let addrs = (address, port).to_socket_addrs().map_err(|_| LinkError::Unreachable)?;
    let tcp = addrs
        .filter_map(|a| {
            let left = deadline.saturating_duration_since(Instant::now());
            (!left.is_zero()).then(|| TcpStream::connect_timeout(&a, left).ok()).flatten()
        })
        .next()
        .ok_or(LinkError::Unreachable)?;
    tune(&tcp);
    let t = tcp.try_clone().map_err(|_| LinkError::Unreachable)?;
    with_deadline(&t, AUTH_TIMEOUT, || hello(SecureChannel::connect(tcp, password, enhanced)?)).unwrap_or(Err(LinkError::Unreachable))
}

/// The accepting side; None when refused (logged).
fn accept(tcp: TcpStream, password: &str, enhanced: bool, limiter: &AuthLimiter) -> Option<FileLink> {
    let ip = tcp.peer_addr().ok()?.ip();
    if enhanced && limiter.is_blocked(ip) {
        log::info(&format!("file port: blocked {ip}: too many wrong passwords"));
        return None;
    }
    tune(&tcp);
    let t = tcp.try_clone().ok()?;
    let r = with_deadline(&t, AUTH_TIMEOUT, || hello(SecureChannel::accept(tcp, password, enhanced)?));
    match r {
        None => log::info(&format!("file port: rejected {ip}: handshake timed out")),
        Some(Ok(link)) => {
            if enhanced {
                limiter.succeed(ip);
            }
            return Some(link);
        }
        Some(Err(LinkError::Auth(AuthError::WrongPassword))) => {
            log::info(&format!("file port: rejected {ip}: {}", AuthError::WrongPassword));
            if enhanced && limiter.fail(ip) {
                log::info(&format!("blocking {ip} for 3 minutes"));
            }
        }
        Some(Err(e)) => log::info(&format!("file port: rejected {ip}: {e:?}")),
    }
    None
}

/// Accepting file links; stops (and frees the port) when dropped.
pub struct LinkListener {
    local: SocketAddr,
    stopped: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl LinkListener {
    pub fn port(&self) -> u16 {
        self.local.port()
    }
}

impl Drop for LinkListener {
    fn drop(&mut self) {
        self.stopped.store(true, SeqCst);
        // Wake the blocking accept so it drops the listener; wait only if the wake got through (never hang).
        let mut a = self.local;
        if a.ip().is_unspecified() {
            a.set_ip(IpAddr::V4(Ipv4Addr::LOCALHOST));
        }
        let woke = TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_ok();
        if let (true, Some(t)) = (woke, self.thread.take()) {
            let _ = t.join();
        }
    }
}

/// Accepts file links on `bind:port`. `on_link` runs on that link's own thread (it may `run` the link right there).
/// `limiter` is the main port's, so wrong passwords count across both ports.
pub fn listen(bind: IpAddr, port: u16, password: &str, enhanced: bool, limiter: Arc<AuthLimiter>, on_link: impl Fn(FileLink) + Send + Sync + 'static) -> std::io::Result<LinkListener> {
    let listener = TcpListener::bind((bind, port))?;
    let local = listener.local_addr()?;
    let stopped = Arc::new(AtomicBool::new(false));
    let (st, password, on_link) = (stopped.clone(), password.to_string(), Arc::new(on_link));
    let thread = thread::Builder::new().name("MonitorBridge file port".into()).spawn(move || {
        for tcp in listener.incoming() {
            if st.load(SeqCst) {
                return;
            }
            let tcp = match tcp {
                Ok(t) => t,
                Err(e) => {
                    log::error(&format!("file port accept: {e}"));
                    thread::sleep(Duration::from_millis(50)); // an error that keeps coming must not flood the log
                    continue;
                }
            };
            let (password, limiter, on_link) = (password.clone(), limiter.clone(), on_link.clone());
            let r = thread::Builder::new().name("MonitorBridge file link".into()).spawn(move || {
                if let Some(link) = accept(tcp, &password, enhanced, &limiter) {
                    on_link(link);
                }
            });
            if let Err(e) = r {
                log::error(&format!("file link thread: {e}"));
            }
        }
    })?;
    Ok(LinkListener { local, stopped, thread: Some(thread) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::quiet_log;
    use mb_core::protocol::messages::Message;
    use std::net::Ipv4Addr;
    use std::sync::mpsc;

    const LO: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

    fn listener(password: &str, enhanced: bool) -> (LinkListener, mpsc::Receiver<FileLink>) {
        quiet_log();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let l = listen(LO, 0, password, enhanced, Arc::new(AuthLimiter::new(5, Duration::from_secs(180))), move |link| {
            let _ = tx.lock().unwrap().send(link);
        })
        .unwrap();
        (l, rx)
    }

    #[test]
    fn link_hello_names_both_ends_and_carries_messages() {
        let (l, rx) = listener("pw", false);
        let a = open("127.0.0.1", l.port(), "pw", false).expect("opens");
        let b = rx.recv_timeout(Duration::from_secs(10)).expect("accepted");
        let me = mb_win::monitors::computer_name();
        assert_eq!((a.pc_id.as_str(), b.pc_id.as_str()), (me.as_str(), me.as_str()));
        let (tx, got) = mpsc::channel();
        thread::spawn(move || b.run(|m| drop(tx.send(m))));
        let a2 = Arc::new(a);
        let a3 = a2.clone();
        thread::spawn(move || a3.run(|_| {}));
        a2.send(Message::FileRequest([7; 16])).unwrap();
        assert_eq!(got.recv_timeout(Duration::from_secs(5)), Ok(Message::FileRequest([7; 16])));
    }

    #[test]
    fn file_link_wrong_password_is_refused() {
        let (l, rx) = listener("pw", true);
        // The accepting side hangs up on a wrong password, as the main port does.
        assert!(matches!(open("127.0.0.1", l.port(), "wrong", true), Err(LinkError::Auth(AuthError::Dropped | AuthError::WrongPassword))));
        // Enhanced security mode: locked out after five wrong tries, as on the main port.
        for _ in 1..5 {
            assert!(open("127.0.0.1", l.port(), "wrong", true).is_err());
        }
        assert!(open("127.0.0.1", l.port(), "pw", true).is_err(), "blocked even with the right password");
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "no link was handed on");
    }

    #[test]
    fn open_unreachable_fails_within_3s() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // freed: nothing listens
        let t = Instant::now();
        assert!(matches!(open("127.0.0.1", port, "pw", false), Err(LinkError::Unreachable)));
        assert!(t.elapsed() < Duration::from_millis(3500), "{:?}", t.elapsed());
    }

    #[test]
    fn idle_link_closes() {
        let (l, rx) = listener("pw", false);
        let t = Instant::now(); // the idle clock starts when the link is made
        let mut a = open("127.0.0.1", l.port(), "pw", false).unwrap();
        let b = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        thread::spawn(move || b.run(|_| {})); // pings keep flowing; they are not file messages
        a.idle = Duration::from_millis(500);
        a.run(|_| {});
        assert!(a.conn.is_closed());
        assert!(t.elapsed() >= Duration::from_millis(500) && t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    }
}
