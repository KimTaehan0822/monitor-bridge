//! Message pump over a [`SecureChannel`] (C# `Net/PeerConnection.cs`). Input messages always go out
//! before queued bulk (file) messages. Each frame starts with a kind byte: 0 = whole message,
//! 1 = fragment, 2 = last fragment. Only bulk messages fragment, so input can slip in between the
//! pieces of a large clipboard image.

use super::secure_channel::SecureChannel;
use crate::protocol::codec::{decode, encode};
use crate::protocol::messages::Message;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Small pieces plus a small socket send buffer keep input from waiting behind bulk data inside TCP.
pub const FRAGMENT_SIZE: usize = 64 * 1024;
pub const MAX_MESSAGE: usize = 128 * 1024 * 1024;
const BULK_SLOTS: usize = 16;
const WHOLE: u8 = 0;
const FRAGMENT: u8 = 1;
const LAST: u8 = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// `send` got more than one fragment (use `send_bulk`), or `send_bulk` more than `MAX_MESSAGE`.
    TooLarge,
    Closed,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            SendError::TooLarge => "Message too large",
            SendError::Closed => "Connection closed",
        })
    }
}

impl std::error::Error for SendError {}

#[derive(Default)]
struct Queues {
    high: VecDeque<Vec<u8>>,
    bulk: VecDeque<Vec<u8>>,
    closed: bool,
}

pub struct PeerConnection {
    ch: SecureChannel,
    ping: Duration,
    timeout: Duration,
    q: Mutex<Queues>,
    /// One condvar for everything (new frame, bulk space, closed): every change does `notify_all`.
    cv: Condvar,
    /// Keeps the fragments of one bulk message together.
    bulk_order: Mutex<()>,
    last_received: Mutex<Instant>,
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(body.len() + 1);
    f.push(kind);
    f.extend_from_slice(body);
    f
}

/// One whole message straight on the channel before `run` starts (a link's first message each way).
pub fn send_first(ch: &SecureChannel, m: &Message) -> std::io::Result<()> {
    ch.send(&frame(WHOLE, &encode(m)))
}

/// The peer's `send_first`; None when the frame is anything else.
pub fn receive_first(ch: &SecureChannel) -> Option<Message> {
    let f = ch.receive().ok()?;
    match f.split_first() {
        Some((&WHOLE, body)) => decode(body).ok(),
        _ => None,
    }
}

impl PeerConnection {
    /// The app uses `ping` 2 s and `timeout` 6 s.
    pub fn new(ch: SecureChannel, ping: Duration, timeout: Duration) -> Arc<Self> {
        Arc::new(PeerConnection {
            ch,
            ping,
            timeout,
            q: Mutex::default(),
            cv: Condvar::new(),
            bulk_order: Mutex::new(()),
            last_received: Mutex::new(Instant::now()),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.q.lock().unwrap().closed
    }

    /// Never waits for the network; safe to call from a hook callback.
    pub fn send(&self, m: Message) -> Result<(), SendError> {
        let body = encode(&m);
        if body.len() > FRAGMENT_SIZE {
            return Err(SendError::TooLarge);
        }
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return Err(SendError::Closed);
        }
        q.high.push_back(frame(WHOLE, &body));
        self.cv.notify_all();
        Ok(())
    }

    /// Waits while the bulk queue is full, so a large file never sits in memory all at once.
    pub fn send_bulk(&self, m: Message) -> Result<(), SendError> {
        let body = encode(&m);
        if body.len() > MAX_MESSAGE {
            return Err(SendError::TooLarge);
        }
        let _order = self.bulk_order.lock().unwrap();
        let frames: Vec<(u8, &[u8])> = if body.len() <= FRAGMENT_SIZE {
            vec![(WHOLE, &body[..])]
        } else {
            let n = body.len().div_ceil(FRAGMENT_SIZE);
            body.chunks(FRAGMENT_SIZE).enumerate().map(|(i, c)| (if i + 1 == n { LAST } else { FRAGMENT }, c)).collect()
        };
        for (kind, piece) in frames {
            let f = frame(kind, piece);
            let mut q = self.cv.wait_while(self.q.lock().unwrap(), |q| !q.closed && q.bulk.len() >= BULK_SLOTS).unwrap();
            if q.closed {
                return Err(SendError::Closed);
            }
            q.bulk.push_back(f);
            self.cv.notify_all();
        }
        Ok(())
    }

    /// Runs the write, read and ping loops until any of them ends, then closes the connection and returns.
    /// `on_message` runs on the calling thread; it never sees `Ping` or `Unknown`.
    pub fn run(&self, mut on_message: impl FnMut(Message)) {
        thread::scope(|s| {
            s.spawn(|| {
                self.write_loop();
                self.close();
            });
            s.spawn(|| {
                self.ping_loop();
                self.close();
            });
            self.read_loop(&mut on_message);
            self.close();
        });
    }

    /// Ends `run` and wakes a waiting `send_bulk` (which then fails). Safe to call more than once.
    pub fn close(&self) {
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return;
        }
        q.closed = true;
        q.high.clear();
        q.bulk.clear();
        self.cv.notify_all();
        drop(q);
        self.ch.shutdown();
    }

