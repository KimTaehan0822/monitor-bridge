//! Decides, for every host input event, whether it stays on the host or goes to the remote PC (C# `InputRouter`).
//! The cursor position lives on the virtual layout; PCs' own Windows layouts are ignored.
//! Not thread-safe: call from the hook thread only.

use crate::layout::monitor_info::{vp, PlacedMonitor, Placement, VPoint};
use crate::layout::virtual_layout::VirtualLayout;
use crate::protocol::messages::{Message, MouseButtonKind};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, PartialEq)]
pub enum LocalAction {
    /// Hide the host cursor and hold it at this OS point while input goes to the remote PC.
    ParkAndHide { os_x: i32, os_y: i32 },
    UnparkAndShow { os_x: i32, os_y: i32 },
    /// Move the host cursor (host monitors whose Windows layout disagrees with the virtual layout).
    Warp { os_x: i32, os_y: i32 },
    ReleaseLocalKeys { keys: Vec<(u16, bool)>, buttons: Vec<MouseButtonKind> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouterResult {
    pub block: bool,
    /// (pc_id of the PC to send to, message)
    pub out: Vec<(String, Message)>,
    pub local: Vec<LocalAction>,
}

impl RouterResult {
    fn pass() -> Self {
        Self { block: false, out: vec![], local: vec![] }
    }
    fn swallow() -> Self {
        Self { block: true, out: vec![], local: vec![] }
    }
    fn forward(pc_id: &str, m: Message) -> Self {
        Self { block: true, out: vec![(pc_id.into(), m)], local: vec![] }
    }
}

// Windows may clamp hook points at a screen edge, so a push shows up as repeated identical points.
// Several in a row are needed, so sub-pixel jitter and our own SetCursorPos echo never cross by accident.
const PUSHES_TO_CROSS: u32 = 3;

pub struct InputRouter {
    host_pc_id: String,
    layout: VirtualLayout,
    prev_os: (i32, i32),
    park: (i32, i32),
    edge_pushes: u32,
    last: HashMap<String, VPoint>,
    held_keys: BTreeSet<(u16, bool)>,
    held_buttons: Vec<MouseButtonKind>,
    active_pc_id: String,
    position: VPoint,
    remote_locked: bool,
    remote_os: Option<VirtualLayout>,
    // A button is held on the remote PC: move like the lock (its own Windows layout) so a window can be dragged
    // between its monitors, but without showing as locked. Ends with the last button-up.
    drag_os: bool,
}

impl InputRouter {
    pub fn new(layout: VirtualLayout, host_pc_id: &str, start_os: VPoint) -> Self {
        let position = layout
            .from_os(host_pc_id, start_os.x, start_os.y)
            .unwrap_or_else(|| layout.move_by(start_os, 0, 0));
        Self {
            host_pc_id: host_pc_id.into(),
            layout,
            prev_os: (start_os.x, start_os.y),
            park: (0, 0),
            edge_pushes: 0,
            last: HashMap::new(),
            held_keys: BTreeSet::new(),
            held_buttons: Vec::new(),
            active_pc_id: host_pc_id.into(),
            position,
            remote_locked: false,
            remote_os: None,
            drag_os: false,
        }
    }

    pub fn active_pc_id(&self) -> &str {
        &self.active_pc_id
    }
    pub fn position(&self) -> VPoint {
        self.position
    }
    pub fn is_remote(&self) -> bool {
        self.active_pc_id != self.host_pc_id
    }
    pub fn remote_locked(&self) -> bool {
        self.remote_locked
    }
    /// Host point the hidden cursor is held at while remote.
    pub fn park_point(&self) -> (i32, i32) {
        self.park
    }
    fn in_remote_os(&self) -> bool {
        self.remote_locked || self.drag_os
    }

    pub fn on_mouse_move(&mut self, x: i32, y: i32) -> RouterResult {
        if self.is_remote() { self.remote_move(x, y) } else { self.host_move(x, y) }
    }

    fn host_move(&mut self, x: i32, y: i32) -> RouterResult {
        let prev = self.prev_os;
        self.prev_os = (x, y);
        let v_prev = self.layout.from_os(&self.host_pc_id, prev.0, prev.1).unwrap_or(self.position);
        let prev_mon = self.layout.monitor_at(v_prev);
        let v = self.layout.from_os(&self.host_pc_id, x, y);
        let (mut dx, mut dy) = (x - prev.0, y - prev.1);

        let push_dir = if dx == 0 && dy == 0 { prev_mon.as_ref().and_then(|m| push_direction(m, v_prev)) } else { None };
        self.edge_pushes = if push_dir.is_none() { 0 } else { self.edge_pushes + 1 };
        if let Some(inside) = v {
            let mon = self.layout.monitor_at(inside);
            if mon == prev_mon && (push_dir.is_none() || self.edge_pushes < PUSHES_TO_CROSS) {
                self.position = inside;
                return RouterResult::pass();
            }
            if let Some(d) = push_dir {
                (dx, dy) = d;
                self.edge_pushes = 0;
            }
        }

        let target = self.layout.move_by(v_prev, dx, dy);
        let target_mon = self.layout.monitor_at(target).expect("target is on a monitor");
        if target_mon.info.pc_id != self.host_pc_id {
            // Never cross mid-drag: it would release the button and abort the drag.
            if !self.held_buttons.is_empty() {
                return self.stay_on_host(v, v_prev);
            }
            return self.enter_remote(target, v_prev, prev_mon);
        }
        self.position = target;
        if let Some(got) = v {
            if self.layout.monitor_at(got).as_ref() == Some(&target_mon) {
                self.position = got;
                return RouterResult::pass();
            }
        }
        if Some(&target_mon) == prev_mon.as_ref() && v.is_none() {
            return self.stay_on_host(v, target); // pushing an edge with no neighbour
        }
        let (_, ox, oy) = self.layout.to_os(target);
        self.prev_os = (ox, oy);
        self.edge_pushes = 0;
        RouterResult { block: true, out: vec![], local: vec![LocalAction::Warp { os_x: ox, os_y: oy }] }
    }

    /// The move stays on the host. A point outside every monitor gets clamped by Windows, so remember the clamped point.
    fn stay_on_host(&mut self, v: Option<VPoint>, fallback: VPoint) -> RouterResult {
        self.position = v.unwrap_or(fallback);
        if v.is_none() {
            let (_, ox, oy) = self.layout.to_os(self.position);
            self.prev_os = (ox, oy);
        }
        RouterResult::pass()
    }

    fn enter_remote(&mut self, target: VPoint, host_last: VPoint, host_mon: Option<PlacedMonitor>) -> RouterResult {
        self.last.insert(self.host_pc_id.clone(), host_last);
        let release = self.take_held();
        let m = host_mon.unwrap_or_else(|| {
            self.layout.monitors.iter().find(|pm| pm.info.pc_id == self.host_pc_id).expect("host monitor").clone()
        });
        self.park = (m.info.os_x + m.info.width / 2, m.info.os_y + m.info.height / 2);
        let (tm, ox, oy) = self.layout.to_os(target);
        self.active_pc_id = tm.info.pc_id;
        self.position = target;
        RouterResult {
            block: true,
            out: vec![(self.active_pc_id.clone(), Message::CursorEnter { os_x: ox, os_y: oy })],
            local: vec![release, LocalAction::ParkAndHide { os_x: self.park.0, os_y: self.park.1 }],
        }
    }

    fn remote_move(&mut self, x: i32, y: i32) -> RouterResult {
        let (dx, dy) = (x - self.park.0, y - self.park.1);
        if dx == 0 && dy == 0 {
            return RouterResult::swallow();
        }
        // Locked: position is in the remote PC's own OS coordinates (see toggle_remote_lock).
        let layout = if self.in_remote_os() { self.remote_os.as_ref().expect("remote os layout") } else { &self.layout };
        let target = layout.move_by(self.position, dx, dy);
        let (tm, ox, oy) = layout.to_os(target);
        if tm.info.pc_id == self.host_pc_id {
            return self.leave_remote(target, true);
        }
        if tm.info.pc_id != self.active_pc_id {
            return self.cross_remote(target); // never mid-drag: the remote OS layout holds only the active PC
        }
        self.position = target;
        RouterResult::forward(&self.active_pc_id, Message::CursorMove { os_x: ox, os_y: oy })
    }

    /// Receiver to receiver: the game PC's cursor stays parked and hidden.
    fn cross_remote(&mut self, target: VPoint) -> RouterResult {
        self.end_remote_lock();
        self.last.insert(self.active_pc_id.clone(), self.position);
        self.take_held(); // the PC being left releases via ReleaseAll
        let (tm, ox, oy) = self.layout.to_os(target);
        let left = std::mem::replace(&mut self.active_pc_id, tm.info.pc_id);
        self.position = target;
        let out = vec![
            (left.clone(), Message::ReleaseAll),
            (left, Message::CursorLeave),
            (self.active_pc_id.clone(), Message::CursorEnter { os_x: ox, os_y: oy }),
        ];
        RouterResult { block: true, out, local: vec![] }
    }

    fn leave_remote(&mut self, host_target: VPoint, notify_remote: bool) -> RouterResult {
        self.end_remote_lock();
        self.last.insert(self.active_pc_id.clone(), self.position);
        self.take_held(); // remote side releases via ReleaseAll
        let left = std::mem::replace(&mut self.active_pc_id, self.host_pc_id.clone());
        self.position = host_target;
        let (_, ox, oy) = self.layout.to_os(host_target);
        self.prev_os = (ox, oy);
        self.edge_pushes = 0;
        let out = if notify_remote { vec![(left.clone(), Message::ReleaseAll), (left, Message::CursorLeave)] } else { vec![] };
        RouterResult { block: true, out, local: vec![LocalAction::UnparkAndShow { os_x: ox, os_y: oy }] }
    }

    fn take_held(&mut self) -> LocalAction {
        let keys = std::mem::take(&mut self.held_keys).into_iter().collect();
        let buttons = std::mem::take(&mut self.held_buttons);
        LocalAction::ReleaseLocalKeys { keys, buttons }
    }

    pub fn on_button(&mut self, b: MouseButtonKind, down: bool) -> RouterResult {
        if down {
            if !self.held_buttons.contains(&b) {
                self.held_buttons.push(b);
            }
        } else if let Some(i) = self.held_buttons.iter().position(|x| *x == b) {
            self.held_buttons.remove(i);
        } else {
            return if self.is_remote() { RouterResult::swallow() } else { RouterResult::pass() };
        }
        if self.is_remote() && down && !self.in_remote_os() {
            self.enter_remote_os();
            self.drag_os = true;
        } else if self.drag_os && self.held_buttons.is_empty() {
            self.leave_remote_os();
        }
        if self.is_remote() { RouterResult::forward(&self.active_pc_id, Message::MouseButton { button: b, down }) } else { RouterResult::pass() }
    }

    pub fn on_wheel(&mut self, horizontal: bool, delta: i32) -> RouterResult {
        if self.is_remote() { RouterResult::forward(&self.active_pc_id, Message::MouseWheel { horizontal, delta }) } else { RouterResult::pass() }
    }

    pub fn on_key(&mut self, scan: u16, extended: bool, down: bool, vk: u16) -> RouterResult {
        if down {
            self.held_keys.insert((scan, extended));
        } else if !self.held_keys.remove(&(scan, extended)) {
            return if self.is_remote() { RouterResult::swallow() } else { RouterResult::pass() };
        }
        if self.is_remote() {
            RouterResult::forward(&self.active_pc_id, Message::Key { scan_code: scan, extended, down, vk })
        } else {
            RouterResult::pass()
        }
    }

    /// Lock screen, Ctrl+Alt+Del or a session switch: key-ups happen where the hooks cannot see them.
    /// Return to the host and forget every held key so nothing stays pressed on either PC.
    pub fn on_session_interrupted(&mut self) -> RouterResult {
        if self.is_remote() {
            let t = self.last_or_center(&self.host_pc_id.clone());
            return self.leave_remote(t, true);
        }
        self.take_held();
        RouterResult::pass()
    }

    /// Re-reads the real host cursor after a period without hook events (lock mode).
    pub fn resync(&mut self, os_x: i32, os_y: i32) {
        if self.is_remote() {
            return;
        }
        self.prev_os = (os_x, os_y);
        self.edge_pushes = 0;
        self.position = self.layout.from_os(&self.host_pc_id, os_x, os_y).unwrap_or(self.position);
    }

    /// Keeps the cursor on the remote PC (the host-side lock is handled by the service). Returns the new state.
    pub fn toggle_remote_lock(&mut self) -> bool {
        if !self.is_remote() {
            return false;
        }
        if self.remote_locked {
            // Unlocked with a window still held: keep the stream layout until the button is released, or the drag drops.
            if !self.held_buttons.is_empty() {
                self.remote_locked = false;
                self.drag_os = true;
            } else {
                self.end_remote_lock();
            }
            return false;
        }
        if self.drag_os {
            self.drag_os = false; // already in the remote layout: the drag becomes a lock that outlives the button
        } else {
            self.enter_remote_os();
        }
        self.remote_locked = true;
        true
    }

    /// Switches to the remote PC's own Windows layout, where its monitors touch even when a host monitor sits
    /// between them on the desk. Placing each monitor at its OS position makes virtual = OS.
    fn enter_remote_os(&mut self) {
        let ms: Vec<_> = self.layout.monitors.iter().filter(|m| m.info.pc_id == self.active_pc_id).map(|m| m.info.clone()).collect();
        let placements = ms.iter().map(|m| Placement { key: m.key(), x: m.os_x, y: m.os_y }).collect();
        self.remote_os = Some(VirtualLayout { edge_assist: self.layout.edge_assist, ..VirtualLayout::new(ms, placements) });
        let (_, ox, oy) = self.layout.to_os(self.position);
        self.position = vp(ox, oy);
    }

    fn leave_remote_os(&mut self) {
        self.position = self.layout.from_os(&self.active_pc_id, self.position.x, self.position.y).unwrap_or(self.position);
        self.remote_locked = false;
        self.drag_os = false;
        self.remote_os = None;
    }

    /// Ends a lock or a drag in the remote layout (leaving, layout change, unlock).
    fn end_remote_lock(&mut self) {
        if self.in_remote_os() {
            self.leave_remote_os();
        }
    }

    /// Goes to the PC after the current one in `order` (the PC table, game PC included), skipping PCs without a monitor.
    pub fn cycle(&mut self, order: &[String]) -> RouterResult {
        let n = order.len();
        let start = order.iter().position(|p| *p == self.active_pc_id).map_or(0, |i| i + 1);
        let next = (0..n).map(|k| &order[(start + k) % n]).find(|p| **p != self.active_pc_id && self.has_monitor(p));
        match next {
            Some(pc) => self.switch_to(&pc.clone()),
            None => RouterResult::pass(),
        }
    }

    /// Jumps to that PC's last spot, or the center of its first monitor. A lock is left (leaving unlocks).
    pub fn switch_to(&mut self, pc_id: &str) -> RouterResult {
        if pc_id == self.active_pc_id || !self.has_monitor(pc_id) {
            return RouterResult::pass();
        }
        if self.drag_os {
            return RouterResult::swallow(); // leaving mid-drag would drop the dragged window
        }
        if pc_id == self.host_pc_id {
            let t = self.last_or_center(pc_id);
            return self.leave_remote(t, true);
        }
        if self.is_remote() {
            self.end_remote_lock(); // position back on the desk layout before it is remembered
            let t = self.last_or_center(pc_id);
            return self.cross_remote(t);
        }
        let host_mon = self.layout.monitor_at(self.position);
        let t = self.last_or_center(pc_id);
        self.enter_remote(t, self.position, host_mon)
    }

    /// The game PC first, then every other PC with a monitor, in layout order.
    pub fn pc_ids(&self) -> Vec<String> {
        let mut ids = vec![self.host_pc_id.clone()];
        for m in &self.layout.monitors {
            if !ids.contains(&m.info.pc_id) {
                ids.push(m.info.pc_id.clone());
            }
        }
        ids
    }

    fn has_monitor(&self, pc_id: &str) -> bool {
        self.layout.monitors.iter().any(|m| m.info.pc_id == pc_id)
    }

    /// Callers check `has_monitor` first.
    fn last_or_center(&self, pc_id: &str) -> VPoint {
        match self.last.get(pc_id) {
            Some(p) if self.layout.monitor_at(*p).is_some_and(|m| m.info.pc_id == pc_id) => *p,
            _ => self.layout.monitors.iter().find(|m| m.info.pc_id == pc_id).map_or(self.position, |m| m.center()),
        }
    }

    /// Drops that PC's monitors until its next layout arrives. The cursor comes home only if it was there.
    pub fn on_disconnected(&mut self, pc_id: &str) -> RouterResult {
        if pc_id == self.host_pc_id {
            return RouterResult::pass();
        }
        let res = if self.active_pc_id == pc_id {
            let t = self.last_or_center(&self.host_pc_id.clone());
            self.leave_remote(t, false)
        } else {
            RouterResult::pass()
        };
        self.layout.monitors.retain(|m| m.info.pc_id != pc_id);
        res
    }

    pub fn on_layout_changed(&mut self, layout: VirtualLayout) -> RouterResult {
        self.end_remote_lock(); // converts back with the old layout; monitors may have changed
        self.layout = layout;
        if self.is_remote() && self.layout.monitor_at(self.position).map(|m| m.info.pc_id) != Some(self.active_pc_id.clone()) {
            self.last.remove(&self.active_pc_id);
            let t = self.last_or_center(&self.host_pc_id.clone());
            return self.leave_remote(t, true);
        }
        if !self.is_remote() {
            self.position = self.layout.from_os(&self.host_pc_id, self.prev_os.0, self.prev_os.1).unwrap_or(self.position);
        }
        RouterResult::pass()
    }
}

fn push_direction(m: &PlacedMonitor, p: VPoint) -> Option<(i32, i32)> {
    if p.x == m.x {
        Some((-1, 0))
    } else if p.x == m.right() - 1 {
        Some((1, 0))
    } else if p.y == m.y {
        Some((0, -1))
    } else if p.y == m.bottom() - 1 {
        Some((0, 1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::fixtures::*;
    use crate::layout::monitor_info::MonitorInfo;
    use crate::protocol::messages::Message as M;
    use MouseButtonKind::Left;

    // Layout A(stream) | B(game, host, OS 0,0 2560x1440, virtual 1920,-180) | C(stream).
    fn new_router() -> InputRouter {
        InputRouter::new(layout(), "game", vp(100, 100))
    }

    /// Walks to the left edge and pushes once; cursor enters A at virtual (1919,320).
    fn cross_to_a() -> (InputRouter, RouterResult) {
        let mut r = new_router();
        r.on_mouse_move(0, 500);
        let res = r.on_mouse_move(-1, 500);
        (r, res)
    }

    /// The one message sent, which must go to the stream PC.
    fn single(v: &[(String, Message)]) -> &Message {
        assert_eq!(v.len(), 1, "{v:?}");
        assert_eq!(v[0].0, "stream");
        &v[0].1
    }
    fn two() -> Vec<String> { vec!["game".into(), "stream".into()] }
    fn to(pc: &str, m: Message) -> (String, Message) { (pc.into(), m) }
    fn mv(x: i32, y: i32) -> Message { M::CursorMove { os_x: x, os_y: y } }
    fn unpark(x: i32, y: i32) -> LocalAction { LocalAction::UnparkAndShow { os_x: x, os_y: y } }
    fn key(scan: u16, down: bool, vk: u16) -> Message { M::Key { scan_code: scan, extended: false, down, vk } }
    fn release_cursor() -> Vec<(String, Message)> { vec![to("stream", M::ReleaseAll), to("stream", M::CursorLeave)] }
    fn release_keys(r: &RouterResult) -> Vec<(u16, bool)> {
        let v: Vec<_> = r.local.iter().filter_map(|a| match a { LocalAction::ReleaseLocalKeys { keys, .. } => Some(keys.clone()), _ => None }).collect();
        assert_eq!(v.len(), 1);
        v[0].clone()
    }

    #[test]
    fn move_inside_host_passes() {
        let res = new_router().on_mouse_move(200, 300);
        assert!(!res.block && res.out.is_empty() && res.local.is_empty());
    }

    #[test]
    fn push_past_left_edge_switches_to_stream() {
        let (r, res) = cross_to_a();
        assert!(res.block);
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&res.out), &M::CursorEnter { os_x: 1919, os_y: 320 });
        assert!(res.local.contains(&LocalAction::ParkAndHide { os_x: 1280, os_y: 720 }));
    }

    #[test]
    fn push_at_edge_clamped_switches_on_third_repeat() {
        let mut r = new_router();
        assert!(!r.on_mouse_move(0, 500).block);
        assert!(!r.on_mouse_move(0, 500).block);
        assert!(!r.on_mouse_move(0, 500).block);
        assert_eq!(r.active_pc_id(), "game");
        let res = r.on_mouse_move(0, 500);
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&res.out), &M::CursorEnter { os_x: 1919, os_y: 320 });
    }

    #[test]
    fn push_where_the_game_monitor_sticks_out_enters_the_nearest_spot() {
        let mut r = new_router();
        for _ in 0..4 {
            r.on_mouse_move(0, 100); // 80 px above the stream monitor's top
        }
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(r.position(), vp(1919, 0));
    }

    #[test]
    fn sub_pixel_jitter_at_edge_does_not_cross() {
        let mut r = new_router();
        for _ in 0..10 {
            r.on_mouse_move(0, 500);
            r.on_mouse_move(0, 500);
            r.on_mouse_move(0, 501);
        }
        assert_eq!(r.active_pc_id(), "game");
    }

    #[test]
    fn held_button_blocks_crossing() {
        let mut r = new_router();
        r.on_button(Left, true);
        r.on_mouse_move(0, 500);
        assert!(!r.on_mouse_move(-1, 500).block);
        assert_eq!(r.active_pc_id(), "game");
        r.on_button(Left, false);
        r.on_mouse_move(-1, 500);
        assert_eq!(r.active_pc_id(), "stream");
    }

    #[test]
    fn session_interrupted_while_remote_returns_and_releases() {
        let (mut r, _) = cross_to_a();
        r.on_key(0x1D, false, true, 0);
        let res = r.on_session_interrupted();
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(res.out, release_cursor());
        assert!(res.local.contains(&unpark(0, 500)));
    }

    #[test]
    fn session_interrupted_on_host_forgets_held_keys() {
        let mut r = new_router();
        r.on_key(0x1D, false, true, 0);
        r.on_session_interrupted();
        r.on_mouse_move(0, 500);
        let cross = r.on_mouse_move(-1, 500);
        assert!(release_keys(&cross).is_empty());
    }

    #[test]
    fn resync_after_unlock_avoids_stale_jump() {
        // Game PC with a second monitor placed right of C. While locked (no events) the user moved to that monitor.
        let d2 = MonitorInfo { pc_id: "game".into(), device_name: r"\\.\DISPLAY2".into(), width: 1920, height: 1080, os_x: 2560, os_y: 0, scale: 1.0 };
        let l = VirtualLayout::new(
            vec![a(), b(), c(), d2.clone()],
            vec![p(&a(), 0, 0), p(&b(), 1920, -180), p(&c(), 4480, 0), p(&d2, 6400, 0)],
        );
        let mut r = InputRouter::new(l, "game", vp(100, 100));
        r.resync(3000, 500);
        assert!(!r.on_mouse_move(3001, 500).block);
        assert_eq!(r.active_pc_id(), "game");
    }

    #[test]
    fn same_point_away_from_edge_passes() {
        let mut r = new_router();
        r.on_mouse_move(500, 500);
        assert!(!r.on_mouse_move(500, 500).block);
        assert_eq!(r.active_pc_id(), "game");
    }

    #[test]
    fn remote_move_sends_cursor_move() {
        let (mut r, _) = cross_to_a();
        let res = r.on_mouse_move(1270, 720);
        assert!(res.block);
        assert_eq!(single(&res.out), &mv(1909, 320));
    }

    #[test]
    fn remote_move_back_onto_host_unparks_and_releases() {
        let (mut r, _) = cross_to_a();
        let res = r.on_mouse_move(1285, 720);
        assert!(res.block);
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(res.out, release_cursor());
        assert!(res.local.contains(&unpark(4, 500)));
    }

    #[test]
    fn returning_onto_host_edge_does_not_bounce_back() {
        // Coming back from A by 1px lands on B's left edge pixel; the echo of our own SetCursorPos must not push back out.
        let (mut r, _) = cross_to_a();
        let back = r.on_mouse_move(1281, 720);
        assert!(back.local.contains(&unpark(0, 500)));
        assert!(!r.on_mouse_move(0, 500).block);
        assert_eq!(r.active_pc_id(), "game");
        r.on_mouse_move(0, 500);
        r.on_mouse_move(0, 500);
        r.on_mouse_move(0, 500);
        assert_eq!(r.active_pc_id(), "stream");
    }

    #[test]
    fn remote_to_other_remote_monitor_across_host_goes_through_host() {
        let (mut r, _) = cross_to_a();
        r.on_mouse_move(1290, 720);
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(layout().monitor_at(r.position()).unwrap().info.pc_id, "game");
    }

    #[test]
    fn host_to_right_remote_enters_c() {
        let mut r = new_router();
        r.on_mouse_move(2559, 500);
        let res = r.on_mouse_move(2560, 500);
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&res.out), &M::CursorEnter { os_x: 1920, os_y: 320 }); // C's own OS origin is 1920,0
    }

    #[test]
    fn crossing_with_held_key_releases_on_leaving_side() {
        let mut r = new_router();
        assert!(!r.on_key(0x1D, false, true, 0).block);
        r.on_mouse_move(0, 500);
        let cross = r.on_mouse_move(-1, 500);
        assert!(release_keys(&cross).contains(&(0x1D, false)));
        let up = r.on_key(0x1D, false, false, 0);
        assert!(up.block && up.out.is_empty());
    }

    #[test]
    fn remote_keys_and_buttons_are_forwarded() {
        let (mut r, _) = cross_to_a();
        assert_eq!(single(&r.on_key(0x1E, false, true, 0).out), &key(0x1E, true, 0));
        assert_eq!(single(&r.on_key(0x72, false, true, 0x15).out), &key(0x72, true, 0x15)); // 한/영 keeps its VK
        assert_eq!(single(&r.on_key(0x1E, false, false, 0).out), &key(0x1E, false, 0));
        assert_eq!(single(&r.on_button(Left, true).out), &M::MouseButton { button: Left, down: true });
        assert_eq!(single(&r.on_wheel(false, 120).out), &M::MouseWheel { horizontal: false, delta: 120 });
    }

    #[test]
    fn quick_switch_releases_keys_held_on_the_host() {
        // Game PC was locked (no hooks): the service reports Ctrl and right Alt as held before switching.
        let mut r = new_router();
        r.on_key(0x1D, false, true, 0);
        r.on_key(0x38, true, true, 0);
        let res = r.cycle(&two());
        let mut keys = release_keys(&res);
        keys.sort();
        assert_eq!(keys, vec![(0x1D, false), (0x38, true)]);
        assert!(r.on_key(0x1D, false, false, 0).block); // the real key-up later stays away from the stream PC
    }

    #[test]
    fn quick_switch_returns_to_last_position() {
        let (mut r, _) = cross_to_a();
        r.on_mouse_move(1280 - 919, 720 - 20); // A at virtual (1000,300)
        let back = r.cycle(&two());
        assert_eq!(r.active_pc_id(), "game");
        assert!(back.local.contains(&unpark(0, 500)));
        let again = r.cycle(&two());
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&again.out), &M::CursorEnter { os_x: 1000, os_y: 300 });
    }

    #[test]
    fn quick_switch_no_remote_does_nothing() {
        let mut r = InputRouter::new(VirtualLayout::new(vec![b()], vec![]), "game", vp(5, 5));
        let res = r.cycle(&two());
        assert_eq!(r.active_pc_id(), "game");
        assert!(res.out.is_empty());
    }

    #[test]
    fn disconnect_while_remote_returns_to_host() {
        let (mut r, _) = cross_to_a();
        let res = r.on_disconnected("stream");
        assert_eq!(r.active_pc_id(), "game");
        assert!(res.out.is_empty());
        assert!(res.local.contains(&unpark(0, 500)));
        // With the receiver gone, the left edge no longer crosses.
        r.on_mouse_move(0, 500);
        assert!(!r.on_mouse_move(-1, 500).block);
    }

    #[test]
    fn layout_changed_active_monitor_removed_moves_to_host() {
        let (mut r, _) = cross_to_a();
        let without_a = VirtualLayout::new(vec![b(), c()], vec![p(&b(), 1920, -180), p(&c(), 4480, 0)]);
        let res = r.on_layout_changed(without_a);
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(res.out, release_cursor());
        assert!(res.local.contains(&unpark(0, 500)));
    }

    #[test]
    fn monitor_removed_while_remote_returns_home() {
        // Every monitor of the remote PC is gone from the new layout.
        let (mut r, _) = cross_to_a();
        let host_only = VirtualLayout::new(vec![b()], vec![p(&b(), 1920, -180)]);
        let res = r.on_layout_changed(host_only);
        assert_eq!(r.active_pc_id(), "game");
        assert!(!r.is_remote());
        assert_eq!(res.out, release_cursor());
        assert!(res.local.contains(&unpark(0, 500)));
    }

    #[test]
    fn remote_lock_follows_stream_windows_layout_across_its_monitors() {
        let (mut r, _) = cross_to_a(); // A at OS (1919,320), park (1280,720)
        assert!(r.toggle_remote_lock());
        let res = r.on_mouse_move(1285, 720); // push right: into C, not the game monitor
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&res.out), &mv(1924, 320));
        assert_eq!(single(&r.on_mouse_move(1270, 720).out), &mv(1914, 320)); // and back into A
    }

    #[test]
    fn remote_lock_keeps_edge_assist_off() {
        let mut l = layout();
        l.edge_assist = false;
        l.monitors.iter_mut().filter(|m| m.info.key() == c().key()).for_each(|m| m.info.os_y = 1000); // C hangs 1000 px lower in Windows
        let mut r = InputRouter::new(l, "game", vp(5, 500));
        r.switch_to("stream"); // middle of A
        r.toggle_remote_lock();
        r.on_mouse_move(1280 + 1500, 720);
        assert_eq!(r.position(), vp(1919, 540));
    }

    #[test]
    fn remote_lock_clamps_at_stream_desktop_edge() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        r.on_mouse_move(1280 - 1919, 720); // to A's left edge
        assert_eq!(single(&r.on_mouse_move(1270, 720).out), &mv(0, 320));
        assert_eq!(r.active_pc_id(), "stream");
    }

    #[test]
    fn remote_lock_unlock_keeps_position_on_virtual_layout() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        r.on_mouse_move(1285, 720); // now on C at OS (1924,320) = virtual (4484,320)
        r.toggle_remote_lock();
        assert_eq!(r.position(), vp(4484, 320));
        r.cycle(&two());
        assert_eq!(single(&r.cycle(&two()).out), &M::CursorEnter { os_x: 1924, os_y: 320 });
    }

    #[test]
    fn remote_lock_quick_switch_leaves_and_unlocks() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        let res = r.cycle(&two());
        assert!(res.out.contains(&("stream".into(), M::CursorLeave)));
        assert_eq!(r.active_pc_id(), "game");
        assert!(!r.remote_locked());
        r.cycle(&two()); // back to the stream PC: its lock is not restored
        assert_eq!(r.active_pc_id(), "stream");
        assert!(!r.remote_locked());
    }

    #[test]
    fn remote_lock_on_host_does_nothing() {
        let mut r = new_router();
        assert!(!r.toggle_remote_lock());
        assert!(!r.remote_locked());
    }

    #[test]
    fn remote_lock_cleared_when_cursor_is_sent_home() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        r.on_session_interrupted();
        assert_eq!(r.active_pc_id(), "game");
        assert!(!r.remote_locked());
    }

    // ---- dragging on the stream PC follows its own Windows layout ----

    #[test]
    fn remote_drag_crosses_to_other_stream_monitor() {
        let (mut r, _) = cross_to_a();
        r.on_button(Left, true);
        let res = r.on_mouse_move(1285, 720); // push right while dragging: into C, not the game monitor
        assert_eq!(single(&res.out), &mv(1924, 320));
        assert_eq!(r.active_pc_id(), "stream");
        assert!(!r.remote_locked()); // no lock icon for a drag
    }

    #[test]
    fn remote_drag_release_returns_to_desk_layout() {
        let (mut r, _) = cross_to_a();
        r.on_button(Left, true);
        r.on_mouse_move(1285, 720); // on C at OS (1924,320)
        r.on_button(Left, false);
        assert_eq!(r.position(), vp(4484, 320));
        r.on_mouse_move(1270, 720); // left from C's edge now reaches the game monitor again
        assert_eq!(r.active_pc_id(), "game");
    }

    #[test]
    fn no_button_still_crosses_to_game() {
        let (mut r, _) = cross_to_a();
        r.on_mouse_move(1285, 720);
        assert_eq!(r.active_pc_id(), "game");
    }

    #[test]
    fn drag_while_locked_release_keeps_lock() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        r.on_button(Left, true);
        r.on_button(Left, false);
        assert!(r.remote_locked());
        assert_eq!(single(&r.on_mouse_move(1285, 720).out), &mv(1924, 320));
    }

    #[test]
    fn lock_during_drag_stays_locked_after_release() {
        let (mut r, _) = cross_to_a();
        r.on_button(Left, true);
        assert!(r.toggle_remote_lock());
        r.on_button(Left, false);
        assert!(r.remote_locked());
        assert_eq!(single(&r.on_mouse_move(1285, 720).out), &mv(1924, 320));
        assert!(!r.toggle_remote_lock());
    }

    #[test]
    fn unlock_during_drag_keeps_dragging_in_stream_layout() {
        let (mut r, _) = cross_to_a();
        r.toggle_remote_lock();
        r.on_button(Left, true);
        assert!(!r.toggle_remote_lock()); // unlocked with the window still held
        assert!(!r.remote_locked());
        assert_eq!(single(&r.on_mouse_move(1285, 720).out), &mv(1924, 320)); // not dropped on the game PC
        r.on_button(Left, false);
        assert_eq!(r.position(), vp(4484, 320)); // desk layout after the release
    }

    #[test]
    fn drag_blocks_quick_switch() {
        let (mut r, _) = cross_to_a();
        r.on_button(Left, true);
        let res = r.cycle(&two());
        assert!(res.block && res.out.is_empty());
        assert_eq!(r.active_pc_id(), "stream");
    }

    #[test]
    fn drag_cleared_when_cursor_is_sent_home() {
        let (mut r, _) = cross_to_a();
        r.on_button(Left, true);
        r.on_session_interrupted();
        assert_eq!(r.active_pc_id(), "game");
        r.on_mouse_move(0, 500);
        r.on_mouse_move(-1, 500); // back into A, no button held
        assert_eq!(r.active_pc_id(), "stream");
        r.on_mouse_move(1285, 720);
        assert_eq!(r.active_pc_id(), "game"); // desk layout again: right of A is the game monitor
    }

    // ---- several receivers: A(stream1) | B(game) | C(stream2) | D(pc3) ----

    fn four() -> Vec<String> { ["game", "stream1", "stream2", "pc3"].map(String::from).to_vec() }

    /// Enters C (stream2) from the game PC's right edge at virtual (4480,320); park (1280,720).
    fn in_c() -> InputRouter {
        let mut r = InputRouter::new(layout4(), "game", vp(100, 100));
        r.on_mouse_move(2559, 500);
        r.on_mouse_move(2560, 500);
        assert_eq!(r.active_pc_id(), "stream2");
        r
    }

    #[test]
    fn crosses_between_two_receivers() {
        let mut r = in_c();
        let res = r.on_mouse_move(1280 + 1920, 720); // C is 1920 wide: one past its right edge is D
        assert!(res.block);
        assert_eq!(r.active_pc_id(), "pc3");
        assert_eq!(res.out, vec![to("stream2", M::ReleaseAll), to("stream2", M::CursorLeave), to("pc3", M::CursorEnter { os_x: 0, os_y: 320 })]);
        assert!(!res.local.iter().any(|a| matches!(a, LocalAction::UnparkAndShow { .. } | LocalAction::ParkAndHide { .. })));
        assert_eq!(r.park_point(), (1280, 720)); // the game PC's cursor stays parked
        assert_eq!(r.on_mouse_move(1290, 720).out, vec![to("pc3", M::CursorMove { os_x: 10, os_y: 320 })]);
    }

    #[test]
    fn crossing_between_receivers_forgets_held_keys() {
        let mut r = in_c();
        r.on_key(0x1D, false, true, 0);
        r.on_mouse_move(1280 + 1920, 720);
        let up = r.on_key(0x1D, false, false, 0);
        assert!(up.block && up.out.is_empty()); // the key-up stays away from pc3
    }

    #[test]
    fn no_cross_between_receivers_mid_drag() {
        let mut r = in_c();
        r.on_button(Left, true);
        let res = r.on_mouse_move(1280 + 1920, 720);
        assert_eq!(r.active_pc_id(), "stream2");
        assert_eq!(res.out, vec![to("stream2", M::CursorMove { os_x: 1919, os_y: 320 })]);
    }

    #[test]
    fn locked_on_a_receiver_does_not_cross_to_the_next() {
        let mut r = in_c();
        assert!(r.toggle_remote_lock());
        let res = r.on_mouse_move(1280 + 1920, 720); // past C's right edge, where D touches it
        assert_eq!(r.active_pc_id(), "stream2");
        assert_eq!(res.out, vec![to("stream2", M::CursorMove { os_x: 1919, os_y: 320 })]);
    }

    #[test]
    fn cycle_visits_in_order_and_skips_offline() {
        let mut l = layout4();
        l.monitors.retain(|m| m.info.pc_id != "stream2");
        let mut r = InputRouter::new(l, "game", vp(100, 100));
        let res = r.cycle(&four());
        assert_eq!(r.active_pc_id(), "stream1");
        assert_eq!(res.out, vec![to("stream1", M::CursorEnter { os_x: 960, os_y: 540 })]);
        let res = r.cycle(&four());
        assert_eq!(r.active_pc_id(), "pc3");
        assert_eq!(res.out, vec![to("stream1", M::ReleaseAll), to("stream1", M::CursorLeave), to("pc3", M::CursorEnter { os_x: 960, os_y: 540 })]);
        let res = r.cycle(&four());
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(res.out, vec![to("pc3", M::ReleaseAll), to("pc3", M::CursorLeave)]);
        assert!(res.local.contains(&unpark(100, 100)));
    }

    #[test]
    fn cycle_with_two_pcs_equals_old_quick_switch() {
        // Old quick_switch: host -> the first remote PC's last spot (or its first monitor's center) -> host.
        let mut r = new_router();
        let go = r.cycle(&two());
        assert_eq!(r.active_pc_id(), "stream");
        assert_eq!(single(&go.out), &M::CursorEnter { os_x: 960, os_y: 540 });
        assert!(go.local.contains(&LocalAction::ParkAndHide { os_x: 1280, os_y: 720 }));
        let back = r.cycle(&two());
        assert_eq!(r.active_pc_id(), "game");
        assert_eq!(back.out, release_cursor());
        assert!(back.local.contains(&unpark(100, 100)));
    }

    #[test]
    fn cycle_with_nowhere_to_go_does_nothing() {
        let mut r = new_router();
        let res = r.cycle(&["game".to_string(), "gone".to_string()]);
        assert_eq!(r.active_pc_id(), "game");
        assert!(res.out.is_empty());
    }

    #[test]
    fn switch_to_returns_to_last_spot() {
        let mut r = in_c();
        r.on_mouse_move(1280 + 100, 720 + 10); // C at virtual (4580,330) = OS (100,330)
        let res = r.switch_to("pc3");
        assert_eq!(r.active_pc_id(), "pc3");
        assert_eq!(res.out, vec![to("stream2", M::ReleaseAll), to("stream2", M::CursorLeave), to("pc3", M::CursorEnter { os_x: 960, os_y: 540 })]);
        let res = r.switch_to("stream2");
        assert_eq!(res.out, vec![to("pc3", M::ReleaseAll), to("pc3", M::CursorLeave), to("stream2", M::CursorEnter { os_x: 100, os_y: 330 })]);
        let home = r.switch_to("game");
        assert_eq!(r.active_pc_id(), "game");
        assert!(home.local.contains(&unpark(2559, 500)));
    }

    #[test]
    fn switch_to_current_pc_does_nothing() {
        let mut r = in_c();
        let res = r.switch_to("stream2");
        assert!(res.out.is_empty() && res.local.is_empty());
        assert_eq!(r.active_pc_id(), "stream2");
        let mut h = InputRouter::new(layout4(), "game", vp(100, 100));
        assert_eq!(h.switch_to("game"), RouterResult::pass());
        assert_eq!(h.switch_to("unknown"), RouterResult::pass()); // no monitor: nowhere to go
    }

    #[test]
    fn switch_to_mid_drag_is_swallowed() {
        let mut r = in_c();
        r.on_button(Left, true);
        assert_eq!(r.switch_to("pc3"), RouterResult::swallow());
        assert_eq!(r.active_pc_id(), "stream2");
    }

    #[test]
    fn disconnect_of_other_pc_keeps_cursor() {
        let mut r = in_c();
        let res = r.on_disconnected("pc3");
        assert_eq!(r.active_pc_id(), "stream2");
        assert!(res.out.is_empty() && res.local.is_empty());
        assert_eq!(r.on_mouse_move(1280 + 1920, 720).out, vec![to("stream2", M::CursorMove { os_x: 1919, os_y: 320 })]); // D is gone
        assert_eq!(r.switch_to("pc3"), RouterResult::pass());
    }

    #[test]
    fn disconnect_of_active_pc_returns_home() {
        let mut r = in_c();
        let res = r.on_disconnected("stream2");
        assert_eq!(r.active_pc_id(), "game");
        assert!(res.out.is_empty());
        assert!(res.local.contains(&unpark(2559, 500)));
        // stream1 is still reachable on the left
        r.on_mouse_move(0, 500);
        r.on_mouse_move(-1, 500);
        assert_eq!(r.active_pc_id(), "stream1");
    }

    #[test]
    fn lock_then_cycle_unlocks_and_moves() {
        let mut r = in_c();
        assert!(r.toggle_remote_lock());
        let res = r.cycle(&four());
        assert_eq!(r.active_pc_id(), "pc3");
        assert!(!r.remote_locked());
        assert_eq!(res.out, vec![to("stream2", M::ReleaseAll), to("stream2", M::CursorLeave), to("pc3", M::CursorEnter { os_x: 960, os_y: 540 })]);
        r.on_mouse_move(1270, 720); // pc3's monitor follows the desk layout again: left of D is C
        assert_eq!(r.active_pc_id(), "pc3");
    }
}
