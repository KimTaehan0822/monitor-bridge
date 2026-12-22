pub mod monitor_info;
pub mod virtual_layout;

/// Shared test layout: A(stream) | B(game, taller, raised 180px) | C(stream).
#[cfg(test)]
pub(crate) mod fixtures {
    use super::monitor_info::{MonitorInfo, Placement};
    use super::virtual_layout::VirtualLayout;

    fn mon(pc: &str, dev: &str, w: i32, h: i32, ox: i32, oy: i32, scale: f64) -> MonitorInfo {
        MonitorInfo { pc_id: pc.into(), device_name: dev.into(), width: w, height: h, os_x: ox, os_y: oy, scale }
    }
    pub fn a() -> MonitorInfo { mon("stream", r"\\.\DISPLAY1", 1920, 1080, 0, 0, 1.0) }
    pub fn b() -> MonitorInfo { mon("game", r"\\.\DISPLAY1", 2560, 1440, 0, 0, 1.25) }
    pub fn c() -> MonitorInfo { mon("stream", r"\\.\DISPLAY2", 1920, 1080, 1920, 0, 1.0) }
    pub fn p(m: &MonitorInfo, x: i32, y: i32) -> Placement { Placement { key: m.key(), x, y } }
    pub fn layout() -> VirtualLayout {
        VirtualLayout::new(
            vec![a(), b(), c()],
            vec![p(&a(), 0, 0), p(&b(), 1920, -180), p(&c(), 4480, 0)],
        )
    }
    /// A(stream1) | B(game) | C(stream2) | D(pc3): the same desk with each receiver its own PC.
    pub fn layout4() -> VirtualLayout {
        let (a, c, d) = (mon("stream1", r"\\.\DISPLAY1", 1920, 1080, 0, 0, 1.0), mon("stream2", r"\\.\DISPLAY1", 1920, 1080, 0, 0, 1.0), mon("pc3", r"\\.\DISPLAY1", 1920, 1080, 0, 0, 1.0));
        VirtualLayout::new(vec![a.clone(), b(), c.clone(), d.clone()], vec![p(&a, 0, 0), p(&b(), 1920, -180), p(&c, 4480, 0), p(&d, 6400, 0)])
    }
}
