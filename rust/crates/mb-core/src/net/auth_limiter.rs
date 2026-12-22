//! Blocks an address for a while after too many wrong passwords in a row (C# `Net/AuthLimiter.cs`). Thread-safe.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct AuthLimiter {
    max_failures: u32,
    lockout_ms: i64,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    // shortcut: entries are never pruned; fine for a home LAN's handful of addresses, prune if this ever faces the internet.
    state: Mutex<HashMap<IpAddr, (u32, i64)>>, // (failures, blocked until ms)
}

impl AuthLimiter {
    pub fn new(max_failures: u32, lockout: Duration) -> Self {
        let start = Instant::now();
        // +1 so a block never ends at time 0, which `fail` reads as "never blocked".
        Self::with_clock(max_failures, lockout, Box::new(move || start.elapsed().as_millis() as i64 + 1))
    }

    /// `clock_ms`: a monotonic millisecond clock (tests pass a fake one).
    pub fn with_clock(max_failures: u32, lockout: Duration, clock_ms: Box<dyn Fn() -> i64 + Send + Sync>) -> Self {
        AuthLimiter { max_failures, lockout_ms: lockout.as_millis() as i64, now: clock_ms, state: Mutex::new(HashMap::new()) }
    }

    pub fn is_blocked(&self, ip: IpAddr) -> bool {
        let state = self.state.lock().unwrap();
        state.get(&ip).is_some_and(|&(_, until)| (self.now)() < until)
    }

    /// Records a wrong password. True when this failure starts a block.
    pub fn fail(&self, ip: IpAddr) -> bool {
        let mut state = self.state.lock().unwrap();
        let mut s = state.get(&ip).copied().unwrap_or_default();
        if s.1 != 0 && (self.now)() >= s.1 {
            s = (0, 0); // the block ran out: start counting again
        }
        s.0 += 1;
        if s.0 < self.max_failures {
            state.insert(ip, s);
            return false;
        }
        state.insert(ip, (0, (self.now)() + self.lockout_ms));
        true
    }

    pub fn succeed(&self, ip: IpAddr) {
        self.state.lock().unwrap().remove(&ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    const THREE_MIN: Duration = Duration::from_secs(180);

    #[test]
    fn blocks_after_five_failures_for_three_minutes() {
        let now = Arc::new(AtomicI64::new(0));
        let clock = now.clone();
        let lim = AuthLimiter::with_clock(5, THREE_MIN, Box::new(move || clock.load(Ordering::SeqCst)));
        let ip: IpAddr = "192.168.0.20".parse().unwrap();
        for _ in 0..4 { assert!(!lim.fail(ip)); }
        assert!(!lim.is_blocked(ip));
        assert!(lim.fail(ip)); // the fifth starts the block
        assert!(lim.is_blocked(ip));
        assert!(!lim.is_blocked("192.168.0.21".parse().unwrap())); // other PCs are not affected
        now.fetch_add(180_000 - 1, Ordering::SeqCst);
        assert!(lim.is_blocked(ip));
        now.fetch_add(1, Ordering::SeqCst);
        assert!(!lim.is_blocked(ip));
        assert!(!lim.fail(ip)); // count starts over after the block
    }

    #[test]
    fn success_resets_count() {
        let lim = AuthLimiter::with_clock(5, THREE_MIN, Box::new(|| 0));
        let ip: IpAddr = "127.0.0.1".parse().unwrap();
        for _ in 0..4 { lim.fail(ip); }
        lim.succeed(ip);
        for _ in 0..4 { assert!(!lim.fail(ip)); }
        assert!(!lim.is_blocked(ip));
    }
}
