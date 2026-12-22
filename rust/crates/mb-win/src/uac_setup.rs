//! Installs the UAC prompt helper as the demand-start service MonitorBridgeUac, under Program Files (only admins
//! can change files there). Turning it off leaves nothing behind but folders that hold other files
//! (C# `UacHelperSetup`).

use mb_core::log;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const SERVICE_NAME: &str = "MonitorBridgeUac";
const FILE_NAME: &str = "MonitorBridge.UacHelper.exe";
const ERR_ALREADY_RUNNING: i32 = 1056;
const ERR_NO_SERVICE: i32 = 1060;
const LOCK_WAIT: Duration = Duration::from_secs(10);
const LOCK_RETRY: Duration = Duration::from_millis(200);

/// Runs sc.exe with these arguments and returns its exit code.
pub type ScFn = Box<dyn Fn(&[&str]) -> i32 + Send + Sync>;

/// This process's Windows session (where the helper must watch for prompts).
pub fn current_session() -> u32 {
    let mut id = 0u32;
    // SAFETY: writes one u32; on failure the console session 0 is wrong but harmless (the helper then waits).
    let _ = unsafe { windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut id) };
    id
}

pub struct UacHelperSetup {
    dir: PathBuf,
    embedded: Vec<u8>,
    sc: ScFn,
}

impl UacHelperSetup {
    pub fn new(dir: PathBuf, embedded: Vec<u8>, sc: ScFn) -> Self {
        Self { dir, embedded, sc }
    }

    /// `helper` is the UAC helper exe packed inside this exe.
    pub fn for_this_pc(helper: Vec<u8>) -> Self {
        let pf = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into()));
        Self::new(pf.join("Monitor Bridge"), helper, Box::new(run_sc))
    }

    fn exe(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    pub fn is_installed(&self) -> bool {
        (self.sc)(&["query", SERVICE_NAME]) == 0
    }

    /// Applies the setting, asking for elevation (UAC) when needed. False if it could not be applied.
    pub fn set(&self, on: bool) -> bool {
        if on == self.is_installed() {
            return true;
        }
        if !crate::admin::is_elevated() {
            return crate::admin::run_elevated(&format!("--uac-helper {}", if on { "on" } else { "off" }), true) == Some(0);
        }
        self.apply_elevated(on)
    }

    /// Runs elevated: writes the helper and registers the service, or removes both.
    pub fn apply_elevated(&self, on: bool) -> bool {
        if !on {
            (self.sc)(&["stop", SERVICE_NAME]);
            let deleted = (self.sc)(&["delete", SERVICE_NAME]);
            let gone = self.try_remove_file();
            log::info(&format!("UAC helper off: delete {deleted}, file removed {gone}"));
            return (deleted == 0 || deleted == ERR_NO_SERVICE) && gone;
        }
        if self.is_installed() {
            return self.update_file();
        }
        if let Err(e) = std::fs::create_dir_all(&self.dir) {
            log::error(&format!("UAC helper folder: {e}"));
            return false;
        }
        if !self.write_file() {
            self.try_remove_file();
            return false;
        }
        let bin = format!("\"{}\" --service", self.exe().display());
        let created = (self.sc)(&["create", SERVICE_NAME, "binPath=", &bin, "start=", "demand", "obj=", "LocalSystem"]);
        log::info(&format!("UAC helper on: create {created}"));
        if created == 0 {
            return true;
        }
        self.try_remove_file();
        false
    }

    /// At start-up: replace an old helper (a newer Monitor Bridge) and start the service in this session.
    pub fn update_and_start(&self, session_id: u32) -> bool {
        if !self.update_file() {
            return false;
        }
        let started = (self.sc)(&["start", SERVICE_NAME, &session_id.to_string()]);
        if started != 0 && started != ERR_ALREADY_RUNNING {
            log::info(&format!("UAC helper start -> {started}"));
        }
        started == 0 || started == ERR_ALREADY_RUNNING
    }

    fn update_file(&self) -> bool {
        if self.is_current() {
            return true;
        }
        (self.sc)(&["stop", SERVICE_NAME]);
        self.write_file()
    }

    fn is_current(&self) -> bool {
        // A locked or unreadable file counts as not current: it is rewritten.
        std::fs::read(self.exe()).is_ok_and(|b| b == self.embedded)
    }

    /// A stopping helper keeps its exe locked for a moment: retry for a while.
    fn write_file(&self) -> bool {
        retry(|| std::fs::write(self.exe(), &self.embedded))
    }

    fn try_remove_file(&self) -> bool {
        let exe = self.exe();
        if !retry(|| if exe.exists() { std::fs::remove_file(&exe) } else { Ok(()) }) {
            return false;
        }
        let _ = std::fs::remove_dir(&self.dir); // only succeeds when empty
        true
    }
}

