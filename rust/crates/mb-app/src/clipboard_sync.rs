//! Clipboard sync between PCs: text, image and files (C# `Shared/ClipboardSync.cs`, plus the paste notices of
//! `UI/TrayContext.OnPaste`). Clipboard work runs on one worker thread (C# used the UI thread), file messages on
//! their own queue thread so disk work never holds up the network read loop that also carries cursor moves.
//! Several PCs: the game PC passes text and images on to the other receivers and tells new-build receivers what
//! another receiver copied (`RelayedOffer`); a receiver fetches those files over a file-only link straight to that PC.

use crate::host::BUILD;
use crate::links::{FileLink, LinkError};
use mb_core::clipboard_echo::ClipboardEcho;
use mb_core::files::progress::TransferProgress;
use mb_core::files::transfer::{FileListOffer, FileTransfer, ListView, RequestResult, EVERY_PC, WAITING_NOTICE};
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::protocol::messages::{Guid16, Message, PcEntry};
use mb_win::clipboard::{self, ClipContent};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;

const NOTHING_OFFERED: &str = "상대 PC에서 복사한 파일이 없어요. 상대 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요.";
/// NOTHING_OFFERED with three PCs or more: no one PC is meant.
const NOTHING_OFFERED_MANY: &str = "다른 PC에서 복사한 파일이 없어요. 가져올 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요.";
pub const UNREACHABLE: &str = "두 PC가 직접 연결되지 않아요. 방화벽에서 Monitor Bridge를 허용해 주세요.";

/// The clipboard as `ClipboardSync` uses it; tests use a fake so the real clipboard is never touched.
pub trait ClipboardPort: Send + Sync {
    /// Files first, then an image, then text. Err: could not open it; Ok(None): nothing we know is on it.
    fn read(&self) -> io::Result<Option<ClipContent>>;
    fn write_text(&self, text: &str) -> io::Result<()>;
    fn write_png(&self, png: &[u8]) -> io::Result<()>;
    /// Calls `on_change` whenever the clipboard changes, until the returned value is dropped.
    fn watch(&self, on_change: Box<dyn Fn() + Send>) -> io::Result<Box<dyn Send + Sync>>;
}

pub struct WinClipboard;

impl ClipboardPort for WinClipboard {
    fn read(&self) -> io::Result<Option<ClipContent>> {
        clipboard::read()
    }
    fn write_text(&self, text: &str) -> io::Result<()> {
        clipboard::write_text(text)
    }
    fn write_png(&self, png: &[u8]) -> io::Result<()> {
        clipboard::write_png(png)
    }
    fn watch(&self, on_change: Box<dyn Fn() + Send>) -> io::Result<Box<dyn Send + Sync>> {
        Ok(Box::new(clipboard::watch(on_change)?))
    }
}

/// A link to another PC: its pc_id ("" = the game PC, seen from a receiver), the link, and whether it runs a build
/// that knows the several-PC messages (only those get them).
pub type Link = (String, Arc<PeerConnection>, bool);
/// Every link to another PC (the game PC has one per receiving PC).
type ConnFn = dyn Fn() -> Vec<Link> + Send + Sync;
/// Opens a file-only link to another receiving PC at that address (`links::open`); receivers only.
pub type Opener = dyn Fn(&str) -> Result<FileLink, LinkError> + Send + Sync;
type Callback<T> = OnceLock<Box<dyn Fn(T) + Send + Sync>>;

/// Why a receiver's speed values stayed on this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptHere {
    /// No link to the main PC.
    NoMain,
    /// The main PC is an older build (no speed messages).
    OldMain,
}

/// A speed change for the app to apply: the mode (fast or not), or the two values (base, fast) to save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedEvent {
    Mode(bool),
    Values(i32, i32),
}

enum Job {
    Changed,
    /// From that PC: put on our clipboard and pass on to the other PCs.
    Text(String, String),
    Png(String, Vec<u8>),
    Saved(Vec<PathBuf>, PathBuf),
    Stop,
}

/// For the file queue thread, in order.
enum FileJob {
    Msg(String, Message),
    /// The link to that PC ended.
    Dropped(String),
    /// A direct link to that PC could not be made.
    Unreachable(String),
    Stop,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_file_message(m: &Message) -> bool {
    matches!(
        m,
        Message::FileRequest(_)
            | Message::FileOfferStart { .. }
            | Message::FileEntry { .. }
            | Message::FileChunk { .. }
            | Message::FileOfferEnd(_)
            | Message::FileCancel(_)
            | Message::PeerSettings { .. }
            | Message::PeerSpeed { .. }
    )
}

/// Where a message for a PC goes: its direct file link, else its link to this PC, else (a receiver asking another
/// receiver for files) a direct link opened for it.
struct Routes {
    conn: Arc<ConnFn>,
    direct: Mutex<Vec<(String, Arc<FileLink>)>>,
    opener: Option<Box<Opener>>,
    /// The game PC's PC list (names; addresses for direct links).
    pcs: Mutex<Vec<PcEntry>>,
    limit_bytes: Arc<dyn Fn() -> u64 + Send + Sync>,
    speed_mbps: Arc<dyn Fn() -> i32 + Send + Sync>,
    file_q: Sender<FileJob>,
    /// This PC is a receiver: its one link ("") is the main PC's.
    receiver: bool,
    /// A receiver's main-PC link that sent a `PcList` (a new build); a later link is new only after its own.
    main_new: Mutex<Option<Arc<PeerConnection>>>,
}

impl Routes {
    fn links(&self) -> Vec<Link> {
        (self.conn)().into_iter().filter(|(_, c, _)| !c.is_closed()).collect()
    }

    fn main(&self, pc: &str) -> Option<Arc<PeerConnection>> {
        self.links().into_iter().find(|(id, _, _)| id == pc).map(|(_, c, _)| c)
    }

    fn direct(&self, pc: &str) -> Option<Arc<FileLink>> {
        lock(&self.direct).iter().find(|(id, l)| id == pc && !l.conn.is_closed()).map(|(_, l)| l.clone())
    }

    fn address(&self, pc: &str) -> Option<String> {
        lock(&self.pcs).iter().find(|p| p.pc_id == pc).map(|p| p.address.clone()).filter(|a| !a.is_empty())
    }

    /// That PC's name when there are three PCs or more.
    fn pc_name(&self, pc: &str) -> Option<String> {
        let pcs = lock(&self.pcs);
        if pcs.len() < 3 {
            return None;
        }
        pcs.iter().find(|p| p.pc_id == pc).map(|p| p.name.clone())
    }

    fn reachable(&self, pc: &str) -> bool {
        self.direct(pc).is_some() || self.main(pc).is_some() || (self.opener.is_some() && self.address(pc).is_some())
    }

    /// A link that knows the several-PC messages: the game PC learns it from `PeerName`; a receiver's one link
    /// ("") is to a new game PC once that sent a `PcList` (older ones never do).
    fn is_new(&self, pc: &str, new_build: bool) -> bool {
        new_build || (self.receiver && pc.is_empty() && self.main("").is_some_and(|c| lock(&self.main_new).as_ref().is_some_and(|n| Arc::ptr_eq(n, &c))))
    }

    fn send(self: &Arc<Self>, to: &str, m: Message) {
        // Old builds do not know the file-list messages: they only go to links that said they are new.
        let new_only = matches!(m, Message::FileListItems { .. } | Message::FileListRemove { .. } | Message::SpeedValues { .. } | Message::SpeedMode { .. });
        if to == EVERY_PC {
            for (id, c, new_build) in self.links() {
                if !new_only || self.is_new(&id, new_build) {
                    let _ = c.send(m.clone());
                }
            }
        } else if let Some(l) = self.direct(to) {
            let _ = l.send(m);
        } else if let Some((id, c, new_build)) = self.links().into_iter().find(|(id, _, _)| id == to) {
            if !new_only || self.is_new(&id, new_build) {
                let _ = c.send(m);
            }
        } else if matches!(m, Message::FileRequest(_)) && self.opener.is_some() {
            self.open_and_send(to, m);
        }
        // else the link is gone: the transfer ends through its disconnect
    }

    fn send_bulk(&self, to: &str, m: Message) -> io::Result<()> {
        match (self.direct(to), self.main(to)) {
            (Some(l), _) => l.send_bulk(m).map_err(io::Error::other),
            (None, Some(c)) => c.send_bulk(m).map_err(io::Error::other),
            (None, None) => Err(io::Error::other("연결이 끊겼어요")),
        }
    }

    /// Opens a file link to `to` off the caller's thread (FileTransfer holds its lock), then sends `first` on it.
    fn open_and_send(self: &Arc<Self>, to: &str, first: Message) {
        let (me, to) = (self.clone(), to.to_string());
        let r = thread::Builder::new().name("MonitorBridge file link".into()).spawn(move || {
            let link = match me.address(&to) {
                Some(a) => (me.opener.as_ref().expect("checked"))(&a).map_err(|e| format!("{a}: {e:?}")),
                None => Err("no address".to_string()),
            };
            // Another PC at that address now (DHCP moved it): not the PC the files are on.
            let link = link.and_then(|l| {
                if l.pc_id == to {
                    return Ok(l);
                }
                l.close();
                Err(format!("answered as {}", l.pc_id))
            });
            match link {
                Ok(l) => me.run_link(to, Arc::new(l), Some(first)),
                Err(e) => {
                    log::info(&format!("file link to {to}: {e}"));
                    let _ = me.file_q.send(FileJob::Unreachable(to));
                }
            }
        });
        if let Err(e) = r {
            log::error(&format!("file link thread: {e}"));
        }
    }

