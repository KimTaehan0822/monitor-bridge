//! Password-authenticated, AES-GCM encrypted frames over TCP (C# `Net/SecureChannel.cs`).
//! Frame: [i32 LE length][12-byte nonce: direction byte, 3 zero bytes, u64 LE counter][ciphertext][16-byte tag].

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce, Tag};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Mutex;
use std::time::Duration;
use subtle::ConstantTimeEq;

pub const MAX_FRAME: usize = 1024 * 1024;
const NONCE_SIZE: usize = 12;
const TAG_SIZE: usize = 16;
const SALT: &[u8] = b"MonitorBridge-v1";
/// The C# callers give the handshake 10 s. Here it is the socket read/write timeout while
/// handshaking; it is cleared once the channel is up (so `receive` blocks until data or `shutdown`).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum AuthError {
    WrongPassword,
    /// The password is right, but only one of the two PCs has enhanced security mode on.
    ModeMismatch { peer_enhanced: bool },
    /// The peer dropped the connection during the handshake (it does that when it rejects our password).
    Dropped,
    /// Timeout or a local socket failure.
    Io(io::Error),
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            AuthError::WrongPassword => f.write_str("비밀번호가 맞지 않아요"),
            AuthError::ModeMismatch { peer_enhanced: true } => f.write_str("상대 PC만 향상된 보안 모드를 켰어요"),
            AuthError::ModeMismatch { peer_enhanced: false } => f.write_str("이 PC만 향상된 보안 모드를 켰어요"),
            AuthError::Dropped => f.write_str("인증 중에 연결이 끊겼어요(비밀번호가 다를 수 있어요)"),
            AuthError::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for AuthError {}

impl From<io::Error> for AuthError {
    fn from(e: io::Error) -> Self {
        // C# turns EOF/IOException into the "dropped" message; a timeout stays a timeout.
        match e.kind() {
            ErrorKind::TimedOut | ErrorKind::WouldBlock => AuthError::Io(e),
            _ => AuthError::Dropped,
        }
    }
}

/// One direction's cipher state: the sender and the reader run on different threads.
struct Half {
    aes: Aes256Gcm,
    dir: u8,
    counter: u64,
}

pub struct SecureChannel {
    stream: TcpStream,
    send: Mutex<Half>,
    recv: Mutex<Half>,
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.ct_eq(b).into()
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, msg.into())
}

impl SecureChannel {
    /// `enhanced`: enhanced security mode. Both PCs must match, or both sides get `ModeMismatch`.
    pub fn connect(stream: TcpStream, password: &str, enhanced: bool) -> Result<Self, AuthError> {
        Self::handshake(stream, password, true, enhanced)
    }

    pub fn accept(stream: TcpStream, password: &str, enhanced: bool) -> Result<Self, AuthError> {
        Self::handshake(stream, password, false, enhanced)
    }

