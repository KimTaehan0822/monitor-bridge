//! "Run at logon with highest privileges" via Task Scheduler (C# `AutoStart`). The task is made from XML because
//! the schtasks defaults would kill the app after 72 hours and skip it on battery power.

use std::path::PathBuf;

pub const TASK_NAME: &str = "MonitorBridge";

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// The task definition: starts `exe` when `user` logs on, elevated, never stopped, also on battery.
pub fn task_xml(user: &str, exe: &str) -> String {
    let (user, exe) = (escape(user), escape(exe));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>\n\
  <Principals><Principal id=\"Author\"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>\n\
  <Settings>\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n\
    <Priority>4</Priority>\n\
  </Settings>\n\
  <Actions Context=\"Author\"><Exec><Command>{exe}</Command></Exec></Actions>\n\
</Task>"
    )
}

/// The exe a task XML runs; None when it is not task XML.
pub fn command_from_xml(xml: &str) -> Option<String> {
    let start = xml.find("<Command>")? + "<Command>".len();
    let end = start + xml[start..].find("</Command>")?;
    Some(unescape(xml[start..end].trim()))
}

/// Is the task's command this exe (quotes and letter case ignored)?
pub fn same_path(command: Option<&str>, exe: &str) -> bool {
    command.is_some_and(|c| c.trim().trim_matches('"').to_lowercase() == exe.to_lowercase())
}

pub fn is_enabled() -> bool {
    run_schtasks(&["/Query", "/TN", TASK_NAME]) == 0
}

/// The exe the task runs. A new version unzipped into a new folder leaves the task on the old exe,
/// so Windows would start the old version at logon.
pub fn task_exe_path() -> Option<PathBuf> {
    com::task_xml().and_then(|x| command_from_xml(&x)).map(|c| PathBuf::from(c.trim_matches('"')))
}

pub fn points_here() -> bool {
    let me = std::env::current_exe().ok();
    match (task_exe_path(), me) {
        (Some(t), Some(m)) => same_path(Some(&t.to_string_lossy()), &m.to_string_lossy()),
        _ => false,
    }
}

/// Applies the setting, asking for elevation (UAC) when needed. False if it could not be applied.
pub fn set(enabled: bool) -> bool {
    if enabled == is_enabled() && (!enabled || points_here()) {
        return true;
    }
    if !crate::admin::is_elevated() {
        return crate::admin::run_elevated(&format!("--autostart {}", if enabled { "on" } else { "off" }), true) == Some(0);
    }
    apply_elevated(enabled)
}

/// Runs inside the elevated process.
pub fn apply_elevated(enabled: bool) -> bool {
    if !enabled {
        return run_schtasks(&["/Delete", "/TN", TASK_NAME, "/F"]) == 0;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let Some(user) = current_user_name() else { return false };
    let file = std::env::temp_dir().join("MonitorBridge-task.xml");
    // UTF-16 with a byte order mark, as the XML header says.
    let bytes: Vec<u8> = std::iter::once(0xFEFFu16).chain(task_xml(&user, &exe.to_string_lossy()).encode_utf16()).flat_map(|c| c.to_le_bytes()).collect();
    if let Err(e) = std::fs::write(&file, bytes) {
        mb_core::log::error(&format!("autostart task file: {e}"));
        return false;
    }
    let ok = run_schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &file.to_string_lossy(), "/F"]) == 0;
    let _ = std::fs::remove_file(&file);
    ok
}

