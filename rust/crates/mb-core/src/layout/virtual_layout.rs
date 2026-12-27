//! The shared virtual desktop (C# `VirtualLayout`). Cursor movement follows this layout, never the PCs' own Windows layouts.

use super::monitor_info::{vp, MonitorInfo, PlacedMonitor, Placement, VPoint};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct VirtualLayout {
    pub monitors: Vec<PlacedMonitor>,
    /// Off: only monitors that touch at the cursor connect, as before `jump`.
    pub edge_assist: bool,
}

impl VirtualLayout {
    /// Unplaced monitors go to the right of everything placed; placements without a monitor are dropped.
    pub fn new(monitors: Vec<MonitorInfo>, placements: Vec<Placement>) -> Self {
        let by_key: HashMap<String, Placement> = placements.into_iter().map(|p| (p.key.clone(), p)).collect(); // last wins
        let mut list = Vec::new();
        let mut unplaced = Vec::new();
        for m in monitors {
            match by_key.get(&m.key()) {
                Some(p) => list.push(PlacedMonitor { info: m, x: p.x, y: p.y }),
                None => unplaced.push(m),
            }
        }
        for m in unplaced {
            let x = list.iter().map(|pm| pm.right()).max().unwrap_or(0);
            list.push(PlacedMonitor { info: m, x, y: 0 });
        }
        Self { monitors: list, edge_assist: true }
    }

    pub fn monitor_at(&self, p: VPoint) -> Option<PlacedMonitor> {
        self.monitors.iter().find(|m| m.contains(p)).cloned()
    }

    pub fn neighbor(&self, edge: VPoint, dir_x: i32, dir_y: i32) -> Option<PlacedMonitor> {
        self.monitor_at(vp(edge.x + dir_x, edge.y + dir_y))
    }

    pub fn move_by(&self, from: VPoint, dx: i32, dy: i32) -> VPoint {
        let p = self.clamp_to_nearest(from);
        let p = self.move_axis(p, dx, true);
        self.move_axis(p, dy, false)
    }

    fn move_axis(&self, mut p: VPoint, mut d: i32, horizontal: bool) -> VPoint {
        while d != 0 {
            let m = self.monitor_at(p).expect("point is on a monitor");
            let dir = d.signum();
            let pos = if horizontal { p.x } else { p.y };
            let edge = if dir > 0 { (if horizontal { m.right() } else { m.bottom() }) - 1 } else if horizontal { m.x } else { m.y };
            let step = if dir > 0 { d.min(edge - pos) } else { d.max(edge - pos) };
            let pos = pos + step;
            d -= step;
            if horizontal { p.x = pos } else { p.y = pos }
            if d == 0 {
                break;
            }
            let (nx, ny) = if horizontal { (dir, 0) } else { (0, dir) };
            if self.neighbor(p, nx, ny).is_some() {
                p = vp(p.x + nx, p.y + ny);
            } else if let Some(q) = self.edge_assist.then(|| self.jump(&m, p, nx, ny)).flatten() {
                p = q;
            } else {
                break;
            }
            d -= dir;
        }
        p
    }

    /// Nothing touches `m` at its edge point `p`: the nearest point of a monitor further that way (over a gap, or
    /// beside a part of `m` that sticks out), changing the other axis least. Only monitors facing `m` count, so
    /// pushing on a taskbar or a corner never throws the cursor to a diagonal one; nor does one behind another.
    fn jump(&self, m: &PlacedMonitor, p: VPoint, nx: i32, ny: i32) -> Option<VPoint> {
        let faces = |a: &PlacedMonitor, b: &PlacedMonitor| if nx != 0 { a.y < b.bottom() && b.y < a.bottom() } else { a.x < b.right() && b.x < a.right() };
        // `b` lies wholly past `a` in the push direction.
        let past = |a: &PlacedMonitor, b: &PlacedMonitor| match (nx, ny) {
            (1, _) => b.x >= a.right(),
            (-1, _) => b.right() <= a.x,
            (_, 1) => b.y >= a.bottom(),
            _ => b.bottom() <= a.y,
        };
        let ahead: Vec<_> = self.monitors.iter().filter(|o| faces(m, o) && past(m, o)).collect();
        ahead
            .iter()
            .filter(|o| !ahead.iter().any(|c| past(c, o) && faces(c, o)))
            .map(|o| vp(p.x.clamp(o.x, o.right() - 1), p.y.clamp(o.y, o.bottom() - 1)))
            .min_by_key(|q| {
                let (dx, dy) = ((q.x - p.x).abs(), (q.y - p.y).abs());
                if nx != 0 { (dy, dx) } else { (dx, dy) }
            })
    }