    // On any error the stream is dropped, which closes the connection (as the C# side disposes it).
    fn handshake(stream: TcpStream, password: &str, is_client: bool, enhanced: bool) -> Result<Self, AuthError> {
        let mut master = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), SALT, 100_000, &mut master);
        let mut mine = [0u8; 16];
        getrandom::getrandom(&mut mine).map_err(|e| AuthError::Io(io::Error::other(e.to_string())))?;
        stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).map_err(AuthError::Io)?;
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT)).map_err(AuthError::Io)?;
        let mut s = &stream;
        s.write_all(&mine)?;
        let mut theirs = [0u8; 16];
        s.read_exact(&mut theirs)?;
        let (nc, ns) = if is_client { (mine, theirs) } else { (theirs, mine) };
        let session = hmac(&master, &[&nc, &ns]);
        // Normal mode keeps the original labels, so it still talks to older builds.
        let client_proof = |e: bool| hmac(&session, &[if e { b"client-enhanced".as_slice() } else { b"client" }]);
        let server_proof = |e: bool| hmac(&session, &[if e { b"server-enhanced".as_slice() } else { b"server" }]);
        let mut proof = [0u8; 32];
        if is_client {
            s.write_all(&client_proof(enhanced))?;
            s.read_exact(&mut proof)?;
            if same(&proof, &server_proof(!enhanced)) {
                return Err(AuthError::ModeMismatch { peer_enhanced: !enhanced });
            }
            if !same(&proof, &server_proof(enhanced)) {
                return Err(AuthError::WrongPassword);
            }
        } else {
            s.read_exact(&mut proof)?;
            let mismatch = same(&proof, &client_proof(!enhanced));
            if !mismatch && !same(&proof, &client_proof(enhanced)) {
                return Err(AuthError::WrongPassword);
            }
            // The password is right either way: answer so the game PC learns the modes differ, then refuse.
            s.write_all(&server_proof(enhanced))?;
            if mismatch {
                return Err(AuthError::ModeMismatch { peer_enhanced: !enhanced });
            }
        }
        stream.set_read_timeout(None).map_err(AuthError::Io)?;
        stream.set_write_timeout(None).map_err(AuthError::Io)?;
        let key = hmac(&session, &[b"enc"]);
        let half = |dir| Half { aes: Aes256Gcm::new(&key.into()), dir, counter: 0 };
        let send_dir = if is_client { 0 } else { 1 };
        Ok(SecureChannel { stream, send: Mutex::new(half(send_dir)), recv: Mutex::new(half(1 - send_dir)) })
    }

    /// Safe from several threads at once.
    pub fn send(&self, plaintext: &[u8]) -> io::Result<()> {
        let mut half = self.send.lock().unwrap();
        let frame = Self::encrypt(&mut half, plaintext)?;
        (&self.stream).write_all(&frame)
    }

    #[cfg(test)]
    fn seal(&self, plaintext: &[u8]) -> Vec<u8> {
        Self::encrypt(&mut self.send.lock().unwrap(), plaintext).unwrap()
    }

    fn encrypt(h: &mut Half, plaintext: &[u8]) -> io::Result<Vec<u8>> {
        if plaintext.len() > MAX_FRAME - NONCE_SIZE - TAG_SIZE {
            return Err(io::Error::new(ErrorKind::InvalidInput, "Frame too large"));
        }
        let len = NONCE_SIZE + plaintext.len() + TAG_SIZE;
        h.counter += 1;
        let mut nonce = [0u8; NONCE_SIZE];
        nonce[0] = h.dir;
        nonce[4..].copy_from_slice(&h.counter.to_le_bytes());
        let mut frame = Vec::with_capacity(4 + len);
        frame.extend_from_slice(&(len as i32).to_le_bytes());
        frame.extend_from_slice(&nonce);
        frame.extend_from_slice(plaintext);
        let tag = h
            .aes
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), b"", &mut frame[4 + NONCE_SIZE..])
            .map_err(|_| io::Error::other("encryption failed"))?;
        frame.extend_from_slice(&tag);
        Ok(frame)
    }

    /// Only one reader at a time. Blocks until a frame arrives, the peer closes, or `shutdown` is called.
    pub fn receive(&self) -> io::Result<Vec<u8>> {
        let mut h = self.recv.lock().unwrap();
        let mut s = &self.stream;
        let mut header = [0u8; 4];
        s.read_exact(&mut header)?;
        let len = i32::from_le_bytes(header);
        if len < (NONCE_SIZE + TAG_SIZE) as i32 || len > MAX_FRAME as i32 {
            return Err(bad(format!("Bad frame length {len}")));
        }
        let mut body = vec![0u8; len as usize];
        s.read_exact(&mut body)?;
        let (nonce, rest) = body.split_at_mut(NONCE_SIZE);
        let counter = u64::from_le_bytes(nonce[4..].try_into().unwrap());
        if nonce[..4] != [h.dir, 0, 0, 0] {
            return Err(bad("Bad frame direction"));
        }
        if counter <= h.counter {
            return Err(bad("Replayed frame"));
        }
        let (data, tag) = rest.split_at_mut(rest.len() - TAG_SIZE);
        h.aes
            .decrypt_in_place_detached(Nonce::from_slice(nonce), b"", data, Tag::from_slice(tag))
            .map_err(|_| bad("Frame failed authentication"))?;
        h.counter = counter;
        Ok(data.to_vec())
    }

    /// Closes the connection; a `receive` blocked on another thread returns an error.
    pub fn shutdown(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        // On Windows, shutdown alone leaves a blocked recv waiting until the peer closes (or up to 2 minutes):
        // cancel the pending socket I/O of every thread. Later reads fail at once because of the shutdown.
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows::Win32::{Foundation::HANDLE, System::IO::CancelIoEx};
            // SAFETY: the socket handle stays open (owned by self.stream) for the whole call.
            let _ = unsafe { CancelIoEx(HANDLE(self.stream.as_raw_socket() as _), None) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Write};
    use std::net::TcpListener;
    use std::thread;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        (c, s)
    }

    type Outcome = Result<SecureChannel, AuthError>;

    fn handshake(pc: &str, ec: bool, ps: &str, es: bool) -> (Outcome, Outcome, TcpStream) {
        let (c, s) = tcp_pair();
        let raw = c.try_clone().unwrap();
        let (pc, ps) = (pc.to_string(), ps.to_string());
        let server = thread::spawn(move || SecureChannel::accept(s, &ps, es));
        let client = SecureChannel::connect(c, &pc, ec);
        (client, server.join().unwrap(), raw)
    }

    fn pair() -> (SecureChannel, SecureChannel, TcpStream) {
        let (c, s, raw) = handshake("pw", false, "pw", false);
        (c.unwrap(), s.unwrap(), raw)
    }

    fn invalid_data(r: io::Result<Vec<u8>>) -> String {
        let e = r.expect_err("frame must be rejected");
        assert_eq!(e.kind(), ErrorKind::InvalidData, "{e}");
        e.to_string()
    }

    #[test]
    fn same_password_round_trips_data() {
        let (c, s, _) = pair();
        c.send(&[1, 2, 3]).unwrap();
        assert_eq!(s.receive().unwrap(), [1, 2, 3]);
        s.send(&[9]).unwrap();
        assert_eq!(c.receive().unwrap(), [9]);
    }

    #[test]
    fn largest_frame_round_trips_and_one_more_byte_is_refused() {
        let (c, s, _) = pair();
        let big = vec![0xAB; MAX_FRAME - 28];
        let t = thread::spawn(move || s.receive().unwrap());
        c.send(&big).unwrap();
        assert_eq!(t.join().unwrap(), big);
        assert_eq!(c.send(&vec![0; MAX_FRAME - 27]).unwrap_err().kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn wrong_password_server_says_wrong_password_and_client_sees_drop() {
        let (c, s, _) = handshake("right", false, "wrong", false);
        assert!(matches!(s, Err(AuthError::WrongPassword)));
        assert!(matches!(c, Err(AuthError::Dropped)));
        assert_eq!(AuthError::WrongPassword.to_string(), "비밀번호가 맞지 않아요");
        assert_eq!(AuthError::Dropped.to_string(), "인증 중에 연결이 끊겼어요(비밀번호가 다를 수 있어요)");
    }

    #[test]
    fn both_enhanced_connects() {
        let (c, s, _) = handshake("password1", true, "password1", true);
        c.unwrap().send(&[5]).unwrap();
        assert_eq!(s.unwrap().receive().unwrap(), [5]);
    }

    #[test]
    fn mode_mismatch_both_sides_say_mismatch() {
        for (ec, es) in [(true, false), (false, true)] {
            let (c, s, _) = handshake("password1", ec, "password1", es);
            assert!(matches!(s, Err(AuthError::ModeMismatch { peer_enhanced }) if peer_enhanced == ec), "server {ec} {es}");
            assert!(matches!(c, Err(AuthError::ModeMismatch { peer_enhanced }) if peer_enhanced == es), "client {ec} {es}");
        }
        assert_eq!(AuthError::ModeMismatch { peer_enhanced: true }.to_string(), "상대 PC만 향상된 보안 모드를 켰어요");
        assert_eq!(AuthError::ModeMismatch { peer_enhanced: false }.to_string(), "이 PC만 향상된 보안 모드를 켰어요");
    }

    #[test]
    fn wrong_password_with_mismatched_mode_is_a_password_error() {
        let (c, s, _) = handshake("password1", true, "password2", false);
        assert!(matches!(s, Err(AuthError::WrongPassword)));
        assert!(c.is_err());
    }

    #[test]
    fn tampered_frame_is_refused() {
        let (_, s, mut raw) = pair();
        let mut frame = vec![0u8; 4 + 12 + 5 + 16];
        let len = (frame.len() - 4) as i32;
        frame[..4].copy_from_slice(&len.to_le_bytes());
        frame[8..16].copy_from_slice(&99u64.to_le_bytes());
        raw.write_all(&frame).unwrap();
        invalid_data(s.receive());
    }

    #[test]
    fn oversized_frame_is_refused() {
        let (_, s, mut raw) = pair();
        raw.write_all(&(2 * 1024 * 1024i32).to_le_bytes()).unwrap();
        assert!(invalid_data(s.receive()).contains("Bad frame length"));
    }

    #[test]
    fn replayed_counter_is_refused() {
        let (c, s, mut raw) = pair();
        let frame = c.seal(&[7]);
        raw.write_all(&frame).unwrap();
        assert_eq!(s.receive().unwrap(), [7]);
        raw.write_all(&frame).unwrap();
        assert!(invalid_data(s.receive()).contains("Replayed"));
    }

    #[test]
    fn frame_from_the_wrong_direction_is_refused() {
        let (_, s, mut raw) = pair();
        raw.write_all(&s.seal(&[1])).unwrap(); // the server's own direction byte, sent back to it
        assert!(invalid_data(s.receive()).contains("direction"));
    }

    #[test]
    fn shutdown_wakes_a_blocked_receive() {
        let (_c, s, _) = pair();
        let s = std::sync::Arc::new(s);
        let (tx, rx) = std::sync::mpsc::channel();
        { let s = s.clone(); thread::spawn(move || tx.send(s.receive().is_err()).unwrap()); }
        thread::sleep(Duration::from_millis(100));
        s.shutdown();
        assert!(rx.recv_timeout(Duration::from_secs(5)).expect("receive still blocked after shutdown"));
        assert!(s.receive().is_err()); // and later reads fail at once
    }
}
