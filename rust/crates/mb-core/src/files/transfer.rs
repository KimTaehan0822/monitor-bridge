//! Copy announces, paste fetches: copying files only tells the peer what is on offer; the files travel when the
//! peer asks for them (right-click paste) and land in the folder it chose. Source files are only ever read.
//! No Windows or UI code here: everything the outside world does goes through the callbacks given to `new`.
//! The callbacks run on the network or sender threads and must not call back into `FileTransfer`.
//! Several PCs: every message names the PC it goes to or came from (its `pc_id`; with two PCs always the other one).
//! One transfer at a time on this PC: a request that comes while one runs waits (at most 3) and starts after it ends.

use super::bundle::FileBundle;
use super::pacer::SpeedPacer;
use super::progress::{TransferProgress, TransferState};
use super::receiver::{FileReceiver, STAGING_FOLDER_NAME};
use super::tracker::{now_ms, TransferTracker};
use crate::log;
use crate::protocol::messages::{FileItem, Guid16, Message, MAX_ITEMS};
use std::fs::{self, File};
use std::io::{self, Read};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const CHUNK_SIZE: usize = 60 * 1024; // fits one 64KB fragment with its header
const MIB: u64 = 1 << 20;
const NO_ID: Guid16 = [0; 16];
const DISCONNECTED_NOTICE: &str = "연결이 끊겨서 파일 전송이 멈췄어요. 다시 가져와 주세요.";
pub const WAITING_NOTICE: &str = "앞 전송이 끝나면 시작해요";
const MAX_WAITING: usize = 3;
/// On the giving PC when a request finds the line full (the asking PC is told to look here).
pub const QUEUE_FULL_NOTICE: &str = "기다리는 전송이 많아서 이번 요청은 취소했어요. 앞 전송이 끝난 뒤 다시 붙여넣어 주세요.";
/// `send` to this goes to every PC linked to this one (the file offer).
pub const EVERY_PC: &str = "*";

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
    /// Another transfer runs: this one starts when it ends.
    Queued,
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

/// The copied-file list to show: this PC's or the latest of another PC.
#[derive(Debug, Clone, PartialEq)]
pub struct ListView {
    /// None = this PC copied; Some(pc) = that PC did (Some("") = the main PC seen from a sub PC).
    pub owner: Option<String>,
    pub from_label: String,
    pub id: Guid16,
    /// At most `MAX_ITEMS`; `more` counts the rest.
    pub items: Vec<FileItem>,
    pub more: i32,
    pub count: i32,
    pub total_bytes: i64,
    /// false = an old build copied: counts only, no items.
    pub known: bool,
    /// Being sent or waiting to be: no removing.
    pub locked: bool,
}

/// Sends a message to a PC by its pc_id.
pub type SendFn = dyn Fn(&str, Message) + Send + Sync;
pub type SendBulkFn = dyn Fn(&str, Message) -> io::Result<()> + Send + Sync;
/// A PC's name for notices (None: the two-PC words).
pub type PcNameFn = dyn Fn(&str) -> Option<String> + Send + Sync;

struct Callbacks {
    /// This PC's copy limit in bytes.
    limit_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    /// Saved items' final paths and their folder; the caller tells the person.
    saved: Box<dyn Fn(Vec<PathBuf>, PathBuf) + Send + Sync>,
    /// Sends a small message to that PC (`EVERY_PC`: all) right away.
    send: Box<SendFn>,
    /// Queues a file message to that PC behind cursor traffic; may block, errors once the link is closed.
    send_bulk: Box<SendBulkFn>,
    /// This PC's send limit in MB/s (0 = none), read per chunk so a saved change applies at once.
    speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
    is_connected: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// That PC's name with three PCs or more; None keeps the two-PC words ("메인컴", "상대 PC").
    pc_name: Box<PcNameFn>,
}

/// A request that waits for the transfer running now.
enum Waiting {
    /// That PC asked for our files.
    Send { to: String, id: Guid16 },
    /// The person pasted that PC's files here.
    Fetch { from: String, id: Guid16, folder: PathBuf },
}

impl Waiting {
    fn pc(&self) -> &str {
        match self {
            Waiting::Send { to, .. } => to,
            Waiting::Fetch { from, .. } => from,
        }
    }
}

struct State {
    // Sender side.
    offer_seq: u64,
    offer_id: Guid16,
    offer_paths: Option<Vec<PathBuf>>,
    offer_msg: Option<FileListOffer>,
    /// One per offered path, in the same order.
    offer_items: Vec<FileItem>,
    /// To which PC, which offer.
    sending: Option<(String, Guid16, Arc<AtomicBool>)>,
    // Receiver side.
    /// The latest offer of any PC, with that PC.
    pending: Option<(String, FileListOffer)>,
    /// The top items of `pending` with the count past `MAX_ITEMS`; None until they come (old builds never send them).
    pending_items: Option<(Vec<FileItem>, i32)>,
    /// Our copy changed after `pending` did: `list_view` shows ours.
    mine_newer: bool,
    /// The last offer id each PC sent: the same id again is a re-announce (reconnect, settings saved), not a newer list.
    seen_offers: HashMap<String, Guid16>,
    /// Asked that PC for that offer; its files have not started coming yet.
    requested: Option<(String, Guid16)>,
    requested_folder: PathBuf,
    rx: Option<FileReceiver>,
    rx_from: String,
    rx_id: Guid16,
    rx_remaining: i64,
    rx_dest: PathBuf,
    rx_staging: PathBuf,
    rx_tops: Vec<String>,
    track: TransferTracker,
    peer_limit_mb: HashMap<String, i32>,
    peer_speed_mbps: HashMap<String, i32>,
    waiting: VecDeque<Waiting>,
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
    /// A transfer runs, or a request waits for its answer.
    fn busy(&self) -> bool {
        self.sending.is_some() || self.rx.is_some() || self.requested.is_some()
    }

    fn requested_is(&self, from: &str, id: Guid16) -> bool {
        id != NO_ID && self.requested.as_ref().is_some_and(|(f, r)| f == from && *r == id)
    }