    fn clamp_to_nearest(&self, p: VPoint) -> VPoint {
        if self.monitor_at(p).is_some() {
            return p;
        }
        let mut best = p;
        let mut best_dist = i64::MAX;
        for m in &self.monitors {
            let c = vp(p.x.clamp(m.x, m.right() - 1), p.y.clamp(m.y, m.bottom() - 1));
            let (ddx, ddy) = ((c.x - p.x) as i64, (c.y - p.y) as i64);
            let dist = ddx * ddx + ddy * ddy;
            if dist < best_dist {
                best_dist = dist;
                best = c;
            }
        }
        best
    }

    pub fn to_os(&self, p: VPoint) -> (PlacedMonitor, i32, i32) {
        let c = self.clamp_to_nearest(p);
        let m = self.monitor_at(c).expect("clamped point is on a monitor");
        let (ox, oy) = (m.info.os_x + (c.x - m.x), m.info.os_y + (c.y - m.y));
        (m, ox, oy)
    }

    pub fn from_os(&self, pc_id: &str, os_x: i32, os_y: i32) -> Option<VPoint> {
        self.monitors.iter().find_map(|m| {
            let i = &m.info;
            (i.pc_id == pc_id && os_x >= i.os_x && os_x < i.os_x + i.width && os_y >= i.os_y && os_y < i.os_y + i.height)
                .then(|| vp(m.x + (os_x - i.os_x), m.y + (os_y - i.os_y)))
        })
    }

    /// Pulls a dragged rectangle onto nearby edges of other monitors (layout editor).
    pub fn snap(x: i32, y: i32, w: i32, h: i32, others: &[PlacedMonitor], threshold: i32) -> (i32, i32) {
        let (mut best_x, mut best_y, mut d_x, mut d_y) = (x, y, threshold + 1, threshold + 1);
        for o in others {
            for cx in [o.right(), o.x - w, o.x, o.right() - w] {
                if (cx - x).abs() < d_x {
                    d_x = (cx - x).abs();
                    best_x = cx;
                }
            }
            for cy in [o.bottom(), o.y - h, o.y, o.bottom() - h] {
                if (cy - y).abs() < d_y {
                    d_y = (cy - y).abs();
                    best_y = cy;
                }
            }
        }
        (if d_x <= threshold { best_x } else { x }, if d_y <= threshold { best_y } else { y })
    }

