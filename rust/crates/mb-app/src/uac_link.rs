//! Pipe to the SYSTEM helper that types into UAC prompts (C# `Receiver/UacLink.cs`). Never blocks the caller:
//! commands go through a small queue, and a helper that stops reading is dropped. Starts the helper again a few
//! times when it goes away.

use mb_core::log;
use mb_core::protocol::messages::MouseButtonKind;
use mb_core::uac::command::UacCommand;
use mb_win::injector::InputSink;
use mb_win::pipes::uac::UacPipe;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::Duration;



const QUEUE_SIZE: usize = 1024;
const MAX_RETRIES: u32 = 3;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The connected helper: its queue and pipe (set only while a trusted helper is connected).
struct Session {
    queue: SyncSender<UacCommand>,
    pipe: Arc<UacPipe>,
}

struct Inner {
    pipe_name: String,
    start_helper: Box<dyn Fn() -> bool + Send + Sync>,
    trusted_owner: String,
    notify: Box<dyn Fn(&str) + Send + Sync>,
    retry: Duration,
    stopped: AtomicBool,
    /// Dropping it ends the retry wait.
    stop_wait: Mutex<Option<mpsc::Sender<()>>>,
    session: Mutex<Option<Session>>,
    prompt: Arc<AtomicBool>,
    on_prompt: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
}

/// Cheap to clone; every clone is the same link. Call `stop` once when done (clones do not stop it on drop).
#[derive(Clone)]
pub struct UacLink {
    inner: Arc<Inner>,
}

impl UacLink {
    /// `start_helper` starts the helper service (true when it started); `trusted_owner` is the only pipe owner
    /// accepted (`SYSTEM_SID` in real use); `retry` is the wait between tries.
    pub fn new(
        pipe_name: &str,
        start_helper: Box<dyn Fn() -> bool + Send + Sync>,
        trusted_owner: &str,
        notify: Box<dyn Fn(&str) + Send + Sync>,
        retry: Duration,
    ) -> UacLink {
        UacLink {
            inner: Arc::new(Inner {
                pipe_name: pipe_name.into(),
                start_helper,
                trusted_owner: trusted_owner.into(),
                notify,
                retry,
                stopped: AtomicBool::new(false),
                stop_wait: Mutex::new(None),
                session: Mutex::new(None),
                prompt: Arc::new(AtomicBool::new(false)),
                on_prompt: OnceLock::new(),
            }),
        }
    }

    /// Prompt opened (true) or closed (false); runs on a background thread. A lost connection always reports false.
    /// Set once, before `start`.
    #[cfg(test)] // the app reads `prompt_active` instead
    pub fn on_prompt_changed(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        let _ = self.inner.on_prompt.set(Box::new(cb));
    }

    /// For `InputRoute`: a lock-free read of whether a prompt is open.
    pub fn prompt_active(&self) -> Box<dyn Fn() -> bool + Send + Sync> {
        let p = self.inner.prompt.clone();
        Box::new(move || p.load(SeqCst))
    }

    pub fn start(&self) {
        let (tx, rx) = mpsc::channel();
        *lock(&self.inner.stop_wait) = Some(tx);
        let inner = self.inner.clone();
        if let Err(e) = thread::Builder::new().name("MonitorBridge UAC".into()).spawn(move || inner.run(rx)) {
            log::error(&format!("UAC thread: {e}"));
        }
    }

    /// Closes the pipe; the helper ends by itself when it does.
    pub fn stop(&self) {
        self.inner.stopped.store(true, SeqCst);
        lock(&self.inner.stop_wait).take();
        if let Some(s) = lock(&self.inner.session).as_ref() {
            s.pipe.cancel();
        }
    }

    fn send(&self, c: UacCommand) {
        let s = lock(&self.inner.session);
        let Some(s) = s.as_ref() else { return };
        if let Err(TrySendError::Full(_)) = s.queue.try_send(c) {
            // Queue full: the helper stopped reading. Drop it; input goes back to the direct path.
            log::info("UAC helper: not reading, dropping it");
            s.pipe.cancel();
        }
    }
}

impl Inner {
    fn set_prompt(&self, on: bool) {
        self.prompt.store(on, SeqCst);
        if let Some(f) = self.on_prompt.get() {
            f(on);
        }
    }