    fn rx_is(&self, from: &str, id: Guid16) -> bool {
        self.rx.is_some() && self.rx_from == from && self.rx_id == id
    }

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
        send: Box<SendFn>,
        send_bulk: Box<SendBulkFn>,
        speed_mbps: Box<dyn Fn() -> i32 + Send + Sync>,
        is_connected: Box<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Self {
        let cb = Callbacks { limit_bytes, notify, saved, send, send_bulk, speed_mbps, is_connected, pc_name: Box::new(|_| None) };
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
        let state = State {
            offer_seq: 0,
            offer_id: NO_ID,
            offer_paths: None,
            offer_msg: None,
            offer_items: Vec::new(),
            sending: None,
            pending: None,
            pending_items: None,
            mine_newer: false,
            seen_offers: HashMap::new(),
            requested: None,
            requested_folder: PathBuf::new(),
            rx: None,
            rx_from: String::new(),
            rx_id: NO_ID,
            rx_remaining: 0,
            rx_dest: PathBuf::new(),
            rx_staging: PathBuf::new(),
            rx_tops: Vec::new(),
            track: TransferTracker::new(&peer_name, None),
            peer_limit_mb: HashMap::new(),
            peer_speed_mbps: HashMap::new(),
            waiting: VecDeque::new(),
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

    /// Names the PCs in notices when there are three or more (see `Callbacks::pc_name`). Call right after `new`.
    pub fn with_pc_names(mut self, pc_name: Box<PcNameFn>) -> Self {
        Arc::get_mut(&mut self.inner).expect("not shared yet").cb.pc_name = pc_name;
        self
    }

    /// "메인컴"/"서브컴퓨터" with two PCs, that PC's name with more.
    pub fn peer_label(&self, pc: &str) -> String {
        (self.inner.cb.pc_name)(pc).unwrap_or_else(|| self.inner.peer_name.clone())
    }

    /// "상대 PC" with two PCs, that PC's name with more.
    fn peer_word(&self, pc: &str) -> String {
        (self.inner.cb.pc_name)(pc).unwrap_or_else(|| "상대 PC".into())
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

    pub fn peer_limit_mb(&self, pc: &str) -> Option<i32> {
        self.st().peer_limit_mb.get(pc).copied()
    }
    pub fn set_peer_limit_mb(&self, pc: &str, v: Option<i32>) {
        set_or_clear(&mut self.st().peer_limit_mb, pc, v);
    }
    pub fn peer_speed_mbps(&self, pc: &str) -> Option<i32> {
        self.st().peer_speed_mbps.get(pc).copied()
    }
    pub fn set_peer_speed_mbps(&self, pc: &str, v: Option<i32>) {
        set_or_clear(&mut self.st().peer_speed_mbps, pc, v);
    }

    /// PCs a transfer runs or waits with (their links must stay open).
    pub fn busy_with(&self) -> Vec<String> {
        let s = self.st();
        let mut pcs: Vec<String> = s.waiting.iter().map(|w| w.pc().to_string()).collect();
        pcs.extend(s.sending.as_ref().map(|(to, _, _)| to.clone()));
        pcs.extend(s.requested.as_ref().map(|(from, _)| from.clone()));
        pcs.extend(s.rx.is_some().then(|| s.rx_from.clone()));
        pcs
    }

    pub fn progress(&self) -> Option<TransferProgress> {
        self.st().track.current()
    }

    /// What another PC copied last and we could fetch (with that PC), or None.
    pub fn pending(&self) -> Option<(String, FileListOffer)> {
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
            let mut any = false;
            let items: Vec<FileItem> = copy
                .iter()
                .map(|p| {
                    let one = std::slice::from_ref(p);
                    let (entries, bytes) = FileBundle::plan(one);
                    any |= !entries.is_empty();
                    FileItem { name: name_of(one), bytes, folder: p.is_dir() }
                })
                .collect();
            let mut s = me.st();
            if seq != s.offer_seq {
                return; // a newer copy won
            }
            // Sent under the same lock as the check, so a late offer can never overtake a newer copy.
            me.set_offer(&mut s, if any { copy } else { Vec::new() }, items);
        });
    }

    /// Something other than files was copied: nothing is on offer any more.
    pub fn withdraw(&self) {
        let mut s = self.st();
        s.offer_seq += 1;
        self.set_offer(&mut s, Vec::new(), Vec::new());
    }

    /// Caller holds the lock. Replaces what is on offer (nothing when `paths` is empty) under a new id and tells every PC.
    fn set_offer(&self, s: &mut State, paths: Vec<PathBuf>, items: Vec<FileItem>) {
        if paths.is_empty() {
            s.offer_id = NO_ID;
            s.offer_paths = None;
            s.offer_msg = None;
            s.offer_items = Vec::new();
        } else {
            let id = new_id();
            let total_bytes = items.iter().map(|i| i.bytes).sum();
            s.offer_id = id;
            s.offer_msg = Some(FileListOffer { id, count: paths.len() as i32, total_bytes, first_name: name_of(&paths) });
            s.offer_paths = Some(paths);
            s.offer_items = items;
        }
        s.mine_newer = true;
        self.announce(s, EVERY_PC);
    }

    /// Caller holds the lock. The offer (or that there is none), then its items right behind it.
    fn announce(&self, s: &State, to: &str) {
        let send = &self.inner.cb.send;
        send(to, s.offer_msg.clone().unwrap_or_else(FileListOffer::empty).to_message());
        if s.offer_msg.is_some() {
            let (items, more) = top_items(&s.offer_items);
            send(to, Message::FileListItems { from_pc_id: String::new(), id: s.offer_id, items, more });
        }
    }

    /// On (re)connect: tell that PC (`EVERY_PC`: all) what is on offer, or that nothing is, so it never keeps a
    /// stale list. The same id is re-sent, so a request already on its way still matches.
    pub fn reannounce(&self, to: &str) {
        let s = self.st();
        self.announce(&s, to);
    }

    /// Our offer is being sent or waits to be.
    fn offer_locked(s: &State) -> bool {
        let id = s.offer_id;
        s.sending.as_ref().is_some_and(|(_, i, _)| *i == id) || s.waiting.iter().any(|w| matches!(w, Waiting::Send { id: i, .. } if *i == id))
    }

    /// Caller holds the lock. Takes one item off our list and offers the rest under a new id; stale or locked asks are ignored.
    fn remove_mine(&self, s: &mut State, id: Guid16, index: i32) {
        let len = s.offer_paths.as_ref().map_or(0, Vec::len);
        if id == NO_ID || id != s.offer_id || Self::offer_locked(s) || index < 0 || index as usize >= len {
            log::info(&format!("file list remove ignored (index {index})"));
            return;
        }
        let mut paths = s.offer_paths.clone().unwrap_or_default();
        let mut items = std::mem::take(&mut s.offer_items);
        paths.remove(index as usize);
        if (index as usize) < items.len() {
            items.remove(index as usize);
        }
        self.set_offer(s, paths, items);
    }

    /// The person removes an item from a list. `owner` None = ours; else that PC (which owns the list) is asked.
    pub fn remove_item(&self, owner: Option<&str>, id: Guid16, index: i32) {
        match owner {
            None => self.remove_mine(&mut self.st(), id, index),
            Some(pc) => (self.inner.cb.send)(pc, Message::FileListRemove { owner_pc_id: pc.to_string(), id, index }),
        }
    }

    /// The list to show: ours if it changed last, else the latest of another PC.
    pub fn list_view(&self) -> Option<ListView> {
        let s = self.st();
        let mine = s.offer_msg.as_ref().filter(|_| s.mine_newer || s.pending.is_none());
        if let Some(o) = mine {
            let (items, more) = top_items(&s.offer_items);
            return Some(ListView {
                owner: None,
                from_label: "이 PC".into(),
                id: o.id,
                items,
                more,
                count: o.count,
                total_bytes: o.total_bytes,
                known: true,
                locked: Self::offer_locked(&s),
            });
        }
        let (pc, o) = s.pending.as_ref()?;
        let fetching = s.requested_is(pc, o.id)
            || s.rx_is(pc, o.id)
            || s.waiting.iter().any(|w| matches!(w, Waiting::Fetch { from, id, .. } if from == pc && *id == o.id));
        let (items, more) = s.pending_items.clone().unwrap_or_default();
        Some(ListView {
            owner: Some(pc.clone()),
            from_label: self.peer_label(pc),
            id: o.id,
            items,
            more,
            count: o.count,
            total_bytes: o.total_bytes,
            known: s.pending_items.is_some(),
            locked: fetching,
        })
    }

    /// Caller holds the lock (passes the state in).
    fn start_send(&self, s: &mut State, to: &str, id: Guid16, paths: Vec<PathBuf>) {
        let cancel = Arc::new(AtomicBool::new(false));
        s.sending = Some((to.to_string(), id, cancel.clone()));
        let (me, to) = (self.clone(), to.to_string());
        std::thread::spawn(move || me.run_send(&to, id, paths, cancel));
    }

    /// This send ended: the next waiting request may start.
    fn clear_sending(&self, s: &mut State, cancel: &Arc<AtomicBool>) {
        if s.sending.as_ref().is_some_and(|(_, _, c)| Arc::ptr_eq(c, cancel)) {
            s.sending = None;
            self.start_next(s);
        }
    }

    /// Starts the oldest waiting request when nothing runs; one whose offer is gone is answered and skipped.
    fn start_next(&self, s: &mut State) {
        while !s.busy() {
            let Some(w) = s.waiting.pop_front() else { return };
            match w {
                Waiting::Send { to, id } => match s.offer_paths.clone() {
                    Some(p) if id == s.offer_id && (self.inner.cb.is_connected)(&to) => self.start_send(s, &to, id, p),
                    _ => (self.inner.cb.send)(&to, Message::FileCancel(id)),
                },
                Waiting::Fetch { from, id, folder } => {
                    if (self.inner.cb.is_connected)(&from) {
                        s.requested = Some((from.clone(), id));
                        s.requested_folder = folder;
                        (self.inner.cb.send)(&from, Message::FileRequest(id));
                    }
                }
            }
        }
    }

    /// Waits behind the running transfer; false when the line is full.
    fn wait(s: &mut State, w: Waiting) -> bool {
        if s.waiting.len() >= MAX_WAITING {
            return false;
        }
        s.waiting.push_back(w);
        true
    }

    fn run_send(&self, to: &str, id: Guid16, paths: Vec<PathBuf>, cancel: Arc<AtomicBool>) {
        let name = name_of(&paths);
        match self.send_all(to, id, &paths, &name, &cancel) {
            Ok(()) => {}
            Err(SendErr::Cancelled) => {
                self.st().track.finish(true, id, TransferState::Cancelled);
            }
            Err(SendErr::Read(msg)) => {
                log::error(&msg);
                self.refuse(to, id, &cancel, &format!("파일을 읽지 못해서 보내지 않았어요: {msg}"));
            }
            Err(SendErr::Net(e)) => {
                // Typically the connection closed mid-transfer; whichever path ends it first tells the person.
                log::error(&format!("{e}"));
                let failed = {
                    let mut s = self.st();
                    let failed = s.track.finish(true, id, TransferState::Failed);
                    self.clear_sending(&mut s, &cancel);
                    failed
                };
                // If the link is still up, the receiver must not be left waiting for files that will not come.
                (self.inner.cb.send)(to, Message::FileCancel(id));
                if failed {
                    (self.inner.cb.notify)(DISCONNECTED_NOTICE);
                }
            }
        }
    }

    fn send_all(&self, to: &str, id: Guid16, paths: &[PathBuf], name: &str, cancel: &Arc<AtomicBool>) -> Result<(), SendErr> {
        let cb = &self.inner.cb;
        let bulk = |m: Message| -> Result<(), SendErr> {
            if cancel.load(Ordering::SeqCst) {
                return Err(SendErr::Cancelled);
            }
            (cb.send_bulk)(to, m).map_err(|e| if cancel.load(Ordering::SeqCst) { SendErr::Cancelled } else { SendErr::Net(e) })
        };
        // Re-read now: the files may have changed or gone since they were copied.
        let (entries, total) = FileBundle::plan(paths);
        if entries.is_empty() {
            self.refuse(to, id, cancel, "복사해 둔 파일을 찾을 수 없어서 보내지 않았어요. 파일을 다시 복사해 주세요.");
            return Ok(());
        }
        let own = (cb.limit_bytes)();
        let peer = self.peer_limit_mb(to).map(|p| p.max(0) as u64 * MIB);
        if total as u64 > TransferProgress::effective_limit(own, peer) {
            let why = match peer {
                Some(pb) if pb < own => {
                    let w = self.peer_word(to);
                    format!("{w} 한도({}MB)보다 커서 보내지 않았어요. {w} 설정에서 한도를 올려 주세요.", n0(pb / MIB))
                }
                _ => format!("파일이 이 PC 한도({}MB)를 넘어서 보내지 않았어요.", n0(own / MIB)),
            };
            self.refuse(to, id, cancel, &why);
            return Ok(());
        }
        let label = self.peer_label(to);
        {
            let mut s = self.st();
            if cancel.load(Ordering::SeqCst) {
                return Ok(());
            }
            s.track.begin(true, id, name, total);
            s.track.set_peer(true, id, &label);
        }
        let size = TransferProgress::size(total);
        // 에 fits any ending (a chosen name or "서브컴퓨터"/"메인컴").
        (cb.notify)(&match (cb.pc_name)(to) {
            Some(n) => format!("{n}에 파일을 보내기 시작했어요: {name} ({size})"),
            None => format!("{label}에 파일을 보내기 시작했어요: {name} ({size})"),
        });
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
                    TransferProgress::effective_speed((cb.speed_mbps)(), s.peer_speed_mbps.get(to).copied())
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
            self.clear_sending(&mut s, cancel);
            done
        };
        if done {
            (cb.notify)(&format!("다 보냈어요: {name}"));
        }
        Ok(())
    }

