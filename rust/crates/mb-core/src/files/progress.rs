//! A snapshot of one file transfer, and the Korean text people see for it (C# `TransferProgress`).

const MIB: i64 = 1 << 20;
const GIB: i64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferState {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransferProgress {
    pub sending: bool,
    pub peer_name: String,
    pub name: String,
    pub total: i64,
    pub done: i64,
    pub elapsed_ms: i64,
    pub state: TransferState,
}

/// `bytes / GiB` with one decimal, rounded half up on the exact value (as .NET "0.0" does).
fn gb(bytes: i64) -> String {
    let tenths = (bytes as i128 * 10 + (GIB as i128) / 2) / GIB as i128;
    format!("{}.{}", tenths / 10, tenths % 10)
}

impl TransferProgress {
    pub fn describe(&self) -> String {
        match self.state {
            TransferState::Done => format!("{}{}", if self.sending { "다 보냈어요: " } else { "다 받았어요: " }, self.name),
            TransferState::Failed => format!("전송 실패: {}", self.name),
            TransferState::Cancelled => format!("전송 취소됨: {}", self.name),
            TransferState::Running => format!(
                "{} {}% · {} · {}",
                if self.sending { "파일 보내는 중" } else { "파일 받는 중" },
                self.percent(),
                self.amount(),
                self.rate()
            ),
        }
    }

    fn percent(&self) -> i64 {
        if self.total <= 0 {
            0
        } else {
            self.done * 100 / self.total
        }
    }

    fn amount(&self) -> String {
        if self.total >= GIB {
            format!("{}/{}GB", gb(self.done), gb(self.total))
        } else {
            format!("{}/{}MB", self.done / MIB, self.total / MIB)
        }
    }

    fn rate(&self) -> String {
        if self.elapsed_ms <= 0 || self.done <= 0 {
            return "계산 중".into();
        }
        let bytes_per_sec = self.done as f64 * 1000.0 / self.elapsed_ms as f64;
        let minutes = (((self.total - self.done) as f64 / bytes_per_sec / 60.0).ceil() as i64).max(1);
        format!("{}MB/s · 약 {}분 남음", (bytes_per_sec / MIB as f64) as i64, minutes)
    }

    pub fn size(bytes: i64) -> String {
        if bytes >= GIB {
            format!("{}GB", gb(bytes))
        } else {
            format!("{}MB", bytes / MIB)
        }
    }

    /// Both PCs check their own limit, so the smaller one decides. Unknown peer (old build, not yet told): ours.
    pub fn effective_limit(own: u64, peer: Option<u64>) -> u64 {
        peer.map_or(own, |p| own.min(p))
    }

    /// The speed both PCs allow (MB/s): the smaller one, where 0 means no limit. Unknown peer: own.
    pub fn effective_speed(own_mbps: i32, peer_mbps: Option<i32>) -> i32 {
        let cap = |v: i32| if v <= 0 { i32::MAX } else { v };
        let m = cap(own_mbps).min(cap(peer_mbps.unwrap_or(0)));
        if m == i32::MAX {
            0
        } else {
            m
        }
    }

    pub fn speed_text(mbps: i32) -> String {
        if mbps <= 0 {
            "제한 없음".into()
        } else {
            format!("{mbps}MB/s")
        }
    }

    /// Windows rejects tray tooltips longer than 127 characters.
    pub fn tooltip(status: &str, progress: Option<&str>) -> String {
        let s = match progress {
            None => status.to_string(),
            Some(p) => format!("{status}\n{p}"),
        };
        s.chars().take(127).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(sending: bool, done: i64, elapsed: i64, state: TransferState) -> TransferProgress {
        TransferProgress { sending, peer_name: "서브컴퓨터".into(), name: "a.mkv".into(), total: 10 << 30, done, elapsed_ms: elapsed, state }
    }
    use TransferState::*;

    #[test]
    fn describe_running() {
        assert_eq!(p(false, 5 << 29, 25_000, Running).describe(), "파일 받는 중 25% · 2.5/10.0GB · 102MB/s · 약 2분 남음");
    }

    #[test]
    fn describe_done_failed_cancelled() {
        assert_eq!(p(true, 10 << 30, 100_000, Done).describe(), "다 보냈어요: a.mkv");
        assert_eq!(p(false, 10 << 30, 100_000, Done).describe(), "다 받았어요: a.mkv");
        assert_eq!(p(false, 1 << 30, 10_000, Failed).describe(), "전송 실패: a.mkv");
        assert_eq!(p(true, 1 << 30, 10_000, Cancelled).describe(), "전송 취소됨: a.mkv");
    }

    #[test]
    fn describe_no_speed_yet() {
        assert_eq!(p(true, 0, 0, Running).describe(), "파일 보내는 중 0% · 0.0/10.0GB · 계산 중");
    }

    #[test]
    fn describe_small_total_uses_mb() {
        let t = TransferProgress { sending: false, peer_name: "메인컴".into(), name: "b.zip".into(), total: 420 << 20, done: 210 << 20, elapsed_ms: 10_000, state: Running };
        assert_eq!(t.describe(), "파일 받는 중 50% · 210/420MB · 21MB/s · 약 1분 남음");
    }

    #[test]
    fn size_formats() {
        assert_eq!(TransferProgress::size(420 << 20), "420MB");
        assert_eq!(TransferProgress::size((69.6 * (1u64 << 30) as f64) as i64), "69.6GB");
    }

    #[test]
    fn one_decimal_rounds_half_up_like_dotnet() {
        assert_eq!(gb(9 * GIB / 4), "2.3"); // 2.25 exactly
    }

    #[test]
    fn effective_limit() {
        assert_eq!(TransferProgress::effective_limit(500, None), 500);
        assert_eq!(TransferProgress::effective_limit(80000, Some(500)), 500);
    }

    #[test]
    fn effective_speed() {
        assert_eq!(TransferProgress::effective_speed(30, None), 30);
        assert_eq!(TransferProgress::effective_speed(0, None), 0);
        for (own, peer, expected) in [(30, 10, 10), (0, 10, 10), (30, 0, 30), (0, 0, 0)] {
            assert_eq!(TransferProgress::effective_speed(own, Some(peer)), expected);
        }
    }

    #[test]
    fn speed_text() {
        assert_eq!(TransferProgress::speed_text(0), "제한 없음");
        assert_eq!(TransferProgress::speed_text(30), "30MB/s");
    }

    #[test]
    fn tooltip_is_capped_at_127() {
        assert_eq!(TransferProgress::tooltip("상태", Some("진행")), "상태\n진행");
        assert_eq!(TransferProgress::tooltip("상태", None), "상태");
        let long = TransferProgress::tooltip(&"가".repeat(100), Some(&"나".repeat(100)));
        assert!(long.chars().count() <= 127);
    }
}
