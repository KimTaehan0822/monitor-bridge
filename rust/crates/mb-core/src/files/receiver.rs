//! Writes an incoming file bundle under `temp_root\<id>`. Entries arrive first; file contents then follow as one
//! byte stream in entry order. Paths from the peer are untrusted and must stay inside the folder (C# `FileReceiver`).

use super::guid_n;
use crate::protocol::messages::Guid16;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Hidden folder inside the save folder that holds files while they arrive.
pub const STAGING_FOLDER_NAME: &str = ".MonitorBridge-받는중";
/// Marker that keeps a staging folder from being cleaned up: it holds files the person still needs.
pub const KEEP_MARKER: &str = ".keep";
const MOVE_ATTEMPTS: u32 = 5;
pub const MOVE_RETRY_DELAY_MS: u64 = 300;

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub struct FileReceiver {
    root: PathBuf,
    files: VecDeque<(PathBuf, u64)>,
    tops: Vec<PathBuf>,
    current: Option<File>,
    remaining: u64,
}

impl FileReceiver {
    pub fn new(temp_root: &Path, id: &Guid16) -> io::Result<Self> {
        let root = temp_root.join(guid_n(id));
        fs::create_dir_all(&root)?;
        Ok(Self { root, files: VecDeque::new(), tops: Vec::new(), current: None, remaining: 0 })
    }

    /// This transfer's staging folder.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn add(&mut self, relative_path: &str, is_directory: bool, length: i64) -> io::Result<()> {
        let unsafe_path = || invalid(format!("Unsafe path: {relative_path}"));
        let rel = relative_path;
        if rel.trim().is_empty()
            || rel.contains(':')
            || rel.starts_with(['\\', '/'])
            || rel.chars().any(|c| (c as u32) < 0x20 || matches!(c, '"' | '<' | '>' | '|'))
            || rel.split(['\\', '/']).any(|seg| seg.is_empty() || seg == "." || seg == ".." || is_reserved_name(seg))
        {
            return Err(unsafe_path());
        }
        if length < 0 {
            return Err(invalid("Negative length"));
        }
        let mut full = self.root.clone();
        let mut first = true;
        for seg in rel.split(['\\', '/']) {
            full.push(seg);
            if first {
                let top = full.clone();
                if !self.tops.iter().any(|t| t.to_string_lossy().to_lowercase() == top.to_string_lossy().to_lowercase()) {
                    self.tops.push(top);
                }
                first = false;
            }
        }
        if is_directory {
            return fs::create_dir_all(&full);
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        if length == 0 {
            fs::write(&full, [])?;
        } else {
            self.files.push_back((full, length as u64));
        }
        Ok(())
    }

