//! The Rust secure channel must talk to the C# `SecureChannel` (run through `CompatPeer --raw`) in both roles.

use mb_core::net::peer_connection::PeerConnection;
use mb_core::net::secure_channel::{AuthError, SecureChannel, MAX_FRAME};
use mb_core::protocol::messages::{FileItem, Message, PcEntry};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::ops::{Deref, DerefMut};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::Duration;

const PASSWORDS: [&str; 2] = ["pw", "비밀번호🔒123"];

/// Builds CompatPeer once and returns its dll (parallel `dotnet run`s would fight over the build output).
fn peer_dll() -> &'static str {
    static DLL: OnceLock<String> = OnceLock::new();
    DLL.get_or_init(|| {
        let project = concat!(env!("CARGO_MANIFEST_DIR"), "/../../compat/CompatPeer");
        let out = Command::new("dotnet")
            .args(["build", project, "-c", "Release"])
            .output()
            .expect("dotnet must be installed to run the compat tests");
        assert!(out.status.success(), "CompatPeer build failed: {}", String::from_utf8_lossy(&out.stdout));
        format!("{project}/bin/Release/net8.0/CompatPeer.dll")
    })
}

/// Kills the dotnet child when a test ends, even by a failed assert, so no CompatPeer is left running.
struct Peer(Child);

impl Deref for Peer {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Peer {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_peer(args: &[&str], enhanced: bool) -> (Peer, BufReader<ChildStdout>) {
    let mut cmd = Command::new("dotnet");
    cmd.arg(peer_dll()).args(args);
    if enhanced {
        cmd.arg("--enhanced");
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    (Peer(child), out)
}

fn line(out: &mut BufReader<ChildStdout>) -> String {
    let mut l = String::new();
    out.read_line(&mut l).unwrap();
    l.trim_end().to_string()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Starts C# `serve` and connects a Rust client to it.
fn rust_client(client_pw: &str, client_enh: bool, server_pw: &str, server_enh: bool) -> (Result<SecureChannel, AuthError>, String, Peer) {
    let (child, mut out) = spawn_peer(&["serve", "0", server_pw, "--raw"], server_enh);
    let ready = line(&mut out);
    let port: u16 = ready.strip_prefix("READY ").unwrap_or_else(|| panic!("serve said {ready:?}")).parse().unwrap();
    let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), client_pw, client_enh);
    let verdict = line(&mut out);
    (ch, verdict, child)
}

/// Starts a Rust server and has C# `connect` to it; the server echoes every frame.
fn rust_server(client_pw: &str, client_enh: bool, server_pw: &str, server_enh: bool) -> (thread::JoinHandle<Result<(), AuthError>>, Peer, BufReader<ChildStdout>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port().to_string();
    let server_pw = server_pw.to_string();
    let server = thread::spawn(move || {
        let ch = SecureChannel::accept(l.accept().unwrap().0, &server_pw, server_enh)?;
        while let Ok(f) = ch.receive() {
            ch.send(&f).unwrap();
        }
        Ok(())
    });
    let (child, out) = spawn_peer(&["connect", "127.0.0.1", &port, client_pw, "--raw"], client_enh);
    (server, child, out)
}

fn payloads() -> Vec<Vec<u8>> {
    vec![vec![1, 2, 3], vec![], "한글 😀".as_bytes().to_vec(), vec![0x5A; MAX_FRAME - 28]]
}

#[test]
fn rust_client_talks_to_csharp_server() {
    for pw in PASSWORDS {
        for enh in [false, true] {
            let (ch, verdict, mut child) = rust_client(pw, enh, pw, enh);
            let ch = ch.unwrap_or_else(|e| panic!("{pw} {enh}: {e}"));
            assert_eq!(verdict, "AUTH_OK");
            for p in payloads() {
                ch.send(&p).unwrap();
                assert_eq!(ch.receive().unwrap(), p, "{pw} {enh}: echo of {} bytes", p.len());
            }
            ch.shutdown();
            assert!(child.wait().unwrap().success());
        }
    }
}

#[test]
fn csharp_client_talks_to_rust_server() {
    for pw in PASSWORDS {
        for enh in [false, true] {
            let (server, mut child, mut out) = rust_server(pw, enh, pw, enh);
            assert_eq!(line(&mut out), "AUTH_OK", "{pw} {enh}");
            let mut stdin = child.stdin.take().unwrap();
            for p in payloads() {
                writeln!(stdin, "{}", hex(&p)).unwrap();
                assert_eq!(line(&mut out), hex(&p), "{pw} {enh}: echo of {} bytes", p.len());
            }
            drop(stdin);
            assert!(child.wait().unwrap().success());
            server.join().unwrap().unwrap();
        }
    }
}

#[test]
fn mode_mismatch_is_reported_on_both_sides() {
    for rust_enh in [false, true] {
        // Rust client, C# server.
        let (ch, verdict, mut child) = rust_client("pw", rust_enh, "pw", !rust_enh);
        assert!(matches!(ch, Err(AuthError::ModeMismatch { peer_enhanced }) if peer_enhanced == !rust_enh), "client {rust_enh}");
        assert_eq!(verdict, format!("MODE_MISMATCH peer_enhanced={rust_enh}"));
        child.wait().unwrap();

        // C# client, Rust server.
        let (server, mut child, mut out) = rust_server("pw", !rust_enh, "pw", rust_enh);
        assert_eq!(line(&mut out), format!("MODE_MISMATCH peer_enhanced={rust_enh}"));
        assert!(matches!(server.join().unwrap(), Err(AuthError::ModeMismatch { peer_enhanced }) if peer_enhanced == !rust_enh), "server {rust_enh}");
        child.wait().unwrap();
    }
}

#[test]
fn wrong_password_is_refused_on_both_sides() {
    let (ch, verdict, mut child) = rust_client("pw", false, "비밀번호🔒123", false);
    assert!(matches!(ch, Err(AuthError::Dropped)), "{:?}", ch.err());
    assert!(verdict.starts_with("AUTH_FAIL "), "{verdict}");
    child.wait().unwrap();

    let (server, mut child, mut out) = rust_server("pw", false, "비밀번호🔒123", false);
    assert!(line(&mut out).starts_with("AUTH_FAIL "));
    assert!(matches!(server.join().unwrap(), Err(AuthError::WrongPassword)));
    child.wait().unwrap();
}

#[test]
fn rust_peer_connection_talks_to_csharp_peer_connection() {
    let (_child, mut out) = spawn_peer(&["serve", "0", "pw"], false);
    let ready = line(&mut out);
    let port: u16 = ready.strip_prefix("READY ").unwrap_or_else(|| panic!("serve said {ready:?}")).parse().unwrap();
    let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), "pw", false).unwrap();
    assert_eq!(line(&mut out), "AUTH_OK");
    let conn = PeerConnection::new(ch, Duration::from_secs(2), Duration::from_secs(6));
    let (tx, got) = mpsc::channel();
    let run = {
        let conn = conn.clone();
        thread::spawn(move || conn.run(|m| tx.send(m).unwrap()))
    };