    /// Runs a direct file link to `pc` until it ends (blocks). Each side first tells its copy and speed limits.
    fn run_link(&self, pc: String, link: Arc<FileLink>, first: Option<Message>) {
        {
            let mut d = lock(&self.direct);
            d.retain(|(id, l)| id != &pc || !l.conn.is_closed());
            d.push((pc.clone(), link.clone()));
        }
        let _ = link.send(Message::PeerSettings { file_limit_mb: ((self.limit_bytes)() >> 20) as i32 });
        let _ = link.send(Message::PeerSpeed { mbps: (self.speed_mbps)() });
        if let Some(m) = first {
            let _ = link.send(m);
        }
        let q = self.file_q.clone();
        link.run(|m| {
            // Only file traffic belongs on a file link.
            if is_file_message(&m) {
                let _ = q.send(FileJob::Msg(pc.clone(), m));
            }
        });
        let last = {
            let mut d = lock(&self.direct);
            d.retain(|(_, l)| !Arc::ptr_eq(l, &link));
            !d.iter().any(|(id, _)| id == &pc)
        };
        if last {
            let _ = self.file_q.send(FileJob::Dropped(pc));
        }
    }

    /// The idle timer must not close a link a transfer still runs or waits on.
    fn keep_open(&self, pcs: &[String]) {
        for (id, l) in lock(&self.direct).iter() {
            if pcs.contains(id) {
                l.keep_alive();
            }
        }
    }

    fn close_all(&self) {
        for (_, l) in lock(&self.direct).drain(..) {
            l.close();
        }
    }
}

/// What the clipboard worker thread needs.
struct Inner {
    port: Arc<dyn ClipboardPort>,
    routes: Arc<Routes>,
    echo: ClipboardEcho,
    files: FileTransfer,
    on_saved: Callback<(Vec<PathBuf>, PathBuf)>,
}

impl Inner {
    /// To every link but the one it came from (`from`: None = our own copy). A receiver's only link is the game
    /// PC's, so it never passes on what the game PC sent.
    fn pass_on(&self, from: Option<&str>, m: Message) {
        for (id, c, _) in self.routes.links().into_iter().filter(|(id, _, _)| Some(id.as_str()) != from) {
            if let Err(e) = c.send_bulk(m.clone()) {
                log::error(&format!("clipboard to {id}: {e}"));
            }
        }
    }

    fn on_local_change(&self) {
        let content = match self.port.read() {
            Ok(Some(c)) => c,
            Ok(None) => {
                // Cleared, or something we cannot send: the copied files are no longer on offer (C# ClipboardSync).
                self.files.withdraw();
                return;
            }
            Err(_) => return, // busy: keep what is on offer
        };
        // Files are only announced; they travel when the other PC asks (right-click paste). Offered even while
        // disconnected, so the offer is re-sent on reconnect.
        if let ClipContent::Files(paths) = &content {
            self.files.offer(paths);
            return;
        }
        // Anything else now on the clipboard means the copied files are no longer what is on offer.
        self.files.withdraw();
        let (echo, m) = match content {
            ClipContent::Png(png) => (self.echo.is_echo(&png), Message::ClipboardImage(png)),
            ClipContent::Text(text) => (self.echo.is_echo(text.as_bytes()), Message::ClipboardText(text)),
            ClipContent::Files(_) => return,
        };
        if !echo {
            self.pass_on(None, m);
        }
    }

    // Marked before writing: our own write comes back as a change on this same thread right after. What came from
    // one PC was already passed on to the others, so that change is never sent anywhere.
    fn set_text(&self, from: &str, text: String) {
        self.echo.mark_received(text.as_bytes());
        if let Err(e) = self.port.write_text(&text) {
            log::error(&format!("clipboard: {e}"));
        }
        self.pass_on(Some(from), Message::ClipboardText(text));
    }

    fn set_image(&self, from: &str, png: Vec<u8>) {
        self.echo.mark_received(&png);
        if let Err(e) = self.port.write_png(&png) {
            log::error(&format!("clipboard: {e}")); // not a valid image, or the clipboard stayed busy
        }
        self.pass_on(Some(from), Message::ClipboardImage(png));
    }
}

/// Once at app start, before any service: removes half-received files a crash left behind (C# did this in every
/// FileTransfer it made; here it runs once, after the single-instance check, so it never hits a running transfer).
pub fn startup_cleanup() {
    FileTransfer::new(
        Box::new(|| 0),
        String::new(),
        Box::new(|_| {}),
        Box::new(|_, _| {}),
        Box::new(|_, _| {}),
        Box::new(|_, _| Ok(())),
        Box::new(|| 0),
        Box::new(|_| false),
    )
    .startup_cleanup(&mb_core::files::transfer::temp_root());
}

pub struct ClipboardSync {
    inner: Arc<Inner>,
    jobs: Sender<Job>,
    file_q: Sender<FileJob>,
    /// The links seen by the last `check_links`.
    known: Mutex<Vec<(String, Arc<PeerConnection>)>>,
    notify: Arc<dyn Fn(&str) + Send + Sync>,
    /// (fast, base, fast value) as the main PC last set them; it tells joining receivers.
    speed: Mutex<(bool, i32, i32)>,
    /// A receiver's values for the main PC once it links (`queue_speed_values`).
    pending_values: Mutex<Option<(i32, i32)>>,
    on_speed: Callback<SpeedEvent>,
    _watch: Option<Box<dyn Send + Sync>>,
}

impl ClipboardSync {
    /// `peer_name`: "메인컴" or "서브컴퓨터", the other PC as people call it in notices (with two PCs).
    /// `limit_bytes` and `speed_mbps` are read when used, so a saved setting applies at once.
    /// `opener`: on a receiver, opens file links to other receivers; None on the game PC.
    /// `receiver`: this PC is a receiver (its one link is the main PC's).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        receiver: bool,
        conn: Box<ConnFn>,
        limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        peer_name: &str,
        notify: Box<dyn Fn(&str) + Send + Sync>,
        opener: Option<Box<Opener>>,
    ) -> ClipboardSync {
        Self::build(receiver, Arc::new(WinClipboard), conn, limit_bytes, speed_mbps, peer_name, notify, opener, None)
    }

    /// `staging_record`: where FileTransfer notes receiving folders (None = the real `%AppData%` one).
    #[allow(clippy::too_many_arguments)]
    fn build(
        receiver: bool,
        port: Arc<dyn ClipboardPort>,
        conn: Box<ConnFn>,
        limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        peer_name: &str,
        notify: Box<dyn Fn(&str) + Send + Sync>,
        opener: Option<Box<Opener>>,
        staging_record: Option<PathBuf>,
    ) -> ClipboardSync {
        let limit_bytes: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::from(limit_bytes);
        let speed_mbps: Arc<dyn Fn() -> i32 + Send + Sync> = Arc::from(speed_mbps);
        let notify: Arc<dyn Fn(&str) + Send + Sync> = Arc::from(notify);
        let (jobs, jobs_rx) = mpsc::channel();
        // shortcut: unbounded, relies on disk being faster than the LAN (as C#); bound it if slow disks show memory growth.
        let (file_q, file_rx) = mpsc::channel::<FileJob>();
        let routes = Arc::new(Routes {
            conn: Arc::from(conn),
            direct: Mutex::new(Vec::new()),
            opener,
            pcs: Mutex::new(Vec::new()),
            limit_bytes: limit_bytes.clone(),
            speed_mbps: speed_mbps.clone(),
            file_q: file_q.clone(),
            receiver,
            main_new: Mutex::new(None),
        });
        // FileTransfer runs these under its lock: none of them calls back into it, none waits on the network
        // except `send_bulk` on its own sender thread.
        let (l, n, j, s) = (limit_bytes.clone(), notify.clone(), jobs.clone(), speed_mbps.clone());
        let (r1, r2, r3, r4) = (routes.clone(), routes.clone(), routes.clone(), routes.clone());
        let mut files = FileTransfer::new(
            Box::new(move || l()),
            peer_name.to_string(),
            Box::new(move |t| n(t)),
            Box::new(move |paths, dest| {
                let _ = j.send(Job::Saved(paths, dest));
            }),
            Box::new(move |to, m| r1.send(to, m)),
            Box::new(move |to, m| r2.send_bulk(to, m)),
            Box::new(move || s()),
            Box::new(move |pc| r3.reachable(pc)),
        )
        .with_pc_names(Box::new(move |pc| r4.pc_name(pc)));
        if let Some(p) = staging_record {
            files = files.with_staging_record(p);
        }
        let inner = Arc::new(Inner { port, routes, echo: ClipboardEcho::new(), files, on_saved: OnceLock::new() });

        let w = inner.clone();
        thread::spawn(move || {
            for job in jobs_rx {
                match job {
                    Job::Stop => break,
                    Job::Changed => w.on_local_change(),
                    Job::Text(from, t) => w.set_text(&from, t),
                    Job::Png(from, p) => w.set_image(&from, p),
                    Job::Saved(paths, dest) => {
                        if let Some(cb) = w.on_saved.get() {
                            cb((paths, dest));
                        }
                    }
                }
            }
        });
        let (f, n) = (inner.files.clone(), notify.clone());
        thread::spawn(move || {
            for job in file_rx {
                match job {
                    FileJob::Stop => break,
                    FileJob::Msg(from, Message::PeerSettings { file_limit_mb }) => f.set_peer_limit_mb(&from, Some(file_limit_mb)),
                    FileJob::Msg(from, Message::PeerSpeed { mbps }) => f.set_peer_speed_mbps(&from, Some(mbps)),
                    FileJob::Msg(from, m) => f.on_message(&from, m),
                    FileJob::Dropped(pc) => f.on_disconnected(&pc),
                    // After the request is cleared, so a paste right after the notice is not "busy".
                    FileJob::Unreachable(pc) => {
                        f.on_disconnected(&pc);
                        n(UNREACHABLE);
                    }
                }
            }
        });
        let j = jobs.clone();
        let watch = match inner.port.watch(Box::new(move || {
            let _ = j.send(Job::Changed);
        })) {
            Ok(w) => Some(w),
            Err(e) => {
                log::error(&format!("clipboard: could not listen for changes: {e}"));
                None
            }
        };
        ClipboardSync { inner, jobs, file_q, known: Mutex::new(Vec::new()), notify, speed: Mutex::new((false, 0, 0)), pending_values: Mutex::new(None), on_speed: OnceLock::new(), _watch: watch }
    }

