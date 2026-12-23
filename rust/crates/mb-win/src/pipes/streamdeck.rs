//! Local named pipe for the Stream Deck plugin: sends the button state as JSON lines and reads button presses
//! (C# `StreamDeckPipe`). Only this user on this PC can open it. The plugin runs without elevation while this
//! process may be elevated, so access is granted to the user's SID explicitly.

use super::io::{create_server_instance, current_user_sid, err, pipe_sddl, Event, Handle};
use mb_core::streamdeck::{parse_press, BridgeState, Press};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};
use windows::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

pub const DEFAULT_NAME: &str = "MonitorBridge.StreamDeck";

type PressFn = dyn Fn(Press) + Send + Sync;

struct Client {
    queue: Mutex<VecDeque<String>>,
    signal: Event,
}

struct Inner {
    last: BridgeState,
    clients: Vec<Arc<Client>>,
}

struct Shared {
    name: String,
    stop: Event,
    stopped: AtomicBool,
    inner: Mutex<Inner>,
    on_press: Mutex<Option<Arc<PressFn>>>,
}

pub struct StreamDeckPipe {
    shared: Arc<Shared>,
}

impl StreamDeckPipe {
    pub fn new(name: &str) -> StreamDeckPipe {
        let shared = Shared {
            name: name.to_string(),
            stop: Event::new(true).expect("event"),
            stopped: AtomicBool::new(false),
            inner: Mutex::new(Inner { last: BridgeState::OFFLINE, clients: Vec::new() }),
            on_press: Mutex::new(None),
        };
        StreamDeckPipe { shared: Arc::new(shared) }
    }

    /// A button was pressed (lock, quick switch, go to a PC). Called on a pipe thread.
    pub fn on_press(&self, cb: impl Fn(Press) + Send + Sync + 'static) {
        *self.shared.on_press.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cb));
    }

    pub fn start(&self) {
        let s = self.shared.clone();
        std::thread::spawn(move || accept_loop(s));
    }

    /// Never blocks: each client has its own write queue.
    /// The services' states carry no speed mode: the one set by `set_fast` is kept.
    pub fn publish(&self, state: &BridgeState) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last = BridgeState { fast: inner.last.fast, ..state.clone() };
        Self::send_last(&inner);
    }

    /// The file transfer speed mode changed.
    pub fn set_fast(&self, fast: bool) {
        let mut inner = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last.fast = fast;
        Self::send_last(&inner);
    }

    fn send_last(inner: &Inner) {
        let line = inner.last.to_json_line();
        for c in &inner.clients {
            c.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(line.clone());
            c.signal.set();
        }
    }
}

impl Drop for StreamDeckPipe {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.stop.set();
    }
}

fn accept_loop(s: Arc<Shared>) {
    let sddl = match current_user_sid() {
        Ok(sid) => pipe_sddl(&sid),
        Err(e) => {
            mb_core::log::error(&format!("stream deck pipe: {e}"));
            return;
        }
    };
    while !s.stopped.load(Ordering::SeqCst) {
        let pipe = match create_server_instance(&s.name, &sddl) {
            Ok(p) => p,
            Err(e) => {
                mb_core::log::error(&format!("stream deck pipe: {e}"));
                // SAFETY: waits on our own event.
                unsafe { WaitForMultipleObjects(&[s.stop.0], false, 2000) };
                continue;
            }
        };
        match wait_for_client(&s, pipe) {
            Ok(true) => {
                let s2 = s.clone();
                std::thread::spawn(move || serve(s2, pipe));
            }
            Ok(false) => pipe.close(),
            Err(e) => {
                mb_core::log::error(&format!("stream deck pipe: {e}"));
                pipe.close();
            }
        }
    }
}

/// True when a client connected; false when we are shutting down.
fn wait_for_client(s: &Shared, pipe: Handle) -> std::io::Result<bool> {
    let ev = Event::new(true)?;
    let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
    // SAFETY: `ov` outlives the operation: we cancel and drain it before returning if it is still pending.
    unsafe {
        if let Err(e) = ConnectNamedPipe(pipe.0, Some(&mut ov)) {
            if e.code() == ERROR_PIPE_CONNECTED.to_hresult() {
                return Ok(true);
            }
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err(e));
            }
            if WaitForMultipleObjects(&[ev.0, s.stop.0], false, INFINITE) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(pipe.0, Some(&ov));
                let mut n = 0;
                let _ = GetOverlappedResult(pipe.0, &ov, &mut n, true);
                return Ok(false);
            }
            let mut n = 0;
            GetOverlappedResult(pipe.0, &ov, &mut n, false).map_err(err)?;
        }
    }
    Ok(true)
}

fn serve(s: Arc<Shared>, pipe: Handle) {
    let client = Arc::new(Client { queue: Mutex::new(VecDeque::new()), signal: Event::new(false).expect("event") });
    {
        let mut inner = s.inner.lock().unwrap_or_else(|e| e.into_inner());
        client.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(inner.last.to_json_line()); // first, before any later publish
        inner.clients.push(client.clone());
    }
    client.signal.set();
    let _ = pump(&s, pipe, &client);
    s.inner.lock().unwrap_or_else(|e| e.into_inner()).clients.retain(|c| !Arc::ptr_eq(c, &client));
    // SAFETY: the pipe handle is ours; nothing uses it after this.
    unsafe {
        let _ = DisconnectNamedPipe(pipe.0);
    }
    pipe.close();
}