    fn run(&self, stop: mpsc::Receiver<()>) {
        let mut retries = 0;
        while !self.stopped.load(SeqCst) {
            let heard = (self.start_helper)() && self.session();
            if heard {
                retries = 0;
            } else {
                retries += 1;
                if retries > MAX_RETRIES {
                    log::info("UAC helper: giving up");
                    (self.notify)("사용자 계정 컨트롤 창 조작 도우미가 실행되지 않아요. 설정에서 껐다가 다시 켜 보세요.");
                    return;
                }
            }
            if !matches!(stop.recv_timeout(self.retry), Err(RecvTimeoutError::Timeout)) {
                return;
            }
        }
    }

    /// One connection to the helper. True if the helper sent its status at least once.
    fn session(&self) -> bool {
        let pipe = match UacPipe::connect(&self.pipe_name, &self.trusted_owner) {
            Ok(p) => Arc::new(p),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return false, // untrusted owner, logged
            Err(e) => {
                log::error(&format!("UAC helper: {e}"));
                return false;
            }
        };
        let (tx, rx) = mpsc::sync_channel::<UacCommand>(QUEUE_SIZE);
        let p = pipe.clone();
        let writer = thread::spawn(move || {
            for c in rx {
                if p.write(&c).is_err() {
                    p.cancel(); // ends the read below too
                    return;
                }
            }
        });
        *lock(&self.session) = Some(Session { queue: tx, pipe: pipe.clone() });
        // `cancel` is sticky in `UacPipe`, so a stop or a dropped helper landing between two reads still ends this.
        let mut heard = false;
        while !self.stopped.load(SeqCst) {
            let Ok(Some(b)) = pipe.read_status() else { break };
            heard = true;
            self.set_prompt(b == 1);
        }
        lock(&self.session).take(); // drops the queue sender: the writer ends
        pipe.cancel();
        let _ = writer.join();
        self.set_prompt(false);
        heard
    }
}

impl InputSink for UacLink {
    fn move_to(&self, os_x: i32, os_y: i32) {
        self.send(UacCommand::move_to(os_x, os_y));
    }
    fn button(&self, b: MouseButtonKind, down: bool) {
        self.send(UacCommand::button(b, down));
    }
    fn wheel(&self, horizontal: bool, delta: i32) {
        self.send(UacCommand::wheel(horizontal, delta));
    }
    fn key(&self, scan: u16, extended: bool, down: bool, vk: u16) {
        self.send(UacCommand::key(scan, extended, down, vk));
    }
    fn release_all(&self) {
        self.send(UacCommand::release_all());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_win::pipes::uac::fake_helper::FakeHelper;
    use mb_win::pipes::uac::SYSTEM_SID;
    use std::sync::atomic::AtomicU32;
    use std::sync::mpsc::Receiver;
    use std::time::Instant;

    const WAIT: Duration = Duration::from_secs(5);

    struct Fx {
        helper: Arc<FakeHelper>,
        link: UacLink,
        prompt: Receiver<bool>,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            self.link.stop();
        }
    }

