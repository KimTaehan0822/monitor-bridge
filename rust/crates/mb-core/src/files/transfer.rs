//! Copy announces, paste fetches: copying files only tells the peer what is on offer; the files travel when the
//! peer asks for them (right-click paste) and land in the folder it chose. Source files are only ever read.
//! No Windows or UI code here: everything the outside world does goes through the callbacks given to `new`.
//! The callbacks run on the network or sender threads and must not call back into `FileTransfer`.

use super::bundle::FileBundle;
use super::pacer::SpeedPacer;
use super::progress::{TransferProgress, TransferState};
use super::receiver::{FileReceiver, STAGING_FOLDER_NAME};
use super::tracker::{now_ms, TransferTracker};
use crate::log;
use crate::protocol::messages::{Guid16, Message};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const CHUNK_SIZE: usize = 60 * 1024; // fits one 64KB fragment with its header
const MIB: u64 = 1 << 20;
const NO_ID: Guid16 = [0; 16];
const DISCONNECTED_NOTICE: &str = "연결이 끊겨서 파일 전송이 멈췄어요. 다시 가져와 주세요.";

/// `%TEMP%\MonitorBridge`
pub fn temp_root() -> PathBuf {
    std::env::temp_dir().join("MonitorBridge")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestResult {
    Started,
    NothingOffered,
    Changed,
    Busy,
    TooBig,
    NotConnected,
}

/// What the peer has copied (the `FileListOffer` message).
#[derive(Debug, Clone, PartialEq)]
pub struct FileListOffer {
    pub id: Guid16,
    pub count: i32,
    pub total_bytes: i64,
    pub first_name: String,
}

impl FileListOffer {
    fn empty() -> Self {
        Self { id: NO_ID, count: 0, total_bytes: 0, first_name: String::new() }
    }
    fn to_message(&self) -> Message {
        Message::FileListOffer { id: self.id, count: self.count, total_bytes: self.total_bytes, first_name: self.first_name.clone() }
    }
}

struct Callbacks {
    /// This PC's copy limit in bytes.
    limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    /// Saved items' final paths and their folder; the caller tells the person.
    saved: Box<dyn Fn(Vec<PathBuf>, PathBuf) + Send + Sync>,
    /// Sends a small message to the peer right away.
    send: Box<dyn Fn(Message) + Send + Sync>,
    /// Queues a file message behind cursor traffic; may block, errors once the link is closed.
    send_bulk: Box<dyn Fn(Message) -> io::Result<()> + Send + Sync>,
    /// This PC's send limit in MB/s (0 = none), read per chunk so a saved change applies at once.
    speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
    is_connected: Box<dyn Fn() -> bool + Send + Sync>,
}

struct State {
    // Sender side.
    offer_seq: u64,
    offer_id: Guid16,
    offer_paths: Option<Vec<PathBuf>>,
    offer_msg: Option<FileListOffer>,
    sending: Option<(Guid16, Arc<AtomicBool>)>,
    // Receiver side.
    pending: Option<FileListOffer>,
    requested_id: Guid16,
    requested_folder: PathBuf,
    rx: Option<FileReceiver>,
    rx_id: Guid16,
    rx_remaining: i64,
    rx_dest: PathBuf,
    rx_staging: PathBuf,
    rx_tops: Vec<String>,
    track: TransferTracker,
    peer_limit_mb: Option<i32>,
    peer_speed_mbps: Option<i32>,
}

struct Inner {
    cb: Callbacks,
    peer_name: String,
    staging_record: PathBuf,
    state: Mutex<State>,
}

#[derive(Clone)]
pub struct FileTransfer {
    inner: Arc<Inner>,
}

enum SendErr {
    Cancelled,
    /// The source could not be read.
    Read(String),
    /// The link failed.
    Net(io::Error),
}

fn n0(v: u64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn name_of(paths: &[PathBuf]) -> String {
    let s = paths[0].to_string_lossy();
    let first = s.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("").to_string();
    if paths.len() == 1 {
        first
    } else {
        format!("{first} 외 {}개", paths.len() - 1)
    }
}

fn new_id() -> Guid16 {
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    b
}

#[cfg(windows)]
fn hide(dir: &Path) {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_FLAGS_AND_ATTRIBUTES};
    let w = HSTRING::from(dir.as_os_str());
    unsafe {
        let a = GetFileAttributesW(&w);
        if a != u32::MAX {
            let _ = SetFileAttributesW(&w, FILE_FLAGS_AND_ATTRIBUTES(a | FILE_ATTRIBUTE_HIDDEN.0));
        }
    }
}
#[cfg(not(windows))]
fn hide(_dir: &Path) {}

fn remove_if_empty(staging: &Path) {
    if staging.is_dir() && fs::read_dir(staging).map(|mut d| d.next().is_none()).unwrap_or(false) {
        if let Err(e) = fs::remove_dir(staging) {
            log::error(&format!("{e}"));
        }
    }
}

impl State {
    /// Drops the receive in progress and leaves no trace in the chosen folder.
    fn drop_rx(&mut self) {
        if let Some(mut rx) = self.rx.take() {
            rx.cancel();
        }
        if !self.rx_staging.as_os_str().is_empty() {
            remove_if_empty(&self.rx_staging);
        }
    }
}

impl FileTransfer {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
        peer_name: String,
        notify: Box<dyn Fn(&str) + Send + Sync>,
        saved: Box<dyn Fn(Vec<PathBuf>, PathBuf) + Send + Sync>,
        send: Box<dyn Fn(Message) + Send + Sync>,
        send_bulk: Box<dyn Fn(Message) -> io::Result<()> + Send + Sync>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        is_connected: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        let cb = Callbacks { limit_bytes, notify, saved, send, send_bulk, speed_mbps, is_connected };
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
        let state = State {
            offer_seq: 0,
            offer_id: NO_ID,
            offer_paths: None,
            offer_msg: None,
            sending: None,
            pending: None,
            requested_id: NO_ID,
            requested_folder: PathBuf::new(),
            rx: None,
            rx_id: NO_ID,
            rx_remaining: 0,
            rx_dest: PathBuf::new(),
            rx_staging: PathBuf::new(),
            rx_tops: Vec::new(),
            track: TransferTracker::new(&peer_name, None),
            peer_limit_mb: None,
            peer_speed_mbps: None,
        };
        Self {
            inner: Arc::new(Inner {
                cb,
                peer_name,
                staging_record: appdata.join("MonitorBridge").join("receiving.txt"),
                state: Mutex::new(state),
            }),
        }
    }

    /// Where receiving folders are written down so a crash can be cleaned up next start (default `%AppData%\MonitorBridge\receiving.txt`).
    /// Call right after `new`, before sharing the value.
    pub fn with_staging_record(mut self, path: PathBuf) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").staging_record = path;
        self
    }

    /// Call once at start: removes half-received files a crash left in recorded folders (folders with `.keep` survive),
    /// and clears what old builds left in `legacy_temp_root` (normally `temp_root()`).
    pub fn startup_cleanup(&self, legacy_temp_root: &Path) {
        self.clean_recorded_staging();
        FileReceiver::cleanup_except(legacy_temp_root, None);
    }

    fn clean_recorded_staging(&self) {
        let rec = &self.inner.staging_record;
        let Ok(text) = fs::read_to_string(rec) else { return };
        let mut seen: Vec<&str> = Vec::new();
        for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
            if !seen.contains(&line) {
                seen.push(line);
                let staging = Path::new(line);
                FileReceiver::cleanup_except(staging, None);
                remove_if_empty(staging);
            }
        }
        if let Err(e) = fs::remove_file(rec) {
            log::error(&format!("{e}"));
        }
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn peer_limit_mb(&self) -> Option<i32> {
        self.st().peer_limit_mb
    }
    pub fn set_peer_limit_mb(&self, v: Option<i32>) {
        self.st().peer_limit_mb = v;
    }
    pub fn peer_speed_mbps(&self) -> Option<i32> {
        self.st().peer_speed_mbps
    }
    pub fn set_peer_speed_mbps(&self, v: Option<i32>) {
        self.st().peer_speed_mbps = v;
    }

    pub fn progress(&self) -> Option<TransferProgress> {
        self.st().track.current()
    }

    /// What the peer has copied and we could fetch, or None.
    pub fn pending(&self) -> Option<FileListOffer> {
        self.st().pending.clone()
    }

    // ---------------- sender ----------------

    /// Files were copied here: tell the peer what is on offer (names and size only).
    pub fn offer(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let seq = {
            let mut s = self.st();
            s.offer_seq += 1;
            s.offer_seq
        };
        let copy = paths.to_vec();
        let me = self.clone();
        // Sizing a big folder walks the disk; keep it off the clipboard (UI) thread.
        std::thread::spawn(move || {
            let (entries, total) = FileBundle::plan(&copy);
            let id = new_id();
            let mut s = me.st();
            if seq != s.offer_seq {
                return; // a newer copy won
            }
            if entries.is_empty() {
                s.offer_id = NO_ID;
                s.offer_paths = None;
                s.offer_msg = None;
            } else {
                s.offer_id = id;
                s.offer_msg = Some(FileListOffer { id, count: copy.len() as i32, total_bytes: total, first_name: name_of(&copy) });
                s.offer_paths = Some(copy);
            }
            // Sent under the same lock as the check, so a late offer can never overtake a newer copy.
            let msg = s.offer_msg.clone().unwrap_or_else(FileListOffer::empty);
            (me.inner.cb.send)(msg.to_message());
        });
    }

    /// Something other than files was copied: nothing is on offer any more.
    pub fn withdraw(&self) {
        let mut s = self.st();
        s.offer_seq += 1;
        s.offer_id = NO_ID;
        s.offer_paths = None;
        s.offer_msg = None;
        (self.inner.cb.send)(FileListOffer::empty().to_message());
    }

    /// On (re)connect: tell the peer what is on offer, or that nothing is, so it never keeps a stale list.
    /// The same id is re-sent, so a request already on its way still matches.
    pub fn reannounce(&self) {
        let s = self.st();
        (self.inner.cb.send)(s.offer_msg.clone().unwrap_or_else(FileListOffer::empty).to_message());
    }

    /// Caller holds the lock (passes the state in).
    fn start_send(&self, s: &mut State, id: Guid16, paths: Vec<PathBuf>) {
        let cancel = Arc::new(AtomicBool::new(false));
        s.sending = Some((id, cancel.clone()));
        let me = self.clone();
        std::thread::spawn(move || me.run_send(id, paths, cancel));
    }

    fn clear_sending(s: &mut State, cancel: &Arc<AtomicBool>) {
        if s.sending.as_ref().is_some_and(|(_, c)| Arc::ptr_eq(c, cancel)) {
            s.sending = None;
        }
    }

    fn run_send(&self, id: Guid16, paths: Vec<PathBuf>, cancel: Arc<AtomicBool>) {
        let name = name_of(&paths);
        match self.send_all(id, &paths, &name, &cancel) {
            Ok(()) => {}
            Err(SendErr::Cancelled) => {
                self.st().track.finish(true, id, TransferState::Cancelled);
            }
            Err(SendErr::Read(msg)) => {
                log::error(&msg);
                self.refuse(id, &cancel, &format!("파일을 읽지 못해서 보내지 않았어요: {msg}"));
            }
            Err(SendErr::Net(e)) => {
                // Typically the connection closed mid-transfer; whichever path ends it first tells the person.
                log::error(&format!("{e}"));
                let failed = {
                    let mut s = self.st();
                    let failed = s.track.finish(true, id, TransferState::Failed);
                    Self::clear_sending(&mut s, &cancel);
                    failed
                };
                // If the link is still up, the receiver must not be left waiting for files that will not come.
                (self.inner.cb.send)(Message::FileCancel(id));
                if failed {
                    (self.inner.cb.notify)(DISCONNECTED_NOTICE);
                }
            }
        }
    }

    fn send_all(&self, id: Guid16, paths: &[PathBuf], name: &str, cancel: &Arc<AtomicBool>) -> Result<(), SendErr> {
        let cb = &self.inner.cb;
        let bulk = |m: Message| -> Result<(), SendErr> {
            if cancel.load(Ordering::SeqCst) {
                return Err(SendErr::Cancelled);
            }
            (cb.send_bulk)(m).map_err(|e| if cancel.load(Ordering::SeqCst) { SendErr::Cancelled } else { SendErr::Net(e) })
        };
        // Re-read now: the files may have changed or gone since they were copied.
        let (entries, total) = FileBundle::plan(paths);
        if entries.is_empty() {
            self.refuse(id, cancel, "복사해 둔 파일을 찾을 수 없어서 보내지 않았어요. 파일을 다시 복사해 주세요.");
            return Ok(());
        }
        let own = (cb.limit_bytes)();
        let peer = self.peer_limit_mb().map(|p| p.max(0) as u64 * MIB);
        if total as u64 > TransferProgress::effective_limit(own, peer) {
            let why = match peer {
                Some(pb) if pb < own => format!("상대 PC 한도({}MB)보다 커서 보내지 않았어요. 상대 PC 설정에서 한도를 올려 주세요.", n0(pb / MIB)),
                _ => format!("파일이 이 PC 한도({}MB)를 넘어서 보내지 않았어요.", n0(own / MIB)),
            };
            self.refuse(id, cancel, &why);
            return Ok(());
        }
        {
            let mut s = self.st();
            if cancel.load(Ordering::SeqCst) {
                return Ok(());
            }
            s.track.begin(true, id, name, total);
        }
        (cb.notify)(&format!("{}으로 파일을 보내기 시작했어요: {name} ({})", self.inner.peer_name, TransferProgress::size(total)));
        bulk(Message::FileOfferStart { id, total_bytes: total, count: entries.len() as i32 })?;
        for e in &entries {
            bulk(Message::FileEntry { id, relative_path: e.relative_path.replace('/', "\\"), is_directory: e.is_directory, length: e.length })?;
        }
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut pacer = SpeedPacer::new(Box::new(now_ms));
        for e in entries.iter().filter(|e| !e.is_directory) {
            let mut left = e.length as u64;
            // Read-only, and other programs may keep using the file (std opens with full sharing): the source is never changed.
            let mut f = File::open(&e.full_path).map_err(|x| SendErr::Read(format!("{}: {x}", e.full_path.display())))?;
            while left > 0 {
                let want = buf.len().min(left as usize);
                let n = f.read(&mut buf[..want]).map_err(|x| SendErr::Read(format!("{}: {x}", e.full_path.display())))?;
                if n == 0 {
                    return Err(SendErr::Read(format!("{} 파일이 보내는 도중 바뀌었어요", e.full_path.display())));
                }
                bulk(Message::FileChunk { id, data: buf[..n].to_vec() })?;
                let speed = {
                    let mut s = self.st();
                    s.track.advance(true, id, n as i64);
                    TransferProgress::effective_speed((cb.speed_mbps)(), s.peer_speed_mbps)
                };
                let wait = pacer.delay_ms(n as i32, speed);
                if wait > 0 {
                    sleep_unless_cancelled(wait as u64, cancel)?;
                }
                left -= n as u64;
            }
        }
        bulk(Message::FileOfferEnd(id))?;
        let done = {
            let mut s = self.st();
            let done = s.track.finish(true, id, TransferState::Done);
            Self::clear_sending(&mut s, cancel);
            done
        };
        if done {
            (cb.notify)(&format!("다 보냈어요: {name}"));
        }
        Ok(())
    }

    /// Sender gives up on a request: tell the peer so it stops waiting, and tell the person why.
    fn refuse(&self, id: Guid16, cancel: &Arc<AtomicBool>, why: &str) {
        {
            let mut s = self.st();
            s.track.finish(true, id, TransferState::Failed);
            Self::clear_sending(&mut s, cancel);
        }
        (self.inner.cb.send)(Message::FileCancel(id));
        (self.inner.cb.notify)(why);
    }

    // ---------------- receiver ----------------

    /// Right-click paste: ask the peer for what it offered, to be saved into `folder`.
    /// `offer_id` is the offer the person saw in the question; a newer copy since then is not fetched.
    pub fn request(&self, folder: &Path, offer_id: Guid16) -> RequestResult {
        let id = {
            let mut s = self.st();
            let Some(p) = s.pending.clone() else { return RequestResult::NothingOffered };
            if p.id != offer_id {
                return RequestResult::Changed;
            }
            // A request into a dead link is never answered, so the wait would never end ("already transferring").
            if !(self.inner.cb.is_connected)() {
                return RequestResult::NotConnected;
            }
            if s.rx.is_some() || s.requested_id != NO_ID {
                return RequestResult::Busy;
            }
            let peer = s.peer_limit_mb.map(|p| p.max(0) as u64 * MIB);
            if p.total_bytes.max(0) as u64 > TransferProgress::effective_limit((self.inner.cb.limit_bytes)(), peer) {
                return RequestResult::TooBig;
            }
            s.requested_id = p.id;
            s.requested_folder = folder.to_path_buf();
            p.id
        };
        (self.inner.cb.send)(Message::FileRequest(id));
        RequestResult::Started
    }

    /// Stops every transfer in flight on this PC, tells the peer, and deletes half-received files.
    pub fn cancel_all(&self) -> bool {
        let (mut sent, mut received) = (false, false);
        {
            let mut s = self.st();
            if let Some((id, cancel)) = s.sending.take() {
                cancel.store(true, Ordering::SeqCst);
                s.track.finish(true, id, TransferState::Cancelled);
                (self.inner.cb.send)(Message::FileCancel(id));
                sent = true;
            }
            if s.rx.is_some() {
                let id = s.rx_id;
                s.track.finish(false, id, TransferState::Cancelled);
                (self.inner.cb.send)(Message::FileCancel(id));
                s.drop_rx(); // only the hidden staging copy; nothing outside it
                received = true;
            }
            if s.requested_id != NO_ID {
                (self.inner.cb.send)(Message::FileCancel(s.requested_id));
                s.requested_id = NO_ID;
                received = true;
            }
        }
        if received {
            (self.inner.cb.notify)("파일 전송을 취소했어요. 받던 파일은 지웠어요.");
        } else if sent {
            (self.inner.cb.notify)("파일 전송을 취소했어요.");
        }
        sent || received
    }

    /// The link dropped: nothing in flight can finish, so say so instead of showing a frozen percentage.
    pub fn on_disconnected(&self) {
        let failed = {
            let mut s = self.st();
            if let Some((_, cancel)) = s.sending.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            s.drop_rx();
            // pending stays: the peer may already have re-announced on the new link. Its reannounce replaces it.
            s.requested_id = NO_ID;
            s.track.fail_all()
        };
        if failed {
            (self.inner.cb.notify)(DISCONNECTED_NOTICE);
        }
    }

    /// Called on the network thread for every file message from the peer.
    pub fn on_message(&self, m: Message) {
        let mut s = self.st();
        if let Err(e) = self.handle(&mut s, m) {
            log::error(&format!("{e}"));
            if s.rx.is_some() {
                let id = s.rx_id;
                s.track.finish(false, id, TransferState::Failed);
                (self.inner.cb.send)(Message::FileCancel(id));
            }
            s.drop_rx();
            (self.inner.cb.notify)(&format!("상대 PC에서 온 파일을 받지 못했어요: {e}"));
        }
    }

    fn handle(&self, s: &mut State, m: Message) -> io::Result<()> {
        let cb = &self.inner.cb;
        match m {
            Message::FileListOffer { id, count, total_bytes, first_name } => {
                s.pending = (count > 0).then_some(FileListOffer { id, count, total_bytes, first_name });
            }
            Message::FileRequest(id) => {
                let paths = s.offer_paths.clone();
                match paths {
                    Some(p) if id == s.offer_id && s.sending.is_none() => self.start_send(s, id, p),
                    _ => (cb.send)(Message::FileCancel(id)),
                }
            }
            Message::FileOfferStart { id, total_bytes, .. } => {
                // Files only come when asked for: anything unrequested is refused, nothing is written.
                if id == NO_ID || id != s.requested_id || s.rx.is_some() {
                    (cb.send)(Message::FileCancel(id));
                    return Ok(());
                }
                s.requested_id = NO_ID;
                let limit = (cb.limit_bytes)();
                if total_bytes < 0 || total_bytes as u64 > limit {
                    (cb.notify)(&format!("파일이 이 PC 한도({}MB)보다 커서 받지 않았어요. 설정에서 한도를 올려 주세요.", n0(limit / MIB)));
                    (cb.send)(Message::FileCancel(id));
                    return Ok(());
                }
                let dest = s.requested_folder.clone();
                let staging = dest.join(STAGING_FOLDER_NAME);
                let prepared = (|| -> io::Result<()> {
                    fs::create_dir_all(&dest)?;
                    fs::create_dir_all(&staging)?;
                    hide(&staging);
                    FileReceiver::cleanup_except(&staging, None);
                    Ok(())
                })();
                if let Err(e) = prepared {
                    log::error(&format!("{e}"));
                    (cb.notify)(&format!("이 폴더({})에 쓸 수 없어서 받지 않았어요. 다른 폴더에서 다시 가져와 주세요.", dest.display()));
                    (cb.send)(Message::FileCancel(id));
                    return Ok(());
                }
                // So a crash is cleaned up next start.
                if let Err(e) = self.record_staging(&staging) {
                    log::error(&format!("{e}"));
                }
                s.rx = Some(FileReceiver::new(&staging, &id)?);
                s.rx_staging = staging;
                s.rx_dest = dest;
                s.rx_id = id;
                s.rx_remaining = total_bytes;
                s.rx_tops.clear();
                let first = s.pending.as_ref().filter(|p| p.id == id).map(|p| p.first_name.clone()).unwrap_or_default();
                s.track.begin(false, id, &first, total_bytes);
                (cb.notify)(&format!(
                    "{}에서 파일을 받기 시작했어요: {}. 트레이 아이콘을 누르면 진행 상황이 보여요.",
                    self.inner.peer_name,
                    TransferProgress::size(total_bytes)
                ));
            }
            Message::FileEntry { id, relative_path, is_directory, length } if s.rx.is_some() && id == s.rx_id => {
                s.rx.as_mut().expect("checked").add(&relative_path, is_directory, length)?;
                let top = relative_path.split(['\\', '/']).next().unwrap_or("").to_string();
                if !s.rx_tops.iter().any(|t| t.eq_ignore_ascii_case(&top)) {
                    s.rx_tops.push(top);
                    let name = if s.rx_tops.len() == 1 { s.rx_tops[0].clone() } else { format!("{} 외 {}개", s.rx_tops[0], s.rx_tops.len() - 1) };
                    s.track.set_name(false, id, &name);
                }
            }
            Message::FileChunk { id, data } if s.rx.is_some() && id == s.rx_id => {
                s.rx_remaining -= data.len() as i64;
                if s.rx_remaining < 0 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "More data than announced"));
                }
                s.rx.as_mut().expect("checked").write(&data)?;
                s.track.advance(false, id, data.len() as i64);
            }
            Message::FileOfferEnd(id) if s.rx.is_some() && id == s.rx_id => {
                let tops = s.rx.as_mut().expect("checked").complete()?;
                let (saved, not_moved) = FileReceiver::move_into(&tops, &s.rx_dest);
                if !not_moved.is_empty() {
                    // Never delete what arrived: keep it, protect it from cleanup and say where it is.
                    let rx = s.rx.take().expect("checked");
                    rx.keep_for_user()?;
                    s.track.finish(false, id, TransferState::Failed);
                    (cb.notify)(&format!("받은 파일을 폴더로 옮기지 못했어요. 파일은 {} 폴더에 그대로 있어요. 직접 옮겨 주세요.", rx.root().display()));
                    return Ok(());
                }
                s.drop_rx(); // only the emptied staging folder is left; remove it
                s.track.finish(false, id, TransferState::Done);
                (cb.saved)(saved, s.rx_dest.clone());
            }
            Message::FileCancel(id) => {
                if s.sending.as_ref().is_some_and(|(sid, _)| *sid == id) {
                    // The peer stopped it (its cancel button, or it refused); it shows its own reason.
                    if s.track.finish(true, id, TransferState::Failed) {
                        (cb.notify)("상대 PC에서 파일 전송을 멈췄어요.");
                    }
                    if let Some((_, c)) = s.sending.take() {
                        c.store(true, Ordering::SeqCst);
                    }
                } else if s.rx.is_some() && id == s.rx_id {
                    s.drop_rx();
                    s.track.finish(false, id, TransferState::Cancelled);
                    (cb.notify)("상대 PC에서 파일 전송을 멈췄어요. 받던 파일은 지웠어요.");
                } else if id == s.requested_id && id != NO_ID {
                    s.requested_id = NO_ID; // the sender could not send; its PC shows why
                    (cb.notify)("상대 PC가 파일을 보내지 못했어요. 상대 PC에 뜬 알림을 확인해 주세요.");
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn record_staging(&self, staging: &Path) -> io::Result<()> {
        use std::io::Write;
        if let Some(dir) = self.inner.staging_record.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&self.inner.staging_record)?;
        writeln!(f, "{}", staging.display())
    }
}