    /// Messages from the PC `from` (its link's pc_id), on that link's network thread.
    pub fn on_message(&self, from: &str, m: Message) {
        match m {
            Message::ClipboardText(t) => {
                let _ = self.jobs.send(Job::Text(from.into(), t));
            }
            Message::ClipboardImage(p) => {
                let _ = self.jobs.send(Job::Png(from.into(), p));
            }
            Message::FileListOffer { .. } | Message::FileListItems { .. } => {
                // The game PC tells the other new-build receivers what this one copied (a receiver has no others),
                // the list right after its offer as it came. Only a new-build, named sender: an older build has no
                // file port to fetch from, and "" is unnamed (on a receiver, "" is the game PC itself).
                let links = self.inner.routes.links();
                if !from.is_empty() && links.iter().any(|(id, _, new)| *new && id == from) {
                    let relayed = match &m {
                        Message::FileListOffer { id, count, total_bytes, first_name } => {
                            Message::RelayedOffer { from_pc_id: from.into(), id: *id, count: *count, total_bytes: *total_bytes, first_name: first_name.clone() }
                        }
                        Message::FileListItems { id, items, more, .. } => Message::FileListItems { from_pc_id: from.into(), id: *id, items: items.clone(), more: *more },
                        _ => unreachable!(),
                    };
                    for (_, c, _) in links.into_iter().filter(|(id, _, new)| *new && id != from) {
                        let _ = c.send(relayed.clone());
                    }
                }
                // Items name their PC in `from_pc_id` when relayed; FileTransfer files them under it.
                let _ = self.file_q.send(FileJob::Msg(from.into(), m));
            }
            // On the game PC, a receiver asks for another receiver's list: passed on to that PC as it is.
            Message::FileListRemove { ref owner_pc_id, .. } if !from.is_empty() && !owner_pc_id.is_empty() => {
                let owner = owner_pc_id.clone();
                self.inner.routes.send(&owner, m);
            }
            Message::FileListRemove { .. } => {
                let _ = self.file_q.send(FileJob::Msg(from.into(), m));
            }
            Message::RelayedOffer { from_pc_id, id, count, total_bytes, first_name } => {
                let offer = Message::FileListOffer { id, count, total_bytes, first_name };
                let _ = self.file_q.send(FileJob::Msg(from_pc_id, offer));
            }
            m if is_file_message(&m) => {
                let _ = self.file_q.send(FileJob::Msg(from.into(), m));
            }
            Message::SpeedMode { .. } | Message::SpeedValues { .. } => self.on_speed_message(from, m),
            _ => {}
        }
    }

    // ---- speed modes: the main PC decides, every new-build PC follows ----

    /// A receiver takes speed changes only from the main PC; the main PC takes a receiver's, applies it and sends
    /// it to every new-build PC (back to the sender too, as its confirmation).
    fn on_speed_message(&self, from: &str, m: Message) {
        let routes = &self.inner.routes;
        if routes.receiver != from.is_empty() {
            return;
        }
        let e = match m {
            Message::SpeedMode { fast } => SpeedEvent::Mode(fast),
            Message::SpeedValues { base_mbps, fast_mbps } => SpeedEvent::Values(base_mbps, fast_mbps),
            _ => return,
        };
        self.apply_speed(e);
        if !routes.receiver {
            routes.send(EVERY_PC, m);
        }
    }

    fn apply_speed(&self, e: SpeedEvent) {
        {
            let mut s = lock(&self.speed);
            match e {
                SpeedEvent::Mode(f) => s.0 = f,
                SpeedEvent::Values(b, f) => (s.1, s.2) = (b, f),
            }
        }
        if let Some(cb) = self.on_speed.get() {
            cb(e);
        }
    }

    /// A receiver linked to a new-build main PC: its changes go there and come back from it to every PC.
    fn via_main(&self) -> bool {
        let r = &self.inner.routes;
        r.receiver && r.main("").is_some() && r.is_new("", false)
    }

    /// Fast or base mode, from this PC (transfer window, tray, hotkey, Stream Deck). The desired state, not a
    /// toggle. Applied through `on_speed`: at once on the main PC or a receiver without one, else when the main
    /// PC sends it back.
    pub fn set_speed_mode(&self, fast: bool) {
        let m = Message::SpeedMode { fast };
        if self.via_main() {
            return self.inner.routes.send("", m);
        }
        self.apply_speed(SpeedEvent::Mode(fast));
        if !self.inner.routes.receiver {
            self.inner.routes.send(EVERY_PC, m);
        }
    }

    /// The two values saved in this PC's settings (the app applied them here already; clamped to 0..=1000 as the
    /// decoder takes them). Err on a receiver without a new-build main PC: they stay on this PC.
    pub fn send_speed_values(&self, base: i32, fast: i32) -> Result<(), KeptHere> {
        let clamp = |v: i32| v.clamp(0, crate::settings_view::MAX_SPEED_MBPS);
        let (base, fast) = (clamp(base), clamp(fast));
        let m = Message::SpeedValues { base_mbps: base, fast_mbps: fast };
        if self.via_main() {
            self.inner.routes.send("", m);
            return Ok(());
        }
        {
            let mut s = lock(&self.speed);
            (s.1, s.2) = (base, fast);
        }
        if self.inner.routes.receiver {
            return Err(if self.inner.routes.main("").is_some() { KeptHere::OldMain } else { KeptHere::NoMain });
        }
        self.inner.routes.send(EVERY_PC, m);
        Ok(())
    }

    /// The main PC, when its PC list changes (a new-build receiver just named itself): every new-build PC gets the
    /// values and the mode.
    pub fn share_speed(&self) {
        let (fast, base, fast_mbps) = *lock(&self.speed);
        self.inner.routes.send(EVERY_PC, Message::SpeedValues { base_mbps: base, fast_mbps });
        self.inner.routes.send(EVERY_PC, Message::SpeedMode { fast });
    }

    /// A receiver's values saved with new connection settings (the link restarts): sent to the main PC once it
    /// says it is a new build (its first `PcList`), so they are not lost to the main PC's on joining. No-op on the
    /// main PC (it started with them).
    pub fn queue_speed_values(&self, base: i32, fast: i32) {
        if self.via_main() {
            let _ = self.send_speed_values(base, fast);
        } else if self.inner.routes.receiver {
            *lock(&self.pending_values) = Some((base, fast));
        }
    }

    /// Speed changes for the app to apply (on the thread that got them).
    pub fn on_speed(&self, cb: impl Fn(SpeedEvent) + Send + Sync + 'static) {
        let _ = self.on_speed.set(Box::new(cb));
    }

    /// The main PC's name: the PC list's first entry (a receiver hears it in `PcList`).
    pub fn main_name(&self) -> Option<String> {
        lock(&self.inner.routes.pcs).first().map(|p| p.name.clone()).filter(|n| !n.is_empty())
    }

    /// The game PC's PC list (from `PcList` on a receiver; what it sends, on the game PC).
    pub fn set_pcs(&self, pcs: Vec<PcEntry>) {
        let routes = &self.inner.routes;
        // The receiver's connection is in place before its read loop hands over the `PcList` (receiver.rs).
        let main = routes.main("").filter(|_| routes.receiver && !pcs.is_empty());
        let first = main.is_some_and(|c| {
            let mut n = lock(&routes.main_new);
            let first = !n.as_ref().is_some_and(|n| Arc::ptr_eq(n, &c));
            *n = Some(c);
            first
        });
        *lock(&routes.pcs) = pcs;
        if first {
            let pending = lock(&self.pending_values).take();
            if let Some((base, fast)) = pending {
                let _ = self.send_speed_values(base, fast);
            }
        }
    }

    /// A receiver's `PcList`: an offer relayed from a PC no longer in it (gone offline) can't be fetched, so it is
    /// dropped and a paste says nothing is on offer. ("" is the game PC itself.) The game PC keeps its own rule:
    /// an offer stays until that PC re-announces.
    pub fn on_pc_list(&self, pcs: Vec<PcEntry>) {
        if let Some((pc, _)) = self.inner.files.pending().filter(|(pc, _)| !pc.is_empty() && !pcs.iter().any(|p| p.pc_id == *pc)) {
            let none = Message::FileListOffer { id: [0; 16], count: 0, total_bytes: 0, first_name: String::new() };
            let _ = self.file_q.send(FileJob::Msg(pc, none)); // clears only that PC's offer, in order with its messages
        }
        self.set_pcs(pcs);
    }

    /// A file link another receiver opened to this PC; runs it here until it ends (call on the link's own thread).
    /// Only a receiver of the game PC's PC list (not the game PC, the list's first entry) may link here.
    pub fn on_file_link(&self, link: FileLink) {
        let pc = link.pc_id.clone();
        let known = !pc.is_empty() && lock(&self.inner.routes.pcs).iter().skip(1).any(|p| p.pc_id == pc);
        if !known {
            log::info(&format!("file link from {pc:?}: not a receiver in the PC list; closed"));
            return link.close();
        }
        self.inner.routes.run_link(pc, Arc::new(link), None);
    }