    fn name() -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!("MonitorBridge.UacTest.{}.{}", std::process::id(), N.fetch_add(1, SeqCst))
    }

    fn link(owner: Option<&str>, start: Option<Box<dyn Fn() -> bool + Send + Sync>>, notify: Option<Box<dyn Fn(&str) + Send + Sync>>) -> Fx {
        crate::host::tests::quiet_log();
        let n = name();
        let helper = Arc::new(FakeHelper::new(&n).unwrap());
        let owner = owner.map(String::from).unwrap_or_else(|| helper.owner().unwrap());
        let link = UacLink::new(&n, start.unwrap_or(Box::new(|| true)), &owner, notify.unwrap_or(Box::new(|_| {})), Duration::from_millis(10));
        let (tx, prompt) = mpsc::channel();
        let tx = Mutex::new(tx);
        link.on_prompt_changed(move |p| {
            let _ = lock(&tx).send(p);
        });
        link.start();
        Fx { helper, link, prompt }
    }

    impl Fx {
        fn next_prompt(&self) -> bool {
            self.prompt.recv_timeout(WAIT).expect("no PromptChanged")
        }
        fn connect_and_say(&self, status: u8) -> std::io::Result<u32> {
            let h = self.helper.clone();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(h.accept().and_then(|_| h.write(&[status])));
            });
            rx.recv_timeout(WAIT).expect("link connected")
        }
        /// Reads until `n` bytes came or the link hung up; panics if the helper waits longer than `WAIT`.
        fn read(&self, n: usize) -> Vec<u8> {
            let h = self.helper.clone();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let mut got = Vec::new();
                while got.len() < n {
                    let mut b = vec![0u8; n - got.len()];
                    match h.read(&mut b) {
                        Ok(r) if r > 0 => got.extend_from_slice(&b[..r as usize]),
                        _ => break,
                    }
                }
                let _ = tx.send(got);
            });
            rx.recv_timeout(WAIT).expect("helper read ended")
        }
    }

    #[test]
    fn status_byte_raises_prompt_changed() {
        let fx = link(None, None, None);
        fx.connect_and_say(1).unwrap();
        assert!(fx.next_prompt());
        assert!((fx.link.prompt_active())());
    }

    #[test]
    fn commands_arrive_in_order() {
        let fx = link(None, None, None);
        fx.connect_and_say(1).unwrap();
        assert!(fx.next_prompt());
        fx.link.move_to(3, 4);
        fx.link.button(MouseButtonKind::Left, true);
        let want: Vec<u8> = UacCommand::move_to(3, 4).to_bytes().into_iter().chain(UacCommand::button(MouseButtonKind::Left, true).to_bytes()).collect();
        assert_eq!(fx.read(24), want);
    }

    #[test]
    fn wrong_owner_gets_nothing() {
        let fx = link(Some(SYSTEM_SID), None, None);
        // The link may hang up before our status byte goes out: a broken pipe here is the expected outcome.
        let _ = fx.connect_and_say(1);
        fx.link.move_to(3, 4);
        assert_eq!(fx.read(12), Vec::<u8>::new());
        assert!(!fx.prompt.recv_timeout(Duration::from_millis(300)).unwrap_or(false));
    }

    #[test]
    fn stuck_helper_never_blocks() {
        let fx = link(None, None, None);
        fx.connect_and_say(1).unwrap();
        assert!(fx.next_prompt());
        let clock = Instant::now();
        for i in 0..100_000 {
            fx.link.move_to(i, i);
        }
        assert!(clock.elapsed() < Duration::from_secs(2), "took {:?}", clock.elapsed());
        assert!(!fx.next_prompt());
        assert!(!(fx.link.prompt_active())());
    }

    #[test]
    fn disconnect_raises_false() {
        let fx = link(None, None, None);
        fx.connect_and_say(1).unwrap();
        assert!(fx.next_prompt());
        fx.helper.disconnect();
        assert!(!fx.next_prompt());
    }

    #[test]
    fn stop_between_reads_frees_the_pipe() {
        crate::host::tests::quiet_log();
        let n = name();
        let helper = Arc::new(FakeHelper::new(&n).unwrap());
        let owner = helper.owner().unwrap();
        let link = UacLink::new(&n, Box::new(|| true), &owner, Box::new(|_| {}), Duration::from_millis(10));
        let (tx, prompt) = mpsc::channel();
        let (tx, me) = (Mutex::new(tx), link.clone());
        // Stops from the reader thread itself, between two reads: no read is pending to cancel.
        link.on_prompt_changed(move |p| {
            if p {
                me.stop();
            }
            let _ = lock(&tx).send(p);
        });
        link.start();
        let fx = Fx { helper, link, prompt };
        fx.connect_and_say(1).unwrap();
        assert!(fx.next_prompt());
        assert!(!fx.next_prompt(), "session did not end after stop");
        // The single-instance pipe is free again: a new link gets it.
        fx.helper.disconnect();
        let next = UacLink::new(&n, Box::new(|| true), &owner, Box::new(|_| {}), Duration::from_millis(10));
        let (tx, prompt) = mpsc::channel();
        let tx = Mutex::new(tx);
        next.on_prompt_changed(move |p| {
            let _ = lock(&tx).send(p);
        });
        next.start();
        let fx2 = Fx { helper: fx.helper.clone(), link: next, prompt };
        fx2.connect_and_say(1).unwrap();
        assert!(fx2.next_prompt());
    }

    #[test]
    fn gives_up_after_three_retries_and_notifies_once() {
        let starts = Arc::new(AtomicU32::new(0));
        let notes = Arc::new(AtomicU32::new(0));
        let (s, n) = (starts.clone(), notes.clone());
        let _fx = link(
            None,
            Some(Box::new(move || {
                s.fetch_add(1, SeqCst);
                false
            })),
            Some(Box::new(move |_| {
                n.fetch_add(1, SeqCst);
            })),
        );
        thread::sleep(Duration::from_millis(500));
        assert_eq!(starts.load(SeqCst), 4);
        assert_eq!(notes.load(SeqCst), 1);
    }
}