/// Sleeps in short slices so a cancel stops a paced send at once.
fn sleep_unless_cancelled(ms: u64, cancel: &AtomicBool) -> Result<(), SendErr> {
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(SendErr::Cancelled);
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::guid_n;
    use super::super::receiver::STAGING_FOLDER_NAME;
    use super::super::temp_dir;
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    #[derive(Default)]
    struct Shared {
        replies: Mutex<Vec<Message>>,
        bulk: Mutex<Vec<Message>>,
        notices: Mutex<Vec<String>>,
        saved: Mutex<Option<Vec<PathBuf>>>,
        connected: AtomicBool,
        /// when set, the 2nd chunk waits until this turns true (or 5s pass)
        hold_chunk2: AtomicBool,
        fail_bulk: AtomicBool,
    }

    struct Rig {
        dir: PathBuf,
        sh: Arc<Shared>,
    }

    impl Rig {
        fn new() -> Self {
            let sh = Arc::new(Shared::default());
            sh.connected.store(true, Ordering::SeqCst);
            Rig { dir: temp_dir("ft"), sh }
        }

        fn transfer(&self, limit: u64, speed: i32) -> FileTransfer {
            let sh = &self.sh;
            let (a, b, c, d, f) = (sh.clone(), sh.clone(), sh.clone(), sh.clone(), sh.clone());
            FileTransfer::new(
                Box::new(move || limit),
                "게임컴".into(),
                Box::new(move |n| a.notices.lock().unwrap().push(n.to_string())),
                Box::new(move |p, _| *b.saved.lock().unwrap() = Some(p)),
                Box::new(move |m| c.replies.lock().unwrap().push(m)),
                Box::new(move |m| {
                    if d.fail_bulk.load(Ordering::SeqCst) {
                        return Err(io::Error::other("boom"));
                    }
                    let chunks = {
                        let mut v = d.bulk.lock().unwrap();
                        v.push(m.clone());
                        v.iter().filter(|x| matches!(x, Message::FileChunk { .. })).count()
                    };
                    if matches!(m, Message::FileChunk { .. }) && chunks == 2 {
                        let until = Instant::now() + Duration::from_secs(5);
                        while d.hold_chunk2.load(Ordering::SeqCst) && Instant::now() < until {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    Ok(())
                }),
                Box::new(move || speed),
                Box::new(move || f.connected.load(Ordering::SeqCst)),
            )
            .with_staging_record(self.dir.join("staging.txt"))
        }

        fn new_t(&self) -> FileTransfer {
            self.transfer(1 << 30, 0)
        }

        fn folder(&self, name: &str) -> PathBuf {
            let p = self.dir.join(name);
            fs::create_dir_all(&p).unwrap();
            p
        }

        fn source(&self, name: &str, bytes: usize) -> PathBuf {
            let p = self.folder("src").join(name);
            fs::write(&p, (0..bytes).map(|i| i as u8).collect::<Vec<u8>>()).unwrap();
            p
        }

        fn replies(&self) -> Vec<Message> {
            self.sh.replies.lock().unwrap().clone()
        }
        fn bulk(&self) -> Vec<Message> {
            self.sh.bulk.lock().unwrap().clone()
        }
        fn notices(&self) -> Vec<String> {
            self.sh.notices.lock().unwrap().clone()
        }

        fn wait_for<T>(&self, mut f: impl FnMut() -> Option<T>) -> T {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(v) = f() {
                    return v;
                }
                assert!(Instant::now() < until, "timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn wait_offer(&self) -> FileListOffer {
            self.wait_for(|| {
                self.replies().into_iter().find_map(|m| match m {
                    Message::FileListOffer { id, count, total_bytes, first_name } if count > 0 => {
                        Some(FileListOffer { id, count, total_bytes, first_name })
                    }
                    _ => None,
                })
            })
        }

        fn wait_end(&self) {
            self.wait_for(|| self.bulk().iter().any(|m| matches!(m, Message::FileOfferEnd(_))).then_some(()));
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn gid(n: u8) -> Guid16 {
        [n; 16]
    }

    fn offer_msg(id: Guid16, total: i64, name: &str) -> Message {
        Message::FileListOffer { id, count: 1, total_bytes: total, first_name: name.into() }
    }

    fn empty_offer() -> Message {
        FileListOffer::empty().to_message()
    }

    /// Receiver side: the peer offered one file and we asked for it.
    fn requested(rig: &Rig, folder: &Path, size: i64, limit: u64) -> (FileTransfer, Guid16) {
        let t = rig.transfer(limit, 0);
        let id = new_id();
        t.on_message(offer_msg(id, size, "a.txt"));
        assert_eq!(t.request(folder, id), RequestResult::Started);
        (t, id)
    }

    fn stream(t: &FileTransfer, id: Guid16, name: &str, data: &[u8], end: bool) {
        t.on_message(Message::FileOfferStart { id, total_bytes: data.len() as i64, count: 1 });
        t.on_message(Message::FileEntry { id, relative_path: name.into(), is_directory: false, length: data.len() as i64 });
        t.on_message(Message::FileChunk { id, data: data.to_vec() });
        if end {
            t.on_message(Message::FileOfferEnd(id));
        }
    }

    // ---- sender ----

    #[test]
    fn request_while_disconnected_is_refused_and_leaves_nothing_waiting() {
        let rig = Rig::new();
        let t = rig.new_t();
        let id = gid(7);
        t.on_message(offer_msg(id, 10, "a.txt")); // offered before the link dropped
        rig.sh.connected.store(false, Ordering::SeqCst);
        assert_eq!(t.request(&rig.folder("dest"), id), RequestResult::NotConnected);
        assert!(!rig.replies().iter().any(|m| matches!(m, Message::FileRequest(_)))); // nothing sent into a dead link
        rig.sh.connected.store(true, Ordering::SeqCst); // link back: a new paste must work, not say "busy"
        assert_eq!(t.request(&rig.folder("dest"), id), RequestResult::Started);
    }

    #[test]
    fn copy_only_announces() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.offer(&[rig.source("a.txt", 10)]);
        let o = rig.wait_offer();
        assert_eq!((o.count, o.total_bytes, o.first_name.as_str()), (1, 10, "a.txt"));
        std::thread::sleep(Duration::from_millis(50));
        assert!(rig.bulk().is_empty());
    }

    #[test]
    fn non_file_copy_withdraws() {
        let rig = Rig::new();
        rig.new_t().withdraw();
        assert_eq!(rig.replies(), vec![empty_offer()]);
    }

    #[test]
    fn request_streams_the_offered_files() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.offer(&[rig.source("a.txt", 10)]);
        let o = rig.wait_offer();
        t.on_message(Message::FileRequest(o.id));
        rig.wait_end();
        let b = rig.bulk();
        assert!(matches!(b[0], Message::FileOfferStart { id, total_bytes: 10, count: 1 } if id == o.id));
        assert!(matches!(&b[1], Message::FileEntry { id, relative_path, length: 10, is_directory: false } if *id == o.id && relative_path == "a.txt"));
        let sum: usize = b.iter().map(|m| if let Message::FileChunk { data, .. } = m { data.len() } else { 0 }).sum();
        assert_eq!(sum, 10);
        assert!(matches!(b.last().unwrap(), Message::FileOfferEnd(id) if *id == o.id));
    }

    #[test]
    fn unknown_request_refused() {
        let rig = Rig::new();
        rig.new_t().on_message(Message::FileRequest(gid(9)));
        assert_eq!(rig.replies(), vec![Message::FileCancel(gid(9))]);
    }

    #[test]
    fn source_gone_before_request_refuses() {
        let rig = Rig::new();
        let t = rig.new_t();
        let src = rig.source("a.txt", 10);
        t.offer(&[src.clone()]);
        let o = rig.wait_offer();
        fs::remove_file(src).unwrap();
        t.on_message(Message::FileRequest(o.id));
        rig.wait_for(|| rig.replies().contains(&Message::FileCancel(o.id)).then_some(()));
        rig.wait_for(|| (!rig.notices().is_empty()).then_some(()));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(rig.notices().len(), 1);
    }

    #[test]
    fn cancel_while_sending_leaves_source_untouched() {
        let rig = Rig::new();
        let src = rig.source("big.bin", CHUNK_SIZE * 3);
        let before = (fs::read(&src).unwrap(), fs::metadata(&src).unwrap().modified().unwrap());
        rig.sh.hold_chunk2.store(true, Ordering::SeqCst);
        let t = rig.new_t();
        t.offer(&[src.clone()]);
        let o = rig.wait_offer();
        t.on_message(Message::FileRequest(o.id));
        rig.wait_for(|| (rig.bulk().iter().filter(|m| matches!(m, Message::FileChunk { .. })).count() >= 2).then_some(()));
        assert!(t.cancel_all());
        rig.sh.hold_chunk2.store(false, Ordering::SeqCst);
        assert!(rig.replies().contains(&Message::FileCancel(o.id)));
        assert_eq!(t.progress().unwrap().state, TransferState::Cancelled);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!rig.bulk().iter().any(|m| matches!(m, Message::FileOfferEnd(_)))); // the send stopped
        assert_eq!(fs::read(&src).unwrap(), before.0);
        assert_eq!(fs::metadata(&src).unwrap().modified().unwrap(), before.1);
    }

    /// Offers one file, asks for it, and returns how long the whole send took.
    fn timed_send(rig: &Rig, t: &FileTransfer, src: PathBuf) -> Duration {
        t.offer(&[src]);
        let o = rig.wait_offer();
        let start = Instant::now();
        t.on_message(Message::FileRequest(o.id));
        rig.wait_end();
        start.elapsed()
    }

    #[test]
    fn paced_send_takes_at_least_the_limit() {
        let rig = Rig::new();
        let src = rig.source("paced.bin", 3 << 19); // 1.5MiB at 1MB/s
        let took = timed_send(&rig, &rig.transfer(1 << 30, 1), src.clone());
        assert!(took >= Duration::from_millis(1000), "{took:?}");
        let got: Vec<u8> = rig.bulk().into_iter().flat_map(|m| if let Message::FileChunk { data, .. } = m { data } else { vec![] }).collect();
        assert_eq!(got, fs::read(src).unwrap());
    }

    #[test]
    fn peer_speed_smaller_wins() {
        let rig = Rig::new();
        let t = rig.transfer(1 << 30, 0);
        t.set_peer_speed_mbps(Some(1));
        let took = timed_send(&rig, &t, rig.source("peer.bin", 3 << 19));
        assert!(took >= Duration::from_millis(1000), "{took:?}");
    }

    #[test]
    fn cancel_during_paced_send_stops_quickly() {
        let rig = Rig::new();
        let src = rig.source("slow.bin", 10 << 20);
        let before = fs::read(&src).unwrap();
        let t = rig.transfer(1 << 30, 1);
        t.offer(&[src.clone()]);
        let o = rig.wait_offer();
        t.on_message(Message::FileRequest(o.id));
        std::thread::sleep(Duration::from_millis(200));
        assert!(t.cancel_all());
        let until = Instant::now() + Duration::from_millis(1000);
        while Instant::now() < until && t.progress().map(|p| p.state) != Some(TransferState::Cancelled) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(t.progress().unwrap().state, TransferState::Cancelled);
        assert_eq!(fs::read(&src).unwrap(), before);
    }

    // ---- receiver ----

    #[test]
    fn request_without_offer_returns_nothing_offered() {
        let rig = Rig::new();
        assert_eq!(rig.new_t().request(&rig.folder("dest"), gid(1)), RequestResult::NothingOffered);
    }

    #[test]
    fn withdrawn_clears_pending() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(offer_msg(gid(1), 3, "a.txt"));
        t.on_message(empty_offer());
        assert!(t.pending().is_none());
    }

    #[test]
    fn request_over_limit_is_too_big() {
        let rig = Rig::new();
        let t = rig.transfer(5, 0);
        t.on_message(offer_msg(gid(1), 10, "a.txt"));
        assert_eq!(t.request(&rig.folder("dest"), gid(1)), RequestResult::TooBig);
        assert!(rig.replies().is_empty());
    }

    #[test]
    fn request_sends_file_request_and_saves_into_that_folder() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 3, 1 << 30);
        assert_eq!(rig.replies(), vec![Message::FileRequest(id)]);
        stream(&t, id, "a.txt", &[1, 2, 3], true);
        assert_eq!(rig.sh.saved.lock().unwrap().clone().unwrap(), vec![dest.join("a.txt")]);
        assert_eq!(fs::read(dest.join("a.txt")).unwrap(), vec![1, 2, 3]);
        assert!(!dest.join(STAGING_FOLDER_NAME).exists()); // no trace left
        assert_eq!(t.progress().unwrap().state, TransferState::Done);
    }

    #[test]
    fn korean_destination_folder() {
        let rig = Rig::new();
        let dest = rig.dir.join("녹화폴더").join("편집용"); // does not exist yet
        let (t, id) = requested(&rig, &dest, 3, 1 << 30);
        stream(&t, id, "영상 파일.txt", &[1, 2, 3], true);
        assert_eq!(rig.sh.saved.lock().unwrap().clone().unwrap(), vec![dest.join("영상 파일.txt")]);
        assert_eq!(fs::read(dest.join("영상 파일.txt")).unwrap(), vec![1, 2, 3]);
        assert!(!dest.join(STAGING_FOLDER_NAME).exists());
    }

    #[test]
    fn second_request_while_receiving_is_refused() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 6, 1 << 30);
        t.on_message(Message::FileOfferStart { id, total_bytes: 6, count: 1 });
        t.on_message(Message::FileEntry { id, relative_path: "a.txt".into(), is_directory: false, length: 6 });
        t.on_message(Message::FileChunk { id, data: vec![0; 3] });
        let second = gid(2);
        t.on_message(offer_msg(second, 1, "b.txt"));
        assert_eq!(t.request(&dest, second), RequestResult::Busy);
        t.on_message(Message::FileChunk { id, data: vec![0; 3] });
        t.on_message(Message::FileOfferEnd(id));
        assert!(dest.join("a.txt").exists()); // the first one still finished
    }

    #[test]
    fn receiver_cancel_deletes_partial_and_tells_sender() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 100, 1 << 30);
        stream(&t, id, "a.txt", &[0; 40], false);
        rig.sh.replies.lock().unwrap().clear();
        assert!(t.cancel_all());
        assert_eq!(rig.replies(), vec![Message::FileCancel(id)]);
        assert!(!dest.join(STAGING_FOLDER_NAME).exists());
        assert!(!dest.join("a.txt").exists());
    }

    #[test]
    fn sender_cancel_receiver_cleans_partial() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 100, 1 << 30);
        stream(&t, id, "a.txt", &[0; 40], false);
        t.on_message(Message::FileCancel(id));
        assert!(!dest.join(STAGING_FOLDER_NAME).exists());
        assert_eq!(t.progress().unwrap().state, TransferState::Cancelled);
    }

    #[test]
    fn unrequested_offer_start_refused() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let t = rig.new_t();
        t.on_message(Message::FileOfferStart { id: gid(5), total_bytes: 3, count: 1 });
        assert_eq!(rig.replies(), vec![Message::FileCancel(gid(5))]);
        assert!(!dest.join(STAGING_FOLDER_NAME).exists());
    }

    #[test]
    fn unwritable_folder_rejects_and_tells_sender() {
        let rig = Rig::new();
        let file = rig.dir.join("afile");
        fs::write(&file, "x").unwrap();
        let (t, id) = requested(&rig, &file.join("sub"), 10, 1 << 30); // a folder cannot be made under a file
        rig.sh.replies.lock().unwrap().clear();
        t.on_message(Message::FileOfferStart { id, total_bytes: 10, count: 1 });
        assert_eq!(rig.replies(), vec![Message::FileCancel(id)]);
        assert!(rig.notices().iter().any(|n| n.contains("쓸 수 없어서")));
    }

    #[cfg(windows)]
    #[test]
    fn move_fails_keeps_files_and_says_where() {
        use std::os::windows::fs::OpenOptionsExt;
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 3, 1 << 30);
        stream(&t, id, "a.txt", &[1, 2, 3], false);
        let staged_dir = dest.join(STAGING_FOLDER_NAME).join(guid_n(&id));
        let staged = staged_dir.join("a.txt");
        {
            let _hold = fs::OpenOptions::new().read(true).share_mode(0).open(&staged).unwrap(); // a scanner holding it
            t.on_message(Message::FileOfferEnd(id));
        }
        assert!(staged.exists()); // nothing deleted
        assert!(rig.notices().iter().any(|n| n.contains(&staged_dir.display().to_string())));
        assert!(rig.sh.saved.lock().unwrap().is_none());
        assert!(staged_dir.join(".keep").exists());
    }

    // ---- review fixes ----

    #[test]
    fn disconnect_keeps_pending_offer() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(offer_msg(gid(3), 3, "a.txt"));
        t.on_disconnected(); // our timer may notice the drop after the peer re-announced
        assert_eq!(t.pending().unwrap().id, gid(3));
    }

    #[test]
    fn reannounce_sends_the_same_offer_or_an_empty_one() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.reannounce();
        assert_eq!(rig.replies(), vec![empty_offer()]);
        t.offer(&[rig.source("a.txt", 10)]);
        rig.wait_for(|| (rig.replies().len() >= 2).then_some(()));
        let offer = rig.replies()[1].clone();
        rig.sh.replies.lock().unwrap().clear();
        t.reannounce();
        assert_eq!(rig.replies(), vec![offer]); // same id: a request already on its way still matches
    }

    #[test]
    fn request_stale_offer_is_refused() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(offer_msg(gid(1), 3, "a.txt"));
        t.on_message(offer_msg(gid(2), 70, "big")); // copied again while the question was open
        assert_eq!(t.request(&rig.folder("dest"), gid(1)), RequestResult::Changed);
        assert!(rig.replies().is_empty());
    }

    #[test]
    fn offer_then_withdraw_last_word_is_withdraw() {
        let rig = Rig::new();
        let t = rig.new_t();
        for i in 0..20 {
            t.offer(&[rig.source(&format!("f{i}.txt"), 10)]);
            t.withdraw();
        }
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rig.replies().last().unwrap(), &empty_offer());
    }

    #[test]
    fn crash_leftovers_are_cleaned_on_next_start() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 100, 1 << 30);
        stream(&t, id, "a.txt", &[0; 40], false); // then the program dies mid-transfer
        let staging = dest.join(STAGING_FOLDER_NAME);
        assert!(staging.exists());
        rig.new_t().startup_cleanup(&rig.dir.join("no-legacy")); // next start
        assert!(!staging.exists());
    }

    #[test]
    fn send_fails_unexpectedly_tells_the_receiver() {
        let rig = Rig::new();
        rig.sh.fail_bulk.store(true, Ordering::SeqCst);
        let t = rig.new_t();
        t.offer(&[rig.source("a.txt", 10)]);
        let o = rig.wait_offer();
        t.on_message(Message::FileRequest(o.id));
        rig.wait_for(|| rig.replies().contains(&Message::FileCancel(o.id)).then_some(())); // otherwise the receiver waits forever
    }

    // ---- new ----

    #[test]
    fn transfer_fails_when_peer_drops() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 100, 1 << 30);
        stream(&t, id, "a.txt", &[0; 40], false);
        assert!(dest.join(STAGING_FOLDER_NAME).join(guid_n(&id)).exists());
        t.on_disconnected();
        assert_eq!(t.progress().unwrap().state, TransferState::Failed);
        assert!(!dest.join(STAGING_FOLDER_NAME).exists()); // temp folder cleaned up
        assert!(rig.notices().iter().any(|n| n.contains("연결이 끊겨서")));
        rig.sh.connected.store(false, Ordering::SeqCst);
        assert_eq!(t.request(&dest, id), RequestResult::NotConnected);
    }

    #[test]
    fn disconnect_notice_only_once() {
        let rig = Rig::new();
        let (t, id) = requested(&rig, &rig.folder("dest"), 100, 1 << 30);
        stream(&t, id, "a.txt", &[0; 40], false);
        t.on_disconnected();
        t.on_disconnected();
        assert_eq!(rig.notices().iter().filter(|n| n.contains("연결이 끊겨서")).count(), 1);
    }

    #[test]
    fn n0_groups_thousands() {
        assert_eq!((n0(0), n0(999), n0(1000), n0(80000), n0(1234567)), ("0".into(), "999".into(), "1,000".into(), "80,000".into(), "1,234,567".into()));
    }
}
