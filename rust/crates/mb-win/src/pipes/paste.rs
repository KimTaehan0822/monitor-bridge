//! Hands a right-clicked folder from the short-lived `--paste` process to the running instance through a file in
//! the settings folder (C# `PasteChannel`). A file works across elevation (the stream PC runs as admin, Explorer's
//! launch does not); a pipe or window message from a lower-integrity process would be blocked.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const FILE_NAME: &str = "paste-request.txt";

/// Watches for requests. Dropping it stops the watching.
pub struct PasteChannel {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PasteChannel {
    /// `%AppData%\MonitorBridge`, where config.json lives too.
    pub fn default_dir() -> PathBuf {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("MonitorBridge")
    }

    pub fn start(dir: &Path, on_folder: impl Fn(PathBuf) + Send + 'static) -> std::io::Result<PasteChannel> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(FILE_NAME);
        let _ = std::fs::remove_file(&path); // a request left from before this run is stale
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        // shortcut: polls every 50 ms instead of a directory watch; a stat per tick is cheap, switch if it ever shows in a profile.
        let thread = std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                if let Some(folder) = take(&path) {
                    on_folder(folder);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Ok(PasteChannel { stop, thread: Some(thread) })
    }
}

impl Drop for PasteChannel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Reads and deletes the request; deleting tells the `--paste` process it was picked up.
fn take(path: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(path).ok()?;
    std::fs::remove_file(path).ok()?; // not complete yet / already taken
    let text = String::from_utf8_lossy(&bytes);
    let folder = text.trim_start_matches('\u{feff}').trim();
    (!folder.is_empty()).then(|| PathBuf::from(folder))
}

/// True once the running instance has taken the request.
pub fn send(dir: &Path, folder: &str, timeout: Duration) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let path = dir.join(FILE_NAME);
    let tmp = dir.join(format!("{FILE_NAME}.{}.tmp", std::process::id()));
    // A rename makes the file appear whole, never half-written.
    if std::fs::write(&tmp, folder.as_bytes()).is_err() || std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if !path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(&path);
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mb-paste-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn round_trip() {
        let dir = temp_dir("rt");
        let (tx, rx) = mpsc::channel();
        let ch = PasteChannel::start(&dir, move |f| {
            let _ = tx.send(f);
        })
        .unwrap();
        assert!(send(&dir, r"C:\x", Duration::from_secs(3)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), PathBuf::from(r"C:\x"));
        drop(ch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn korean_folder_round_trips() {
        let dir = temp_dir("ko");
        let (tx, rx) = mpsc::channel();
        let _ch = PasteChannel::start(&dir, move |f| {
            let _ = tx.send(f);
        })
        .unwrap();
        assert!(send(&dir, r"C:\Users\김태한\문서", Duration::from_secs(3)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), PathBuf::from(r"C:\Users\김태한\문서"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nobody_listening_returns_false() {
        let dir = temp_dir("none");
        assert!(!send(&dir, r"C:\x", Duration::from_millis(300)));
        assert!(!dir.join(FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_request_is_dropped_at_start() {
        let dir = temp_dir("stale");
        std::fs::write(dir.join(FILE_NAME), r"C:\old").unwrap();
        let _ch = PasteChannel::start(&dir, |_| panic!("stale request delivered")).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!dir.join(FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