    pub fn to_placements(&self) -> Vec<Placement> {
        self.monitors.iter().map(|m| Placement { key: m.info.key(), x: m.x, y: m.y }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::fixtures::*;

    #[test]
    fn move_within_monitor_adds_delta() {
        assert_eq!(layout().move_by(vp(100, 100), 10, -5), vp(110, 95));
    }

    #[test]
    fn move_crosses_right_edge_into_neighbor() {
        let l = layout();
        let p = l.move_by(vp(1915, 500), 10, 0);
        assert_eq!(p, vp(1925, 500));
        assert_eq!(l.monitor_at(p).unwrap().info.pc_id, "game");
    }

    #[test]
    fn move_crosses_between_different_sizes_keeps_virtual_y() {
        let l = layout();
        let p = l.move_by(vp(4475, 1000), 10, 0);
        assert_eq!(p.y, 1000);
        assert_eq!(l.monitor_at(p).unwrap().info.key(), c().key());
    }

    #[test]
    fn move_no_neighbor_stops_at_edge() {
        assert_eq!(layout().move_by(vp(5, 500), -50, 0), vp(0, 500));
    }

    #[test]
    fn move_from_overhang_lands_on_the_nearest_point() {
        // B sticks out 180 px above and below A: the leftover move goes on along A's edge row.
        assert_eq!(layout().move_by(vp(1930, -180), -50, 0), vp(1880, 0));
        assert_eq!(layout().move_by(vp(1930, 1259), -50, 0), vp(1880, 1079));
    }

    /// Monitors of one PC as (x, y, width, height).
    fn desk(m: &[(i32, i32, i32, i32)]) -> VirtualLayout {
        let ms: Vec<_> = m.iter().enumerate().map(|(i, t)| MonitorInfo { device_name: i.to_string(), width: t.2, height: t.3, ..a() }).collect();
        let ps = ms.iter().zip(m).map(|(i, t)| p(i, t.0, t.1)).collect();
        VirtualLayout::new(ms, ps)
    }

    #[test]
    fn move_skips_a_gap_in_every_direction() {
        let l = desk(&[(0, 0, 100, 100), (107, 0, 100, 100), (0, 103, 100, 100)]);
        assert_eq!(l.move_by(vp(99, 50), 1, 0), vp(107, 50));
        assert_eq!(l.move_by(vp(107, 50), -1, 0), vp(99, 50));
        assert_eq!(l.move_by(vp(50, 99), 0, 1), vp(50, 103));
        assert_eq!(l.move_by(vp(50, 103), 0, -1), vp(50, 99));
    }

    #[test]
    fn move_with_edge_assist_off_stops_at_gaps_and_overhangs() {
        let mut l = desk(&[(0, 0, 100, 100), (107, 0, 100, 100), (0, 100, 200, 100)]);
        l.edge_assist = false;
        assert_eq!(l.move_by(vp(99, 50), 5, 0), vp(99, 50)); // gap
        assert_eq!(l.move_by(vp(150, 100), 0, 5), vp(150, 105));
        assert_eq!(l.move_by(vp(104, 100), 0, -5), vp(104, 100)); // between the two above
        assert_eq!(l.move_by(vp(50, 99), 0, 5), vp(50, 104)); // touching monitors still cross
    }

    #[test]
    fn move_toward_a_diagonal_monitor_stops() {
        let l = desk(&[(0, 0, 100, 100), (100, 100, 100, 100)]); // they touch only at a corner
        assert_eq!(l.move_by(vp(99, 99), 5, 0), vp(99, 99));
        assert_eq!(l.move_by(vp(99, 99), 0, 5), vp(99, 99));
    }

    #[test]
    fn move_from_overhang_never_skips_the_monitor_next_door() {
        // stream 1 | game 1 | stream 2 (portrait, highest) and game 2 up right, touching nothing.
        let l = desk(&[(0, 240, 2560, 1440), (2560, 480, 2560, 1440), (5120, 80, 1080, 1920), (6200, -1440, 2560, 1440)]);
        for y in [80, 300, 479] {
            assert_eq!(l.move_by(vp(5120, y), -1, 0), vp(5119, 480), "from y {y}"); // game 1, not stream 1 behind it
        }
        assert_eq!(l.move_by(vp(6199, 80), 1, 0), vp(6199, 80)); // game 2 is only diagonal
        assert_eq!(l.move_by(vp(6199, 80), 0, -1), vp(6199, 80));
    }

    #[test]
    fn move_from_overhang_picks_the_least_sideways_jump_then_the_nearest() {
        // Tall monitor, to its right: one flush at the top, two (near and far) lower down behind a gap.
        let l = desk(&[(0, 0, 100, 400), (100, 0, 100, 100), (320, 200, 100, 100), (110, 200, 100, 100)]);
        assert_eq!(l.move_by(vp(99, 120), 1, 0), vp(100, 99));
        assert_eq!(l.move_by(vp(99, 190), 1, 0), vp(110, 200));
        assert_eq!(l.move_by(vp(99, 250), 1, 0), vp(110, 250));
    }

    #[test]
    fn move_large_delta_spans_two_monitors() {
        let l = layout();
        let p = l.move_by(vp(1900, 500), 3000, 0);
        assert_eq!(p.x, 4900);
        assert_eq!(l.monitor_at(p).unwrap().info.key(), c().key());
    }

    #[test]
    fn to_os_from_os_round_trip() {
        let l = layout();
        let (m, x, y) = l.to_os(vp(4500, 10));
        assert_eq!(m.info.key(), c().key());
        assert_eq!((x, y), (1940, 10));
        assert_eq!(l.from_os("stream", 1940, 10), Some(vp(4500, 10)));
    }

    #[test]
    fn mixed_scale_round_trip() {
        // Scale 1.0 (stream) and 1.25/1.5 (game) monitors: OS coordinates are physical pixels, so scale never changes the point.
        let mut b15 = b();
        b15.scale = 1.5;
        let l = VirtualLayout::new(vec![a(), b15.clone(), c()], vec![p(&a(), 0, 0), p(&b15, 1920, -180), p(&c(), 4480, 0)]);
        for (pc, ox, oy) in [("stream", 10, 20), ("game", 2559, 1439), ("game", 0, 0), ("stream", 1940, 10)] {
            let v = l.from_os(pc, ox, oy).unwrap();
            let (m, x, y) = l.to_os(v);
            assert_eq!((m.info.pc_id.as_str(), x, y), (pc, ox, oy));
            assert_eq!(l.from_os(pc, x, y), Some(v));
        }
    }

    #[test]
    fn constructor_unplaced_monitor_appended_right() {
        let l = VirtualLayout::new(vec![a(), b()], vec![p(&a(), 0, 0)]);
        let m = l.monitors.iter().find(|m| m.info.key() == b().key()).unwrap();
        assert_eq!((m.x, m.y), (1920, 0));
    }

    #[test]
    fn constructor_placement_without_monitor_dropped() {
        let gone = Placement { key: "gone/X".into(), x: 5, y: 5 };
        let l = VirtualLayout::new(vec![a()], vec![p(&a(), 0, 0), gone]);
        assert_eq!(l.to_placements().len(), 1);
    }

    #[test]
    fn snap_within_threshold_aligns_edges() {
        let others = [PlacedMonitor { info: a(), x: 0, y: 0 }];
        assert_eq!(VirtualLayout::snap(1935, 10, 100, 100, &others, 20), (1920, 0));
        assert_eq!(VirtualLayout::snap(1945, 30, 100, 100, &others, 20), (1945, 30));
    }
}