/// Reads press lines and writes queued state lines on one thread (a synchronous handle would block one direction
/// while the other waits). Ends when the client goes away or the pipe is stopped.
fn pump(s: &Shared, pipe: Handle, client: &Client) -> std::io::Result<()> {
    let read_ev = Event::new(true)?;
    let mut ov = OVERLAPPED { hEvent: read_ev.0, ..Default::default() };
    let mut buf = [0u8; 1024];
    let mut line: Vec<u8> = Vec::new();
    let mut pending = false;
    let result = loop {
        if !pending {
            // SAFETY: `buf` and `ov` stay alive until the read finished or was cancelled and drained (below).
            let r = unsafe { ReadFile(pipe.0, Some(&mut buf), None, Some(&mut ov)) };
            if let Err(e) = r {
                if e.code() != ERROR_IO_PENDING.to_hresult() {
                    break Ok(());
                }
            }
            pending = true;
        }
        // SAFETY: waits on events we own.
        let w = unsafe { WaitForMultipleObjects(&[read_ev.0, client.signal.0, s.stop.0], false, INFINITE) };
        match w.0 - WAIT_OBJECT_0.0 {
            0 => {
                let mut n = 0u32;
                // SAFETY: the read finished (its event fired).
                if unsafe { GetOverlappedResult(pipe.0, &ov, &mut n, false) }.is_err() || n == 0 {
                    pending = false;
                    break Ok(());
                }
                pending = false;
                line.extend_from_slice(&buf[..n as usize]);
                take_lines(s, &mut line);
            }
            1 => loop {
                let next = client.queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                let Some(text) = next else { break };
                if write_all(pipe.0, text.as_bytes(), &s.stop).is_err() {
                    return finish(pipe, &mut ov, pending);
                }
            },
            _ => break Ok(()),
        }
    };
    let _ = finish(pipe, &mut ov, pending);
    result
}

/// A read that is still pending must be cancelled and drained before its buffer goes away.
fn finish(pipe: Handle, ov: &mut OVERLAPPED, pending: bool) -> std::io::Result<()> {
    if pending {
        // SAFETY: cancels our own read and waits until the kernel let go of the buffer.
        unsafe {
            let _ = CancelIoEx(pipe.0, Some(ov));
            let mut n = 0;
            let _ = GetOverlappedResult(pipe.0, ov, &mut n, true);
        }
    }
    Ok(())
}

fn write_all(pipe: HANDLE, bytes: &[u8], stop: &Event) -> std::io::Result<()> {
    let ev = Event::new(true)?;
    let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
    // SAFETY: `bytes` and `ov` outlive the write: we wait for it (or cancel and drain it) before returning.
    unsafe {
        if let Err(e) = WriteFile(pipe, Some(bytes), None, Some(&mut ov)) {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err(e));
            }
        }
        if WaitForMultipleObjects(&[ev.0, stop.0], false, INFINITE) != WAIT_OBJECT_0 {
            let _ = CancelIoEx(pipe, Some(&ov));
            let mut n = 0;
            let _ = GetOverlappedResult(pipe, &ov, &mut n, true);
            return Err(std::io::Error::other("stopped"));
        }
        let mut n = 0;
        GetOverlappedResult(pipe, &ov, &mut n, false).map_err(err)?;
    }
    Ok(())
}

