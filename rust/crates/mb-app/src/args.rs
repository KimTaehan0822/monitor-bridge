//! The command line (every branch of C# `Program.Main`), checked in the same order as C#.

use crate::render::RenderOpts;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// `--paste <folder>` from the right-click menu: hand the folder to the running instance and leave.
    Paste(PathBuf),
    /// `--selftest`: hardware checks unit tests cannot do.
    SelfTest,
    /// `--autostart on|off`: run elevated by `autostart::set`.
    AutoStart(bool),
    /// `--uac-helper on|off`: run elevated by `UacHelperSetup::set`.
    UacHelper(bool),
    /// `--render-settings <folder> [--same-limit --speed-guide --enhanced]` (`--receiver` is accepted; both roles are always drawn).
    RenderSettings(PathBuf, RenderOpts),
    RenderConfirm(PathBuf),
    RenderTransfer(PathBuf),
    RenderIcon(PathBuf),
    /// `--render-ripple <png file>`
    RenderRipple(PathBuf),
    RenderTrayMenu(PathBuf),
    /// `--preview-settings <config.json>`: only the settings window, on a copy of that file.
    PreviewSettings(PathBuf),
    /// `--preview-menu <log file>`: only the tray menu, opened at the bottom-right corner for 3 s; logs its size,
    /// position and whether it kept the foreground.
    PreviewMenu(PathBuf),
    /// `--preview-windows <log file>`: the transfer window and the paste question for 3 s; logs where they ended up.
    PreviewWindows(PathBuf),
    /// The tray app. `--wait-for <pid>`: restarted as admin, take the mutex over from that process.
    Run { wait_for: Option<u32> },
}

pub fn parse(args: &[String]) -> Command {
    let has = |s: &str| args.iter().any(|a| a == s);
    let value = |s: &str| args.iter().position(|a| a == s).and_then(|i| args.get(i + 1));
    let path = |s: &str| value(s).map(PathBuf::from);
    if let Some(f) = mb_win::shell_menu::paste_args(args) {
        return Command::Paste(f);
    }
    if has("--selftest") {
        return Command::SelfTest;
    }
    if let Some(v) = value("--autostart") {
        return Command::AutoStart(v == "on");
    }
    if let Some(v) = value("--uac-helper") {
        return Command::UacHelper(v == "on");
    }
    if let Some(p) = path("--render-settings") {
        return Command::RenderSettings(p, RenderOpts { same_limit: has("--same-limit"), speed_guide: has("--speed-guide"), enhanced: has("--enhanced") });
    }
    let single: [(&str, fn(PathBuf) -> Command); 8] = [
        ("--render-confirm", Command::RenderConfirm),
        ("--render-transfer", Command::RenderTransfer),
        ("--render-icon", Command::RenderIcon),
        ("--render-ripple", Command::RenderRipple),
        ("--render-tray-menu", Command::RenderTrayMenu),
        ("--preview-settings", Command::PreviewSettings),
        ("--preview-menu", Command::PreviewMenu),
        ("--preview-windows", Command::PreviewWindows),
    ];
    for (name, make) in single {
        if let Some(p) = path(name) {
            return make(p);
        }
    }
    Command::Run { wait_for: mb_win::admin::wait_for_pid(args) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Command {
        parse(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn every_branch() {
        assert_eq!(p(&[]), Command::Run { wait_for: None });
        assert_eq!(p(&["--wait-for", "1234"]), Command::Run { wait_for: Some(1234) });
        assert_eq!(p(&["--paste", r"C:\a b"]), Command::Paste(r"C:\a b".into()));
        assert_eq!(p(&["--paste", "D:\""]), Command::Paste(r"D:\".into()));
        assert_eq!(p(&["--selftest"]), Command::SelfTest);
        assert_eq!(p(&["--autostart", "on"]), Command::AutoStart(true));
        assert_eq!(p(&["--autostart", "off"]), Command::AutoStart(false));
        assert_eq!(p(&["--uac-helper", "on"]), Command::UacHelper(true));
        assert_eq!(p(&["--uac-helper", "x"]), Command::UacHelper(false));
        assert_eq!(p(&["--render-settings", "out"]), Command::RenderSettings("out".into(), RenderOpts::default()));
        assert_eq!(
            p(&["--render-settings", "out", "--receiver", "--same-limit", "--speed-guide", "--enhanced"]),
            Command::RenderSettings("out".into(), RenderOpts { same_limit: true, speed_guide: true, enhanced: true })
        );
        assert_eq!(p(&["--render-confirm", "o"]), Command::RenderConfirm("o".into()));
        assert_eq!(p(&["--render-transfer", "o"]), Command::RenderTransfer("o".into()));
        assert_eq!(p(&["--render-icon", "o"]), Command::RenderIcon("o".into()));
        assert_eq!(p(&["--render-ripple", "r.png"]), Command::RenderRipple("r.png".into()));
        assert_eq!(p(&["--render-tray-menu", "o"]), Command::RenderTrayMenu("o".into()));
        assert_eq!(p(&["--preview-settings", r"C:\c.json"]), Command::PreviewSettings(r"C:\c.json".into()));
    }

    #[test]
    fn a_switch_without_its_value_falls_through_like_csharp() {
        assert_eq!(p(&["--autostart"]), Command::Run { wait_for: None });
        assert_eq!(p(&["--render-icon"]), Command::Run { wait_for: None });
        assert_eq!(p(&["--paste", "  "]), Command::Run { wait_for: None });
        assert_eq!(p(&["--wait-for", "x"]), Command::Run { wait_for: None });
    }

    #[test]
    fn csharp_order_wins() {
        // paste first, then selftest, then autostart (C# checks them in this order).
        assert_eq!(p(&["--selftest", "--paste", r"C:\a"]), Command::Paste(r"C:\a".into()));
        assert_eq!(p(&["--autostart", "on", "--selftest"]), Command::SelfTest);
        assert_eq!(p(&["--render-icon", "o", "--autostart", "on"]), Command::AutoStart(true));
    }
}
