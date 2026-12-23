//! Progress of the latest send and the latest receive, kept apart so one never overwrites the other.
//! Not thread-safe: the caller holds its own lock (C# `TransferTracker`).

use super::progress::{TransferProgress, TransferState};
use crate::protocol::messages::Guid16;

#[derive(Default)]
struct Slot {
    id: Guid16,
    name: String,
    total: i64,
    done: i64,
    start: i64,
    end: i64,
    state: Option<TransferState>,
    active: bool,
    /// The other PC of this transfer; None = the tracker's `peer_name`.
    peer: Option<String>,
}

impl Slot {
    fn running(&self) -> bool {
        self.active && self.state == Some(TransferState::Running)
    }
}

pub struct TransferTracker {
    send: Slot,
    recv: Slot,
    peer_name: String,
    now: Box<dyn Fn() -> i64 + Send>,
}

pub fn now_ms() -> i64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as i64
}

impl TransferTracker {
    pub fn new(peer_name: &str, now: Option<Box<dyn Fn() -> i64 + Send>>) -> Self {
        Self { send: Slot::default(), recv: Slot::default(), peer_name: peer_name.into(), now: now.unwrap_or_else(|| Box::new(now_ms)) }
    }

    fn slot(&mut self, sending: bool) -> &mut Slot {
        if sending {
            &mut self.send
        } else {
            &mut self.recv
        }
    }

    /// Starts tracking; an older transfer in the same direction is replaced.
    pub fn begin(&mut self, sending: bool, id: Guid16, name: &str, total: i64) {
        let now = (self.now)();
        *self.slot(sending) = Slot { id, name: name.into(), total, done: 0, start: now, end: 0, state: Some(TransferState::Running), active: true, peer: None };
    }

    /// With several PCs: which one this transfer is with.
    pub fn set_peer(&mut self, sending: bool, id: Guid16, peer: &str) {
        let s = self.slot(sending);
        if s.active && s.id == id {
            s.peer = Some(peer.into());
        }
    }

    pub fn set_name(&mut self, sending: bool, id: Guid16, name: &str) {
        let s = self.slot(sending);
        if s.active && s.id == id {
            s.name = name.into();
        }
    }

    pub fn advance(&mut self, sending: bool, id: Guid16, bytes: i64) {
        let s = self.slot(sending);
        if s.running() && s.id == id {
            s.done += bytes;
        }
    }

    /// True only for the first end of a transfer still tracked, so exactly one path tells the person.
    pub fn finish(&mut self, sending: bool, id: Guid16, state: TransferState) -> bool {
        let now = (self.now)();
        let s = self.slot(sending);
        if !s.running() || s.id != id {
            return false;
        }
        s.state = Some(state);
        s.end = now;
        true
    }

    /// The link dropped: every running transfer has failed. True if there was one.
    pub fn fail_all(&mut self) -> bool {
        let now = (self.now)();
        let mut any = false;
        for s in [&mut self.send, &mut self.recv] {
            if s.running() {
                s.state = Some(TransferState::Failed);
                s.end = now;
                any = true;
            }
        }
        any
    }

    /// The newest running transfer; if none runs, the one that ended last (ties: the send).
    pub fn current(&self) -> Option<TransferProgress> {
        fn newest<'a>(a: &'a Slot, b: &'a Slot, key: fn(&Slot) -> i64, ok: fn(&Slot) -> bool) -> Option<&'a Slot> {
            match (ok(a), ok(b)) {
                (true, true) => Some(if key(b) > key(a) { b } else { a }),
                (true, false) => Some(a),
                (false, true) => Some(b),
                _ => None,
            }
        }
        let s = newest(&self.send, &self.recv, |s| s.start, |s| s.running())
            .or_else(|| newest(&self.send, &self.recv, |s| s.end, |s| s.active))?;
        let end = if s.running() { (self.now)() } else { s.end };
        Some(TransferProgress {
            sending: std::ptr::eq(s, &self.send),
            peer_name: s.peer.clone().unwrap_or_else(|| self.peer_name.clone()),
            name: s.name.clone(),
            total: s.total,
            done: s.done,
            elapsed_ms: end - s.start,
            state: s.state.unwrap_or(TransferState::Running),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    const A: Guid16 = [1; 16];
    const B: Guid16 = [2; 16];

    fn new() -> (TransferTracker, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(1000));
        let n = now.clone();
        (TransferTracker::new("서브컴퓨터", Some(Box::new(move || n.load(Ordering::SeqCst)))), now)
    }

    #[test]
    fn send_while_receiving_keeps_receive_running() {
        let (mut t, now) = new();
        t.begin(false, A, "big.mkv", 1000);
        t.advance(false, A, 400);
        now.fetch_add(10, Ordering::SeqCst);
        t.begin(true, B, "small.txt", 10);
        assert_eq!(t.current().unwrap().name, "small.txt"); // the newest running transfer is shown
        assert!(t.finish(true, B, TransferState::Done));
        let c = t.current().unwrap();
        assert_eq!((c.state, c.name.as_str()), (TransferState::Running, "big.mkv"));
        t.advance(false, A, 600);
        assert_eq!(t.current().unwrap().done, 1000);
        assert!(t.finish(false, A, TransferState::Done));
    }

    #[test]
    fn finish_reports_only_once() {
        let (mut t, _) = new();
        t.begin(true, A, "a", 10);
        assert!(t.finish(true, A, TransferState::Failed));
        assert!(!t.fail_all()); // the disconnect path must not notify twice
        assert!(!t.finish(true, A, TransferState::Done));
    }

    #[test]
    fn fail_all_fails_every_running_transfer() {
        let (mut t, _) = new();
        t.begin(true, A, "a", 10);
        t.begin(false, B, "b", 10);
        assert!(t.fail_all());
        assert_eq!(t.current().unwrap().state, TransferState::Failed);
        assert!(!t.finish(false, B, TransferState::Done));
    }

    #[test]
    fn new_transfer_same_direction_replaces_old() {
        let (mut t, _) = new();
        t.begin(true, A, "a", 10);
        t.begin(true, B, "b", 10);
        assert!(!t.finish(true, A, TransferState::Done)); // a late finish of the replaced one changes nothing
        let c = t.current().unwrap();
        assert_eq!((c.name.as_str(), c.state), ("b", TransferState::Running));
    }

    #[test]
    fn current_frozen_after_finish() {
        let (mut t, now) = new();
        t.begin(false, A, "a", 100);
        now.fetch_add(5000, Ordering::SeqCst);
        t.finish(false, A, TransferState::Done);
        now.fetch_add(60_000, Ordering::SeqCst);
        let c = t.current().unwrap();
        assert_eq!((c.elapsed_ms, c.peer_name.as_str()), (5000, "서브컴퓨터"));
    }

    #[test]
    fn nothing_tracked_is_none() {
        assert!(new().0.current().is_none());
    }
}
