//! Two-way clipboard sync: text, image and files (C# `Shared/ClipboardSync.cs`, plus the paste notices of
//! `UI/TrayContext.OnPaste`). Clipboard work runs on one worker thread (C# used the UI thread), file messages on
//! their own queue thread so disk work never holds up the network read loop that also carries cursor moves.

use crate::host::BUILD;
use mb_core::clipboard_echo::ClipboardEcho;
use mb_core::files::progress::TransferProgress;
use mb_core::files::transfer::{FileListOffer, FileTransfer, RequestResult};
use mb_core::log;
use mb_core::net::peer_connection::PeerConnection;
use mb_core::protocol::messages::Message;
use mb_win::clipboard::{self, ClipContent};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;

const NOTHING_OFFERED: &str = "상대 PC에서 복사한 파일이 없어요. 상대 PC에서 파일을 먼저 복사(Ctrl+C)해 주세요.";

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

/// Every link to another PC (the game PC has one per receiving PC).
type ConnFn = dyn Fn() -> Vec<Arc<PeerConnection>> + Send + Sync;
type Callback<T> = OnceLock<Box<dyn Fn(T) + Send + Sync>>;

enum Job {
    Changed,
    Text(String),
    Png(Vec<u8>),
    Saved(Vec<PathBuf>, PathBuf),
    Stop,
}

fn live(conn: &ConnFn) -> Vec<Arc<PeerConnection>> {
    conn().into_iter().filter(|c| !c.is_closed()).collect()
}

// shortcut: files talk to the first link only, so with several receiving PCs only the first can copy files; Task 6 gives transfers a peer.
fn first(conn: &ConnFn) -> Option<Arc<PeerConnection>> {
    live(conn).into_iter().next()
}

/// What the clipboard worker thread needs.
struct Inner {
    port: Arc<dyn ClipboardPort>,
    conn: Arc<ConnFn>,
    echo: ClipboardEcho,
    files: FileTransfer,
    on_saved: Callback<(Vec<PathBuf>, PathBuf)>,
}

impl Inner {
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
        let conns = live(&*self.conn);
        if conns.is_empty() {
            return;
        }
        let (echo, m) = match content {
            ClipContent::Png(png) => (self.echo.is_echo(&png), Message::ClipboardImage(png)),
            ClipContent::Text(text) => (self.echo.is_echo(text.as_bytes()), Message::ClipboardText(text)),
            ClipContent::Files(_) => return,
        };
        if echo {
            return;
        }
        for c in conns {
            if let Err(e) = c.send_bulk(m.clone()) {
                log::error(&format!("clipboard: {e}"));
            }
        }
    }

    // Marked before writing: our own write comes back as a change on this same thread right after.
    fn set_text(&self, text: &str) {
        self.echo.mark_received(text.as_bytes());
        if let Err(e) = self.port.write_text(text) {
            log::error(&format!("clipboard: {e}"));
        }
    }

    fn set_image(&self, png: &[u8]) {
        self.echo.mark_received(png);
        if let Err(e) = self.port.write_png(png) {
            log::error(&format!("clipboard: {e}")); // not a valid image, or the clipboard stayed busy
        }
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
        Box::new(|_| {}),
        Box::new(|_| Ok(())),
        Box::new(|| 0),
        Box::new(|| false),
    )
    .startup_cleanup(&mb_core::files::transfer::temp_root());
}

pub struct ClipboardSync {
    inner: Arc<Inner>,
    jobs: Sender<Job>,
    file_q: Sender<Message>,
    limit_bytes: Arc<dyn Fn() -> u64 + Send + Sync>,
    speed_mbps: Arc<dyn Fn() -> i32 + Send + Sync>,
    peer_name: String,
    notify: Arc<dyn Fn(&str) + Send + Sync>,
    _watch: Option<Box<dyn Send + Sync>>,
}

impl ClipboardSync {
    /// `peer_name`: "게임컴" or "송출컴", the other PC as people call it in notices.
    /// `limit_bytes` and `speed_mbps` are read when used, so a saved setting applies at once.
    pub fn new(
        conn: Box<ConnFn>,
        limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        peer_name: &str,
        notify: Box<dyn Fn(&str) + Send + Sync>,
    ) -> ClipboardSync {
        Self::build(Arc::new(WinClipboard), conn, limit_bytes, speed_mbps, peer_name, notify, None)
    }