    pub fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        let mut offset = 0;
        while offset < chunk.len() {
            if self.current.is_none() {
                let (path, len) = self.files.pop_front().ok_or_else(|| invalid("More data than announced"))?;
                self.current = Some(create_exclusive(&path)?);
                self.remaining = len;
            }
            let n = self.remaining.min((chunk.len() - offset) as u64) as usize;
            self.current.as_mut().expect("opened above").write_all(&chunk[offset..offset + n])?;
            offset += n;
            self.remaining -= n as u64;
            if self.remaining == 0 {
                self.current = None;
            }
        }
        Ok(())
    }

    /// Returns the top-level copied items, ready for a file-drop clipboard entry.
    pub fn complete(&mut self) -> io::Result<Vec<PathBuf>> {
        if self.current.is_some() || !self.files.is_empty() {
            self.cancel();
            return Err(invalid("Transfer ended early"));
        }
        Ok(self.tops.clone())
    }

    pub fn cancel(&mut self) {
        self.current = None;
        self.files.clear();
        let _ = fs::remove_dir_all(&self.root);
    }

    /// Protects this folder from `cleanup_except` (used when moving the files out failed).
    pub fn keep_for_user(&self) -> io::Result<()> {
        fs::write(
            self.root.join(KEEP_MARKER),
            "Monitor Bridge가 옮기지 못한 받은 파일이에요. 필요한 파일을 꺼낸 뒤 이 폴더를 지워 주세요.",
        )
    }

    /// A path in `folder` for `name` that is not taken: "a.mkv", then "a (2).mkv"...
    pub fn unique_name(folder: &Path, name: &str) -> PathBuf {
        let path = folder.join(name);
        if !path.exists() {
            return path;
        }
        // Same split as .NET: the extension starts at the last dot (none if the dot ends the name).
        let (stem, ext) = match name.rfind('.') {
            Some(i) if i + 1 < name.len() => (&name[..i], &name[i..]),
            _ => (name, ""),
        };
        (2..)
            .map(|i| folder.join(format!("{stem} ({i}){ext}")))
            .find(|p| !p.exists())
            .expect("endless range")
    }

    /// Moves finished items into the save folder without overwriting or merging anything there.
    /// An item that stays locked (antivirus, indexer) is left where it is and returned in the second list:
    /// received data is never thrown away because a move failed.
    pub fn move_into(tops: &[PathBuf], dest: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        Self::move_into_with_delay(tops, dest, MOVE_RETRY_DELAY_MS)
    }

    pub fn move_into_with_delay(tops: &[PathBuf], dest: &Path, retry_delay_ms: u64) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut moved, mut left) = (Vec::new(), Vec::new());
        for src in tops {
            let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            for attempt in 1.. {
                let target = Self::unique_name(dest, &name);
                match move_no_replace(src, &target) {
                    Ok(()) => {
                        moved.push(target);
                        break;
                    }
                    Err(_) => {
                        // A name taken just now, or a scanner briefly holding the file: wait and try again.
                        if attempt >= MOVE_ATTEMPTS {
                            left.push(src.clone());
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(retry_delay_ms));
                    }
                }
            }
        }
        (moved, left)
    }

    /// Deletes every folder in `temp_root` except `keep` and those holding a `.keep` marker.
    pub fn cleanup_except(temp_root: &Path, keep: Option<&Guid16>) {
        let Ok(rd) = fs::read_dir(temp_root) else { return };
        let keep_name = keep.map(guid_n);
        for e in rd.flatten() {
            let p = e.path();
            if !p.is_dir() || keep_name.as_deref() == p.file_name().and_then(|n| n.to_str()) || p.join(KEEP_MARKER).exists() {
                continue;
            }
            let _ = fs::remove_dir_all(&p);
        }
    }
}

/// Windows device names (`CON`, `NUL.txt`, `com1`...): opening them would write to a device, not a file.
fn is_reserved_name(seg: &str) -> bool {
    let base = seg.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|p| {
            base.strip_prefix(p).is_some_and(|d| matches!(d.chars().collect::<Vec<_>>()[..], [c] if c.is_ascii_digit() || matches!(c, '\u{b9}' | '\u{b2}' | '\u{b3}')))
        })
}

/// Rename that fails if `to` exists (Rust's `fs::rename` replaces it on Windows; C# `File.Move` throws).
fn move_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
        unsafe { MoveFileExW(&HSTRING::from(from.as_os_str()), &HSTRING::from(to.as_os_str()), MOVE_FILE_FLAGS(0)) }
            .map_err(|e| io::Error::from_raw_os_error((e.code().0 & 0xFFFF) as i32))
    }
    #[cfg(not(windows))]
    {
        if to.exists() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)
    }
}

/// Like C# `FileMode.Create` + `FileShare.None`.
fn create_exclusive(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 0);
    o.open(path)
}

#[cfg(test)]
mod tests {
    use super::super::bundle::FileBundle;
    use super::super::temp_dir;
    use super::*;

    fn make(base: &Path, rel: &str, content: &str) -> PathBuf {
        let p = base.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }

    fn id() -> Guid16 {
        let mut b = [0u8; 16];
        getrandom::getrandom(&mut b).unwrap();
        b
    }