    fn settings_to(&self, c: &PeerConnection) {
        let _ = c.send(Message::Hello { build: BUILD.into() });
        let _ = c.send(Message::PeerSettings { file_limit_mb: ((self.inner.routes.limit_bytes)() >> 20) as i32 });
        let _ = c.send(Message::PeerSpeed { mbps: (self.inner.routes.speed_mbps)() });
    }

    /// Tells every PC our build, copy limit and speed limit (C# `SendSettings`, same order) and re-sends our file
    /// offer; call when the settings change. New links get the same from `check_links`.
    pub fn send_settings(&self) {
        let links = self.inner.routes.links();
        if links.is_empty() {
            return;
        }
        for (_, c, _) in &links {
            self.settings_to(c);
        }
        self.inner.files.reannounce(EVERY_PC);
    }

    /// Tells every PC our new speed limit only (a speed mode or value change): no `Hello` and no re-announced
    /// offer, which would make another PC's older list look newer.
    pub fn send_speed(&self) {
        let m = Message::PeerSpeed { mbps: (self.inner.routes.speed_mbps)() };
        for (_, c, _) in self.inner.routes.links() {
            let _ = c.send(m.clone());
        }
    }

    /// Call every second: a link that went away ends that PC's transfers (with a notice); a new one gets our
    /// settings and file offer, which the other PC forgot when its link dropped. True when the links changed.
    pub fn check_links(&self) -> bool {
        let now = self.inner.routes.links();
        let (gone, new) = {
            let mut known = lock(&self.known);
            let gone: Vec<String> = known.iter().filter(|(_, c)| !now.iter().any(|(_, n, _)| Arc::ptr_eq(c, n))).map(|(id, _)| id.clone()).collect();
            let new: Vec<Link> = now.iter().filter(|(_, n, _)| !known.iter().any(|(_, c)| Arc::ptr_eq(c, n))).cloned().collect();
            *known = now.iter().map(|(id, c, _)| (id.clone(), c.clone())).collect();
            (gone, new)
        };
        for pc in &gone {
            let _ = self.file_q.send(FileJob::Dropped(pc.clone()));
        }
        for (pc, c, _) in &new {
            self.settings_to(c);
            self.inner.files.reannounce(pc);
        }
        self.inner.routes.keep_open(&self.inner.files.busy_with());
        !gone.is_empty() || !new.is_empty()
    }

    /// Right-click "붙여넣기" landed here with the folder it was used on (C# `TrayContext.OnPaste`).
    /// `confirm` asks the person (the paste confirmation window) with the name of the PC the files are on; false
    /// stops quietly.
    pub fn paste_into(&self, folder: &Path, confirm: impl FnOnce(&str, &FileListOffer) -> bool) {
        if !folder.is_dir() {
            // Quick access, libraries and similar views pass a virtual location, not a folder.
            return (self.notify)("이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.");
        }
        let nothing = if self.many() { NOTHING_OFFERED_MANY } else { NOTHING_OFFERED };
        let Some((from, offer)) = self.inner.files.pending() else { return (self.notify)(nothing) };
        let peer = self.inner.files.peer_label(&from);
        let name = self.pc_name(&from);
        if !confirm(&peer, &offer) {
            return;
        }
        let notice = match self.inner.files.request(folder, offer.id) {
            RequestResult::Started => return,
            RequestResult::Queued => WAITING_NOTICE.to_string(),
            RequestResult::Changed => format!("그 사이에 {}에서 다른 파일을 복사했어요. 다시 우클릭해서 가져와 주세요.", name.as_deref().unwrap_or("상대 PC")),
            RequestResult::NotConnected => match &name {
                Some(n) => format!("{n}: 연결되어 있지 않아서 가져올 수 없어요. 연결된 뒤에 다시 가져와 주세요."),
                None => format!("{peer}: 연결되어 있지 않아서 가져올 수 없어요. 연결된 뒤에 다시 가져와 주세요."),
            },
            RequestResult::Busy => match &name {
                Some(n) => format!("{n}의 파일은 이미 주고받는 중이거나 기다리고 있어요. 끝나거나 취소한 뒤에 다시 가져와 주세요."),
                None => "이미 파일을 주고받는 중이에요. 끝나거나 취소한 뒤에 다시 가져와 주세요.".to_string(),
            },
            RequestResult::TooBig => "파일이 복사 한도보다 커서 가져올 수 없어요. 두 PC 설정의 파일 복사 한도를 확인해 주세요.".to_string(),
            RequestResult::NothingOffered => nothing.to_string(),
        };
        (self.notify)(&notice);
    }

    /// Three PCs or more in the game PC's list: notices name the PC instead of "상대 PC"/"서브컴퓨터".
    fn many(&self) -> bool {
        lock(&self.inner.routes.pcs).len() >= 3
    }

    /// That PC's name with three PCs or more; `None` with two (the texts stay as they were).
    pub fn pc_name(&self, pc: &str) -> Option<String> {
        self.inner.routes.pc_name(pc)
    }

    /// This PC as the transfer window names it with three PCs or more (`own`: this PC's pc_id); `None` with two.
    pub fn own_label(&self, own: &str) -> Option<String> {
        let pcs = lock(&self.inner.routes.pcs);
        (pcs.len() >= 3).then(|| pcs.iter().find(|p| p.pc_id == own).map_or("이 PC".into(), |p| p.name.clone()))
    }

    pub fn progress(&self) -> Option<TransferProgress> {
        self.inner.files.progress()
    }
    #[cfg(test)]
    pub fn pending(&self) -> Option<(String, FileListOffer)> {
        self.inner.files.pending()
    }
    pub fn cancel_all(&self) -> bool {
        self.inner.files.cancel_all()
    }

    /// The copied-file list to show (this PC's, or the latest another PC copied).
    pub fn list_view(&self) -> Option<ListView> {
        self.inner.files.list_view()
    }

    /// Removes item `index` from list `id` (`owner` as in `ListView`).
    pub fn remove_item(&self, owner: Option<&str>, id: Guid16, index: i32) {
        match owner {
            // A receiver has no link of its own to another receiver's list: it asks through the game PC ("").
            Some(pc) if !pc.is_empty() && self.inner.routes.main(pc).is_none() => {
                self.inner.routes.send("", Message::FileListRemove { owner_pc_id: pc.into(), id, index })
            }
            _ => self.inner.files.remove_item(owner, id, index),
        }
    }

    // shortcut: with 3+ PCs the tray and settings show the first linked PC's limits only; show each PC's in the PC table if people ask.
    fn first_pc(&self) -> Option<String> {
        self.inner.routes.links().into_iter().next().map(|(id, _, _)| id)
    }
    pub fn peer_limit_mb(&self) -> Option<i32> {
        self.inner.files.peer_limit_mb(&self.first_pc()?)
    }
    pub fn peer_speed_mbps(&self) -> Option<i32> {
        self.inner.files.peer_speed_mbps(&self.first_pc()?)
    }