fn retry(act: impl Fn() -> std::io::Result<()>) -> bool {
    let start = Instant::now();
    loop {
        match act() {
            Ok(()) => return true,
            Err(e) => {
                if start.elapsed() > LOCK_WAIT {
                    log::info(&format!("UAC helper file: {e}"));
                    return false;
                }
                std::thread::sleep(LOCK_RETRY);
            }
        }
    }
}

fn run_sc(args: &[&str]) -> i32 {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new("sc.exe").args(args).creation_flags(CREATE_NO_WINDOW).output() {
        Ok(o) => o.status.code().unwrap_or(-1),
        Err(e) => {
            log::error(&format!("sc.exe: {e}"));
            -1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    const EMBEDDED: &[u8] = &[b'M', b'Z', 1, 2, 3];

    struct Fixture {
        root: PathBuf,
        dir: PathBuf,
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        codes: Arc<Mutex<HashMap<String, i32>>>,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            crate::testutil::quiet_log();
            let root = std::env::temp_dir().join(format!("MBUacSetup.{}.{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let codes = Arc::new(Mutex::new(HashMap::from([("query".to_string(), 1060)])));
            Fixture { dir: root.join("Monitor Bridge"), root, calls: Arc::default(), codes }
        }
        fn setup(&self) -> UacHelperSetup {
            let (calls, codes) = (self.calls.clone(), self.codes.clone());
            UacHelperSetup::new(
                self.dir.clone(),
                EMBEDDED.to_vec(),
                Box::new(move |args| {
                    calls.lock().unwrap().push(args.iter().map(|s| s.to_string()).collect());
                    codes.lock().unwrap().get(args[0]).copied().unwrap_or(0)
                }),
            )
        }
        fn exe(&self) -> PathBuf {
            self.dir.join(FILE_NAME)
        }
        fn verbs(&self) -> Vec<String> {
            self.calls.lock().unwrap().iter().map(|c| c[0].clone()).collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn on_writes_helper_and_creates_service() {
        let f = Fixture::new("on");
        assert!(f.setup().apply_elevated(true));
        assert_eq!(std::fs::read(f.exe()).unwrap(), EMBEDDED);
        let calls = f.calls.lock().unwrap();
        let create: Vec<_> = calls.iter().filter(|c| c[0] == "create").collect();
        assert_eq!(create.len(), 1);
        let want = ["create", "MonitorBridgeUac", "binPath=", &format!("\"{}\" --service", f.exe().display()), "start=", "demand", "obj=", "LocalSystem"];
        assert_eq!(create[0].iter().map(String::as_str).collect::<Vec<_>>(), want);
    }

    #[test]
    fn on_fails_when_create_fails() {
        let f = Fixture::new("fail");
        f.codes.lock().unwrap().insert("create".into(), 5);
        assert!(!f.setup().apply_elevated(true));
        assert!(!f.exe().exists());
        assert!(!f.dir.exists());
    }

    #[test]
    fn off_removes_only_our_file() {
        let f = Fixture::new("off");
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.exe(), EMBEDDED).unwrap();
        std::fs::write(f.dir.join("keep.txt"), "x").unwrap();
        assert!(f.setup().apply_elevated(false));
        assert!(!f.exe().exists());
        assert!(f.dir.join("keep.txt").exists());
        assert!(f.verbs().contains(&"delete".to_string()));
    }

    #[test]
    fn off_removes_empty_folder() {
        let f = Fixture::new("off2");
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.exe(), EMBEDDED).unwrap();
        assert!(f.setup().apply_elevated(false));
        assert!(!f.dir.exists());
    }

    #[test]
    fn update_replaces_different_helper() {
        let f = Fixture::new("upd");
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.exe(), [9u8, 9]).unwrap();
        assert!(f.setup().update_and_start(3));
        assert_eq!(std::fs::read(f.exe()).unwrap(), EMBEDDED);
        assert_eq!(f.verbs(), ["stop", "start"]);
    }

    #[test]
    fn same_helper_is_not_stopped() {
        let f = Fixture::new("same");
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.exe(), EMBEDDED).unwrap();
        f.codes.lock().unwrap().insert("start".into(), 1056); // already running
        assert!(f.setup().update_and_start(3));
        assert_eq!(*f.calls.lock().unwrap(), [vec!["start", "MonitorBridgeUac", "3"]]);
    }

    #[test]
    fn update_waits_for_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let f = Fixture::new("lock");
        std::fs::create_dir_all(&f.dir).unwrap();
        std::fs::write(f.exe(), [9u8, 9]).unwrap();
        let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(f.exe()).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1000));
            drop(locked);
        });
        assert!(f.setup().update_and_start(3));
        release.join().unwrap();
        assert_eq!(std::fs::read(f.exe()).unwrap(), EMBEDDED);
    }
}