    #[test]
    fn writes_files_and_returns_top_level() {
        let (src, dst) = (temp_dir("rx-src"), temp_dir("rx-dst"));
        let f1 = make(&src, "x.txt", "12345");
        make(&src, "d/y.txt", "abc");
        make(&src, "d/z.txt", "");
        let (entries, _) = FileBundle::plan(&[f1, src.join("d")]);
        let id = id();
        let mut r = FileReceiver::new(&dst, &id).unwrap();
        for e in &entries {
            r.add(&e.relative_path, e.is_directory, e.length).unwrap();
        }
        for e in entries.iter().filter(|e| !e.is_directory) {
            // Split across chunk boundaries to exercise file switching.
            for piece in fs::read(&e.full_path).unwrap().chunks(2) {
                r.write(piece).unwrap();
            }
        }
        let mut top = r.complete().unwrap();
        top.sort();
        let root = dst.join(guid_n(&id));
        assert_eq!(top, vec![root.join("d"), root.join("x.txt")]);
        assert_eq!(fs::read_to_string(root.join("x.txt")).unwrap(), "12345");
        assert_eq!(fs::read_to_string(root.join("d/y.txt")).unwrap(), "abc");
        assert_eq!(fs::read_to_string(root.join("d/z.txt")).unwrap(), "");
    }

    #[test]
    fn rejects_traversal() {
        let dst = temp_dir("rx-dst");
        for rel in ["..\\evil.txt", "a\\..\\..\\evil.txt", "C:\\evil.txt", "\\\\server\\share\\x", "\\rooted.txt", "a:b.txt", "", "CON", "a\\NUL.txt", "com1", "LPT9.log", "aux .txt", "x\\COM\u{b9}", "lpt\u{b2}.txt"] {
            let mut r = FileReceiver::new(&dst, &id()).unwrap();
            assert_eq!(r.add(rel, false, 1).unwrap_err().kind(), io::ErrorKind::InvalidData, "{rel:?}");
        }
    }

    #[test]
    fn move_no_replace_never_overwrites() {
        let (dest, src) = dirs();
        let existing = make(&dest, "a.mkv", "user's file");
        let from = make(&src, "a.mkv", "new");
        assert!(move_no_replace(&from, &existing).is_err());
        assert_eq!(fs::read_to_string(&existing).unwrap(), "user's file");
        assert!(from.exists());
        let free = dest.join("b.mkv");
        move_no_replace(&from, &free).unwrap();
        assert_eq!(fs::read_to_string(&free).unwrap(), "new");
    }

    #[test]
    fn too_many_bytes_errors() {
        let mut r = FileReceiver::new(&temp_dir("rx-dst"), &id()).unwrap();
        r.add("a.txt", false, 2).unwrap();
        assert!(r.write(&[0; 3]).is_err());
    }

    #[test]
    fn missing_bytes_complete_errors() {
        let mut r = FileReceiver::new(&temp_dir("rx-dst"), &id()).unwrap();
        r.add("a.txt", false, 5).unwrap();
        r.write(&[0; 2]).unwrap();
        assert!(r.complete().is_err());
    }

    #[test]
    fn cancel_deletes_folder() {
        let mut r = FileReceiver::new(&temp_dir("rx-dst"), &id()).unwrap();
        r.add("a.txt", false, 5).unwrap();
        r.write(&[0; 2]).unwrap();
        r.cancel();
        assert!(!r.root().exists());
    }

