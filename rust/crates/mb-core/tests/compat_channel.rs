//! The Rust secure channel must talk to the C# `SecureChannel` (run through `CompatPeer --raw`) in both roles.

use mb_core::net::secure_channel::{AuthError, SecureChannel, MAX_FRAME};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::thread;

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

fn spawn_peer(args: &[&str], enhanced: bool) -> (Child, BufReader<ChildStdout>) {
    let mut cmd = Command::new("dotnet");
    cmd.arg(peer_dll()).args(args).arg("--raw");
    if enhanced {
        cmd.arg("--enhanced");
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let out = BufReader::new(child.stdout.take().unwrap());
    (child, out)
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
fn rust_client(client_pw: &str, client_enh: bool, server_pw: &str, server_enh: bool) -> (Result<SecureChannel, AuthError>, String, Child) {
    let (child, mut out) = spawn_peer(&["serve", "0", server_pw], server_enh);
    let ready = line(&mut out);
    let port: u16 = ready.strip_prefix("READY ").unwrap_or_else(|| panic!("serve said {ready:?}")).parse().unwrap();
    let ch = SecureChannel::connect(TcpStream::connect(("127.0.0.1", port)).unwrap(), client_pw, client_enh);
    let verdict = line(&mut out);
    (ch, verdict, child)
}

/// Starts a Rust server and has C# `connect` to it; the server echoes every frame.
fn rust_server(client_pw: &str, client_enh: bool, server_pw: &str, server_enh: bool) -> (thread::JoinHandle<Result<(), AuthError>>, Child, BufReader<ChildStdout>) {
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
    let (child, out) = spawn_peer(&["connect", "127.0.0.1", &port, client_pw], client_enh);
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