    fn write_loop(&self) {
        loop {
            let f = {
                let mut q = self.cv.wait_while(self.q.lock().unwrap(), |q| !q.closed && q.high.is_empty() && q.bulk.is_empty()).unwrap();
                if q.closed {
                    return;
                }
                let f = match q.high.pop_front() {
                    Some(f) => f,
                    None => q.bulk.pop_front().unwrap(),
                };
                self.cv.notify_all(); // a bulk slot may have freed up
                f
            };
            if self.ch.send(&f).is_err() {
                return;
            }
        }
    }

    fn read_loop(&self, on_message: &mut impl FnMut(Message)) {
        let mut partial: Option<Vec<u8>> = None;
        while let Ok(f) = self.ch.receive() {
            *self.last_received.lock().unwrap() = Instant::now();
            let body = match f.first() {
                None => return, // empty frame
                Some(&WHOLE) => f[1..].to_vec(),
                Some(&k @ (FRAGMENT | LAST)) => {
                    let p = partial.get_or_insert_with(Vec::new);
                    if p.len() + f.len() - 1 > MAX_MESSAGE {
                        return;
                    }
                    p.extend_from_slice(&f[1..]);
                    if k == FRAGMENT {
                        continue;
                    }
                    partial.take().unwrap()
                }
                Some(_) => return, // bad frame kind
            };
            match decode(&body) {
                Ok(Message::Ping | Message::Unknown(_)) => {}
                Ok(m) => on_message(m),
                Err(_) => return,
            }
        }
    }

