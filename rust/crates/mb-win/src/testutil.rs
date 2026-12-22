//! Test-only helpers.

use std::sync::Once;

/// Sends `mb_core::log` output to a temp file so tests never write the real %AppData%\MonitorBridge\log.txt.
pub fn quiet_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| mb_core::log::set_path(std::env::temp_dir().join(format!("mb-win-test-{}.log", std::process::id()))));
}

/// A name no other test or running Monitor Bridge uses.
pub fn unique(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!("{prefix}-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}