    /// Sender gives up on a request: tell the peer so it stops waiting, and tell the person why.
    fn refuse(&self, to: &str, id: Guid16, cancel: &Arc<AtomicBool>, why: &str) {
        {
            let mut s = self.st();
            s.track.finish(true, id, TransferState::Failed);
            self.clear_sending(&mut s, cancel);
        }
        (self.inner.cb.send)(to, Message::FileCancel(id));
        (self.inner.cb.notify)(why);
    }

    // ---------------- receiver ----------------

    /// Right-click paste: ask the peer for what it offered, to be saved into `folder`.
    /// `offer_id` is the offer the person saw in the question; a newer copy since then is not fetched.
    /// Another transfer running: it waits (`Queued`), or `Busy` when 3 already wait.
    pub fn request(&self, folder: &Path, offer_id: Guid16) -> RequestResult {
        let (from, id) = {
            let mut s = self.st();
            let Some((from, p)) = s.pending.clone() else { return RequestResult::NothingOffered };
            if p.id != offer_id {
                return RequestResult::Changed;
            }
            // A request into a dead link is never answered, so the wait would never end ("already transferring").
            if !(self.inner.cb.is_connected)(&from) {
                return RequestResult::NotConnected;
            }
            let peer = s.peer_limit_mb.get(&from).map(|p| (*p).max(0) as u64 * MIB);
            if p.total_bytes.max(0) as u64 > TransferProgress::effective_limit((self.inner.cb.limit_bytes)(), peer) {
                return RequestResult::TooBig;
            }
            if s.requested_is(&from, p.id) || s.rx_is(&from, p.id) || s.waiting.iter().any(|w| matches!(w, Waiting::Fetch { from: f, id, .. } if *f == from && *id == p.id)) {
                return RequestResult::Busy; // that one is already on its way
            }
            if s.busy() {
                let w = Waiting::Fetch { from, id: p.id, folder: folder.to_path_buf() };
                return if Self::wait(&mut s, w) { RequestResult::Queued } else { RequestResult::Busy };
            }
            s.requested = Some((from.clone(), p.id));
            s.requested_folder = folder.to_path_buf();
            (from, p.id)
        };
        (self.inner.cb.send)(&from, Message::FileRequest(id));
        RequestResult::Started
    }