    #[test]
    fn cleanup_except_keeps_only_given() {
        let dst = temp_dir("rx-dst");
        let keep = id();
        fs::create_dir(dst.join(guid_n(&keep))).unwrap();
        fs::create_dir(dst.join(guid_n(&id()))).unwrap();
        FileReceiver::cleanup_except(&dst, Some(&keep));
        let left: Vec<_> = fs::read_dir(&dst).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(left, vec![dst.join(guid_n(&keep))]);
        FileReceiver::cleanup_except(&dst, None);
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 0);
    }

    // ---- move / unique name (FileReceiverMoveTests) ----

    fn dirs() -> (PathBuf, PathBuf) {
        let base = temp_dir("mv");
        fs::create_dir_all(base.join("dest")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        (base.join("dest"), base.join("src"))
    }

    #[test]
    fn unique_name_free() {
        let (dest, _) = dirs();
        assert_eq!(FileReceiver::unique_name(&dest, "a.mkv"), dest.join("a.mkv"));
    }

    #[test]
    fn unique_name_skips_taken() {
        let (dest, _) = dirs();
        make(&dest, "a.mkv", "x");
        make(&dest, "a (2).mkv", "x");
        assert_eq!(FileReceiver::unique_name(&dest, "a.mkv"), dest.join("a (3).mkv"));
    }

    #[test]
    fn unique_name_no_extension_and_dotfile() {
        let (dest, _) = dirs();
        make(&dest, "README", "x");
        make(&dest, ".gitignore", "x");
        assert_eq!(FileReceiver::unique_name(&dest, "README"), dest.join("README (2)"));
        assert_eq!(FileReceiver::unique_name(&dest, ".gitignore"), dest.join(" (2).gitignore")); // as .NET splits it
    }

    #[test]
    fn move_into_file_collision() {
        let (dest, src) = dirs();
        make(&dest, "a.mkv", "old");
        let (got, left) = FileReceiver::move_into(&[make(&src, "a.mkv", "new")], &dest);
        assert!(left.is_empty());
        assert_eq!(got, vec![dest.join("a (2).mkv")]);
        assert_eq!(fs::read_to_string(&got[0]).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("a.mkv")).unwrap(), "old");
    }

    #[test]
    fn move_into_folder_collision() {
        let (dest, src) = dirs();
        make(&dest, "dir/x.txt", "old");
        make(&src, "dir/y.txt", "new");
        let (got, _) = FileReceiver::move_into(&[src.join("dir")], &dest);
        assert_eq!(got, vec![dest.join("dir (2)")]);
        assert!(dest.join("dir (2)/y.txt").exists());
        assert!(!dest.join("dir/y.txt").exists()); // never merged into the existing folder
    }

    #[test]
    fn cancel_leaves_destination_empty() {
        let (dest, _) = dirs();
        let staging = dest.join(STAGING_FOLDER_NAME);
        let mut rx = FileReceiver::new(&staging, &[0; 16]).unwrap();
        rx.add("big.bin", false, 100).unwrap();
        rx.write(&[0; 40]).unwrap();
        rx.cancel();
        let others = fs::read_dir(&dest).unwrap().filter(|e| e.as_ref().unwrap().file_name() != STAGING_FOLDER_NAME).count();
        assert_eq!(others, 0);
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn move_into_locked_item_stays_where_it_is() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dest, src) = dirs();
        let f = make(&src, "locked.mkv", "data");
        let (moved, left) = {
            let _hold = OpenOptions::new().read(true).share_mode(0).open(&f).unwrap(); // antivirus or indexer holding it
            FileReceiver::move_into_with_delay(&[f.clone()], &dest, 1)
        };
        assert!(moved.is_empty());
        assert_eq!(left, vec![f.clone()]);
        assert!(f.exists()); // the received data is never thrown away
    }

    #[test]
    fn cleanup_except_skips_kept_folders() {
        let (dest, _) = dirs();
        let staging = dest.join(STAGING_FOLDER_NAME);
        let mut kept = FileReceiver::new(&staging, &id()).unwrap();
        kept.add("a.txt", false, 0).unwrap();
        kept.keep_for_user().unwrap();
        let mut junk = FileReceiver::new(&staging, &id()).unwrap();
        junk.add("b.txt", false, 0).unwrap();
        FileReceiver::cleanup_except(&staging, None);
        assert!(kept.root().join("a.txt").exists());
        assert!(!junk.root().exists());
    }
}
