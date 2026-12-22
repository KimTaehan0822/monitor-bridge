//! Is a UAC consent prompt the thing taking input right now? (C# `PromptGate`)

/// `desktop`: name of the current input desktop. `consent_running`: consent.exe from System32 runs in this
/// session (asked only on the secure desktop). `consent_in_front`: the foreground window belongs to it.
pub fn is_active(desktop: Option<&str>, consent_running: impl Fn() -> bool, consent_in_front: impl Fn() -> bool) -> bool {
    match desktop {
        // Winlogon is also the lock, sign-in and Ctrl+Alt+Del screen, even while a prompt still runs: the prompt must be in front.
        Some(d) if d.eq_ignore_ascii_case("Winlogon") => consent_running() && consent_in_front(),
        Some(d) if d.eq_ignore_ascii_case("Default") => consent_in_front(),
        _ => false,
    }
}

pub struct PromptGate;

impl PromptGate {
    pub fn is_active(desktop: Option<&str>, consent_running: impl Fn() -> bool, consent_in_front: impl Fn() -> bool) -> bool {
        is_active(desktop, consent_running, consent_in_front)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides() {
        for (desktop, running, front, expected) in [
            (Some("Winlogon"), true, true, true),
            (Some("Winlogon"), true, false, false), // locked or Ctrl+Alt+Del while a prompt still runs
            (Some("Winlogon"), false, false, false), // lock screen, sign-in screen
            (Some("Default"), true, true, true),
            (Some("Default"), true, false, false),
            (Some("Screen-saver"), true, true, false),
            (None, true, true, false),
        ] {
            assert_eq!(PromptGate::is_active(desktop, || running, || front), expected, "{desktop:?}");
        }
    }

    #[test]
    fn does_not_list_processes_on_the_normal_desktop() {
        assert!(!PromptGate::is_active(Some("Default"), || panic!("consent_running"), || false));
    }
}