    /// Files fetched from the peer were saved: final paths and their folder. Runs on the clipboard worker thread.
    pub fn on_saved(&self, cb: impl Fn((Vec<PathBuf>, PathBuf)) + Send + Sync + 'static) {
        let _ = self.inner.on_saved.set(Box::new(cb));
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Stop);
        let _ = self.file_q.send(FileJob::Stop); // the routes keep a sender, so the queue would never end by itself
        self.inner.routes.close_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{peer_dll, quiet_log};
    use crate::links::{self, LinkError};
    use mb_core::net::auth_limiter::AuthLimiter;
    use mb_core::net::secure_channel::SecureChannel;
    use std::io::{BufRead, BufReader};
    use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicI32, AtomicU64, Ordering::SeqCst};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const PING: Duration = Duration::from_secs(2);
    const TIMEOUT: Duration = Duration::from_secs(6);
    const DISCONNECTED: &str = "연결이 끊겨서 파일 전송이 멈췄어요. 다시 가져와 주세요.";

    /// Stands in for the Windows clipboard: a write is seen as a change, as the real listener would.
    #[derive(Default)]
    struct FakeClip {
        content: Mutex<Option<ClipContent>>,
        writes: Mutex<Vec<ClipContent>>,
        on_change: Mutex<Option<Box<dyn Fn() + Send>>>,
    }

    impl FakeClip {
        fn copy(&self, c: ClipContent) {
            *self.content.lock().unwrap() = Some(c);
            self.changed();
        }
        fn clear(&self) {
            *self.content.lock().unwrap() = None;
            self.changed();
        }
        fn changed(&self) {
            if let Some(f) = self.on_change.lock().unwrap().as_ref() {
                f();
            }
        }
        fn writes(&self) -> Vec<ClipContent> {
            self.writes.lock().unwrap().clone()
        }
        fn put(&self, c: ClipContent) -> io::Result<()> {
            self.writes.lock().unwrap().push(c.clone());
            self.copy(c);
            Ok(())
        }
    }

    impl ClipboardPort for FakeClip {
        fn read(&self) -> io::Result<Option<ClipContent>> {
            Ok(self.content.lock().unwrap().clone())
        }
        fn write_text(&self, text: &str) -> io::Result<()> {
            self.put(ClipContent::Text(text.into()))
        }
        fn write_png(&self, png: &[u8]) -> io::Result<()> {
            self.put(ClipContent::Png(png.to_vec()))
        }
        fn watch(&self, on_change: Box<dyn Fn() + Send>) -> io::Result<Box<dyn Send + Sync>> {
            *self.on_change.lock().unwrap() = Some(on_change);
            Ok(Box::new(()))
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!("mb-clip-{tag}-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// One PC: a ClipboardSync on a fake clipboard, its links, a temp folder, and what it was told and shown.
    struct Side {
        sync: Arc<ClipboardSync>,
        clip: Arc<FakeClip>,
        slot: Arc<Mutex<Vec<Link>>>,
        notices: Arc<Mutex<Vec<String>>>,
        /// Every message that came in on its links.
        got: Arc<Mutex<Vec<Message>>>,
        saved: mpsc::Receiver<(Vec<PathBuf>, PathBuf)>,
        speed: Arc<AtomicI32>,
        dir: PathBuf,
    }

    impl Drop for Side {
        fn drop(&mut self) {
            for (_, c, _) in self.slot.lock().unwrap().drain(..) {
                c.close();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn side_with(peer_name: &str, opener: Option<Box<Opener>>) -> Side {
        quiet_log();
        let (clip, slot, notices, speed, dir) = (Arc::new(FakeClip::default()), Arc::new(Mutex::new(Vec::<Link>::new())), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicI32::new(0)), temp_dir("side"));
        let (s, n, sp) = (slot.clone(), notices.clone(), speed.clone());
        let sync = ClipboardSync::build(
            peer_name == "메인컴", // a receiver calls the other PC 메인컴
            clip.clone(),
            Box::new(move || s.lock().unwrap().clone()),
            Box::new(|| 1 << 30),
            Box::new(move || sp.load(SeqCst)),
            peer_name,
            Box::new(move |t| n.lock().unwrap().push(t.to_string())),
            opener,
            Some(dir.join("receiving.txt")),
        );
        let (tx, saved) = mpsc::channel();
        sync.on_saved(move |s| {
            let _ = tx.send(s);
        });
        Side { sync: Arc::new(sync), clip, slot, notices, got: Arc::default(), saved, speed, dir }
    }

    fn side(peer_name: &str) -> Side {
        side_with(peer_name, None)
    }

    /// Runs `conn` for `side` as its link to `pc_id`, handing every message to its ClipboardSync.
    fn attach(side: &Side, pc_id: &str, conn: Arc<PeerConnection>, new_build: bool) {
        side.slot.lock().unwrap().push((pc_id.into(), conn.clone(), new_build));
        let (s, got, id) = (side.sync.clone(), side.got.clone(), pc_id.to_string());
        thread::spawn(move || {
            conn.run(|m| {
                got.lock().unwrap().push(m.clone());
                s.on_message(&id, m)
            })
        });
    }

    /// Links the game PC `game` (which calls the receiver `rx_id`) and the receiver `rx` over loopback, then each
    /// notices the new link as the tray's tick does (settings and file offer go over).
    fn connect(game: &Side, rx_id: &str, rx: &Side, new_build: bool) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = thread::spawn(move || SecureChannel::accept(l.accept().unwrap().0, "pw", false).unwrap());
        let ca = SecureChannel::connect(TcpStream::connect(addr).unwrap(), "pw", false).unwrap();
        let cb = server.join().unwrap();
        attach(game, rx_id, PeerConnection::new(ca, PING, TIMEOUT), new_build);
        attach(rx, "", PeerConnection::new(cb, PING, TIMEOUT), false);
        game.sync.check_links();
        rx.sync.check_links();
    }

    fn link(a: &Side, b: &Side) {
        connect(a, "RX", b, false);
    }

    /// The game PC `a` and one receiving PC `b`, as with two PCs today.
    fn pair() -> (Side, Side) {
        let (a, b) = (side("서브컴퓨터"), side("메인컴"));
        link(&a, &b);
        (a, b)
    }

    fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(Instant::now() < until, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn offer_of(s: &Side) -> Option<FileListOffer> {
        s.sync.pending().map(|(_, o)| o)
    }

    #[test]
    fn text_roundtrip() {
        let (a, b) = pair();
        a.clip.copy(ClipContent::Text("한글 text 😀".into()));
        wait_for("text", || (b.clip.writes() == [ClipContent::Text("한글 text 😀".into())]).then_some(()));
    }

    #[test]
    fn png_roundtrip() {
        let (a, b) = pair();
        let png: Vec<u8> = [0x89, b'P', b'N', b'G'].into_iter().chain((0..200_000).map(|i| i as u8)).collect(); // larger than one fragment
        a.clip.copy(ClipContent::Png(png.clone()));
        wait_for("image", || (b.clip.writes() == [ClipContent::Png(png.clone())]).then_some(()));
    }

    #[test]
    fn echo_not_resent() {
        let (a, b) = pair();
        a.clip.copy(ClipContent::Text("hi".into()));
        wait_for("text", || (!b.clip.writes().is_empty()).then_some(()));
        // b's write showed up as a clipboard change there; it must not come back to a.
        thread::sleep(Duration::from_millis(300));
        assert!(a.clip.writes().is_empty());
        // A new copy on b still goes over.
        b.clip.copy(ClipContent::Text("bye".into()));
        wait_for("reply", || (a.clip.writes() == [ClipContent::Text("bye".into())]).then_some(()));
    }

    #[test]
    fn files_offer_request_and_save_korean_names() {
        let (a, b) = pair();
        let src = a.dir.join("편집용 영상.mp4");
        std::fs::write(&src, b"video bytes").unwrap();
        a.clip.copy(ClipContent::Files(vec![src]));
        let offer = wait_for("offer", || offer_of(&b));
        assert_eq!((offer.count, offer.total_bytes, offer.first_name.as_str()), (1, 11, "편집용 영상.mp4"));
        let dest = b.dir.join("받은 곳");
        std::fs::create_dir_all(&dest).unwrap();
        let mut asked = None;
        b.sync.paste_into(&dest, |peer, o| {
            asked = Some((peer.to_string(), o.first_name.clone()));
            true
        });
        assert_eq!(asked, Some(("메인컴".to_string(), "편집용 영상.mp4".to_string())));
        let (paths, folder) = b.saved.recv_timeout(Duration::from_secs(10)).expect("saved");
        assert_eq!((paths, folder), (vec![dest.join("편집용 영상.mp4")], dest.clone()));
        assert_eq!(std::fs::read(dest.join("편집용 영상.mp4")).unwrap(), b"video bytes");
    }

    #[test]
    fn clearing_the_clipboard_withdraws_the_file_offer() {
        let (a, b) = pair();
        let src = a.dir.join("a.txt");
        std::fs::write(&src, b"x").unwrap();
        a.clip.copy(ClipContent::Files(vec![src]));
        wait_for("offer", || offer_of(&b));
        a.clip.clear();
        wait_for("withdrawn", || b.sync.pending().is_none().then_some(()));
    }

    #[test]
    fn paste_notices_match_csharp() {
        let (_a, b) = pair();
        b.sync.paste_into(&b.dir.join("없는 폴더"), |_, _| panic!("not asked"));
        b.sync.paste_into(&b.dir, |_, _| panic!("not asked"));
        assert_eq!(*b.notices.lock().unwrap(), ["이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.", NOTHING_OFFERED]);
        assert_eq!((b.sync.pc_name("RX1"), b.sync.own_label("RX1")), (None, None)); // two PCs: texts as they were
    }

    #[test]
    fn three_pcs_name_the_pc_in_paste_notices() {
        let (_game, rx1, rx2, offer) = three(Box::new(|_| Err(LinkError::Unreachable)));
        assert_eq!(rx2.sync.pc_name("RX1").as_deref(), Some("편집 PC"));
        assert_eq!(rx2.sync.own_label("RX2").as_deref(), Some("채팅 PC"));
        assert_eq!(rx2.sync.own_label("ELSE").as_deref(), Some("이 PC"));
        // Copied again while the question was open: the notice names the PC.
        let dest = rx2.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        rx2.sync.paste_into(&dest, |peer, _| {
            assert_eq!(peer, "편집 PC");
            let src = rx1.dir.join("둘째.mp4");
            std::fs::write(&src, b"second").unwrap();
            rx1.clip.copy(ClipContent::Files(vec![src]));
            wait_for("newer offer", || rx2.sync.pending().filter(|(_, o)| o.id != offer.id).map(|_| ()));
            true
        });
        assert_eq!(rx2.notices.lock().unwrap().last().map(String::as_str), Some("그 사이에 편집 PC에서 다른 파일을 복사했어요. 다시 우클릭해서 가져와 주세요."));
        // RX1 is in the list but can't be reached: the name, then no particle after it.
        rx2.sync.set_pcs(pcs().into_iter().map(|mut p| {
            p.address.clear();
            p
        }).collect());
        rx2.sync.paste_into(&dest, |_, _| true);
        assert_eq!(rx2.notices.lock().unwrap().last().map(String::as_str), Some("편집 PC: 연결되어 있지 않아서 가져올 수 없어요. 연결된 뒤에 다시 가져와 주세요."));
        let lone = side("메인컴");
        lone.sync.set_pcs(pcs());
        lone.sync.paste_into(&lone.dir, |_, _| panic!("not asked"));
        assert_eq!(lone.notices.lock().unwrap().last().map(String::as_str), Some(NOTHING_OFFERED_MANY));
    }

    #[test]
    fn peer_drop_mid_file_fails_and_next_works() {
        let (a, b) = pair();
        a.speed.store(1, SeqCst); // 1 MB/s: the drop lands mid-file
        let src = a.dir.join("big.bin");
        let data: Vec<u8> = (0..4 << 20).map(|i: u32| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        a.clip.copy(ClipContent::Files(vec![src]));
        let offer = wait_for("offer", || offer_of(&b));
        let dest = b.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        b.sync.paste_into(&dest, |_, _| true);
        wait_for("some bytes", || b.sync.progress().filter(|p| p.done > 0).map(|_| ()));

        let (_, old, _) = a.slot.lock().unwrap().pop().unwrap();
        old.close();
        b.slot.lock().unwrap().clear();
        assert!(a.sync.check_links());
        assert!(b.sync.check_links());
        wait_for("disconnect notice", || b.notices.lock().unwrap().iter().any(|n| n == DISCONNECTED).then_some(()));
        assert!(!dest.join("big.bin").exists());

        a.speed.store(0, SeqCst);
        link(&a, &b); // a re-announces its offer
        let again = wait_for("offer again", || offer_of(&b).filter(|o| o.id == offer.id));
        b.sync.paste_into(&dest, |_, _| true);
        let (paths, _) = b.saved.recv_timeout(Duration::from_secs(20)).expect("saved");
        assert_eq!(paths, [dest.join("big.bin")]);
        assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), data);
        assert_eq!(again.total_bytes, data.len() as i64);
    }

    #[test]
    fn two_pc_transfer_unchanged() {
        let (a, b) = pair();
        // Game PC → receiver, then receiver → game PC, as with two PCs today.
        let src = a.dir.join("a.txt");
        std::fs::write(&src, b"from the game PC").unwrap();
        a.clip.copy(ClipContent::Files(vec![src]));
        wait_for("offer", || offer_of(&b));
        let dest = b.dir.join("in");
        std::fs::create_dir_all(&dest).unwrap();
        b.sync.paste_into(&dest, |_, _| true);
        b.saved.recv_timeout(Duration::from_secs(10)).expect("saved on the receiver");
        let src = b.dir.join("b.txt");
        std::fs::write(&src, b"from the stream PC").unwrap();
        b.clip.copy(ClipContent::Files(vec![src]));
        wait_for("offer", || offer_of(&a).filter(|o| o.first_name == "b.txt"));
        let dest = a.dir.join("in");
        std::fs::create_dir_all(&dest).unwrap();
        let mut asked = None;
        a.sync.paste_into(&dest, |peer, _| {
            asked = Some(peer.to_string());
            true
        });
        assert_eq!(asked.as_deref(), Some("서브컴퓨터"));
        a.saved.recv_timeout(Duration::from_secs(10)).expect("saved on the game PC");
        assert_eq!(std::fs::read(dest.join("b.txt")).unwrap(), b"from the stream PC");
        // Only messages older builds know went over (types below 26).
        for m in a.got.lock().unwrap().iter().chain(b.got.lock().unwrap().iter()) {
            assert!(mb_core::protocol::codec::encode(m)[0] < 26, "{m:?}");
        }
    }

    // ---- several PCs ----

    #[test]
    fn text_from_receiver_reaches_other_receivers_not_back() {
        let (game, rx1, rx2) = (side("서브컴퓨터"), side("메인컴"), side("메인컴"));
        connect(&game, "RX1", &rx1, true);
        connect(&game, "RX2", &rx2, true);
        let text = ClipContent::Text("편집 PC에서 복사".into());
        rx1.clip.copy(text.clone());
        wait_for("game PC", || (game.clip.writes() == [text.clone()]).then_some(()));
        wait_for("other receiver", || (rx2.clip.writes() == [text.clone()]).then_some(()));
        thread::sleep(Duration::from_millis(300));
        assert!(rx1.clip.writes().is_empty(), "not sent back to where it came from");
        assert_eq!(rx2.clip.writes().len(), 1, "once");
    }

    fn pcs() -> Vec<PcEntry> {
        pcs_with("RX1")
    }

    fn pcs_with(rx1_id: &str) -> Vec<PcEntry> {
        let e = |id: &str, name: &str, address: &str| PcEntry { pc_id: id.into(), name: name.into(), hotkey: String::new(), address: address.into() };
        vec![e("GAME", "메인컴", ""), e(rx1_id, "편집 PC", "10.0.0.7"), e("RX2", "채팅 PC", "10.0.0.8")]
    }

    /// Game PC with two receivers; RX1 copies a file and RX2 has its relayed offer.
    fn three(rx2_opener: Box<Opener>) -> (Side, Side, Side, FileListOffer) {
        three_with("RX1", rx2_opener)
    }

    /// `three` with RX1 named `rx1_id` (this computer's name, for a real file link: LinkHello must match).
    fn three_with(rx1_id: &str, rx2_opener: Box<Opener>) -> (Side, Side, Side, FileListOffer) {
        let (game, rx1, rx2) = (side("서브컴퓨터"), side("메인컴"), side_with("메인컴", Some(rx2_opener)));
        connect(&game, rx1_id, &rx1, true);
        connect(&game, "RX2", &rx2, true);
        rx1.sync.set_pcs(pcs_with(rx1_id)); // the game PC's PcList
        rx2.sync.set_pcs(pcs_with(rx1_id));
        let src = rx1.dir.join("편집본.mp4");
        std::fs::write(&src, b"edited video").unwrap();
        rx1.clip.copy(ClipContent::Files(vec![src]));
        let offer = wait_for("relayed offer", || rx2.sync.pending().filter(|(pc, _)| pc == rx1_id).map(|(_, o)| o));
        (game, rx1, rx2, offer)
    }

    #[test]
    fn relayed_offer_paste_uses_direct_link() {
        quiet_log();
        // RX1's file port, handing each link to its ClipboardSync (as the receiver service does).
        let rx1_sync: Arc<Mutex<Option<Arc<ClipboardSync>>>> = Arc::default();
        let s = rx1_sync.clone();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let port = links::listen(lo, 0, "pw", false, Arc::new(AuthLimiter::new(5, Duration::from_secs(180))), move |l| {
            if let Some(s) = s.lock().unwrap().clone() {
                s.on_file_link(l);
            }
        })
        .unwrap();
        let p = port.port();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let a = asked.clone();
        // Both ends have this computer's name, as LinkHello says.
        let me = mb_win::monitors::computer_name();
        let (game, rx1, rx2, offer) = three_with(&me, Box::new(move |address| {
            a.lock().unwrap().push(address.to_string());
            links::open("127.0.0.1", p, "pw", false)
        }));
        *rx1_sync.lock().unwrap() = Some(rx1.sync.clone());
        // RX1 knows RX2 from the PC list.
        let mut list = pcs_with(&me);
        list[2].pc_id = mb_win::monitors::computer_name();
        rx1.sync.set_pcs(list);
        assert_eq!(offer.first_name, "편집본.mp4");
        let dest = rx2.dir.join("받은 곳");
        std::fs::create_dir_all(&dest).unwrap();
        let mut asked_peer = None;
        rx2.sync.paste_into(&dest, |peer, _| {
            asked_peer = Some(peer.to_string());
            true
        });
        assert_eq!(asked_peer.as_deref(), Some("편집 PC"), "three PCs: the PC's name");
        let (paths, _) = rx2.saved.recv_timeout(Duration::from_secs(10)).expect("saved");
        assert_eq!(paths, [dest.join("편집본.mp4")]);
        assert_eq!(std::fs::read(dest.join("편집본.mp4")).unwrap(), b"edited video");
        assert_eq!(*asked.lock().unwrap(), ["10.0.0.7"], "opened RX1's address from the PC list");
        assert!(!game.got.lock().unwrap().iter().any(|m| matches!(m, Message::FileChunk { .. } | Message::FileRequest(_))), "the game PC relays nothing");
        drop(port);
    }

    #[test]
    fn relayed_offer_unreachable_notifies() {
        let opened = Arc::new(AtomicI32::new(0));
        let o = opened.clone();
        let (_game, _rx1, rx2, _) = three(Box::new(move |_| {
            o.fetch_add(1, SeqCst);
            Err(LinkError::Unreachable)
        }));
        let dest = rx2.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let unreachable = || rx2.notices.lock().unwrap().iter().filter(|n| *n == UNREACHABLE).count();
        rx2.sync.paste_into(&dest, |_, _| true);
        wait_for("notice", || (unreachable() == 1).then_some(()));
        rx2.sync.paste_into(&dest, |_, _| true); // not stuck "busy": it tries again
        wait_for("second notice", || (unreachable() == 2).then_some(()));
        assert_eq!(opened.load(SeqCst), 2);
        assert_eq!(UNREACHABLE, "두 PC가 직접 연결되지 않아요. 방화벽에서 Monitor Bridge를 허용해 주세요.");
    }

    #[test]
    fn direct_link_to_another_pc_at_that_address_is_closed() {
        quiet_log();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let (tx, got) = mpsc::channel();
        let port = links::listen(lo, 0, "pw", false, Arc::new(AuthLimiter::new(5, Duration::from_secs(180))), move |l| {
            let _ = tx.send(());
            l.run(|_| {}); // stays open until the opener closes it
        })
        .unwrap();
        let p = port.port();
        // The PC list says RX1 is there, but the PC that answers says it is this computer (an address moved).
        let (_game, _rx1, rx2, _) = three(Box::new(move |_| links::open("127.0.0.1", p, "pw", false)));
        let dest = rx2.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        rx2.sync.paste_into(&dest, |_, _| true);
        got.recv_timeout(Duration::from_secs(10)).expect("the link was opened");
        wait_for("notice", || rx2.notices.lock().unwrap().iter().any(|n| n == UNREACHABLE).then_some(()));
        assert!(rx2.sync.inner.routes.direct("RX1").is_none(), "not kept as RX1's link");
        drop(port);
    }

    #[test]
    fn offer_from_a_pc_that_went_offline_is_dropped() {
        let opened = Arc::new(AtomicI32::new(0));
        let o = opened.clone();
        let (_game, _rx1, rx2, _) = three(Box::new(move |_| {
            o.fetch_add(1, SeqCst);
            Err(LinkError::Unreachable)
        }));
        // RX1 is off: the game PC's next PcList leaves it out.
        rx2.sync.on_pc_list(pcs().into_iter().filter(|p| p.pc_id != "RX1").collect());
        wait_for("offer dropped", || rx2.sync.pending().is_none().then_some(()));
        let dest = rx2.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        rx2.sync.paste_into(&dest, |_, _| true);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(*rx2.notices.lock().unwrap(), [NOTHING_OFFERED], "not the firewall notice");
        assert_eq!(opened.load(SeqCst), 0);
    }

    #[test]
    fn old_build_offer_is_not_relayed() {
        let (game, old, new1, new2) = (side("서브컴퓨터"), side("메인컴"), side("메인컴"), side("메인컴"));
        connect(&game, "OLD", &old, false);
        connect(&game, "NEW1", &new1, true);
        connect(&game, "NEW2", &new2, true);
        let file = |s: &Side, name: &str| {
            let p = s.dir.join(name);
            std::fs::write(&p, b"x").unwrap();
            s.clip.copy(ClipContent::Files(vec![p]));
        };
        file(&old, "old.txt");
        wait_for("the game PC has it", || offer_of(&game).filter(|o| o.first_name == "old.txt"));
        file(&new1, "new.txt"); // a new build's offer still goes round
        wait_for("relayed", || new2.sync.pending().filter(|(pc, o)| pc == "NEW1" && o.first_name == "new.txt"));
        assert!(!new2.got.lock().unwrap().iter().any(|m| matches!(m, Message::RelayedOffer { from_pc_id, .. } if from_pc_id == "OLD")), "an older build has no file port to fetch from");
        // An unnamed link ("") is never relayed either.
        game.sync.on_message("", Message::FileListOffer { id: [5; 16], count: 1, total_bytes: 1, first_name: "x".into() });
        thread::sleep(Duration::from_millis(300));
        assert!(!new2.got.lock().unwrap().iter().any(|m| matches!(m, Message::RelayedOffer { from_pc_id, .. } if from_pc_id.is_empty())));
    }

    fn no_link(_: &str) -> Result<FileLink, LinkError> {
        Err(LinkError::Unreachable)
    }

    fn copy_files(s: &Side, names: &[&str]) {
        let paths = names.iter().map(|n| {
            let p = s.dir.join(n);
            std::fs::write(&p, b"x").unwrap();
            p
        });
        s.clip.copy(ClipContent::Files(paths.collect()));
    }

    /// The list `s` shows once it has `n` known items.
    fn view_with(s: &Side, n: usize) -> ListView {
        wait_for("list", || s.sync.list_view().filter(|v| v.known && v.items.len() == n))
    }

    #[test]
    fn items_from_one_receiver_reach_the_others_in_order() {
        let (game, _rx1, rx2, offer) = three(Box::new(no_link));
        let v = view_with(&rx2, 1);
        assert_eq!((v.owner.as_deref(), v.id, v.items[0].name.as_str()), (Some("RX1"), offer.id, "편집본.mp4"));
        assert_eq!(view_with(&game, 1).owner.as_deref(), Some("RX1"));
        let got = rx2.got.lock().unwrap().clone();
        let at = |f: &dyn Fn(&Message) -> bool| got.iter().position(f).expect("received");
        let o = at(&|m| matches!(m, Message::RelayedOffer { from_pc_id, id, .. } if from_pc_id == "RX1" && *id == offer.id));
        let i = at(&|m| matches!(m, Message::FileListItems { from_pc_id, id, .. } if from_pc_id == "RX1" && *id == offer.id));
        assert!(o < i, "the offer first, then its items");
    }

    #[test]
    fn remove_on_another_receiver_goes_through_the_main_pc() {
        let (game, rx1, rx2, _) = three(Box::new(no_link));
        copy_files(&rx1, &["a.txt", "b.txt"]);
        let v = view_with(&rx2, 2);
        rx2.sync.remove_item(v.owner.as_deref(), v.id, 0);
        let mine = view_with(&rx1, 1);
        assert_eq!((mine.owner, mine.items[0].name.as_str()), (None, "b.txt"));
        assert_ne!(mine.id, v.id, "offered again with a new id");
        for s in [&game, &rx2] {
            let v = wait_for("new list", || s.sync.list_view().filter(|v| v.id == mine.id && v.known));
            assert_eq!(v.items, mine.items);
        }
    }

    #[test]
    fn remove_on_a_receiver_for_the_main_pcs_copy() {
        let (game, rx1, _rx2, _) = three(Box::new(no_link));
        copy_files(&game, &["a.txt", "b.txt"]);
        let v = wait_for("the main PC's list", || rx1.sync.list_view().filter(|v| v.owner.as_deref() == Some("") && v.items.len() == 2));
        rx1.sync.remove_item(v.owner.as_deref(), v.id, 1);
        let mine = view_with(&game, 1);
        assert_eq!((mine.owner, mine.items[0].name.as_str()), (None, "a.txt"));
        wait_for("rx1 sees it", || rx1.sync.list_view().filter(|v| v.id == mine.id && v.items.len() == 1));
    }

    #[test]
    fn old_build_link_gets_no_items() {
        let (game, old, new1, new2) = (side("서브컴퓨터"), side("메인컴"), side("메인컴"), side("메인컴"));
        connect(&game, "OLD", &old, false);
        connect(&game, "NEW1", &new1, true);
        connect(&game, "NEW2", &new2, true);
        let list = |id: &str| PcEntry { pc_id: id.into(), name: id.into(), hotkey: String::new(), address: String::new() };
        for s in [&game, &new1, &new2] {
            s.sync.set_pcs(["GAME", "NEW1", "NEW2"].map(list).to_vec()); // OLD gets no PcList
        }
        copy_files(&game, &["main.txt"]);
        view_with(&new2, 1);
        copy_files(&new1, &["new.txt"]);
        wait_for("relayed items", || new2.sync.list_view().filter(|v| v.owner.as_deref() == Some("NEW1") && v.known));
        copy_files(&old, &["old.txt"]);
        wait_for("the game PC has it", || offer_of(&game).filter(|o| o.first_name == "old.txt"));
        thread::sleep(Duration::from_millis(300));
        assert!(old.got.lock().unwrap().iter().any(|m| matches!(m, Message::FileListOffer { .. })));
        assert!(!old.got.lock().unwrap().iter().any(|m| matches!(m, Message::FileListItems { .. } | Message::FileListRemove { .. })));
    }

    #[test]
    fn file_link_from_unknown_pc_is_closed() {
        quiet_log();
        let rx = side("메인컴");
        rx.sync.set_pcs(pcs()); // this computer's name is not in it
        let s = rx.sync.clone();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let l = links::listen(lo, 0, "pw", false, Arc::new(AuthLimiter::new(5, Duration::from_secs(180))), move |link| s.on_file_link(link)).unwrap();
        let mine = links::open("127.0.0.1", l.port(), "pw", false).expect("handshake passes");
        let start = Instant::now();
        mine.run(|_| {}); // returns once the other end hangs up
        assert!(start.elapsed() < Duration::from_secs(10), "closed at once, not by the idle timer");
    }

    // ---- speed modes ----

    type Events = Arc<Mutex<Vec<SpeedEvent>>>;

    /// What the app does with a speed event: records it, and on a mode change sets this PC's speed (`base` or
    /// `fast`) and tells every PC the new speed (`send_speed`).
    fn follow_speed(s: &Side, base: i32, fast: i32) -> Events {
        let (events, speed, me): (Events, _, _) = (Arc::default(), s.speed.clone(), Arc::downgrade(&s.sync));
        let e = events.clone();
        s.speed.store(base, SeqCst);
        s.sync.on_speed(move |ev| {
            e.lock().unwrap().push(ev);
            if let SpeedEvent::Mode(f) = ev {
                speed.store(if f { fast } else { base }, SeqCst);
                if let Some(me) = me.upgrade() {
                    me.send_speed();
                }
            }
        });
        events
    }

    fn events_are(what: &str, e: &Events, want: &[SpeedEvent]) {
        wait_for(what, || (e.lock().unwrap().as_slice() == want).then_some(()));
    }

    /// The main PC and two new-build receivers that have its PC list.
    fn three_new() -> (Side, Side, Side) {
        let (game, rx1, rx2) = (side("서브컴퓨터"), side("메인컴"), side("메인컴"));
        connect(&game, "RX1", &rx1, true);
        connect(&game, "RX2", &rx2, true);
        for s in [&game, &rx1, &rx2] {
            s.sync.set_pcs(pcs());
        }
        (game, rx1, rx2)
    }

    fn is_speed(m: &Message) -> bool {
        matches!(m, Message::SpeedMode { .. } | Message::SpeedValues { .. })
    }

    #[test]
    fn receiver_mode_change_reaches_every_pc() {
        let (game, rx1, rx2) = three_new();
        let e: Vec<Events> = [&game, &rx1, &rx2].map(|s| follow_speed(s, 10, 100)).into();
        rx1.sync.set_speed_mode(true);
        for (e, who) in e.iter().zip(["main PC", "the receiver that asked", "the other receiver"]) {
            events_are(who, e, &[SpeedEvent::Mode(true)]);
        }
        // A desired state, not a toggle: asking again changes nothing.
        rx2.sync.set_speed_mode(true);
        events_are("the main PC again", &e[0], &[SpeedEvent::Mode(true), SpeedEvent::Mode(true)]);
        events_are("rx1 again", &e[1], &[SpeedEvent::Mode(true), SpeedEvent::Mode(true)]);
    }

    #[test]
    fn values_saved_on_a_receiver_reach_every_pc() {
        let (game, rx1, rx2) = three_new();
        let e: Vec<Events> = [&game, &rx1, &rx2].map(|s| follow_speed(s, 10, 100)).into();
        assert_eq!(rx2.sync.send_speed_values(20, 5000), Ok(()), "went to the main PC");
        for e in &e {
            events_are("values", e, &[SpeedEvent::Values(20, 1000)]); // clamped to what the decoder takes
        }
        // Saved on the main PC: to every receiver; the main PC applied it itself already.
        assert_eq!(game.sync.send_speed_values(-3, 40), Ok(()));
        events_are("rx1", &e[1], &[SpeedEvent::Values(20, 1000), SpeedEvent::Values(0, 40)]);
        events_are("rx2", &e[2], &[SpeedEvent::Values(20, 1000), SpeedEvent::Values(0, 40)]);
        assert_eq!(*e[0].lock().unwrap(), [SpeedEvent::Values(20, 1000)]);
    }

    #[test]
    fn new_receiver_gets_mode_and_values_on_join() {
        let game = side("서브컴퓨터");
        let _ = game.sync.send_speed_values(30, 90);
        game.sync.set_speed_mode(true);
        let rx = side("메인컴");
        let e = follow_speed(&rx, 1, 2);
        connect(&game, "RX1", &rx, true);
        rx.sync.set_pcs(pcs());
        game.sync.share_speed(); // as the main PC does when it sends a new PC list
        events_are("join", &e, &[SpeedEvent::Values(30, 90), SpeedEvent::Mode(true)]);
    }

    #[test]
    fn old_build_link_gets_no_speed_messages() {
        let (game, old, new) = (side("서브컴퓨터"), side("메인컴"), side("메인컴"));
        connect(&game, "OLD", &old, false);
        connect(&game, "NEW", &new, true);
        new.sync.set_pcs(pcs());
        let e = follow_speed(&new, 1, 2);
        game.sync.set_pcs(pcs());
        assert!(!game.sync.inner.routes.is_new("", false), "the main PC has no unnamed new-build link");
        let _ = game.sync.send_speed_values(5, 6);
        game.sync.set_speed_mode(true);
        game.sync.share_speed();
        events_are("new build", &e, &[SpeedEvent::Values(5, 6), SpeedEvent::Mode(true), SpeedEvent::Values(5, 6), SpeedEvent::Mode(true)]);
        thread::sleep(Duration::from_millis(300));
        assert!(!old.got.lock().unwrap().iter().any(is_speed));
        // A receiver of an older main PC (no PC list) applies its own change and sends nothing.
        let (old_main, rx) = (side("서브컴퓨터"), side("메인컴"));
        connect(&old_main, "RX", &rx, false);
        let e = follow_speed(&rx, 1, 2);
        rx.sync.set_speed_mode(true);
        events_are("applied here", &e, &[SpeedEvent::Mode(true)]);
        assert_eq!(rx.sync.send_speed_values(3, 4), Err(KeptHere::OldMain), "stays on this PC");
        thread::sleep(Duration::from_millis(300));
        assert!(!old_main.got.lock().unwrap().iter().any(is_speed));
    }

    #[test]
    fn disconnected_receiver_applies_locally() {
        let rx = side("메인컴");
        rx.sync.set_pcs(pcs()); // heard a list before
        let e = follow_speed(&rx, 1, 2);
        rx.sync.set_speed_mode(true);
        events_are("applied here", &e, &[SpeedEvent::Mode(true)]);
        assert_eq!(rx.speed.load(SeqCst), 2);
        assert_eq!(rx.sync.send_speed_values(3, 4), Err(KeptHere::NoMain), "the app shows the not-connected notice");
    }

    #[test]
    fn receiver_keeps_the_pc_list_but_an_older_main_pc_gets_no_new_messages() {
        let (_game, rx1, _rx2) = three_new();
        let (_, c, _) = rx1.slot.lock().unwrap().pop().unwrap();
        c.close();
        assert!(rx1.sync.check_links());
        // A short main-PC outage: other receivers' files can still be fetched, and named.
        assert_eq!(rx1.sync.inner.routes.address("RX2").as_deref(), Some("10.0.0.8"));
        assert_eq!(rx1.sync.pc_name("RX2").as_deref(), Some("채팅 PC"));
        // An older main PC links next: no speed or list messages for it.
        let old_main = side("서브컴퓨터");
        connect(&old_main, "RX1", &rx1, false);
        let e = follow_speed(&rx1, 1, 2);
        rx1.sync.set_speed_mode(true);
        events_are("applied here", &e, &[SpeedEvent::Mode(true)]);
        assert_eq!(rx1.sync.send_speed_values(3, 4), Err(KeptHere::OldMain));
        copy_files(&rx1, &["a.txt"]);
        wait_for("the older main PC has the offer", || offer_of(&old_main));
        thread::sleep(Duration::from_millis(300));
        assert!(!old_main.got.lock().unwrap().iter().any(|m| is_speed(m) || matches!(m, Message::FileListItems { .. } | Message::FileListRemove { .. })));
    }

    #[test]
    fn a_main_pc_link_replaced_in_one_tick_is_new_only_after_its_own_pc_list() {
        let (game, rx) = (side("서브컴퓨터"), side("메인컴"));
        connect(&game, "RX1", &rx, true);
        rx.sync.set_pcs(pcs());
        assert!(rx.sync.inner.routes.is_new("", false));
        // The game PC died (half-open link); an older main PC links before the next tick.
        let (_, c, _) = rx.slot.lock().unwrap().pop().unwrap();
        c.close();
        let old_main = side("서브컴퓨터");
        connect(&old_main, "RX1", &rx, false); // one check_links sees the old link gone and the new one
        assert!(!rx.sync.inner.routes.is_new("", false), "not new until this link sends a PC list");
        let e = follow_speed(&rx, 1, 2);
        rx.sync.set_speed_mode(true);
        events_are("applied here, not waiting for a reply", &e, &[SpeedEvent::Mode(true)]);
        rx.sync.on_pc_list(pcs());
        assert!(rx.sync.inner.routes.is_new("", false));
    }

    #[test]
    fn values_saved_while_reconnecting_reach_the_main_pc_once() {
        let (game, rx) = (side("서브컴퓨터"), side("메인컴"));
        rx.sync.queue_speed_values(7, 70); // saved with new connection settings: the link restarts
        rx.sync.set_pcs(pcs()); // a list with no main-PC link keeps them queued
        let (ge, re) = (follow_speed(&game, 1, 2), follow_speed(&rx, 1, 2));
        connect(&game, "RX1", &rx, true);
        rx.sync.on_pc_list(pcs()); // the main PC's list: now it is a new build
        events_are("the main PC adopts them", &ge, &[SpeedEvent::Values(7, 70)]);
        events_are("and sends them back", &re, &[SpeedEvent::Values(7, 70)]);
        rx.sync.on_pc_list(pcs());
        thread::sleep(Duration::from_millis(300));
        assert_eq!(ge.lock().unwrap().len(), 1, "sent once");
        // The main PC ignores the call: it applied its own values already.
        game.sync.queue_speed_values(9, 9);
        game.sync.set_pcs(pcs());
        thread::sleep(Duration::from_millis(300));
        assert_eq!(re.lock().unwrap().len(), 1);
    }

    #[test]
    fn mode_change_resends_peer_speed() {
        let (game, rx1, _rx2) = three_new();
        for s in [&game, &rx1] {
            follow_speed(s, 10, 100);
            s.sync.send_settings();
        }
        wait_for("base speeds", || (rx1.sync.peer_speed_mbps() == Some(10) && game.sync.peer_speed_mbps() == Some(10)).then_some(()));
        rx1.sync.set_speed_mode(true);
        wait_for("rx1 hears the main PC's fast speed", || (rx1.sync.peer_speed_mbps() == Some(100)).then_some(()));
        wait_for("the main PC hears rx1's fast speed", || (game.sync.peer_speed_mbps() == Some(100)).then_some(()));
    }

    #[test]
    fn speed_change_sends_no_offer_or_hello() {
        let (game, rx1, rx2) = three_new();
        for s in [&game, &rx1, &rx2] {
            follow_speed(s, 10, 100);
        }
        wait_for("links settled", || (rx2.sync.peer_speed_mbps().is_some()).then_some(()));
        thread::sleep(Duration::from_millis(200));
        for s in [&game, &rx1, &rx2] {
            s.got.lock().unwrap().clear();
        }
        rx1.sync.set_speed_mode(true);
        wait_for("rx2 hears the fast speed", || (rx2.sync.peer_speed_mbps() == Some(100)).then_some(()));
        thread::sleep(Duration::from_millis(200));
        for s in [&game, &rx1, &rx2] {
            let got = s.got.lock().unwrap();
            assert!(!got.iter().any(|m| matches!(m, Message::FileListOffer { .. } | Message::Hello { .. })), "{got:?}");
            assert!(got.iter().any(|m| matches!(m, Message::PeerSpeed { mbps: 100 })));
        }
    }

    /// Kills the C# peer when the test ends, even by a failed assert.
    struct Peer(Child);

    impl Drop for Peer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn text_to_csharp() {
        // C# `CompatPeer serve` sends back every message it gets: our text must come back as the same string.
        let mut child = Command::new("dotnet").arg(peer_dll()).args(["serve", "0", "pw"]).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let _peer = Peer(child);
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let port: u16 = line.trim().strip_prefix("READY ").expect("READY line").parse().unwrap();
        let a = side("메인컴");
        let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), "pw", false).unwrap();
        attach(&a, "", PeerConnection::new(ch, PING, TIMEOUT), false);
        let text = "방송 제목 🎮 C# 확인";
        a.clip.copy(ClipContent::Text(text.into()));
        wait_for("echo from C#", || (a.clip.writes() == [ClipContent::Text(text.into())]).then_some(()));
        // Our own write came back as a change: it must not be sent again (C# would echo it a second time).
        thread::sleep(Duration::from_millis(300));
        assert_eq!(a.clip.writes().len(), 1);
    }
}