    /// Stops every transfer in flight on this PC, tells the peer, and deletes half-received files.
    pub fn cancel_all(&self) -> bool {
        let (mut sent, mut received) = (false, false);
        {
            let mut s = self.st();
            if let Some((to, id, cancel)) = s.sending.take() {
                cancel.store(true, Ordering::SeqCst);
                s.track.finish(true, id, TransferState::Cancelled);
                (self.inner.cb.send)(&to, Message::FileCancel(id));
                sent = true;
            }
            if s.rx.is_some() {
                let id = s.rx_id;
                s.track.finish(false, id, TransferState::Cancelled);
                (self.inner.cb.send)(&s.rx_from, Message::FileCancel(id));
                s.drop_rx(); // only the hidden staging copy; nothing outside it
                received = true;
            }
            if let Some((from, id)) = s.requested.take() {
                (self.inner.cb.send)(&from, Message::FileCancel(id));
                received = true;
            }
            self.start_next(&mut s);
        }
        if received {
            (self.inner.cb.notify)("파일 전송을 취소했어요. 받던 파일은 지웠어요.");
        } else if sent {
            (self.inner.cb.notify)("파일 전송을 취소했어요.");
        }
        sent || received
    }

    /// The link to that PC dropped: nothing in flight with it can finish, so say so instead of showing a frozen
    /// percentage. What waited for it is dropped; transfers with other PCs go on.
    pub fn on_disconnected(&self, pc: &str) {
        let failed = {
            let mut s = self.st();
            let mut failed = false;
            if s.sending.as_ref().is_some_and(|(to, _, _)| to == pc) {
                let (_, id, cancel) = s.sending.take().expect("checked");
                cancel.store(true, Ordering::SeqCst);
                failed |= s.track.finish(true, id, TransferState::Failed);
            }
            if s.rx.is_some() && s.rx_from == pc {
                let id = s.rx_id;
                failed |= s.track.finish(false, id, TransferState::Failed);
                s.drop_rx();
            }
            // pending stays: the peer may already have re-announced on the new link. Its reannounce replaces it.
            if s.requested.as_ref().is_some_and(|(from, _)| from == pc) {
                s.requested = None;
            }
            s.waiting.retain(|w| w.pc() != pc);
            self.start_next(&mut s);
            failed
        };
        if failed {
            (self.inner.cb.notify)(DISCONNECTED_NOTICE);
        }
    }

    /// Called for every file message from that PC (on one thread, in order).
    pub fn on_message(&self, from: &str, m: Message) {
        let mut s = self.st();
        if let Err(e) = self.handle(&mut s, from, m) {
            log::error(&format!("{e}"));
            if s.rx.is_some() {
                let id = s.rx_id;
                s.track.finish(false, id, TransferState::Failed);
                (self.inner.cb.send)(&s.rx_from, Message::FileCancel(id));
            }
            s.drop_rx();
            (self.inner.cb.notify)(&format!("{}에서 온 파일을 받지 못했어요: {e}", self.peer_word(from)));
        }
        // Whatever ended here (done, refused, stopped), the next waiting request may start.
        self.start_next(&mut s);
    }

