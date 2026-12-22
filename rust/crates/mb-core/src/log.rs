//! Appends to %AppData%\MonitorBridge\log.txt (reset when over 1,000,000 bytes). Same format as C# Shared/Log.cs.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

const MAX_BYTES: u64 = 1_000_000;

static PATH: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn set_path(path: PathBuf) {
    *PATH.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

pub fn info(msg: &str) {
    write("INFO", msg);
}

pub fn error(msg: &str) {
    write("ERROR", msg);
}

fn default_path() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_default();
    base.join("MonitorBridge").join("log.txt")
}

fn write(level: &str, msg: &str) {
    // The lock is held for the whole write so lines from different threads never mix.
    let mut guard = PATH.lock().unwrap_or_else(|e| e.into_inner());
    // Unit tests must never write the real log: only the log test's own thread writes (to a temp file).
    #[cfg(test)]
    if !tests::ENABLED.with(|e| e.get()) {
        return;
    }
    let path = guard.get_or_insert_with(default_path).clone();
    let line = format!(
        "{} {} {}\r\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
        level,
        msg
    );
    // Logging must never break input handling.
    let _ = (|| -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        if fs::metadata(&path).map(|m| m.len() > MAX_BYTES).unwrap_or(false) {
            fs::remove_file(&path)?;
        }
        OpenOptions::new().create(true).append(true).open(&path)?.write_all(line.as_bytes())
    })();
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local!(pub(super) static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

    #[test]
    fn writes_line_with_level() {
        ENABLED.with(|e| e.set(true));
        let p = std::env::temp_dir().join(format!("mb-log-test-{}.txt", std::process::id()));
        let _ = fs::remove_file(&p);
        set_path(p.clone());
        info("a");
        error("b");
        let text = fs::read_to_string(&p).unwrap();
        let _ = fs::remove_file(&p);
        let lines: Vec<&str> = text.split("\r\n").filter(|l| !l.is_empty()).collect();
        assert_eq!(lines.len(), 2);
        for (l, tail) in lines.iter().zip([" INFO a", " ERROR b"]) {
            // "yyyy-MM-dd HH:mm:ss.fff" = 23 chars
            let (ts, rest) = l.split_at(23);
            assert_eq!(rest, tail);
            let b = ts.as_bytes();
            assert!(b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':' && b[16] == b':' && b[19] == b'.', "{ts}");
            assert!(ts.chars().enumerate().all(|(i, c)| [4, 7, 10, 13, 16, 19].contains(&i) || c.is_ascii_digit()), "{ts}");
        }
    }
}
