//! Puts the Stream Deck plugin packed inside this exe into the Stream Deck app's plugin folder, or removes it
//! (C# `StreamDeckInstaller`). The package is a .streamDeckPlugin zip handed in by the app.

use crate::zipmini;
use std::io::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const UUID: &str = "com.haeunga0822.monitor-bridge";

pub struct StreamDeckInstaller {
    root: PathBuf,
    package: Vec<u8>,
}

fn version_of(manifest: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(manifest);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    Some(v.get("Version")?.as_str()?.to_string())
}

/// `rel` must stay inside the plugin folder: no drive, no absolute path, no `..`.
fn is_safe(rel: &str) -> bool {
    !rel.contains(':') && !rel.starts_with(['/', '\\']) && !rel.split(['/', '\\']).any(|c| c == "..")
}

impl StreamDeckInstaller {
    pub fn new(plugins_root: PathBuf, package: Vec<u8>) -> Self {
        Self { root: plugins_root, package }
    }

    pub fn default_root() -> PathBuf {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Elgato").join("StreamDeck").join("Plugins")
    }

    fn folder(&self) -> PathBuf {
        self.root.join(format!("{UUID}.sdPlugin"))
    }

    /// The Stream Deck app keeps its data next to the plugin folder: no such folder, no app.
    pub fn stream_deck_present(&self) -> bool {
        self.root.parent().is_some_and(Path::is_dir)
    }

    pub fn installed_version(&self) -> Option<String> {
        version_of(&std::fs::read(self.folder().join("manifest.json")).ok()?)
    }

    pub fn packaged_version(&self) -> Result<String> {
        let want = format!("{UUID}.sdPlugin/manifest.json");
        let entries = zipmini::read_all(&self.package)?;
        let (_, data) = entries.iter().find(|(n, _)| *n == want).ok_or_else(|| Error::new(ErrorKind::InvalidData, "no manifest.json in the plugin package"))?;
        version_of(data).ok_or_else(|| Error::new(ErrorKind::InvalidData, "no Version in the plugin manifest"))
    }

    pub fn install(&self) -> Result<()> {
        let prefix = format!("{UUID}.sdPlugin/");
        let target = self.folder();
        // Check every path before touching the old copy, so a bad package leaves the installed plugin alone.
        let entries: Vec<_> = zipmini::read_all(&self.package)?.into_iter().filter(|(n, _)| n.starts_with(&prefix) && n.len() > prefix.len()).collect();
        if entries.iter().any(|(n, _)| !is_safe(&n[prefix.len()..])) {
            return Err(Error::new(ErrorKind::InvalidData, "the plugin package has a path outside its folder"));
        }
        self.uninstall()?;
        for (name, data) in &entries {
            let path = target.join(&name[prefix.len()..]);
            if name.ends_with('/') {
                std::fs::create_dir_all(&path)?;
                continue;
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, data)?;
        }
        mb_core::log::info(&format!("Stream Deck plugin {} installed", self.packaged_version()?));
        Ok(())
    }