    fn handle(&self, s: &mut State, from: &str, m: Message) -> io::Result<()> {
        let cb = &self.inner.cb;
        match m {
            Message::FileListOffer { id, count, total_bytes, first_name } => {
                let key = |s: &State| s.pending.as_ref().map(|(pc, p)| (pc.clone(), p.id));
                let before = key(s);
                let again = count > 0 && s.seen_offers.insert(from.to_string(), id) == Some(id);
                if again {
                    // Shown again only where nothing else is; it never replaces a newer list or hides ours.
                    if s.pending.is_none() {
                        s.pending = Some((from.to_string(), FileListOffer { id, count, total_bytes, first_name }));
                        s.pending_items = None;
                    }
                    return Ok(());
                }
                if count > 0 {
                    s.pending = Some((from.to_string(), FileListOffer { id, count, total_bytes, first_name }));
                } else if s.pending.as_ref().is_some_and(|(pc, _)| pc == from) {
                    s.pending = None; // that PC copied something else; another PC's offer stays
                }
                // A re-announce of the same list keeps its items and does not count as newer than ours.
                if key(s) != before {
                    s.pending_items = None;
                    if s.pending.is_some() {
                        s.mine_newer = false;
                    }
                }
            }
            Message::FileListItems { from_pc_id, id, items, more } => {
                let owner = if from_pc_id.is_empty() { from } else { from_pc_id.as_str() };
                if s.pending.as_ref().is_some_and(|(pc, p)| pc == owner && p.id == id) {
                    s.pending_items = Some((items, more));
                }
            }
            Message::FileListRemove { id, index, .. } => self.remove_mine(s, id, index),
            Message::FileRequest(id) => {
                let sending_to_it = s.sending.as_ref().is_some_and(|(to, _, _)| to == from);
                match s.offer_paths.clone() {
                    Some(p) if id == s.offer_id && !sending_to_it => {
                        if s.sending.is_none() && s.rx.is_none() {
                            self.start_send(s, from, id, p);
                        } else if Self::wait(s, Waiting::Send { to: from.to_string(), id }) {
                            (cb.notify)(WAITING_NOTICE);
                        } else {
                            (cb.notify)(QUEUE_FULL_NOTICE);
                            (cb.send)(from, Message::FileCancel(id));
                        }
                    }
                    _ => (cb.send)(from, Message::FileCancel(id)),
                }
            }
            Message::FileOfferStart { id, total_bytes, .. } => {
                // Files only come when asked for: anything unrequested is refused, nothing is written.
                if !s.requested_is(from, id) || s.rx.is_some() {
                    (cb.send)(from, Message::FileCancel(id));
                    return Ok(());
                }
                s.requested = None;
                let limit = (cb.limit_bytes)();
                if total_bytes < 0 || total_bytes as u64 > limit {
                    (cb.notify)(&format!("파일이 이 PC 한도({}MB)보다 커서 받지 않았어요. 설정에서 한도를 올려 주세요.", n0(limit / MIB)));
                    (cb.send)(from, Message::FileCancel(id));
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
                    (cb.send)(from, Message::FileCancel(id));
                    return Ok(());
                }
                // So a crash is cleaned up next start.
                if let Err(e) = self.record_staging(&staging) {
                    log::error(&format!("{e}"));
                }
                s.rx = Some(FileReceiver::new(&staging, &id)?);
                s.rx_from = from.to_string();
                s.rx_staging = staging;
                s.rx_dest = dest;
                s.rx_id = id;
                s.rx_remaining = total_bytes;
                s.rx_tops.clear();
                let first = s.pending.as_ref().filter(|(_, p)| p.id == id).map(|(_, p)| p.first_name.clone()).unwrap_or_default();
                let label = self.peer_label(from);
                s.track.begin(false, id, &first, total_bytes);
                s.track.set_peer(false, id, &label);
                (cb.notify)(&format!("{label}에서 파일을 받기 시작했어요: {}. 트레이 아이콘을 누르면 진행 상황이 보여요.", TransferProgress::size(total_bytes)));
            }
            Message::FileEntry { id, relative_path, is_directory, length } if s.rx_is(from, id) => {
                s.rx.as_mut().expect("checked").add(&relative_path, is_directory, length)?;
                let top = relative_path.split(['\\', '/']).next().unwrap_or("").to_string();
                if !s.rx_tops.iter().any(|t| t.eq_ignore_ascii_case(&top)) {
                    s.rx_tops.push(top);
                    let name = if s.rx_tops.len() == 1 { s.rx_tops[0].clone() } else { format!("{} 외 {}개", s.rx_tops[0], s.rx_tops.len() - 1) };
                    s.track.set_name(false, id, &name);
                }
            }
            Message::FileChunk { id, data } if s.rx_is(from, id) => {
                s.rx_remaining -= data.len() as i64;
                if s.rx_remaining < 0 {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "More data than announced"));
                }
                s.rx.as_mut().expect("checked").write(&data)?;
                s.track.advance(false, id, data.len() as i64);
            }
            Message::FileOfferEnd(id) if s.rx_is(from, id) => {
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
                let w = self.peer_word(from);
                if s.sending.as_ref().is_some_and(|(to, sid, _)| to == from && *sid == id) {
                    // The peer stopped it (its cancel button, or it refused); it shows its own reason.
                    if s.track.finish(true, id, TransferState::Failed) {
                        (cb.notify)(&format!("{w}에서 파일 전송을 멈췄어요."));
                    }
                    if let Some((_, _, c)) = s.sending.take() {
                        c.store(true, Ordering::SeqCst);
                    }
                } else if s.rx_is(from, id) {
                    s.drop_rx();
                    s.track.finish(false, id, TransferState::Cancelled);
                    (cb.notify)(&format!("{w}에서 파일 전송을 멈췄어요. 받던 파일은 지웠어요."));
                } else if s.requested_is(from, id) {
                    s.requested = None; // the sender could not send; its PC shows why
                    (cb.notify)(&match (cb.pc_name)(from) {
                        Some(n) => format!("{n}에서 파일을 보내지 못했어요. {n}에 뜬 알림을 확인해 주세요."),
                        None => format!("{w}가 파일을 보내지 못했어요. {w}에 뜬 알림을 확인해 주세요."),
                    });
                } else {
                    s.waiting.retain(|q| !matches!(q, Waiting::Send { to, id: wid } if to == from && *wid == id)); // it no longer wants it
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

/// The first `MAX_ITEMS` items and how many are left out.
fn top_items(all: &[FileItem]) -> (Vec<FileItem>, i32) {
    let n = all.len().min(MAX_ITEMS);
    (all[..n].to_vec(), (all.len() - n) as i32)
}

fn set_or_clear(map: &mut HashMap<String, i32>, pc: &str, v: Option<i32>) {
    match v {
        Some(v) => map.insert(pc.to_string(), v),
        None => map.remove(pc),
    };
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

    /// The PC the tests talk to; `Q` is a third PC.
    const P: &str = "peer";
    const Q: &str = "third";

    #[derive(Default)]
    struct Shared {
        replies: Mutex<Vec<Message>>,
        bulk: Mutex<Vec<Message>>,
        /// The same messages with the PC each went to.
        replies_to: Mutex<Vec<(String, Message)>>,
        bulk_to: Mutex<Vec<(String, Message)>>,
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
                "메인컴".into(),
                Box::new(move |n| a.notices.lock().unwrap().push(n.to_string())),
                Box::new(move |p, _| *b.saved.lock().unwrap() = Some(p)),
                Box::new(move |to, m| {
                    c.replies_to.lock().unwrap().push((to.to_string(), m.clone()));
                    c.replies.lock().unwrap().push(m);
                }),
                Box::new(move |to, m| {
                    if d.fail_bulk.load(Ordering::SeqCst) {
                        return Err(io::Error::other("boom"));
                    }
                    d.bulk_to.lock().unwrap().push((to.to_string(), m.clone()));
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
                Box::new(move |_| f.connected.load(Ordering::SeqCst)),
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
        fn sent_to(&self, pc: &str, m: Message) -> bool {
            self.sh.replies_to.lock().unwrap().contains(&(pc.to_string(), m))
        }
        fn bulk_to(&self, pc: &str) -> Vec<Message> {
            self.sh.bulk_to.lock().unwrap().iter().filter(|(to, _)| to == pc).map(|(_, m)| m.clone()).collect()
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
        t.on_message(P, offer_msg(id, size, "a.txt"));
        assert_eq!(t.request(folder, id), RequestResult::Started);
        (t, id)
    }

    fn stream(t: &FileTransfer, id: Guid16, name: &str, data: &[u8], end: bool) {
        t.on_message(P, Message::FileOfferStart { id, total_bytes: data.len() as i64, count: 1 });
        t.on_message(P, Message::FileEntry { id, relative_path: name.into(), is_directory: false, length: data.len() as i64 });
        t.on_message(P, Message::FileChunk { id, data: data.to_vec() });
        if end {
            t.on_message(P, Message::FileOfferEnd(id));
        }
    }

    // ---- sender ----

    #[test]
    fn request_while_disconnected_is_refused_and_leaves_nothing_waiting() {
        let rig = Rig::new();
        let t = rig.new_t();
        let id = gid(7);
        t.on_message(P, offer_msg(id, 10, "a.txt")); // offered before the link dropped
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
        t.on_message(P, Message::FileRequest(o.id));
        rig.wait_end();
        let b = rig.bulk();
        assert!(matches!(b[0], Message::FileOfferStart { id, total_bytes: 10, count: 1 } if id == o.id));
        assert!(matches!(&b[1], Message::FileEntry { id, relative_path, length: 10, is_directory: false } if *id == o.id && relative_path == "a.txt"));
        let sum: usize = b.iter().map(|m| if let Message::FileChunk { data, .. } = m { data.len() } else { 0 }).sum();
        assert_eq!(sum, 10);
        assert!(matches!(b.last().unwrap(), Message::FileOfferEnd(id) if *id == o.id));
    }

    #[test]
    fn named_pcs_get_no_particle_that_depends_on_the_name() {
        let rig = Rig::new();
        let t = rig.new_t().with_pc_names(Box::new(|pc| Some(format!("{pc} PC1"))));
        t.offer(&[rig.source("a.txt", 10)]);
        let o = rig.wait_offer();
        t.on_message(P, Message::FileRequest(o.id));
        rig.wait_end();
        assert!(rig.notices().iter().any(|n| n == "peer PC1에 파일을 보내기 시작했어요: a.txt (0MB)"), "{:?}", rig.notices());
        let id = gid(7);
        t.on_message(Q, offer_msg(id, 3, "b.txt"));
        assert_eq!(t.request(&rig.folder("dest"), id), RequestResult::Started);
        t.on_message(Q, Message::FileCancel(id));
        assert_eq!(rig.notices().last().map(String::as_str), Some("third PC1에서 파일을 보내지 못했어요. third PC1에 뜬 알림을 확인해 주세요."));
        // With two PCs, as before.
        let t = rig.new_t();
        t.on_message(P, offer_msg(id, 3, "b.txt"));
        assert_eq!(t.request(&rig.folder("dest"), id), RequestResult::Started);
        t.on_message(P, Message::FileCancel(id));
        assert_eq!(rig.notices().last().map(String::as_str), Some("상대 PC가 파일을 보내지 못했어요. 상대 PC에 뜬 알림을 확인해 주세요."));
    }

    #[test]
    fn unknown_request_refused() {
        let rig = Rig::new();
        rig.new_t().on_message(P, Message::FileRequest(gid(9)));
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
        t.on_message(P, Message::FileRequest(o.id));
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
        t.on_message(P, Message::FileRequest(o.id));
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
        t.on_message(P, Message::FileRequest(o.id));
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
        t.set_peer_speed_mbps(P, Some(1));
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
        t.on_message(P, Message::FileRequest(o.id));
        // Cancel once bytes are moving (a fixed sleep raced the send thread's start under load).
        rig.wait_for(|| t.progress().filter(|p| p.state == TransferState::Running && p.done > 0).map(|_| ()));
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
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        t.on_message(P, empty_offer());
        assert!(t.pending().is_none());
    }

    #[test]
    fn request_over_limit_is_too_big() {
        let rig = Rig::new();
        let t = rig.transfer(5, 0);
        t.on_message(P, offer_msg(gid(1), 10, "a.txt"));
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
    fn second_request_waits_then_starts() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 6, 1 << 30);
        t.on_message(P, Message::FileOfferStart { id, total_bytes: 6, count: 1 });
        t.on_message(P, Message::FileEntry { id, relative_path: "a.txt".into(), is_directory: false, length: 6 });
        t.on_message(P, Message::FileChunk { id, data: vec![0; 3] });
        let second = gid(2);
        t.on_message(Q, offer_msg(second, 1, "b.txt")); // a third PC copied meanwhile
        assert_eq!(t.request(&dest, second), RequestResult::Queued);
        assert!(!rig.sent_to(Q, Message::FileRequest(second)), "waits for the first");
        t.on_message(P, Message::FileChunk { id, data: vec![0; 3] });
        t.on_message(P, Message::FileOfferEnd(id));
        assert!(dest.join("a.txt").exists()); // the first one still finished
        assert!(rig.sent_to(Q, Message::FileRequest(second)), "then the waiting one starts");
        t.on_message(Q, Message::FileOfferStart { id: second, total_bytes: 1, count: 1 });
        t.on_message(Q, Message::FileEntry { id: second, relative_path: "b.txt".into(), is_directory: false, length: 1 });
        t.on_message(Q, Message::FileChunk { id: second, data: vec![9] });
        t.on_message(Q, Message::FileOfferEnd(second));
        assert!(dest.join("b.txt").exists());
    }

    #[test]
    fn failed_transfer_starts_next_waiting() {
        let rig = Rig::new();
        rig.sh.hold_chunk2.store(true, Ordering::SeqCst);
        let t = rig.new_t();
        t.offer(&[rig.source("big.bin", CHUNK_SIZE * 3)]);
        let o = rig.wait_offer();
        t.on_message(P, Message::FileRequest(o.id));
        rig.wait_for(|| (rig.bulk().iter().filter(|m| matches!(m, Message::FileChunk { .. })).count() >= 2).then_some(()));
        t.on_message(Q, Message::FileRequest(o.id)); // a third PC pastes while we send
        assert!(rig.notices().iter().any(|n| n == "앞 전송이 끝나면 시작해요"));
        assert!(rig.bulk_to(Q).is_empty(), "waits for the first");
        t.on_message(P, Message::FileCancel(o.id)); // the first one fails
        rig.sh.hold_chunk2.store(false, Ordering::SeqCst);
        rig.wait_for(|| rig.bulk_to(Q).iter().any(|m| matches!(m, Message::FileOfferEnd(_))).then_some(()));
        let sum: usize = rig.bulk_to(Q).iter().map(|m| if let Message::FileChunk { data, .. } = m { data.len() } else { 0 }).sum();
        assert_eq!(sum, CHUNK_SIZE * 3);
    }

    #[test]
    fn fourth_waiting_request_is_cancelled_with_a_notice() {
        let rig = Rig::new();
        rig.sh.hold_chunk2.store(true, Ordering::SeqCst);
        let t = rig.new_t();
        t.offer(&[rig.source("big.bin", CHUNK_SIZE * 3)]);
        let o = rig.wait_offer();
        t.on_message(P, Message::FileRequest(o.id));
        rig.wait_for(|| (rig.bulk().iter().filter(|m| matches!(m, Message::FileChunk { .. })).count() >= 2).then_some(()));
        for pc in ["C", "D", "E"] {
            t.on_message(pc, Message::FileRequest(o.id));
        }
        assert_eq!(rig.notices().iter().filter(|n| *n == WAITING_NOTICE).count(), 3);
        t.on_message("F", Message::FileRequest(o.id)); // the line is full
        assert!(rig.sent_to("F", Message::FileCancel(o.id)));
        assert_eq!(rig.notices().last().map(String::as_str), Some(QUEUE_FULL_NOTICE), "the PC that asked points here");
        assert_eq!(QUEUE_FULL_NOTICE, "기다리는 전송이 많아서 이번 요청은 취소했어요. 앞 전송이 끝난 뒤 다시 붙여넣어 주세요.");
        rig.sh.hold_chunk2.store(false, Ordering::SeqCst);
    }

    #[test]
    fn waiting_request_dropped_when_peer_drops() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let (t, id) = requested(&rig, &dest, 6, 1 << 30);
        t.on_message(P, Message::FileOfferStart { id, total_bytes: 6, count: 1 });
        t.on_message(P, Message::FileEntry { id, relative_path: "a.txt".into(), is_directory: false, length: 6 });
        t.on_message(P, Message::FileChunk { id, data: vec![0; 3] });
        let second = gid(2);
        t.on_message(Q, offer_msg(second, 1, "b.txt"));
        assert_eq!(t.request(&dest, second), RequestResult::Queued);
        t.on_disconnected(Q); // the waiting request's PC went away
        assert_eq!(t.progress().unwrap().state, TransferState::Running, "the transfer with the other PC goes on");
        t.on_message(P, Message::FileChunk { id, data: vec![0; 3] });
        t.on_message(P, Message::FileOfferEnd(id));
        assert!(dest.join("a.txt").exists());
        assert!(!rig.sent_to(Q, Message::FileRequest(second)), "nothing asked of a PC that left");
    }

    #[test]
    fn replies_go_to_the_pc_that_asked() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.offer(&[rig.source("a.txt", 10)]);
        let o = rig.wait_offer();
        t.on_message(Q, Message::FileRequest(o.id));
        rig.wait_for(|| rig.bulk_to(Q).iter().any(|m| matches!(m, Message::FileOfferEnd(_))).then_some(()));
        assert!(rig.bulk_to(P).is_empty());
        t.on_message(P, offer_msg(gid(4), 3, "x")); // a PC's offer replaces another's; a withdraw only clears its own
        t.on_message(Q, empty_offer());
        assert_eq!(t.pending().map(|(pc, o)| (pc, o.id)), Some((P.to_string(), gid(4))));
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
        t.on_message(P, Message::FileCancel(id));
        assert!(!dest.join(STAGING_FOLDER_NAME).exists());
        assert_eq!(t.progress().unwrap().state, TransferState::Cancelled);
    }

    #[test]
    fn unrequested_offer_start_refused() {
        let rig = Rig::new();
        let dest = rig.folder("dest");
        let t = rig.new_t();
        t.on_message(P, Message::FileOfferStart { id: gid(5), total_bytes: 3, count: 1 });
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
        t.on_message(P, Message::FileOfferStart { id, total_bytes: 10, count: 1 });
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
            t.on_message(P, Message::FileOfferEnd(id));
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
        t.on_message(P, offer_msg(gid(3), 3, "a.txt"));
        t.on_disconnected(P); // our timer may notice the drop after the peer re-announced
        assert_eq!(t.pending().unwrap().1.id, gid(3));
    }

    #[test]
    fn reannounce_sends_the_same_offer_or_an_empty_one() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.reannounce(P);
        assert_eq!(rig.replies(), vec![empty_offer()]);
        t.offer(&[rig.source("a.txt", 10)]);
        rig.wait_for(|| (rig.replies().len() >= 3).then_some(()));
        let sent = rig.replies()[1..3].to_vec(); // the offer and its items
        rig.sh.replies.lock().unwrap().clear();
        t.reannounce(P);
        assert_eq!(rig.replies(), sent); // same id: a request already on its way still matches; the list comes back too
    }

    #[test]
    fn request_stale_offer_is_refused() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        t.on_message(P, offer_msg(gid(2), 70, "big")); // copied again while the question was open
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
        t.on_message(P, Message::FileRequest(o.id));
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
        t.on_disconnected(P);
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
        t.on_disconnected(P);
        t.on_disconnected(P);
        assert_eq!(rig.notices().iter().filter(|n| n.contains("연결이 끊겨서")).count(), 1);
    }

    // ---- copied-file list ----

    fn list_msgs(rig: &Rig) -> Vec<Message> {
        rig.replies().into_iter().filter(|m| matches!(m, Message::FileListOffer { .. } | Message::FileListItems { .. })).collect()
    }

    fn items_of(m: &Message) -> (Guid16, Vec<FileItem>, i32) {
        match m {
            Message::FileListItems { from_pc_id, id, items, more } if from_pc_id.is_empty() => (*id, items.clone(), *more),
            other => panic!("not items: {other:?}"),
        }
    }

    /// Offers these files and waits until the list went out; then forgets the messages sent so far.
    fn offered(rig: &Rig, t: &FileTransfer, names: &[&str]) -> Guid16 {
        let paths: Vec<PathBuf> = names.iter().map(|n| rig.source(n, 10)).collect();
        t.offer(&paths);
        let id = rig.wait_for(|| rig.replies().iter().find(|m| matches!(m, Message::FileListItems { .. })).map(|m| items_of(m).0));
        rig.sh.replies.lock().unwrap().clear();
        id
    }

    fn remove(id: Guid16, index: i32) -> Message {
        Message::FileListRemove { owner_pc_id: String::new(), id, index }
    }

    #[test]
    fn offer_sends_items_right_after_the_offer() {
        let rig = Rig::new();
        let t = rig.new_t();
        let dir = rig.folder("src").join("dirx");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("in.bin"), [0u8; 7]).unwrap();
        t.offer(&[rig.source("a.txt", 10), dir.clone()]);
        rig.wait_for(|| (list_msgs(&rig).len() == 2).then_some(()));
        let m = list_msgs(&rig);
        assert!(matches!(m[0], Message::FileListOffer { count: 2, total_bytes: 17, .. }));
        let (id, items, more) = items_of(&m[1]);
        assert_eq!(id, t.list_view().unwrap().id);
        assert_eq!(
            items,
            vec![FileItem { name: "a.txt".into(), bytes: 10, folder: false }, FileItem { name: "dirx".into(), bytes: 7, folder: true }]
        );
        assert_eq!(more, 0);

        rig.sh.replies.lock().unwrap().clear();
        let many: Vec<PathBuf> = (0..201).map(|i| rig.source(&format!("m{i}.txt"), 1)).collect();
        t.offer(&many);
        rig.wait_for(|| (list_msgs(&rig).len() == 2).then_some(()));
        let (_, items, more) = items_of(&list_msgs(&rig)[1]);
        assert_eq!((items.len(), more), (200, 1));
        let v = t.list_view().unwrap();
        assert_eq!((v.owner, v.from_label.as_str(), v.count, v.known, v.locked), (None, "이 PC", 201, true, false));
    }