    let key = Message::Key { scan_code: 0x1E, extended: false, down: true, vk: 0 };
    let image = Message::ClipboardImage((0..200 * 1024u32).map(|i| (i * 7 + i / 251) as u8).collect());
    conn.send(key.clone()).unwrap();
    assert_eq!(got.recv_timeout(Duration::from_secs(10)).unwrap(), key);
    conn.send_bulk(image.clone()).unwrap(); // more than one fragment
    assert!(got.recv_timeout(Duration::from_secs(10)).unwrap() == image, "bulk echo differs");

    conn.close();
    run.join().unwrap();
}

/// The C# side skips types 26-33 and stays connected: it echoes the `Key`s sent after them.
#[test]
fn compat_old_peer_ignores_new_messages() {
    let (_child, mut out) = spawn_peer(&["serve", "0", "pw"], false);
    let ready = line(&mut out);
    let port: u16 = ready.strip_prefix("READY ").unwrap_or_else(|| panic!("serve said {ready:?}")).parse().unwrap();
    let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), "pw", false).unwrap();
    assert_eq!(line(&mut out), "AUTH_OK");
    let conn = PeerConnection::new(ch, Duration::from_secs(2), Duration::from_secs(6));
    let (tx, got) = mpsc::channel();
    let run = {
        let conn = conn.clone();
        thread::spawn(move || conn.run(|m| tx.send(m).unwrap()))
    };

    let pc = || "stream".to_string();
    for m in [
        Message::PcList(vec![PcEntry { pc_id: pc(), name: "방송 PC".into(), hotkey: String::new(), address: "192.168.0.5".into() }]),
        Message::SwitchRequest { pc_id: pc() },
        Message::ActivePc { pc_id: pc() },
        Message::RelayedOffer { from_pc_id: pc(), id: [7; 16], count: 1, total_bytes: 2, first_name: "a.txt".into() },
        Message::LinkHello { pc_id: pc(), build: "0.8.0".into() },
        Message::PeerName { pc_id: pc() },
        Message::FileListItems { from_pc_id: pc(), id: [7; 16], items: vec![FileItem { name: "a.txt".into(), bytes: 2, folder: false }], more: 0 },
        Message::FileListRemove { owner_pc_id: pc(), id: [7; 16], index: 0 },
        Message::SpeedValues { base_mbps: 30, fast_mbps: 0 },
        Message::SpeedMode { fast: true },
    ] {
        conn.send(m).unwrap();
    }
    // Twice, so the link is shown to survive past the first reply.
    for scan_code in [0x1E, 0x1F] {
        let key = Message::Key { scan_code, extended: false, down: true, vk: 0 };
        conn.send(key.clone()).unwrap();
        assert_eq!(got.recv_timeout(Duration::from_secs(10)).unwrap(), key);
    }

    conn.close();
    run.join().unwrap();
}