    /// Removes our folder. The plugin's node process can hold files in it for a moment after the Stream Deck app
    /// closed, so a locked file is retried for up to 10 seconds.
    pub fn uninstall(&self) -> Result<()> {
        let folder = self.folder();
        for tries in 0.. {
            match std::fs::remove_dir_all(&folder) {
                Ok(()) => return Ok(()),
                Err(_) if !folder.exists() => return Ok(()),
                Err(e) if tries >= 40 => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        unreachable!()
    }

    /// Called while the setting is on: missing or from another version, install this one. True when it did.
    pub fn ensure_current(&self) -> Result<bool> {
        if self.installed_version().as_deref() == Some(self.packaged_version()?.as_str()) {
            return Ok(false);
        }
        self.install()?;
        Ok(true)
    }
}

/// Runs a change to the plugin folder with the Stream Deck app closed: while it runs, its plugin keeps the folder
/// in use. Starts it again afterwards, only if it was running. This process may run elevated; starting it through
/// explorer.exe gives it the user's normal rights.
pub fn with_stream_deck_closed<T>(change: impl FnOnce() -> T) -> T {
    let (was_running, exe) = win::close_stream_deck();
    let r = change();
    if was_running {
        let exe = exe.unwrap_or_else(|| PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default()).join("Elgato").join("StreamDeck").join("StreamDeck.exe"));
        if let Err(e) = std::process::Command::new("explorer.exe").arg(&exe).spawn() {
            mb_core::log::error(&format!("Stream Deck restart failed: {e}"));
        } else {
            mb_core::log::info("Stream Deck restarted");
        }
    }
    r
}

/// Installs the packed plugin (Stream Deck app closed meanwhile, started again after).
pub fn install(package: &[u8]) -> Result<()> {
    let i = StreamDeckInstaller::new(StreamDeckInstaller::default_root(), package.to_vec());
    with_stream_deck_closed(|| i.install())
}

pub fn uninstall() -> Result<()> {
    let i = StreamDeckInstaller::new(StreamDeckInstaller::default_root(), Vec::new());
    with_stream_deck_closed(|| i.uninstall())
}

pub fn is_installed() -> bool {
    StreamDeckInstaller::new(StreamDeckInstaller::default_root(), Vec::new()).installed_version().is_some()
}

mod win {
    use std::path::PathBuf;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    /// Ends every StreamDeck.exe. Returns whether one ran and where its exe was.
    pub fn close_stream_deck() -> (bool, Option<PathBuf>) {
        let mut ids = Vec::new();
        // SAFETY: plain ToolHelp enumeration; the snapshot handle is closed below.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return (false, None) };
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut ok = Process32FirstW(snap, &mut e).is_ok();
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("StreamDeck.exe") {
                    ids.push(e.th32ProcessID);
                }
                ok = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        let mut exe = None;
        for pid in &ids {
            // SAFETY: the handle is ours and closed after use; the buffer length is passed in `len`.
            unsafe {
                let h = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, *pid) {
                    Ok(h) => h,
                    Err(e) => {
                        mb_core::log::error(&format!("Stream Deck {pid}: cannot open: {e}"));
                        continue;
                    }
                };
                if exe.is_none() {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                        exe = Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])));
                    }
                }
                if let Err(e) = TerminateProcess(h, 1) {
                    mb_core::log::error(&format!("Stream Deck {pid}: cannot end: {e}"));
                }
                WaitForSingleObject(h, 5000);
                let _ = CloseHandle(h);
            }
        }
        (!ids.is_empty(), exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            crate::testutil::quiet_log();
            let p = std::env::temp_dir().join(format!("mb-sd-{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], ""));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Tmp(p)
        }
        fn plugins(&self) -> PathBuf {
            let p = self.0.join("StreamDeck").join("Plugins");
            std::fs::create_dir_all(&p).unwrap();
            p
        }
        fn ours(&self) -> PathBuf {
            self.plugins().join(format!("{UUID}.sdPlugin"))
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn package(version: &str, extra: &[&str]) -> Vec<u8> {
        let dir = format!("{UUID}.sdPlugin/");
        let manifest = format!("{{\"UUID\":\"{UUID}\",\"Version\":\"{version}\"}}");
        let mut entries: Vec<(String, Vec<u8>)> = vec![(format!("{dir}manifest.json"), manifest.into_bytes()), (format!("{dir}bin/plugin.js"), b"// plugin".to_vec())];
        entries.extend(extra.iter().map(|e| (e.to_string(), b"x".to_vec())));
        let refs: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        zipmini::build(&refs)
    }

    fn installer(t: &Tmp, version: &str, extra: &[&str]) -> StreamDeckInstaller {
        StreamDeckInstaller::new(t.plugins(), package(version, extra))
    }

    #[test]
    fn install_extracts_plugin_folder() {
        let t = Tmp::new();
        let i = installer(&t, "0.5.0.0", &[]);
        i.install().unwrap();
        assert!(t.ours().join("manifest.json").is_file());
        assert!(t.ours().join("bin").join("plugin.js").is_file());
        assert_eq!(i.installed_version().as_deref(), Some("0.5.0.0"));
        assert_eq!(i.packaged_version().unwrap(), i.installed_version().unwrap());
    }

    #[test]
    fn install_replaces_old_files() {
        let t = Tmp::new();
        let i = installer(&t, "0.5.0.0", &[]);
        std::fs::create_dir_all(t.ours()).unwrap();
        std::fs::write(t.ours().join("old.txt"), "old").unwrap();
        i.install().unwrap();
        assert!(!t.ours().join("old.txt").exists());
    }

    #[test]
    fn uninstall_removes_only_our_folder() {
        let t = Tmp::new();
        let i = installer(&t, "0.5.0.0", &[]);
        let other = t.plugins().join("com.other.sdPlugin");
        std::fs::create_dir_all(&other).unwrap();
        i.install().unwrap();
        i.uninstall().unwrap();
        assert!(!t.ours().exists());
        assert!(other.is_dir());
        i.uninstall().unwrap(); // nothing there: no error
    }

    #[test]
    fn ensure_current() {
        let t = Tmp::new();
        assert!(installer(&t, "0.5.0.0", &[]).ensure_current().unwrap()); // turned on but missing: install
        assert!(t.ours().is_dir());
        assert!(!installer(&t, "0.5.0.0", &[]).ensure_current().unwrap());
        let newer = installer(&t, "0.5.1.0", &[]);
        assert!(newer.ensure_current().unwrap());
        assert_eq!(newer.installed_version().as_deref(), Some("0.5.1.0"));
    }

    #[test]
    fn uninstall_waits_for_files_still_in_use() {
        // The plugin's node process can still hold its log file for a moment after the app is closed.
        use std::os::windows::fs::OpenOptionsExt;
        let t = Tmp::new();
        let i = installer(&t, "0.5.0.0", &[]);
        i.install().unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(t.ours().join("bin").join("plugin.js")).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            drop(held);
        });
        i.uninstall().unwrap();
        assert!(!t.ours().exists());
    }

    #[test]
    fn rejects_entries_outside_folder() {
        let t = Tmp::new();
        let i = installer(&t, "0.5.0.0", &[&format!("{UUID}.sdPlugin/../evil.txt")]);
        assert_eq!(i.install().unwrap_err().kind(), ErrorKind::InvalidData);
        assert!(!t.plugins().join("evil.txt").exists());
        assert!(!t.ours().exists());
    }

    #[test]
    fn stream_deck_present_follows_parent_folder() {
        let t = Tmp::new();
        let i = StreamDeckInstaller::new(t.0.join("StreamDeck").join("Plugins"), package("0.5.0.0", &[]));
        assert!(!i.stream_deck_present());
        std::fs::create_dir_all(t.0.join("StreamDeck")).unwrap();
        assert!(i.stream_deck_present());
    }

    #[test]
    fn embedded_plugin_matches_app_version() {
        // The file the app embeds (release.mjs copies it here).
        let bytes = include_bytes!("../../../../src/MonitorBridge/StreamDeck/monitor-bridge.streamDeckPlugin");
        let i = StreamDeckInstaller::new(PathBuf::from("unused"), bytes.to_vec());
        assert_eq!(i.packaged_version().unwrap(), format!("{}.0", env!("CARGO_PKG_VERSION")));
    }
}
