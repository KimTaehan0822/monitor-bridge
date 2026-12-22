//! Keeps a send at or under a MB/s limit: after each piece, says how long to wait. Time lost to a slow disk is
//! not saved up, so the link never gets a catch-up burst; a changed limit starts counting afresh (C# `SpeedPacer`).

const MIB: i64 = 1 << 20;
const MAX_LAG_MS: i64 = 50; // ~3 timer ticks: covers sleep oversleep, too short to build a burst

pub struct SpeedPacer {
    now_ms: Box<dyn Fn() -> i64 + Send>,
    start_ms: i64,
    sent: i64,
    mbps: i32,
}

impl SpeedPacer {
    pub fn new(now_ms: Box<dyn Fn() -> i64 + Send>) -> Self {
        Self { now_ms, start_ms: 0, sent: 0, mbps: -1 }
    }

    /// Call right after sending `bytes`; returns the milliseconds to wait (0 = go on).
    pub fn delay_ms(&mut self, bytes: i32, mbps: i32) -> i32 {
        let now = (self.now_ms)();
        if mbps <= 0 {
            self.mbps = mbps;
            return 0;
        }
        if mbps != self.mbps {
            self.mbps = mbps;
            self.start_ms = now;
            self.sent = 0;
        }
        self.sent += bytes as i64;
        let rate = mbps as i64 * MIB;
        let mut wait = self.start_ms + self.sent * 1000 / rate - now;
        if wait < -MAX_LAG_MS {
            self.start_ms = now;
            self.sent = bytes as i64;
            wait = self.sent * 1000 / rate;
        }
        wait.clamp(0, i32::MAX as i64) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    const MIB32: i32 = 1 << 20;

    fn new() -> (SpeedPacer, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(0));
        let n = now.clone();
        (SpeedPacer::new(Box::new(move || n.load(Ordering::SeqCst))), now)
    }

    fn near(v: i32, lo: i32, hi: i32) {
        assert!((lo..=hi).contains(&v), "{v} not in {lo}..={hi}");
    }

    #[test]
    fn unlimited_never_waits() {
        assert_eq!(new().0.delay_ms(MIB32, 0), 0);
    }

    #[test]
    fn ten_mbps_one_mib_waits_100ms() {
        near(new().0.delay_ms(MIB32, 10), 99, 101);
    }

    #[test]
    fn steady_keeps_pace() {
        let (mut p, now) = new();
        p.delay_ms(MIB32, 10);
        now.fetch_add(100, Ordering::SeqCst);
        near(p.delay_ms(MIB32, 10), 99, 101);
    }

    #[test]
    fn slow_sender_does_not_burst() {
        let (mut p, now) = new();
        p.delay_ms(MIB32, 10);
        now.fetch_add(5000, Ordering::SeqCst); // the disk was slow; that time is not saved up
        near(p.delay_ms(MIB32, 10), 99, 101);
    }

    #[test]
    fn short_stall_does_not_burst() {
        let (mut p, now) = new();
        p.delay_ms(MIB32, 10);
        now.fetch_add(500, Ordering::SeqCst);
        near(p.delay_ms(MIB32, 10), 99, 101);
    }

    #[test]
    fn timer_oversleep_is_made_up() {
        let (mut p, now) = new();
        p.delay_ms(MIB32, 10);
        now.fetch_add(115, Ordering::SeqCst);
        near(p.delay_ms(MIB32, 10), 84, 86);
    }

    #[test]
    fn rate_change_starts_fresh() {
        let (mut p, _) = new();
        for _ in 0..3 {
            p.delay_ms(MIB32, 10);
        }
        near(p.delay_ms(MIB32, 30), 32, 35);
    }
}