/// `DOMAIN\user`, as the C# `WindowsIdentity.GetCurrent().Name`.
fn current_user_name() -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `len` is the buffer length in characters.
    (unsafe { GetUserNameExW(NameSamCompatible, Some(PWSTR(buf.as_mut_ptr())), &mut len) } != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn run_schtasks(args: &[&str]) -> i32 {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    match std::process::Command::new("schtasks").args(args).creation_flags(CREATE_NO_WINDOW).output() {
        Ok(o) => {
            let code = o.status.code().unwrap_or(-1);
            if code != 0 {
                mb_core::log::info(&format!("schtasks {} -> {code}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim()));
            }
            code
        }
        Err(e) => {
            mb_core::log::error(&format!("schtasks: {e}"));
            -1
        }
    }
}

/// Read through the Task Scheduler API: schtasks output would garble non-ASCII paths (Korean user names).
mod com {
    use windows::core::BSTR;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
    use windows::Win32::System::Variant::VARIANT;

    pub fn task_xml() -> Option<String> {
        // SAFETY: COM calls on interfaces we create; uninitialised again only if this call initialised.
        unsafe {
            let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok(); // already initialised another way on this thread: still fine
            let xml = (|| -> windows::core::Result<String> {
                let svc: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
                let none = VARIANT::default();
                svc.Connect(&none, &none, &none, &none)?;
                let task = svc.GetFolder(&BSTR::from("\\"))?.GetTask(&BSTR::from(super::TASK_NAME))?;
                Ok(String::from_utf16_lossy(&task.Xml()?))
            })();
            if init {
                CoUninitialize();
            }
            match xml {
                Ok(x) => Some(x),
                Err(e) => {
                    mb_core::log::info(&format!("autostart task not readable: {e}"));
                    None
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n  <Actions Context=\"Author\"><Exec><Command>C:\\Users\\a\\Downloads\\Monitor-Bridge-v0.5.1\\MonitorBridge.exe</Command></Exec></Actions>\n</Task>";

    #[test]
    fn reads_the_exe_the_task_runs() {
        assert_eq!(command_from_xml(XML).as_deref(), Some(r"C:\Users\a\Downloads\Monitor-Bridge-v0.5.1\MonitorBridge.exe"));
    }

    #[test]
    fn unreadable_task_gives_none() {
        assert_eq!(command_from_xml("not xml"), None);
        assert_eq!(command_from_xml("<Command>no end"), None);
    }

    #[test]
    fn same_path_cases() {
        for (command, exe, same) in [
            (Some(r"C:\a\MonitorBridge.exe"), r"C:\a\MonitorBridge.exe", true),
            (Some(r#""C:\A\monitorbridge.EXE""#), r"C:\a\MonitorBridge.exe", true), // quoted, other case
            (Some(r"C:\Users\a\Downloads\Monitor-Bridge-v0.5.1\MonitorBridge.exe"), r"C:\Users\a\Downloads\Monitor-Bridge-v0.6.0\MonitorBridge.exe", false),
            (None, r"C:\a\MonitorBridge.exe", false),
        ] {
            assert_eq!(same_path(command, exe), same, "{command:?}");
        }
    }

    #[test]
    fn autostart_xml_with_korean_path() {
        let exe = r"C:\Users\김태한\Downloads\Monitor-Bridge\MonitorBridge.exe";
        let xml = task_xml(r"PC\김태한", exe);
        assert!(xml.contains(&format!("<Command>{exe}</Command>")));
        assert!(xml.contains("<UserId>PC\\김태한</UserId>"));
        assert_eq!(command_from_xml(&xml).as_deref(), Some(exe));
    }

    #[test]
    fn xml_has_the_settings_that_keep_it_running() {
        let xml = task_xml(r"PC\a", r"C:\x.exe");
        for part in [
            "<RunLevel>HighestAvailable</RunLevel>",
            "<LogonType>InteractiveToken</LogonType>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<Priority>4</Priority>",
            "<LogonTrigger><Enabled>true</Enabled><UserId>PC\\a</UserId></LogonTrigger>",
        ] {
            assert!(xml.contains(part), "{part}");
        }
    }

    #[test]
    fn special_characters_are_escaped_and_come_back() {
        let exe = r"C:\R&D <x>\MonitorBridge.exe";
        let xml = task_xml("PC\\a", exe);
        assert!(xml.contains("R&amp;D &lt;x&gt;"));
        assert_eq!(command_from_xml(&xml).as_deref(), Some(exe));
    }

    /// Opt-in: reads (never changes) the real task through the Task Scheduler API.
    #[test]
    #[ignore]
    fn reads_the_real_task_without_changing_it() {
        println!("is_enabled={} exe={:?}", is_enabled(), task_exe_path());
    }
}