    /// `staging_record`: where FileTransfer notes receiving folders (None = the real `%AppData%` one).
    fn build(
        port: Arc<dyn ClipboardPort>,
        conn: Box<ConnFn>,
        limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        peer_name: &str,
        notify: Box<dyn Fn(&str) + Send + Sync>,
        staging_record: Option<PathBuf>,
    ) -> ClipboardSync {
        let conn: Arc<ConnFn> = Arc::from(conn);
        let limit_bytes: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::from(limit_bytes);
        let speed_mbps: Arc<dyn Fn() -> i32 + Send + Sync> = Arc::from(speed_mbps);
        let notify: Arc<dyn Fn(&str) + Send + Sync> = Arc::from(notify);
        let (jobs, jobs_rx) = mpsc::channel();
        // FileTransfer runs these under its lock: none of them calls back into it.
        let (l, n, j, c1, c2, s, c3) = (limit_bytes.clone(), notify.clone(), jobs.clone(), conn.clone(), conn.clone(), speed_mbps.clone(), conn.clone());
        let mut files = FileTransfer::new(
            Box::new(move || l()),
            peer_name.to_string(),
            Box::new(move |t| n(t)),
            Box::new(move |paths, dest| {
                let _ = j.send(Job::Saved(paths, dest));
            }),
            Box::new(move |m| {
                if let Some(c) = first(&*c1) {
                    let _ = c.send(m);
                }
            }),
            Box::new(move |m| match first(&*c2) {
                Some(c) => c.send_bulk(m).map_err(io::Error::other),
                None => Err(io::Error::other("연결이 끊겼어요")),
            }),
            Box::new(move || s()),
            Box::new(move || first(&*c3).is_some()),
        );
        if let Some(p) = staging_record {
            files = files.with_staging_record(p);
        }
        let inner = Arc::new(Inner { port, conn, echo: ClipboardEcho::new(), files, on_saved: OnceLock::new() });

        let w = inner.clone();
        thread::spawn(move || {
            for job in jobs_rx {
                match job {
                    Job::Stop => break,
                    Job::Changed => w.on_local_change(),
                    Job::Text(t) => w.set_text(&t),
                    Job::Png(p) => w.set_image(&p),
                    Job::Saved(paths, dest) => {
                        if let Some(cb) = w.on_saved.get() {
                            cb((paths, dest));
                        }
                    }
                }
            }
        });
        // shortcut: unbounded, relies on disk being faster than the LAN (as C#); bound it if slow disks show memory growth.
        let (file_q, file_rx) = mpsc::channel::<Message>();
        let f = inner.files.clone();
        thread::spawn(move || {
            for m in file_rx {
                f.on_message(m);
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
        ClipboardSync { inner, jobs, file_q, limit_bytes, speed_mbps, peer_name: peer_name.to_string(), notify, _watch: watch }
    }

    /// Messages from the peer, on the network thread.
    pub fn on_message(&self, m: Message) {
        match m {
            Message::ClipboardText(t) => {
                let _ = self.jobs.send(Job::Text(t));
            }
            Message::ClipboardImage(p) => {
                let _ = self.jobs.send(Job::Png(p));
            }
            Message::FileListOffer { .. }
            | Message::FileRequest(_)
            | Message::FileOfferStart { .. }
            | Message::FileEntry { .. }
            | Message::FileChunk { .. }
            | Message::FileOfferEnd(_)
            | Message::FileCancel(_) => {
                let _ = self.file_q.send(m);
            }
            Message::PeerSettings { file_limit_mb } => self.inner.files.set_peer_limit_mb(Some(file_limit_mb)),
            Message::PeerSpeed { mbps } => self.inner.files.set_peer_speed_mbps(Some(mbps)),
            _ => {}
        }
    }

    /// Tells the peer our build, copy limit and speed limit (C# `SendSettings`, same order); call on every new
    /// connection and whenever the settings change. Also re-sends our file offer, which the peer forgot when the link dropped.
    pub fn send_settings(&self) {
        let conns = live(&*self.inner.conn);
        if conns.is_empty() {
            return;
        }
        for c in conns {
            let _ = c.send(Message::Hello { build: BUILD.into() });
            let _ = c.send(Message::PeerSettings { file_limit_mb: ((self.limit_bytes)() >> 20) as i32 });
            let _ = c.send(Message::PeerSpeed { mbps: (self.speed_mbps)() });
        }
        self.inner.files.reannounce();
    }

    /// The link dropped: transfers in flight fail with a notice.
    pub fn on_disconnected(&self) {
        self.inner.files.on_disconnected();
    }

    /// Right-click "붙여넣기" landed here with the folder it was used on (C# `TrayContext.OnPaste`).
    /// `confirm` asks the person (the paste confirmation window); false stops quietly.
    pub fn paste_into(&self, folder: &Path, confirm: impl FnOnce(&FileListOffer) -> bool) {
        if !folder.is_dir() {
            // Quick access, libraries and similar views pass a virtual location, not a folder.
            return (self.notify)("이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.");
        }
        let Some(offer) = self.inner.files.pending() else { return (self.notify)(NOTHING_OFFERED) };
        if !confirm(&offer) {
            return;
        }
        let notice = match self.inner.files.request(folder, offer.id) {
            RequestResult::Started => return,
            RequestResult::Changed => "그 사이에 상대 PC에서 다른 파일을 복사했어요. 다시 우클릭해서 가져와 주세요.".to_string(),
            RequestResult::NotConnected => format!("{}과 연결되어 있지 않아서 가져올 수 없어요. 연결된 뒤에 다시 가져와 주세요.", self.peer_name),
            RequestResult::Busy => "이미 파일을 주고받는 중이에요. 끝나거나 취소한 뒤에 다시 가져와 주세요.".to_string(),
            RequestResult::TooBig => "파일이 복사 한도보다 커서 가져올 수 없어요. 두 PC 설정의 파일 복사 한도를 확인해 주세요.".to_string(),
            RequestResult::NothingOffered => NOTHING_OFFERED.to_string(),
        };
        (self.notify)(&notice);
    }

    pub fn progress(&self) -> Option<TransferProgress> {
        self.inner.files.progress()
    }
    #[cfg(test)]
    pub fn pending(&self) -> Option<FileListOffer> {
        self.inner.files.pending()
    }
    pub fn cancel_all(&self) -> bool {
        self.inner.files.cancel_all()
    }
    pub fn peer_limit_mb(&self) -> Option<i32> {
        self.inner.files.peer_limit_mb()
    }
    pub fn peer_speed_mbps(&self) -> Option<i32> {
        self.inner.files.peer_speed_mbps()
    }

    /// Files fetched from the peer were saved: final paths and their folder. Runs on the clipboard worker thread.
    pub fn on_saved(&self, cb: impl Fn((Vec<PathBuf>, PathBuf)) + Send + Sync + 'static) {
        let _ = self.inner.on_saved.set(Box::new(cb));
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::{peer_dll, quiet_log};
    use mb_core::net::secure_channel::SecureChannel;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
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

    /// One PC: a ClipboardSync on a fake clipboard, a temp folder, and what it told the person.
    struct Side {
        sync: Arc<ClipboardSync>,
        clip: Arc<FakeClip>,
        slot: Arc<Mutex<Option<Arc<PeerConnection>>>>,
        notices: Arc<Mutex<Vec<String>>>,
        saved: mpsc::Receiver<(Vec<PathBuf>, PathBuf)>,
        speed: Arc<AtomicI32>,
        dir: PathBuf,
    }

    impl Drop for Side {
        fn drop(&mut self) {
            if let Some(c) = self.slot.lock().unwrap().take() {
                c.close();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn side(peer_name: &str) -> Side {
        quiet_log();
        let (clip, slot, notices, speed, dir) = (Arc::new(FakeClip::default()), Arc::new(Mutex::new(None::<Arc<PeerConnection>>)), Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicI32::new(0)), temp_dir("side"));
        let (s, n, sp) = (slot.clone(), notices.clone(), speed.clone());
        let sync = ClipboardSync::build(
            clip.clone(),
            Box::new(move || s.lock().unwrap().clone().into_iter().collect()),
            Box::new(|| 1 << 30),
            Box::new(move || sp.load(SeqCst)),
            peer_name,
            Box::new(move |t| n.lock().unwrap().push(t.to_string())),
            Some(dir.join("receiving.txt")),
        );
        let (tx, saved) = mpsc::channel();
        sync.on_saved(move |s| {
            let _ = tx.send(s);
        });
        Side { sync: Arc::new(sync), clip, slot, notices, saved, speed, dir }
    }

    /// Runs `conn` for `side`, handing every message to its ClipboardSync.
    fn attach(side: &Side, conn: Arc<PeerConnection>) {
        *side.slot.lock().unwrap() = Some(conn.clone());
        let s = side.sync.clone();
        thread::spawn(move || conn.run(|m| s.on_message(m)));
    }

    /// Connects two sides over loopback, then each sends its settings as the tray does on a new connection.
    fn link(a: &Side, b: &Side) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = thread::spawn(move || SecureChannel::accept(l.accept().unwrap().0, "pw", false).unwrap());
        let ca = SecureChannel::connect(TcpStream::connect(addr).unwrap(), "pw", false).unwrap();
        let cb = server.join().unwrap();
        attach(a, PeerConnection::new(ca, PING, TIMEOUT));
        attach(b, PeerConnection::new(cb, PING, TIMEOUT));
        a.sync.send_settings();
        b.sync.send_settings();
    }

    fn pair() -> (Side, Side) {
        let (a, b) = (side("송출컴"), side("게임컴"));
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
        let offer = wait_for("offer", || b.sync.pending());
        assert_eq!((offer.count, offer.total_bytes, offer.first_name.as_str()), (1, 11, "편집용 영상.mp4"));
        let dest = b.dir.join("받은 곳");
        std::fs::create_dir_all(&dest).unwrap();
        let mut asked = None;
        b.sync.paste_into(&dest, |o| {
            asked = Some(o.first_name.clone());
            true
        });
        assert_eq!(asked.as_deref(), Some("편집용 영상.mp4"));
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
        wait_for("offer", || b.sync.pending());
        a.clip.clear();
        wait_for("withdrawn", || b.sync.pending().is_none().then_some(()));
    }

    #[test]
    fn paste_notices_match_csharp() {
        let (_a, b) = pair();
        b.sync.paste_into(&b.dir.join("없는 폴더"), |_| panic!("not asked"));
        b.sync.paste_into(&b.dir, |_| panic!("not asked"));
        assert_eq!(*b.notices.lock().unwrap(), ["이 위치에는 붙여넣을 수 없어요. 일반 폴더나 바탕화면에서 우클릭해 주세요.", NOTHING_OFFERED]);
    }

    #[test]
    fn peer_drop_mid_file_fails_and_next_works() {
        let (a, b) = pair();
        a.speed.store(1, SeqCst); // 1 MB/s: the drop lands mid-file
        let src = a.dir.join("big.bin");
        let data: Vec<u8> = (0..4 << 20).map(|i: u32| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        a.clip.copy(ClipContent::Files(vec![src]));
        let offer = wait_for("offer", || b.sync.pending());
        let dest = b.dir.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        b.sync.paste_into(&dest, |_| true);
        wait_for("some bytes", || b.sync.progress().filter(|p| p.done > 0).map(|_| ()));

        let old = a.slot.lock().unwrap().take().unwrap();
        old.close();
        b.slot.lock().unwrap().take();
        a.sync.on_disconnected();
        b.sync.on_disconnected();
        assert!(b.notices.lock().unwrap().iter().any(|n| n == DISCONNECTED));
        assert!(!dest.join("big.bin").exists());

        a.speed.store(0, SeqCst);
        link(&a, &b); // a re-announces its offer
        let again = wait_for("offer again", || b.sync.pending().filter(|o| o.id == offer.id));
        b.sync.paste_into(&dest, |_| true);
        let (paths, _) = b.saved.recv_timeout(Duration::from_secs(20)).expect("saved");
        assert_eq!(paths, [dest.join("big.bin")]);
        assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), data);
        assert_eq!(again.total_bytes, data.len() as i64);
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
        let a = side("게임컴");
        let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), "pw", false).unwrap();
        attach(&a, PeerConnection::new(ch, PING, TIMEOUT));
        let text = "방송 제목 🎮 C# 확인";
        a.clip.copy(ClipContent::Text(text.into()));
        wait_for("echo from C#", || (a.clip.writes() == [ClipContent::Text(text.into())]).then_some(()));
        // Our own write came back as a change: it must not be sent again (C# would echo it a second time).
        thread::sleep(Duration::from_millis(300));
        assert_eq!(a.clip.writes().len(), 1);
    }
}