    #[test]
    fn remove_reoffers_the_rest_with_a_new_id() {
        let rig = Rig::new();
        let t = rig.new_t();
        let id = offered(&rig, &t, &["a.txt", "b.txt", "c.txt"]);
        t.on_message(P, remove(id, 1));
        let m = list_msgs(&rig);
        assert_eq!(m.len(), 2);
        let Message::FileListOffer { id: new, count, total_bytes, .. } = m[0].clone() else { panic!() };
        assert_eq!((count, total_bytes), (2, 20));
        assert_ne!(new, id);
        let (iid, items, _) = items_of(&m[1]);
        assert_eq!(iid, new);
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["a.txt", "c.txt"]);
        // The PC that copied can remove too.
        t.remove_item(None, new, 0);
        let (_, items, _) = items_of(list_msgs(&rig).last().unwrap());
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["c.txt"]);
    }

    #[test]
    fn remove_with_an_old_id_or_bad_index_is_ignored() {
        let rig = Rig::new();
        let t = rig.new_t();
        let id = offered(&rig, &t, &["a.txt", "b.txt", "c.txt"]);
        t.on_message(P, remove(gid(9), 0));
        t.on_message(P, remove(id, -1));
        t.on_message(P, remove(id, 3));
        assert!(rig.replies().is_empty());
        assert_eq!(t.list_view().unwrap().items.len(), 3);
    }

    #[test]
    fn remove_while_sending_or_waiting_is_ignored_and_view_is_locked() {
        let rig = Rig::new();
        let t = rig.new_t();
        let src = rig.source("big.bin", CHUNK_SIZE * 3);
        t.offer(&[src, rig.source("b.txt", 10)]);
        let id = rig.wait_for(|| rig.replies().iter().find(|m| matches!(m, Message::FileListItems { .. })).map(|m| items_of(m).0));
        rig.sh.replies.lock().unwrap().clear();
        rig.sh.hold_chunk2.store(true, Ordering::SeqCst);
        t.on_message(P, Message::FileRequest(id));
        t.on_message(Q, Message::FileRequest(id)); // waits behind P's
        assert!(t.list_view().unwrap().locked);
        t.on_message(P, remove(id, 0));
        t.remove_item(None, id, 1);
        assert!(list_msgs(&rig).is_empty());
        rig.sh.hold_chunk2.store(false, Ordering::SeqCst);
        rig.wait_end();
    }

    #[test]
    fn removing_the_last_item_clears_the_offer() {
        let rig = Rig::new();
        let t = rig.new_t();
        let id = offered(&rig, &t, &["a.txt"]);
        t.on_message(P, remove(id, 0));
        assert_eq!(list_msgs(&rig), vec![empty_offer()]);
        assert!(t.list_view().is_none());
    }

    #[test]
    fn remove_item_of_another_pc_asks_that_pc() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.remove_item(Some(P), gid(3), 2);
        assert!(rig.sent_to(P, Message::FileListRemove { owner_pc_id: P.into(), id: gid(3), index: 2 }));
    }

    #[test]
    fn pending_items_follow_their_offer() {
        let rig = Rig::new();
        let t = rig.new_t();
        let item = FileItem { name: "a.txt".into(), bytes: 3, folder: false };
        let items = |from: &str, id| Message::FileListItems { from_pc_id: from.into(), id, items: vec![item.clone()], more: 0 };
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        t.on_message(P, items("", gid(2))); // another list: not this one's
        assert!(!t.list_view().unwrap().known);
        t.on_message(P, items("", gid(1)));
        let v = t.list_view().unwrap();
        assert_eq!((v.owner.as_deref(), v.id, v.known, v.items.clone(), v.from_label.as_str()), (Some(P), gid(1), true, vec![item.clone()], "메인컴"));
        t.on_message(P, offer_msg(gid(1), 3, "a.txt")); // re-announced on reconnect: same list
        assert!(t.list_view().unwrap().known);
        t.on_message(P, Message::FileListOffer { id: gid(2), count: 4, total_bytes: 70, first_name: "big".into() });
        let v = t.list_view().unwrap();
        assert_eq!((v.known, v.count, v.total_bytes), (false, 4, 70));
        // A list relayed by the main PC names the PC that copied.
        t.on_message(P, items(Q, gid(2)));
        assert!(!t.list_view().unwrap().known);
        t.on_message(P, items(P, gid(2)));
        assert!(t.list_view().unwrap().known);
    }

    #[test]
    fn old_build_offer_shows_counts_only() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(P, Message::FileListOffer { id: gid(1), count: 5, total_bytes: 99, first_name: "x 외 4개".into() });
        let v = t.list_view().unwrap();
        assert_eq!((v.known, v.count, v.total_bytes, v.items.len(), v.locked), (false, 5, 99, 0, false));
    }

    #[test]
    fn the_newest_list_is_shown() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        offered(&rig, &t, &["mine.txt"]);
        assert_eq!(t.list_view().unwrap().owner, None);
        t.on_message(P, offer_msg(gid(2), 3, "b.txt"));
        assert_eq!(t.list_view().unwrap().owner.as_deref(), Some(P));
        t.withdraw();
        assert_eq!(t.list_view().unwrap().owner.as_deref(), Some(P));
    }

    #[test]
    fn another_pcs_empty_offer_keeps_the_items() {
        let rig = Rig::new();
        let t = rig.new_t();
        let item = FileItem { name: "a.txt".into(), bytes: 3, folder: false };
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        t.on_message(P, Message::FileListItems { from_pc_id: String::new(), id: gid(1), items: vec![item.clone()], more: 0 });
        t.on_message(Q, empty_offer()); // Q withdrew or re-announced nothing
        let v = t.list_view().unwrap();
        assert_eq!((v.known, v.items), (true, vec![item]));
    }

    #[test]
    fn a_re_announced_older_list_does_not_hide_ours() {
        let rig = Rig::new();
        let t = rig.new_t();
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        offered(&rig, &t, &["mine.txt"]);
        t.on_message(P, offer_msg(gid(1), 3, "a.txt")); // P re-announces the same list
        assert_eq!(t.list_view().unwrap().owner, None);
    }

    #[test]
    fn a_re_announced_seen_offer_is_not_newer() {
        let rig = Rig::new();
        let t = rig.new_t();
        let shown = |t: &FileTransfer| t.list_view().map(|v| (v.owner, v.id));
        t.on_message(P, offer_msg(gid(1), 3, "a.txt"));
        t.on_message(Q, offer_msg(gid(2), 3, "b.txt"));
        t.on_message(P, offer_msg(gid(1), 3, "a.txt")); // P re-announces (reconnect, settings saved)
        assert_eq!(shown(&t), Some((Some(Q.into()), gid(2))));
        offered(&rig, &t, &["mine.txt"]);
        t.on_message(Q, offer_msg(gid(2), 3, "b.txt"));
        assert_eq!(shown(&t).unwrap().0, None, "a re-announce does not hide ours");
        t.on_message(P, offer_msg(gid(3), 3, "c.txt"));
        assert_eq!(shown(&t), Some((Some(P.into()), gid(3))));
    }

    #[test]
    fn n0_groups_thousands() {
        assert_eq!((n0(0), n0(999), n0(1000), n0(80000), n0(1234567)), ("0".into(), "999".into(), "1,000".into(), "80,000".into(), "1,234,567".into()));
    }
}