    fn ping_loop(&self) {
        let tick = self.ping.min(self.timeout / 4);
        let mut last_ping = Instant::now();
        loop {
            let (q, _) = self.cv.wait_timeout_while(self.q.lock().unwrap(), tick, |q| !q.closed).unwrap();
            if q.closed {
                return;
            }
            drop(q);
            if self.last_received.lock().unwrap().elapsed() > self.timeout {
                return;
            }
            if last_ping.elapsed() >= self.ping {
                let _ = self.send(Message::Ping);
                last_ping = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc::{channel, Receiver};

    const SEC: Duration = Duration::from_secs(1);

    fn channels() -> (SecureChannel, SecureChannel) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        let server = thread::spawn(move || SecureChannel::accept(s, "pw", false).unwrap());
        let client = SecureChannel::connect(c, "pw", false).unwrap();
        (client, server.join().unwrap())
    }

    fn conn(ch: SecureChannel) -> Arc<PeerConnection> {
        PeerConnection::new(ch, 2 * SEC, 6 * SEC)
    }

    /// Runs `c` on its own thread; the receiver gets each message, and `()` on the second one when `run` returns.
    fn start(c: &Arc<PeerConnection>) -> (Receiver<Message>, Receiver<()>) {
        let (tx, rx) = channel();
        let (done_tx, done) = channel();
        let c = c.clone();
        thread::spawn(move || {
            c.run(|m| {
                let _ = tx.send(m);
            });
            let _ = done_tx.send(());
        });
        (rx, done)
    }

    const KEY: Message = Message::Key { scan_code: 0x1E, extended: false, down: true, vk: 0 };

    #[test]
    fn input_beats_bulk() {
        let (c, s) = channels();
        let (sender, receiver) = (conn(c), conn(s));
        for _ in 0..5 {
            sender.send_bulk(Message::FileChunk { id: [7; 16], data: vec![0; 60 * 1024] }).unwrap();
        }
        sender.send(KEY).unwrap();
        start(&sender);
        let (got, _) = start(&receiver);
        let mut index = 0;
        while let Ok(m) = got.recv_timeout(5 * SEC) {
            if m == KEY {
                break;
            }
            index += 1;
        }
        assert!(index <= 3, "Key arrived after {index} bulk messages");
        sender.close();
        receiver.close();
    }

    #[test]
    fn input_overtakes_bulk() {
        let (c, s) = channels();
        let (sender, receiver) = (conn(c), conn(s));
        for i in 0..3u8 {
            sender.send_bulk(Message::ClipboardImage(vec![i; 200 * 1024])).unwrap(); // 4 fragments each
        }
        let mv = Message::CursorMove { os_x: 5, os_y: 6 };
        sender.send(mv.clone()).unwrap();
        start(&sender);
        let (got, _) = start(&receiver);
        let order: Vec<Message> = (0..4).map(|_| got.recv_timeout(5 * SEC).unwrap()).collect();
        assert!(order[0] == mv, "input must go out before every queued bulk fragment");
        for (i, m) in order[1..].iter().enumerate() {
            assert!(*m == Message::ClipboardImage(vec![i as u8; 200 * 1024]), "bulk order at {i}");
        }
        sender.close();
        receiver.close();
    }

    #[test]
    fn large_bulk_message_is_reassembled() {
        let (c, s) = channels();
        let (sender, receiver) = (conn(c), conn(s));
        start(&sender);
        let (got, _) = start(&receiver);
        let png: Vec<u8> = (0..3 * 1024 * 1024 + 7u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let bulk = {
            let (sender, png) = (sender.clone(), png.clone());
            thread::spawn(move || sender.send_bulk(Message::ClipboardImage(png)))
        };
        sender.send(KEY).unwrap(); // input may slip between fragments
        bulk.join().unwrap().unwrap();
        let all: Vec<Message> = (0..2).map(|_| got.recv_timeout(5 * SEC).unwrap()).collect();
        assert!(all.contains(&KEY));
        assert!(all.contains(&Message::ClipboardImage(png)));
        sender.close();
        receiver.close();
    }

    #[test]
    fn send_refuses_a_message_over_one_fragment() {
        let (c, _s) = channels();
        let c = conn(c);
        assert_eq!(c.send(Message::ClipboardImage(vec![0; FRAGMENT_SIZE])), Err(SendError::TooLarge));
        assert_eq!(c.send_bulk(Message::ClipboardImage(vec![0; MAX_MESSAGE])), Err(SendError::TooLarge));
    }

    #[test]
    fn no_traffic_closes_after_timeout() {
        let (c, _s) = channels();
        let c = PeerConnection::new(c, 30 * SEC, Duration::from_millis(300));
        let (_, done) = start(&c);
        done.recv_timeout(3 * SEC).expect("run did not end after the timeout");
        assert!(c.is_closed());
        assert_eq!(c.send(KEY), Err(SendError::Closed));
    }

    #[test]
    fn pings_keep_connection_alive() {
        let (c, s) = channels();
        let a = PeerConnection::new(c, Duration::from_millis(50), Duration::from_millis(400));
        let b = PeerConnection::new(s, Duration::from_millis(50), Duration::from_millis(400));
        let (_, da) = start(&a);
        let (_, db) = start(&b);
        thread::sleep(SEC);
        assert!(da.try_recv().is_err() && db.try_recv().is_err(), "a run ended");
        a.close();
        da.recv_timeout(3 * SEC).unwrap();
        db.recv_timeout(3 * SEC).expect("closing one side ends the other");
    }

    #[test]
    fn unknown_message_keeps_the_link_up() {
        // A newer build may send message types this build does not know; mouse and keyboard must keep working.
        let (c, s) = channels();
        let (sender, receiver) = (conn(c), conn(s));
        start(&sender);
        let (got, _) = start(&receiver);
        sender.send(Message::Unknown(200)).unwrap();
        sender.send(KEY).unwrap();
        assert_eq!(got.recv_timeout(5 * SEC).unwrap(), KEY); // the unknown one is not passed on
        assert!(!receiver.is_closed());
        sender.close();
        receiver.close();
    }

    #[test]
    fn peer_killed_mid_bulk_ends_run() {
        let (c, peer) = channels(); // the peer never reads, so the bulk message backs up
        let sender = conn(c);
        let (_, done) = start(&sender);
        let bulk = {
            let sender = sender.clone();
            thread::spawn(move || sender.send_bulk(Message::ClipboardImage(vec![1; 64 * 1024 * 1024])))
        };
        thread::sleep(Duration::from_millis(500));
        assert!(!bulk.is_finished(), "send_bulk should still be waiting for queue space");
        drop(peer);
        done.recv_timeout(2 * SEC).expect("run did not end within 2 s of the peer closing");
        assert_eq!(bulk.join().unwrap(), Err(SendError::Closed));
    }
}