fn take_lines(s: &Shared, pending: &mut Vec<u8>) {
    while let Some(i) = pending.iter().position(|&b| b == b'\n') {
        let raw: Vec<u8> = pending.drain(..=i).collect();
        let text = String::from_utf8_lossy(&raw);
        if let Some(press) = parse_press(text.trim()) {
            let cb = s.on_press.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(cb) = cb {
                cb(press);
            }
        }
    }
    if pending.len() > 64 * 1024 {
        pending.clear(); // no newline in sight: not our plugin
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{quiet_log, unique};
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(5);

    fn server() -> (StreamDeckPipe, String) {
        quiet_log();
        let name = unique("mb-sd");
        let p = StreamDeckPipe::new(&name);
        p.start();
        (p, name)
    }

    fn connect(name: &str) -> std::fs::File {
        let path = format!(r"\\.\pipe\{name}");
        for _ in 0..100 {
            if let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).open(&path) {
                return f;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("could not connect to {path}");
    }

    /// One line from the pipe, or a failure after 5 seconds (the read runs on a helper thread).
    fn line(f: &std::fs::File) -> String {
        let mut f = f.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let mut b = [0u8; 1];
            while f.read_exact(&mut b).is_ok() {
                if b[0] == b'\n' {
                    break;
                }
                out.push(b[0]);
            }
            let _ = tx.send(String::from_utf8_lossy(&out).into_owned());
        });
        rx.recv_timeout(WAIT).expect("a line within 5 seconds")
    }

    #[test]
    fn sends_last_state_on_connect() {
        let (p, name) = server();
        p.publish(&BridgeState { connected: true, locked: true, remote: true, ..BridgeState::OFFLINE });
        let c = connect(&name);
        let l = line(&c);
        assert!(l.contains("\"locked\":true"), "{l}");
        assert!(l.contains("\"active\":\"stream\""), "{l}");
    }

    #[test]
    fn sends_offline_before_any_publish() {
        let (_p, name) = server();
        assert!(line(&connect(&name)).contains("\"connected\":false"));
    }

    #[test]
    fn two_clients_both_get_updates() {
        let (p, name) = server();
        let (c1, c2) = (connect(&name), connect(&name));
        line(&c1);
        line(&c2);
        p.publish(&BridgeState { connected: true, locked: false, remote: true, ..BridgeState::OFFLINE });
        assert!(line(&c1).contains("\"active\":\"stream\""));
        assert!(line(&c2).contains("\"active\":\"stream\""));
    }

    #[test]
    fn press_raises_event() {
        let (p, name) = server();
        let (tx, rx) = mpsc::channel();
        p.on_press(move |q| {
            let _ = tx.send(q);
        });
        let mut c = connect(&name);
        line(&c);
        c.write_all(b"not json\n{\"press\":\"quick\"}\n{\"press\":\"lock\"}\n{\"press\":\"goto\",\"pc\":\"RX1\"}\n{\"press\":\"speed\"}\n").unwrap();
        assert_eq!(rx.recv_timeout(WAIT), Ok(Press::Quick));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Press::Lock));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Press::Goto("RX1".into())));
        assert_eq!(rx.recv_timeout(WAIT), Ok(Press::Speed));
    }

    #[test]
    fn speed_mode_is_sent_and_kept_across_publishes() {
        let (p, name) = server();
        let c = connect(&name);
        assert!(line(&c).contains("\"fast\":false"));
        p.set_fast(true);
        assert!(line(&c).contains("\"fast\":true"));
        // The services know nothing of the speed: their states keep the mode.
        p.publish(&BridgeState { connected: true, locked: true, remote: false, ..BridgeState::OFFLINE });
        let l = line(&c);
        assert!(l.contains("\"locked\":true") && l.contains("\"fast\":true"), "{l}");
        assert!(line(&connect(&name)).contains("\"fast\":true"));
    }

    #[test]
    fn closed_client_does_not_break_publish() {
        let (p, name) = server();
        let c1 = connect(&name);
        line(&c1);
        drop(c1);
        p.publish(&BridgeState { connected: true, locked: false, remote: false, ..BridgeState::OFFLINE });
        p.publish(&BridgeState { connected: true, locked: true, remote: false, ..BridgeState::OFFLINE });
        let c2 = connect(&name);
        assert!(line(&c2).contains("\"locked\":true"));
    }

    #[test]
    fn dropping_the_pipe_ends_its_threads_and_name() {
        let (p, name) = server();
        let c = connect(&name);
        line(&c);
        drop(p);
        // the server side goes away: the client sees the end of the pipe
        let mut f = c.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut b = [0u8; 1];
            let _ = tx.send(f.read(&mut b).unwrap_or(0));
        });
        assert_eq!(rx.recv_timeout(WAIT), Ok(0));
    }

    #[test]
    fn streamdeck_pipe_rejects_other_user() {
        // Only this user is allowed, and network logons are denied: the access list is exactly these two entries.
        assert_eq!(pipe_sddl("S-1-5-21-1-2-3-1001"), "D:(D;;GA;;;NU)(A;;GA;;;S-1-5-21-1-2-3-1001)");
        let (_p, name) = server();
        let _c = connect(&name); // the pipe exists and this user gets in
        let sddl = live_dacl(&name);
        let me = current_user_sid().unwrap();
        // Windows shows the generic-all right as its file-specific form (FA), so match the shape, not the right.
        assert!(sddl.starts_with("D:(D;;") && sddl.contains(";;;NU)(A;;"), "{sddl}");
        assert!(sddl.ends_with(&format!(";;;{me})")), "{sddl}");
        assert_eq!(sddl.matches('(').count(), 2, "no other entries: {sddl}");
    }

    /// The access list the running pipe really has, read back from the kernel.
    fn live_dacl(name: &str) -> String {
        use std::os::windows::io::AsRawHandle;
        use windows::core::PWSTR;
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT};
        use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
        let f = connect(name);
        // SAFETY: read-only queries on a handle we hold; the returned descriptor and string are freed.
        unsafe {
            let mut psd = PSECURITY_DESCRIPTOR::default();
            let rc = GetSecurityInfo(HANDLE(f.as_raw_handle()), SE_KERNEL_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, Some(&mut psd));
            assert_eq!(rc.0, 0, "GetSecurityInfo");
            let mut s = PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(psd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut s, None).unwrap();
            let text = s.to_string().unwrap();
            let _ = LocalFree(Some(HLOCAL(s.0 as *mut _)));
            let _ = LocalFree(Some(HLOCAL(psd.0)));
            text
        }
    }
}
