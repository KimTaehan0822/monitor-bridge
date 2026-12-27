//! The settings window (C# `SettingsForm` in the new look). Nothing is applied before 저장; `show` returns the new
//! settings and the tray saves them (ruling R10). Only the theme is previewed live, and only in this window.

use crate::host::PcStatus;
use crate::ui::{FoundPc, MapPc, PcRow, SettingsWindow, Theme, Tile};
use crate::windows_view::{ListFn, PendingShown, RemoveFn};
use mb_core::config::app_config::PORT_TOO_HIGH;
use mb_core::config::{validate_pcs, AppConfig, Hotkey, PcConfig, Role};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::layout::monitor_info::{MonitorInfo, PlacedMonitor, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use mb_core::peers::Peer;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MAX_FILE_LIMIT_MB: i32 = 100_000;
pub const MAX_SPEED_MBPS: i32 = 1_000;
/// The hotkey box number of "전송 속도 바꾸기 키" (0 lock, 1 quick switch, 2 + n the PC table's row n).
pub(crate) const SPEED_KEY: i32 = -1;
pub(crate) const KEY_CLASH: &str = "단축키가 겹쳐요. 서로 다른 키로 정해 주세요.";
const FULL: &str = "메인컴 말고 3대까지 연결할 수 있어요.";
const NOT_FOUND: &str = "찾지 못했어요. 수신 PC에서 Monitor Bridge가 켜져 있는지 확인하고 주소를 직접 넣어 주세요.";
const NO_PENDING: &str = "복사한 파일이 없어요. 파일을 복사(Ctrl+C)하면 여기에 보여요.";
const FIND_WAIT: Duration = Duration::from_millis(1500);

/// Each PC of the game PC's table: address, how it is doing, pc_id once seen (`HostService::pc_statuses`).
pub type PcStatuses = Vec<(String, PcStatus, Option<String>)>;
/// (name, address) of each PC that answered "네트워크에서 찾기".
pub type Found = Vec<(String, String)>;
/// "네트워크에서 찾기" on a port.
pub type Finder = Arc<dyn Fn(u16) -> Found + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
    #[default]
    Dark,
    Light,
    /// Follows the Windows app mode, also while a window is open.
    System,
}

impl ThemeChoice {
    pub fn is_dark(self) -> bool {
        match self {
            ThemeChoice::Dark => true,
            ThemeChoice::Light => false,
            ThemeChoice::System => mb_win::dark_title::system_dark(),
        }
    }
    fn index(self) -> i32 {
        self as i32
    }
    fn from_index(i: i32) -> Self {
        match i {
            1 => ThemeChoice::Light,
            2 => ThemeChoice::System,
            _ => ThemeChoice::Dark,
        }
    }
}

/// What the C# form read live from the running app while it was open, plus facts the window shows.
pub struct SettingsLive {
    pub peer_limit_mb: Box<dyn Fn() -> Option<i32>>,
    pub peer_speed_mbps: Box<dyn Fn() -> Option<i32>>,
    /// Fast transfer is on now (`App.fast`): the speed warning compares the value of the mode in use.
    pub fast: Box<dyn Fn() -> bool>,
    pub progress: Box<dyn Fn() -> Option<TransferProgress>>,
    pub connected: Box<dyn Fn() -> bool>,
    /// True while a hotkey box waits for a key: the game PC must not act on its own hotkeys then.
    pub capturing: Box<dyn Fn(bool)>,
    pub is_admin: bool,
    /// The game PC's layout including the stream PC's monitors (`HostService::layout`); `None` on the stream PC.
    pub layout: Option<VirtualLayout>,
    pub host_pc_id: String,
    /// The game PC's PCs as it is doing with them now; empty on the stream PC.
    pub pc_statuses: Box<dyn Fn() -> PcStatuses>,
    /// Monitors of PCs that left this run, at their kept spot (`HostService::away_monitors`).
    pub away: Vec<PlacedMonitor>,
    pub find: Finder,
    /// The UAC helper service is installed (it lives outside AppConfig).
    pub uac_helper: bool,
    pub stream_deck_present: bool,
    pub theme: ThemeChoice,
    /// Stream PC: "이 PC의 IP: …" so the user can type it on the game PC. Empty hides it.
    pub local_addresses: String,
    pub version: String,
    /// A receiver: the main PC's name from its PC list ("메인컴" until it has one).
    pub main_name: String,
    /// The copied-file list for the 파일 tab (`ClipboardSync::list_view`) and its 빼기 (`remove_item`).
    pub list: Box<ListFn>,
    pub remove: Box<RemoveFn>,
}

impl Default for SettingsLive {
    fn default() -> Self {
        Self {
            peer_limit_mb: Box::new(|| None),
            peer_speed_mbps: Box::new(|| None),
            fast: Box::new(|| false),
            progress: Box::new(|| None),
            connected: Box::new(|| false),
            capturing: Box::new(|_| {}),
            is_admin: true,
            layout: None,
            host_pc_id: String::new(),
            pc_statuses: Box::new(Vec::new),
            away: Vec::new(),
            find: Arc::new(find_pcs),
            uac_helper: false,
            stream_deck_present: false,
            theme: ThemeChoice::Dark,
            local_addresses: String::new(),
            version: String::new(),
            main_name: "메인컴".into(),
            list: Box::new(|| None),
            remove: Box::new(|_, _, _| {}),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Saved {
    pub config: AppConfig,
    /// The UAC prompt switch; the caller installs or removes the helper service.
    pub uac_helper: bool,
    /// The caller stores it and applies it to the other windows.
    pub theme: ThemeChoice,
}

#[derive(Debug, Clone)]
pub enum Outcome {
    Saved(Saved),
    Cancelled,
    /// Closed with "관리자 권한으로 다시 켜기": nothing is saved, the caller restarts the app.
    RestartAsAdmin,
    /// Closed with "종료": nothing is saved, the caller ends the app.
    Exit,
}

/// The editable values as the window holds them (numbers as typed).
#[derive(Debug, Clone, PartialEq)]
struct Form {
    host: bool,
    /// The PC table (game PC), as typed.
    pcs: Vec<PcConfig>,
    port: String,
    /// Empty = automatic (the port + 1).
    file_port: String,
    password: String,
    enhanced: bool,
    hide_cursor: bool,
    lock_key: String,
    quick_key: String,
    speed_key: String,
    start_locked: bool,
    edge_assist: bool,
    file_limit: String,
    speed: String,
    fast_speed: String,
    auto_start: bool,
    stream_deck: bool,
    uac_helper: bool,
    theme: ThemeChoice,
    pc_name: String,
}

/// Which role-dependent items show (C# `ApplyRole`).
#[derive(Debug, PartialEq)]
struct Visible {
    address: bool,
    hotkeys: bool,
    layout: bool,
    hide_cursor: bool,
    uac: bool,
}

/// Digits as a NumericUpDown would keep them: clamped into range; empty or unreadable text keeps `before`
/// (the value the window opened with), as NumericUpDown reverts to its last value.
fn num(s: &str, min: i32, max: i32, before: &str) -> i32 {
    let s = s.trim();
    match s.parse::<i64>() {
        Ok(v) => v.clamp(min as i64, max as i64) as i32,
        Err(_) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => max, // too many digits
        Err(_) => before.parse().unwrap_or(min),
    }
}

/// .NET "N0": thousands separated by commas.
pub(crate) fn n0(v: i32) -> String {
    let digits = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0 {
        out.insert(0, '-');
    }
    out
}

/// How a key in the hotkey box is shown (C# `HotkeyBox.Pretty`).
fn pretty(s: &str) -> String {
    s.split('+')
        .map(|p| match p {
            "Oem3" => "`".to_string(),
            "Oem5" => "\\".to_string(),
            "OemMinus" => "-".to_string(),
            "Oemplus" => "=".to_string(),
            "Oemcomma" => ",".to_string(),
            "OemPeriod" => ".".to_string(),
            "Scroll" => "Scroll Lock".to_string(),
            _ if p.len() == 2 && p.starts_with('D') && p.as_bytes()[1].is_ascii_digit() => p[1..].to_string(),
            _ => p.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// What a key press in the hotkey box does (C# `HotkeyBox.ProcessCmdKey`).
#[derive(Debug, PartialEq)]
enum Capture {
    /// Esc: keep the old key, stop waiting.
    Cancel,
    /// Backspace or Delete alone: the key is not used.
    Clear,
    /// A modifier alone: keep waiting.
    Wait,
    Set(String),
    /// Shown in the box while it keeps waiting.
    Unusable(String),
}

/// Slint key text (letters, or the private-use codes of `Key`) as the System.Windows.Forms.Keys name.
fn key_name(t: &str) -> String {
    let mut cs = t.chars();
    let (Some(c), None) = (cs.next(), cs.next()) else { return t.to_string() };
    let s = match c {
        'a'..='z' | 'A'..='Z' => return c.to_ascii_uppercase().to_string(),
        '0'..='9' => return format!("D{c}"),
        // Shifted digits and punctuation on a US / Korean layout name the same key.
        ')' => "D0", '!' => "D1", '@' => "D2", '#' => "D3", '$' => "D4",
        '%' => "D5", '^' => "D6", '&' => "D7", '*' => "D8", '(' => "D9",
        '`' | '~' => "Oem3", '-' | '_' => "OemMinus", '=' | '+' => "Oemplus",
        '\\' | '|' => "Oem5", ',' | '<' => "Oemcomma", '.' | '>' => "OemPeriod",
        ' ' => "Space", '\n' => "Enter", '\u{7f}' => "Delete", '\u{8}' => "Back", '\u{14}' => "CapsLock",
        '\u{F700}' => "Up", '\u{F701}' => "Down", '\u{F702}' => "Left", '\u{F703}' => "Right",
        '\u{F704}'..='\u{F71B}' => return format!("F{}", c as u32 - 0xF703),
        '\u{F727}' => "Insert", '\u{F729}' => "Home", '\u{F72B}' => "End",
        '\u{F72C}' => "PageUp", '\u{F72D}' => "PageDown", '\u{F72F}' => "Scroll", '\u{F730}' => "Pause",
        _ => return c.to_string(),
    };
    s.to_string()
}

fn capture(text: &str, ctrl: bool, alt: bool, shift: bool) -> Capture {
    match text {
        "\u{1b}" => return Capture::Cancel,
        "\u{8}" | "\u{7f}" if !ctrl && !alt && !shift => return Capture::Clear,
        // Shift, Ctrl, Alt, AltGr, right Shift/Ctrl, Win keys, Tab.
        "\u{10}" | "\u{11}" | "\u{12}" | "\u{13}" | "\u{15}" | "\u{16}" | "\u{17}" | "\u{18}" | "\t" | "\u{19}" => return Capture::Wait,
        _ => {}
    }
    let mut parts = Vec::new();
    if ctrl { parts.push("Ctrl".to_string()); }
    if alt { parts.push("Alt".to_string()); }
    if shift { parts.push("Shift".to_string()); }
    parts.push(key_name(text));
    let s = parts.join("+");
    match Hotkey::parse(&s) {
        Some(h) => Capture::Set(h.to_string()),
        None => Capture::Unusable(format!("{s} 키는 쓸 수 없어요")),
    }
}

/// A monitor on the layout editor (C# `LayoutCanvas.Item`).
#[derive(Debug, Clone)]
struct Item {
    info: MonitorInfo,
    label: String,
    x: i32,
    y: i32,
    /// Colour: 0 the game PC, 1..3 the receiving PCs in table order.
    pc: i32,
    /// Its PC left this run: drawn dashed at its last spot.
    offline: bool,
}

impl Item {
    fn intersects(&self, o: &Item) -> bool {
        self.x < o.x + o.info.width && o.x < self.x + self.info.width && self.y < o.y + o.info.height && o.y < self.y + self.info.height
    }
}

/// Layout editor state (C# `LayoutCanvas`): selection, drag, snap, overlap, and the part of the desk in view.
struct Canvas {
    items: Vec<Item>,
    /// Last monitor pressed: the arrow keys move it.
    selected: Option<usize>,
    /// (item, pointer at press, item position at press, scale)
    drag: Option<(usize, (f32, f32), (i32, i32), f32)>,
    /// (pointer at press, center at press, scale)
    pan: Option<((f32, f32), (f32, f32), f32)>,
    bounds: (i32, i32, i32, i32),
    /// 1 = the whole desk (`bounds`) in view.
    zoom: f32,
    /// Desk point in the middle of the view.
    center: (f32, f32),
}

impl Canvas {
    const MAX_ZOOM: f32 = 20.0;

    /// `who`: a receiving PC's name and colour by pc_id. `away`: monitors of PCs that left, drawn after the others.
    fn new(layout: &VirtualLayout, host_pc_id: &str, who: &dyn Fn(&str) -> (String, i32), away: &[PlacedMonitor]) -> Canvas {
        let mut groups: Vec<(String, bool, Vec<&PlacedMonitor>)> = Vec::new();
        let live = layout.monitors.iter().map(|m| (m, false));
        for (m, offline) in live.chain(away.iter().map(|m| (m, true))) {
            match groups.iter_mut().find(|(id, _, _)| *id == m.info.pc_id) {
                Some((_, _, g)) => g.push(m),
                None => groups.push((m.info.pc_id.clone(), offline, vec![m])),
            }
        }
        let mut items = Vec::new();
        for (id, offline, mut g) in groups {
            g.sort_by_key(|m| (m.info.os_x, m.info.os_y));
            let (name, pc) = if id == host_pc_id { ("메인컴".to_string(), 0) } else { who(&id) };
            for (n, m) in g.into_iter().enumerate() {
                items.push(Item { info: m.info.clone(), label: format!("{name} {}", n + 1), x: m.x, y: m.y, pc, offline });
            }
        }
        let mut c = Canvas { items, selected: None, drag: None, pan: None, bounds: (0, 0, 1, 1), zoom: 1.0, center: (0.0, 0.0) };
        c.show_all();
        c
    }

    fn show_all(&mut self) {
        self.bounds = self.fit();
        let (x0, y0, x1, y1) = self.bounds;
        self.zoom = 1.0;
        self.center = ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0);
    }

    /// Zooms around the pointer. `delta`: 60 per wheel notch, up = closer. All the way out shows the whole desk again.
    fn wheel(&mut self, delta: f32, mx: f32, my: f32, scale: f32, ox: f32, oy: f32) {
        let zoom = (self.zoom * 1.25f32.powf(delta / 60.0)).min(Self::MAX_ZOOM);
        if zoom <= 1.0 {
            return self.show_all();
        }
        let k = self.zoom / zoom;
        let (vx, vy) = ((mx - ox) / scale, (my - oy) / scale);
        self.center = (vx + (self.center.0 - vx) * k, vy + (self.center.1 - vy) * k);
        self.zoom = zoom;
    }

    fn fit(&self) -> (i32, i32, i32, i32) {
        let min_x = self.items.iter().map(|i| i.x).min().unwrap_or(0);
        let min_y = self.items.iter().map(|i| i.y).min().unwrap_or(0);
        let max_x = self.items.iter().map(|i| i.x + i.info.width).max().unwrap_or(1);
        let max_y = self.items.iter().map(|i| i.y + i.info.height).max().unwrap_or(1);
        (min_x, min_y, max_x, max_y)
    }

    fn overlaps(&self, i: usize) -> bool {
        self.items.iter().enumerate().any(|(j, o)| j != i && self.items[i].intersects(o))
    }

    fn has_overlap(&self) -> bool {
        (0..self.items.len()).any(|i| self.overlaps(i))
    }

    fn placements(&self) -> Vec<Placement> {
        self.items.iter().map(|i| Placement { key: i.info.key(), x: i.x, y: i.y }).collect()
    }

    fn press(&mut self, mx: f32, my: f32, scale: f32, ox: f32, oy: f32) {
        let (vx, vy) = ((mx - ox) / scale, (my - oy) / scale);
        let on = |i: &Item| vx >= i.x as f32 && vx < (i.x + i.info.width) as f32 && vy >= i.y as f32 && vy < (i.y + i.info.height) as f32;
        // The selected monitor is drawn on top, so it is hit first.
        self.selected = self.selected.filter(|i| on(&self.items[*i])).or_else(|| self.items.iter().rposition(on));
        self.drag = self.selected.map(|i| (i, (mx, my), (self.items[i].x, self.items[i].y), scale));
        self.pan = self.selected.is_none().then_some(((mx, my), self.center, scale));
    }

    /// Moves the pressed monitor, or the view when the press was on the empty desk.
    fn drag_to(&mut self, mx: f32, my: f32, snap: bool) -> bool {
        if let Some(((px, py), (cx, cy), scale)) = self.pan {
            self.center = (cx - (mx - px) / scale, cy - (my - py) / scale);
            return true;
        }
        let Some((i, (px, py), (sx, sy), scale)) = self.drag else { return false };
        let mut x = sx + ((mx - px) / scale).round() as i32;
        let mut y = sy + ((my - py) / scale).round() as i32;
        if snap {
            let others: Vec<PlacedMonitor> = self
                .items
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, o)| PlacedMonitor { info: o.info.clone(), x: o.x, y: o.y })
                .collect();
            let it = &self.items[i];
            // Snap distance is ~8 screen pixels whatever the zoom.
            (x, y) = VirtualLayout::snap(x, y, it.info.width, it.info.height, &others, (8.0 / scale) as i32);
        }
        self.items[i].x = x;
        self.items[i].y = y;
        true
    }

    /// True if a monitor was being moved.
    fn release(&mut self) -> bool {
        self.pan = None;
        self.drag.take().is_some()
    }

    /// Arrow keys: exact pixels, no snapping. False if nothing is selected.
    fn nudge(&mut self, dx: i32, dy: i32) -> bool {
        let Some(i) = self.selected else { return false };
        self.items[i].x += dx;
        self.items[i].y += dy;
        true
    }

    /// Where the selected monitor is; empty if none.
    fn position(&self) -> String {
        self.selected.map(|i| &self.items[i]).map_or(String::new(), |i| format!("{} · 가로 {} · 세로 {}", i.label, i.x, i.y))
    }

    /// Drawing order puts the selected monitor on top.
    fn tiles(&self) -> Vec<Tile> {
        let mut order: Vec<usize> = (0..self.items.len()).filter(|i| Some(*i) != self.selected).collect();
        order.extend(self.selected);
        order
            .into_iter()
            .map(|i| {
                let it = &self.items[i];
                Tile {
                    x: it.x,
                    y: it.y,
                    w: it.info.width,
                    h: it.info.height,
                    label: it.label.clone().into(),
                    size: if it.offline { "연결 안 됨".into() } else { format!("{}×{}", it.info.width, it.info.height).into() },
                    pc: it.pc,
                    offline: it.offline,
                    bad: self.overlaps(i),
                    selected: Some(i) == self.selected,
                }
            })
            .collect()
    }
}

/// Everything the window edits, without the window (tested headless).
struct Settings {
    source: AppConfig,
    original: Form,
    form: Form,
    canvas: Option<Canvas>,
    original_placements: Vec<Placement>,
    /// What "네트워크에서 찾기" found: (name, address); `None` before a search.
    found: Option<Found>,
    finding: bool,
    /// A PC row's hotkey box message while it waits for a usable key.
    pc_msg: Option<(usize, String)>,
    /// The 파일 tab's copied-file list as last shown.
    pending: PendingShown,
}

/// Host part (lower case) and port of an address, as the game PC dials it.
fn endpoint(address: &str, port: u16) -> (String, u16) {
    let (host, port) = Peer { name: String::new(), address: address.into(), hotkey: String::new() }.endpoint(port);
    (host.to_lowercase(), port)
}

/// The table row a status belongs to, by endpoint.
fn row_of(pcs: &[PcConfig], address: &str, port: u16) -> Option<usize> {
    pcs.iter().position(|p| endpoint(&p.address, port) == endpoint(address, port))
}

impl Settings {
    fn new(cfg: &AppConfig, live: &SettingsLive) -> Settings {
        let form = Form {
            host: cfg.role == Role::Host,
            pcs: cfg.pcs.clone(),
            port: cfg.port.clamp(1, 65535).to_string(),
            file_port: if (1..=65535).contains(&cfg.file_port) { cfg.file_port.to_string() } else { String::new() },
            password: cfg.password.clone(),
            enhanced: cfg.enhanced_security,
            hide_cursor: cfg.hide_receiver_cursor,
            lock_key: cfg.lock_hotkey.clone(),
            quick_key: cfg.quick_switch_hotkey.clone(),
            speed_key: cfg.speed_hotkey.clone(),
            start_locked: cfg.start_locked,
            edge_assist: cfg.edge_assist,
            file_limit: cfg.file_size_limit_mb.clamp(1, MAX_FILE_LIMIT_MB).to_string(),
            speed: cfg.file_speed_limit_mbps.clamp(0, MAX_SPEED_MBPS).to_string(),
            fast_speed: cfg.file_speed_fast_mbps.clamp(0, MAX_SPEED_MBPS).to_string(),
            auto_start: cfg.auto_start,
            stream_deck: cfg.stream_deck_plugin,
            uac_helper: live.uac_helper,
            theme: live.theme,
            pc_name: cfg.pc_name.clone(),
        };
        // Monitors are named and coloured after the table row of their PC (its pc_id as the game PC saw it).
        let port = cfg.port.clamp(1, 65535) as u16;
        let known: Vec<(String, usize)> =
            (live.pc_statuses)().into_iter().filter_map(|(a, _, id)| Some((id?, row_of(&cfg.pcs, &a, port)?))).collect();
        let who = |id: &str| match known.iter().find(|k| k.0 == id) {
            Some((_, i)) => (cfg.pcs[*i].name.clone(), *i as i32 + 1),
            None => ("서브컴퓨터".to_string(), 1),
        };
        let canvas = live.layout.as_ref().map(|l| Canvas::new(l, &live.host_pc_id, &who, &live.away));
        let original_placements = canvas.as_ref().map(|c| c.placements()).unwrap_or_default();
        Settings { source: cfg.clone(), original: form.clone(), form, canvas, original_placements, found: None, finding: false, pc_msg: None, pending: PendingShown::default() }
    }

    fn set_key(&mut self, which: i32, key: String) {
        match which {
            0 => self.form.lock_key = key,
            1 => self.form.quick_key = key,
            SPEED_KEY => self.form.speed_key = key,
            n => {
                if let Some(p) = self.form.pcs.get_mut((n - 2) as usize) {
                    p.hotkey = key;
                }
            }
        }
    }

    /// "+ PC 추가": false when the table is full.
    fn add_row(&mut self) -> bool {
        if self.form.pcs.len() >= AppConfig::MAX_PCS {
            return false;
        }
        self.form.pcs.push(PcConfig::default());
        true
    }

    fn remove_row(&mut self, i: usize) {
        if i < self.form.pcs.len() {
            self.form.pcs.remove(i);
            self.pc_msg = None;
        }
    }

    fn set_row(&mut self, i: usize, name: String, address: String) {
        if let Some(p) = self.form.pcs.get_mut(i) {
            p.name = name;
            p.address = address;
        }
    }

    fn add_note(&self) -> &'static str {
        if self.form.pcs.len() >= AppConfig::MAX_PCS { FULL } else { "" }
    }

    /// (name, address, already in the table) for each found PC.
    fn found_rows(&self) -> Vec<(String, String, bool)> {
        let port = self.port() as u16;
        let found = self.found.iter().flatten();
        found.map(|(n, a)| (n.clone(), a.clone(), row_of(&self.form.pcs, a, port).is_some())).collect()
    }

    /// Adds a found PC with its computer name; false when it is already there or the table is full.
    fn add_found(&mut self, i: usize) -> bool {
        let Some((name, address, false)) = self.found_rows().get(i).cloned() else { return false };
        if !self.add_row() {
            return false;
        }
        let last = self.form.pcs.len() - 1;
        self.set_row(last, name, address);
        true
    }

    fn find_message(&self) -> &'static str {
        match &self.found {
            _ if self.finding => "",
            Some(f) if f.is_empty() => NOT_FOUND,
            _ => "",
        }
    }

    /// How a row's PC is doing, matched by endpoint on the saved port (what the game PC dials).
    fn status_of(&self, address: &str, statuses: &PcStatuses) -> Option<PcStatus> {
        let port = self.source.port.clamp(1, 65535) as u16;
        statuses.iter().find(|(a, _, _)| endpoint(a, port) == endpoint(address, port)).map(|s| s.1)
    }

    fn rows(&self, statuses: &PcStatuses) -> Vec<PcRow> {
        let rows = self.form.pcs.iter().enumerate();
        rows.map(|(i, p)| {
            let (status, kind) = match self.status_of(&p.address, statuses) {
                Some(PcStatus::Connected) => ("연결됨", 1),
                Some(PcStatus::WrongPassword) => ("비밀번호가 달라요", 2),
                Some(PcStatus::ModeMismatch) => ("보안 모드가 달라요", 2),
                Some(PcStatus::NoAnswer) => ("응답 없음", 0),
                Some(PcStatus::DuplicateName) => ("이름이 같은 PC가 있어요", 2),
                None => ("-", 0), // not saved yet
            };
            let message = self.pc_msg.as_ref().filter(|(r, _)| *r == i).map(|(_, m)| m.as_str()).unwrap_or("");
            PcRow {
                name: p.name.as_str().into(),
                address: p.address.as_str().into(),
                hotkey: pretty(&p.hotkey).into(),
                message: message.into(),
                status: status.into(),
                status_kind: kind,
                pc: i as i32 + 1,
            }
        })
        .collect()
    }

    /// The connection map's receiving PCs (game PC): the table's rows.
    fn map_pcs(&self, statuses: &PcStatuses) -> Vec<MapPc> {
        if self.form.pcs.is_empty() {
            return vec![MapPc { name: "서브컴퓨터".into(), pc: 1, connected: false }];
        }
        let rows = self.form.pcs.iter().enumerate();
        rows.map(|(i, p)| MapPc {
            name: if p.name.trim().is_empty() { format!("PC {}", i + 1).into() } else { p.name.as_str().into() },
            pc: i as i32 + 1,
            connected: self.status_of(&p.address, statuses) == Some(PcStatus::Connected),
        })
        .collect()
    }

    fn port(&self) -> i32 {
        num(&self.form.port, 1, 65535, &self.original.port)
    }

    /// The file port typed: `None` when empty (automatic), `Some(0)` when it is not a port.
    fn file_port(&self) -> Option<i32> {
        let t = self.form.file_port.trim();
        (!t.is_empty()).then(|| t.parse::<u16>().ok().filter(|&p| p > 0).map_or(0, i32::from))
    }

    fn limit(&self) -> i32 {
        num(&self.form.file_limit, 1, MAX_FILE_LIMIT_MB, &self.original.file_limit)
    }

    fn speed(&self) -> i32 {
        num(&self.form.speed, 0, MAX_SPEED_MBPS, &self.original.speed)
    }

    fn fast_speed(&self) -> i32 {
        num(&self.form.fast_speed, 0, MAX_SPEED_MBPS, &self.original.fast_speed)
    }

    /// Writes numbers back as the window will keep them (after Enter or leaving the box).
    fn normalize_numbers(&mut self) {
        self.form.port = self.port().to_string();
        self.form.file_limit = self.limit().to_string();
        self.form.speed = self.speed().to_string();
        self.form.fast_speed = self.fast_speed().to_string();
    }

    fn visible(&self) -> Visible {
        let h = self.form.host;
        // Only the stream PC hides its own cursor; prompts on the game PC take its own mouse.
        Visible { address: h, hotkeys: h, layout: h && self.canvas.is_some(), hide_cursor: !h, uac: !h }
    }

    /// The first thing that blocks saving (C# `Problem`), same texts.
    fn problem(&self) -> Option<String> {
        let f = &self.form;
        if f.password.trim().is_empty() {
            return Some("비밀번호를 입력해 주세요.".into());
        }
        if f.enhanced && f.password.encode_utf16().count() < AppConfig::ENHANCED_MIN_PASSWORD {
            return Some(format!(
                "향상된 보안 모드에서는 비밀번호를 {}자 이상으로 정해 주세요. 상대 PC도 같은 비밀번호로 바꿔 주세요.",
                AppConfig::ENHANCED_MIN_PASSWORD
            ));
        }
        match self.file_port() {
            None if self.port() > AppConfig::MAX_PORT as i32 => return Some(PORT_TOO_HIGH.into()),
            Some(0) => return Some("파일 전송 포트는 1부터 65535 사이의 숫자로 넣어 주세요.".into()),
            Some(p) if p == self.port() => return Some("파일 전송 포트는 연결 포트와 다른 번호로 넣어 주세요.".into()),
            _ => {}
        }
        if f.host && f.pcs.is_empty() {
            return Some("연결할 PC를 추가해 주세요. 수신 PC 설정 창의 '연결'에 IP가 나와 있어요.".into());
        }
        if f.host {
            if let Err(e) = validate_pcs(&f.pcs, self.port() as u16) {
                return Some(e);
            }
        }
        // Empty keys are fine: "not used" twice is not a clash. The PC rows' keys count too (the speed key wins).
        let keys: Vec<&String> = [&f.lock_key, &f.quick_key, &f.speed_key].into_iter().chain(f.pcs.iter().map(|p| &p.hotkey)).collect();
        if f.host && keys.iter().enumerate().any(|(i, k)| !k.is_empty() && keys[i + 1..].contains(k)) {
            return Some(KEY_CLASH.into());
        }
        if f.host && self.canvas.as_ref().is_some_and(|c| c.has_overlap()) {
            return Some("모니터가 겹쳐 있어요. 빨간 테두리 모니터를 옆으로 옮겨 주세요.".into());
        }
        None
    }

    fn dirty(&self) -> bool {
        self.form != self.original || self.canvas.as_ref().is_some_and(|c| c.placements() != self.original_placements)
    }

    fn limit_warning(&self, peer: Option<i32>) -> String {
        let own = self.limit();
        match peer {
            Some(p) if p != own => format!("상대 PC 한도는 {}MB예요. 작은 쪽({}MB)까지만 보낼 수 있어요.", n0(p), n0(own.min(p))),
            _ => String::new(),
        }
    }

    fn speed_warning(&self, peer: Option<i32>, fast: bool) -> String {
        let own = if fast { self.fast_speed() } else { self.speed() };
        match peer {
            Some(p) if p != own => format!(
                "상대 PC 설정은 {}, 실제 전송 속도는 {}예요.",
                TransferProgress::speed_text(p),
                TransferProgress::speed_text(TransferProgress::effective_speed(own, Some(p)))
            ),
            _ => String::new(),
        }
    }

    /// `None` while something blocks saving.
    fn save(&self) -> Option<Saved> {
        if self.problem().is_some() {
            return None;
        }
        let f = &self.form;
        let mut c = self.source.clone(); // keeps keys this build does not know
        c.role = if f.host { Role::Host } else { Role::Receiver };
        let trim = |p: &PcConfig| PcConfig { name: p.name.trim().into(), address: p.address.trim().into(), hotkey: p.hotkey.clone() };
        c.pcs = f.pcs.iter().map(trim).collect();
        c.receiver_address = c.pcs.first().map(|p| p.address.clone()).unwrap_or_default();
        c.port = self.port();
        c.file_port = self.file_port().unwrap_or(0);
        c.password = f.password.clone();
        c.enhanced_security = f.enhanced;
        c.hide_receiver_cursor = f.hide_cursor;
        c.lock_hotkey = f.lock_key.clone();
        c.quick_switch_hotkey = f.quick_key.clone();
        c.speed_hotkey = f.speed_key.clone();
        c.file_size_limit_mb = self.limit();
        c.file_speed_limit_mbps = self.speed();
        c.file_speed_fast_mbps = self.fast_speed();
        c.auto_start = f.auto_start;
        c.stream_deck_plugin = f.stream_deck;
        c.start_locked = f.start_locked;
        c.edge_assist = f.edge_assist;
        c.pc_name = f.pc_name.trim().into();
        if let Some(canvas) = &self.canvas {
            // Spots of monitors not on the canvas (a PC away since before this run) stay for when they come back.
            let mut p = canvas.placements();
            let kept: Vec<Placement> = c.placements.iter().filter(|o| !p.iter().any(|n| n.key == o.key)).cloned().collect();
            p.extend(kept);
            c.placements = p;
        }
        Some(Saved { config: c, uac_helper: f.uac_helper, theme: f.theme })
    }
}

fn import_hint() -> String {
    format!(
        "상대 PC에서 복사(Ctrl+C)한 파일은 탐색기에서 우클릭 → (윈도우 11은 '더 많은 옵션 표시' 또는 Shift+우클릭) → '{}'로 가져와요.",
        mb_win::shell_menu::TEXT
    )
}

fn stream_deck_hint(present: bool) -> &'static str {
    if present {
        "켜거나 끄고 저장하면 스트림덱 앱이 잠깐 꺼졌다가 다시 켜져요. 스트림덱 앱에서 ‘Monitor Bridge’ 버튼을 끌어다 놓으면 돼요."
    } else {
        "스트림덱 앱이 없어요"
    }
}

/// The window with its state wired up, not yet shown. Shared by `show` and the PNG renderer.
pub(crate) struct View {
    pub ui: SettingsWindow,
    outcome: Rc<RefCell<Option<Outcome>>>,
    live: Rc<SettingsLive>,
    state: Rc<RefCell<Settings>>,
    done: Done,
}

/// What `open`'s caller hears once the window has closed.
type Done = Rc<RefCell<Option<Box<dyn FnOnce(Outcome)>>>>;

/// Tells `open`'s caller how the window ended (once). Without a caller the outcome stays for `View::outcome`.
fn report(o: &Rc<RefCell<Option<Outcome>>>, done: &Done) {
    let d = done.borrow_mut().take();
    if let Some(d) = d {
        let outcome = o.borrow_mut().take().unwrap_or(Outcome::Cancelled);
        d(outcome);
    }
}

fn finish(ui: &SettingsWindow, o: &Rc<RefCell<Option<Outcome>>>, done: &Done) {
    let _ = ui.hide();
    report(o, done);
}

/// Reads the edited values back from the window.
fn read_form(ui: &SettingsWindow, f: &mut Form) {
    f.host = ui.get_role() == 0;
    f.port = ui.get_port().into();
    f.file_port = ui.get_file_port().into();
    f.password = ui.get_password().into();
    f.enhanced = ui.get_enhanced();
    f.start_locked = ui.get_start_locked();
    f.edge_assist = ui.get_edge_assist();
    f.file_limit = ui.get_file_limit().into();
    f.speed = ui.get_speed().into();
    f.fast_speed = ui.get_fast_speed().into();
    f.theme = ThemeChoice::from_index(ui.get_theme());
    f.hide_cursor = ui.get_hide_cursor();
    f.stream_deck = ui.get_stream_deck();
    f.auto_start = ui.get_auto_start();
    f.uac_helper = ui.get_uac_helper();
    f.pc_name = ui.get_pc_name().into();
}

fn write_form(ui: &SettingsWindow, f: &Form) {
    ui.set_role(if f.host { 0 } else { 1 });
    ui.set_port(f.port.as_str().into());
    ui.set_file_port(f.file_port.as_str().into());
    ui.set_password(f.password.as_str().into());
    ui.set_enhanced(f.enhanced);
    ui.set_start_locked(f.start_locked);
    ui.set_edge_assist(f.edge_assist);
    ui.set_file_limit(f.file_limit.as_str().into());
    ui.set_speed(f.speed.as_str().into());
    ui.set_fast_speed(f.fast_speed.as_str().into());
    ui.set_theme(f.theme.index());
    ui.set_hide_cursor(f.hide_cursor);
    ui.set_stream_deck(f.stream_deck);
    ui.set_auto_start(f.auto_start);
    ui.set_uac_helper(f.uac_helper);
    ui.set_pc_name(f.pc_name.as_str().into());
}

/// The window's raw handle once Windows has created it.
fn hwnd(ui: &SettingsWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match ui.window().window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

fn apply_theme(ui: &SettingsWindow, dark: bool) {
    ui.global::<Theme>().set_dark(dark);
    if let Some(h) = hwnd(ui) {
        mb_win::dark_title::apply(h, dark);
    }
}

fn show_canvas(ui: &SettingsWindow, c: &Canvas) {
    ui.set_tiles(ModelRc::new(VecModel::from(c.tiles())));
    ui.set_layout_position(c.position().into());
    let (x0, y0, x1, y1) = c.bounds;
    ui.set_min_x(x0);
    ui.set_min_y(y0);
    ui.set_max_x(x1);
    ui.set_max_y(y1);
    ui.set_zoom(c.zoom);
    ui.set_center_x(c.center.0);
    ui.set_center_y(c.center.1);
}

/// Everything shown that follows from the state (problem, warnings, visibility, keys, layout).
fn refresh(ui: &SettingsWindow, st: &Settings, live: &SettingsLive) {
    let v = st.visible();
    ui.set_show_host(v.address && v.hotkeys);
    ui.set_show_receiver(v.hide_cursor && v.uac);
    ui.set_lock_key(pretty(&st.form.lock_key).into());
    ui.set_quick_key(pretty(&st.form.quick_key).into());
    ui.set_speed_key(pretty(&st.form.speed_key).into());
    ui.set_error(st.problem().unwrap_or_default().into());
    ui.set_dirty(st.dirty());
    ui.set_admin_text(if live.is_admin { String::new() } else { mb_win::admin::settings(if st.form.host { Role::Host } else { Role::Receiver }) }.into());
    if let Some(c) = &st.canvas {
        show_canvas(ui, c);
    }
    ui.set_can_add(st.form.pcs.len() < AppConfig::MAX_PCS);
    ui.set_add_note(st.add_note().into());
    ui.set_finding(st.finding);
    ui.set_find_message(if st.finding { "" } else { st.find_message() }.into());
    let found: Vec<FoundPc> = st.found_rows().into_iter().map(|(n, a, added)| FoundPc { name: n.into(), address: a.into(), added }).collect();
    ui.set_found(ModelRc::new(VecModel::from(found)));
    apply_theme(ui, st.form.theme.is_dark());
    refresh_live(ui, st, live);
}

/// Puts the table's rows into the window, changing only rows that differ, so a box being typed in keeps its focus.
fn sync_rows(ui: &SettingsWindow, rows: Vec<PcRow>) {
    let model = ui.get_pc_rows();
    if model.row_count() != rows.len() {
        return ui.set_pc_rows(ModelRc::new(VecModel::from(rows)));
    }
    for (i, r) in rows.into_iter().enumerate() {
        if model.row_data(i).as_ref() != Some(&r) {
            model.set_row_data(i, r);
        }
    }
}

/// Values that change while the window is open (C# `UpdateLive`, once a second).
fn refresh_live(ui: &SettingsWindow, st: &Settings, live: &SettingsLive) {
    ui.set_limit_warn(st.limit_warning((live.peer_limit_mb)()).into());
    let (peer, fast) = ((live.peer_speed_mbps)(), (live.fast)());
    ui.set_speed_warn(if fast { String::new() } else { st.speed_warning(peer, false) }.into());
    ui.set_fast_warn(if fast { st.speed_warning(peer, true) } else { String::new() }.into());
    let p = (live.progress)();
    ui.set_transfer_active(p.is_some());
    ui.set_transfer_bad(p.as_ref().is_some_and(|p| p.state == TransferState::Failed));
    ui.set_transfer_done(p.as_ref().map_or(0.0, |p| if p.total <= 0 { 0.0 } else { (p.done as f64 / p.total as f64) as f32 }));
    ui.set_transfer_text(p.map_or("전송 중인 파일이 없어요".to_string(), |p| p.describe()).into());
    ui.set_connected((live.connected)());
    let statuses = (live.pc_statuses)();
    sync_rows(ui, st.rows(&statuses));
    ui.set_map_pcs(ModelRc::new(VecModel::from(st.map_pcs(&statuses))));
    if let Some(p) = st.pending.refresh(&*live.list, NO_PENDING) {
        ui.set_pending(p);
    }
}

impl View {
    pub(crate) fn new(cfg: &AppConfig, live: SettingsLive) -> Result<View, slint::PlatformError> {
        let ui = SettingsWindow::new()?;
        ui.set_app_icon(crate::windows_view::app_icon());
        let state = Rc::new(RefCell::new(Settings::new(cfg, &live)));
        let live = Rc::new(live);
        let outcome = Rc::new(RefCell::new(None));
        let done: Done = Rc::new(RefCell::new(None));
        {
            let st = state.borrow();
            write_form(&ui, &st.form);
            ui.set_stream_deck_enabled(live.stream_deck_present || cfg.stream_deck_plugin); // still allows turning it off
            ui.set_stream_deck_hint(stream_deck_hint(live.stream_deck_present).into());
            ui.set_local_addresses(live.local_addresses.as_str().into());
            ui.set_main_name(live.main_name.as_str().into());
            ui.set_import_hint(import_hint().into());
            ui.set_version_text(format!("버전 {}", live.version).into());
            ui.set_empty_hint(match () {
                _ if (live.connected)() => "",
                _ if cfg.pcs.len() >= 2 => "PC와 연결되면 그 PC의 모니터도 여기에 나타나요.",
                _ => "서브컴퓨터와 연결되면 서브컴퓨터 모니터도 여기에 나타나요.",
            }.into());
            refresh(&ui, &st, &live);
        }

        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_changed(move || {
            let ui = w.unwrap();
            let mut st = s.borrow_mut();
            read_form(&ui, &mut st.form);
            refresh(&ui, &st, &l);
        });
        let (w, s, l) = (ui.as_weak(), state.clone(), live.clone());
        ui.on_remove_pending(move |i| {
            let ui = w.unwrap();
            let st = s.borrow();
            st.pending.remove(i, &*l.remove);
            refresh_live(&ui, &st, &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_numbers_finished(move || {
            let ui = w.unwrap();
            let mut st = s.borrow_mut();
            read_form(&ui, &mut st.form);
            st.normalize_numbers();
            write_form(&ui, &st.form);
            refresh(&ui, &st, &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_hotkey_key(move |which, text, ctrl, alt, shift| {
            let ui = w.unwrap();
            let set_msg = |m: &str| match which {
                0 => ui.set_lock_message(m.into()),
                1 => ui.set_quick_message(m.into()),
                SPEED_KEY => ui.set_speed_message(m.into()),
                n => {
                    s.borrow_mut().pc_msg = (!m.is_empty()).then(|| ((n - 2) as usize, m.to_string()));
                    sync_rows(&ui, s.borrow().rows(&(l.pc_statuses)()));
                }
            };
            let key = match capture(&text, ctrl, alt, shift) {
                Capture::Wait => return false,
                Capture::Unusable(m) => {
                    set_msg(&m);
                    return false;
                }
                Capture::Cancel => None,
                Capture::Clear => Some(String::new()),
                Capture::Set(k) => Some(k),
            };
            if let Some(k) = key {
                s.borrow_mut().set_key(which, k);
            }
            set_msg("");
            refresh(&ui, &s.borrow(), &l);
            true
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_hotkey_clear(move |which| {
            s.borrow_mut().set_key(which, String::new());
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_capturing(move |on| {
            if !on {
                // Leaving the box shows the chosen key again (C# OnLeave).
                let ui = w.unwrap();
                ui.set_lock_message("".into());
                ui.set_quick_message("".into());
                ui.set_speed_message("".into());
                if s.borrow_mut().pc_msg.take().is_some() {
                    sync_rows(&ui, s.borrow().rows(&(l.pc_statuses)()));
                }
            }
            (l.capturing)(on)
        });

        // The PC table.
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_pc_edited(move |i, name, address| {
            s.borrow_mut().set_row(i as usize, name.into(), address.into());
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_pc_add(move || {
            s.borrow_mut().add_row();
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_pc_remove(move |i| {
            s.borrow_mut().remove_row(i as usize);
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_pc_add_found(move |i| {
            s.borrow_mut().add_found(i as usize);
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        // The search runs off the UI thread; `find-done` brings its answer back.
        let answer: Arc<Mutex<Option<Found>>> = Arc::default();
        let w = ui.as_weak();
        let (s, l, a) = (state.clone(), live.clone(), answer.clone());
        ui.on_pc_find(move || {
            let port = {
                let mut st = s.borrow_mut();
                if st.finding {
                    return;
                }
                st.finding = true;
                st.found = None;
                refresh(&w.unwrap(), &st, &l);
                st.port() as u16
            };
            let (find, a, w) = (l.find.clone(), a.clone(), w.clone());
            std::thread::spawn(move || {
                *a.lock().unwrap_or_else(|e| e.into_inner()) = Some(find(port));
                let _ = w.upgrade_in_event_loop(|ui| ui.invoke_find_done());
            });
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_find_done(move || {
            let Some(found) = answer.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
            let mut st = s.borrow_mut();
            st.finding = false;
            st.found = Some(found);
            refresh(&w.unwrap(), &st, &l);
        });

        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_press(move |x, y, scale, ox, oy| {
            let mut st = s.borrow_mut();
            if let Some(c) = &mut st.canvas {
                c.press(x, y, scale, ox, oy);
                show_canvas(&w.unwrap(), c);
            }
        });
        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_drag(move |x, y, snap| {
            let mut st = s.borrow_mut();
            if let Some(c) = &mut st.canvas {
                if c.drag_to(x, y, snap) {
                    show_canvas(&w.unwrap(), c);
                }
            }
        });
        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_wheel(move |delta, x, y, scale, ox, oy| {
            let mut st = s.borrow_mut();
            if let Some(c) = &mut st.canvas {
                c.wheel(delta, x, y, scale, ox, oy);
                show_canvas(&w.unwrap(), c);
            }
        });
        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_double_click(move || {
            let mut st = s.borrow_mut();
            if let Some(c) = st.canvas.as_mut().filter(|c| c.selected.is_none()) {
                c.show_all();
                show_canvas(&w.unwrap(), c);
            }
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_canvas_nudge(move |dx, dy| {
            let moved = s.borrow_mut().canvas.as_mut().is_some_and(|c| c.nudge(dx, dy));
            if moved {
                refresh(&w.unwrap(), &s.borrow(), &l);
            }
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_canvas_release(move || {
            let released = s.borrow_mut().canvas.as_mut().is_some_and(|c| c.release());
            if released {
                refresh(&w.unwrap(), &s.borrow(), &l);
            }
        });

        let w = ui.as_weak();
        let (s, o, d) = (state.clone(), outcome.clone(), done.clone());
        ui.on_save(move || {
            let ui = w.unwrap();
            let mut st = s.borrow_mut();
            read_form(&ui, &mut st.form);
            st.normalize_numbers();
            if let Some(saved) = st.save() {
                *o.borrow_mut() = Some(Outcome::Saved(saved));
                drop(st);
                finish(&ui, &o, &d);
            }
        });
        let w = ui.as_weak();
        let (o, d) = (outcome.clone(), done.clone());
        ui.on_cancel(move || finish(&w.unwrap(), &o, &d));
        let w = ui.as_weak();
        let (o, d) = (outcome.clone(), done.clone());
        ui.on_restart_admin(move || {
            *o.borrow_mut() = Some(Outcome::RestartAsAdmin);
            finish(&w.unwrap(), &o, &d);
        });
        let w = ui.as_weak();
        let (o, d) = (outcome.clone(), done.clone());
        ui.on_quit_app(move || {
            *o.borrow_mut() = Some(Outcome::Exit);
            finish(&w.unwrap(), &o, &d);
        });
        // The window's X is 취소.
        let (o, d) = (outcome.clone(), done.clone());
        ui.window().on_close_requested(move || {
            report(&o, &d);
            slint::CloseRequestResponse::HideWindow
        });
        Ok(View { ui, outcome, live, state, done })
    }

    /// What closing ended with; closing without 저장 (취소, Esc, the window's X) is `Cancelled`.
    pub(crate) fn outcome(&self) -> Outcome {
        self.outcome.borrow_mut().take().unwrap_or(Outcome::Cancelled)
    }

    /// For the pictures: as if "네트워크에서 찾기" had found these (name, address).
    pub(crate) fn picture_found(&self, found: Vec<(String, String)>) {
        self.state.borrow_mut().found = Some(found);
        refresh(&self.ui, &self.state.borrow(), &self.live);
    }

    /// Shows the update link when GitHub has a newer release (checked off the UI thread).
    fn check_update(&self) {
        let w = self.ui.as_weak();
        let current = self.live.version.clone();
        std::thread::spawn(move || {
            let Some((tag, url)) = mb_win::update_check::latest() else { return };
            if !mb_core::updates::is_newer(&tag, &current) {
                return;
            }
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_update_text(format!("새 버전 {tag}이 나왔어요 — 릴리즈 페이지 열기").into());
                ui.on_open_update(move || {
                    // explorer gives the browser the user's normal rights even when this app runs as admin.
                    let _ = std::process::Command::new("explorer.exe").arg(&url).spawn();
                });
            });
        });
    }
}

/// This PC's IPv4 addresses (as "이 PC의 IP" finds them).
pub(crate) fn local_ipv4() -> Vec<Ipv4Addr> {
    let name = mb_win::monitors::computer_name();
    let all = (name.as_str(), 0).to_socket_addrs().map(|a| a.collect::<Vec<_>>()).unwrap_or_default();
    all.into_iter().filter_map(|a| match a.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }).collect()
}

/// "네트워크에서 찾기": one request from each of this PC's addresses to 255.255.255.255 and that network's
/// broadcast address, then the answers for 1.5 s. Windows sends a limited broadcast out of the bound address's card.
pub(crate) fn find_pcs(port: u16) -> Vec<(String, String)> {
    let all = SocketAddr::from((Ipv4Addr::BROADCAST, port));
    let mut socks = Vec::new();
    for ip in local_ipv4() {
        // shortcut: the network's broadcast assumes a /24 (home LANs); read the prefix from the card if a bigger LAN misses PCs.
        let o = ip.octets();
        let net = SocketAddr::from((Ipv4Addr::new(o[0], o[1], o[2], 255), port));
        if let Ok(s) = UdpSocket::bind((ip, 0)) {
            socks.push((s, vec![all, net]));
        }
    }
    if let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        socks.push((s, vec![all]));
    }
    ask(socks, FIND_WAIT)
}

/// Sends the request once from each socket to its targets and collects the answers until `wait` is over.
/// (name, address) in the order they came, one per address.
fn ask(socks: Vec<(UdpSocket, Vec<SocketAddr>)>, wait: Duration) -> Vec<(String, String)> {
    let end = Instant::now() + wait;
    for (s, to) in &socks {
        let _ = s.set_broadcast(true);
        let _ = s.set_nonblocking(true);
        for t in to {
            if let Err(e) = s.send_to(mb_core::discovery::REQUEST, t) {
                mb_core::log::info(&format!("find: {t}: {e}"));
            }
        }
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut buf = [0u8; 2048];
    while Instant::now() < end {
        for (s, _) in &socks {
            while let Ok((n, from)) = s.recv_from(&mut buf) {
                let Some(f) = mb_core::discovery::parse_reply(&buf[..n]) else { continue };
                let address = from.ip().to_string();
                if !out.iter().any(|(_, a)| *a == address) {
                    out.push((f.name, address));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    out
}

/// Live values once a second and the Windows theme when following it; the title bar once the window exists.
fn start_live(view: &View) -> slint::Timer {
    let ui = &view.ui;
    let timer = slint::Timer::default();
    let (w, s, l) = (ui.as_weak(), view.state.clone(), view.live.clone());
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(ui) = w.upgrade() {
            let st = s.borrow();
            refresh_live(&ui, &st, &l);
            if st.form.theme == ThemeChoice::System {
                apply_theme(&ui, ThemeChoice::System.is_dark());
            }
        }
    });
    let (w, s) = (ui.as_weak(), view.state.clone());
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = w.upgrade() {
            apply_theme(&ui, s.borrow().form.theme.is_dark());
        }
    });
    timer
}

/// Opens the settings window and waits until it closes. Closing with the window's X is 취소.
pub fn show(cfg: &AppConfig, live: SettingsLive) -> Outcome {
    let view = match View::new(cfg, live) {
        Ok(v) => v,
        Err(e) => {
            mb_core::log::error(&format!("설정 창을 열지 못했어요: {e}"));
            return Outcome::Cancelled;
        }
    };
    let _timer = start_live(&view);
    view.check_update();
    if let Err(e) = view.ui.run() {
        mb_core::log::error(&format!("설정 창을 열지 못했어요: {e}"));
    }
    // However the window closed, a hotkey capture is over: hotkeys must not stay paused.
    (view.live.capturing)(false);
    view.outcome()
}

/// An open settings window inside a running event loop (the tray's). Keep it until `done` ran, then drop it.
pub struct Opened {
    view: View,
    _timer: slint::Timer,
}

impl Opened {
    /// Brings the open window forward (C# `Activate`).
    pub fn focus(&self) {
        if let Some(h) = hwnd(&self.view.ui) {
            mb_win::tray::bring_to_front(h);
        }
    }
}

/// Shows the settings window without waiting; `done` runs once when it closes (저장, 취소, X, restart).
pub fn open(cfg: &AppConfig, live: SettingsLive, done: impl FnOnce(Outcome) + 'static) -> Option<Opened> {
    let view = match View::new(cfg, live) {
        Ok(v) => v,
        Err(e) => {
            mb_core::log::error(&format!("설정 창을 열지 못했어요: {e}"));
            return None;
        }
    };
    let l = view.live.clone();
    *view.done.borrow_mut() = Some(Box::new(move |o| {
        // However the window closed, a hotkey capture is over: hotkeys must not stay paused.
        (l.capturing)(false);
        done(o);
    }));
    let timer = start_live(&view);
    if let Err(e) = view.ui.show() {
        mb_core::log::error(&format!("설정 창을 열지 못했어요: {e}"));
        return None;
    }
    view.check_update();
    // The handle exists only after show(): the title bar follows the theme from then on.
    crate::windows_view::after_shown(&view.ui, |ui, h, first| {
        if first {
            mb_win::dark_title::apply(h, ui.global::<Theme>().get_dark());
        }
    });
    Some(Opened { view, _timer: timer })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(pc: &str, dev: &str, w: i32, h: i32, x: i32) -> MonitorInfo {
        MonitorInfo { pc_id: pc.into(), device_name: dev.into(), width: w, height: h, os_x: x, os_y: 0, scale: 1.0 }
    }

    fn layout() -> VirtualLayout {
        let (s1, g, s2) = (mon("stream", "D1", 1920, 1080, 0), mon("game", "D1", 2560, 1440, 0), mon("stream", "D2", 1920, 1080, 1920));
        let p = |m: &MonitorInfo, x, y| Placement { key: m.key(), x, y };
        VirtualLayout::new(vec![s1.clone(), g.clone(), s2.clone()], vec![p(&s1, 0, 180), p(&g, 1920, 0), p(&s2, 4480, 180)])
    }

    fn pc(name: &str, address: &str) -> PcConfig {
        PcConfig { name: name.into(), address: address.into(), hotkey: String::new() }
    }

    #[test]
    fn pc_table_round_trips_to_pcs() {
        let two = with(|c| c.pcs = vec![PcConfig { hotkey: "F9".into(), ..pc("거실", "a") }, pc("노트북", "b")]);
        let mut s = Settings::new(&two, &host_live());
        assert_eq!(s.form.pcs, two.pcs);
        assert_eq!(s.save().unwrap().config.pcs, two.pcs); // untouched table: nothing is lost
        s.set_row(1, "편집컴".into(), " 10.0.0.7 ".into());
        assert!(s.add_row());
        s.set_row(2, " 채팅컴 ".into(), "c".into());
        s.set_key(2 + 2, "Ctrl+Alt+D3".into());
        s.remove_row(0);
        assert!(s.dirty());
        let c = s.save().expect("valid").config;
        assert_eq!(c.pcs, [pc("편집컴", "10.0.0.7"), PcConfig { hotkey: "Ctrl+Alt+D3".into(), ..pc("채팅컴", "c") }]);
        assert_eq!(c.receiver_address, "10.0.0.7");
        s.remove_row(0);
        s.remove_row(0);
        assert_eq!(s.problem().as_deref(), Some("연결할 PC를 추가해 주세요. 수신 PC 설정 창의 '연결'에 IP가 나와 있어요."));
        assert!(s.add_row());
        assert_eq!(s.problem().as_deref(), Some("주소를 넣어 주세요.")); // validate_pcs on save
        s.set_row(0, "".into(), "pc3".into());
        assert_eq!(s.problem().as_deref(), Some("PC 이름을 넣어 주세요."));
    }

    #[test]
    fn fourth_pc_cannot_be_added() {
        let mut s = Settings::new(&with(|c| c.pcs = vec![pc("a", "1.1.1.1"), pc("b", "1.1.1.2")]), &host_live());
        assert_eq!(s.add_note(), "");
        assert!(s.add_row());
        assert_eq!(s.add_note(), "메인컴 말고 3대까지 연결할 수 있어요.");
        assert!(!s.add_row());
        s.found = Some(vec![("D".into(), "1.1.1.9".into())]);
        assert!(!s.add_found(0));
        assert_eq!(s.form.pcs.len(), 3);
    }

    #[test]
    fn found_pc_is_added_once() {
        let mut s = Settings::new(&cfg(), &host_live()); // 서브컴퓨터 192.168.0.10
        assert_eq!(s.find_message(), "");
        s.found = Some(vec![]);
        assert_eq!(s.find_message(), "찾지 못했어요. 수신 PC에서 Monitor Bridge가 켜져 있는지 확인하고 주소를 직접 넣어 주세요.");
        s.found = Some(vec![("STREAM-PC".into(), "192.168.0.10".into()), ("EDIT-PC".into(), "10.0.0.21".into())]);
        assert_eq!(s.find_message(), "");
        assert_eq!(s.found_rows(), [("STREAM-PC".to_string(), "192.168.0.10".to_string(), true), ("EDIT-PC".into(), "10.0.0.21".into(), false)]);
        assert!(!s.add_found(0)); // already in the table
        assert!(s.add_found(1));
        assert!(!s.add_found(1));
        assert_eq!(s.form.pcs, [pc("서브컴퓨터", "192.168.0.10"), pc("EDIT-PC", "10.0.0.21")]);
        assert!(s.found_rows()[1].2);
        // "pc:24850" is the same PC as "pc" on the default port.
        s.set_row(1, "EDIT-PC".into(), "10.0.0.21:24850".into());
        assert!(s.found_rows()[1].2);
    }

    #[test]
    fn port_above_65534_is_refused() {
        let mut s = Settings::new(&cfg(), &host_live());
        s.form.port = "65535".into();
        assert_eq!(s.problem().as_deref(), Some(mb_core::config::app_config::PORT_TOO_HIGH));
        s.form.host = false;
        assert_eq!(s.problem().as_deref(), Some(mb_core::config::app_config::PORT_TOO_HIGH)); // the receiver's file port too
        s.form.port = "65534".into();
        assert_eq!(s.problem(), None);
    }

    #[test]
    fn find_asks_once_and_lists_answers() {
        let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = rx.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut b = [0u8; 512];
            while let Ok((n, from)) = rx.recv_from(&mut b) {
                if mb_core::discovery::is_request(&b[..n]) {
                    let _ = rx.send_to(b"garbage", from);
                    let _ = rx.send_to(&mb_core::discovery::reply_bytes("RX-PC", "RX-PC", "1.0.0"), from);
                    let _ = rx.send_to(&mb_core::discovery::reply_bytes("RX-PC", "RX-PC", "1.0.0"), from); // two NICs: once
                }
            }
        });
        let me = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let t = std::time::Instant::now();
        assert_eq!(ask(vec![(me, vec![at])], Duration::from_millis(400)), [("RX-PC".to_string(), "127.0.0.1".to_string())]);
        assert!(t.elapsed() >= Duration::from_millis(400));
    }

    #[test]
    fn pc_table_edits_through_the_window() {
        let v = view(&cfg(), host_live());
        assert_eq!(v.ui.get_pc_rows().row_count(), 1);
        v.ui.invoke_pc_add();
        assert_eq!(v.ui.get_pc_rows().row_count(), 2);
        v.ui.invoke_pc_edited(1, "편집컴".into(), "10.0.0.7".into());
        assert_eq!(v.ui.get_pc_rows().row_data(1).unwrap().name.as_str(), "편집컴");
        v.ui.invoke_pc_remove(0);
        v.ui.invoke_save();
        assert_eq!(saved(&v).config.pcs, [pc("편집컴", "10.0.0.7")]);
    }

    fn cfg() -> AppConfig {
        with(|_| {})
    }

    /// AppConfig has private fields, so tests change a default one.
    fn with(f: impl FnOnce(&mut AppConfig)) -> AppConfig {
        let mut c = AppConfig::default();
        c.password = "pw".into();
        c.pcs = vec![pc("서브컴퓨터", "192.168.0.10")];
        f(&mut c);
        c
    }

    fn host_live() -> SettingsLive {
        SettingsLive { layout: Some(layout()), host_pc_id: "game".into(), ..Default::default() }
    }

    #[test]
    fn file_port_and_own_name_are_checked_and_saved() {
        let mut s = Settings::new(&with(|c| c.role = Role::Receiver), &SettingsLive::default());
        assert_eq!(s.form.file_port, "", "automatic shows empty");
        for bad in ["0", "70000", "abc", "24850"] {
            s.form.file_port = bad.into();
            assert!(s.problem().is_some_and(|p| p.contains("파일 전송 포트")), "{bad}");
        }
        s.form.file_port = " 40000 ".into();
        s.form.pc_name = " 편집컴 ".into();
        let n = s.save().expect("valid").config;
        assert_eq!((n.file_port, n.file_port_in_use(), n.pc_name.as_str()), (40000, 40000, "편집컴"));
        s.form.file_port = String::new();
        assert_eq!(s.save().expect("valid").config.file_port, 0);
    }

    #[test]
    fn save_applies_all_fields() {
        let mut s = Settings::new(&cfg(), &host_live());
        assert!(!s.dirty());
        let f = &mut s.form;
        f.pcs[0].address = " 10.0.0.2 ".into();
        f.port = "5000".into();
        f.password = "longpassword".into();
        f.enhanced = true;
        f.hide_cursor = false;
        f.lock_key = "F8".into();
        f.quick_key = "".into();
        f.start_locked = true;
        f.edge_assist = false;
        f.file_limit = "800".into();
        f.speed = "0".into();
        f.auto_start = true;
        f.stream_deck = true;
        f.uac_helper = true;
        f.theme = ThemeChoice::Light;
        let c = s.canvas.as_mut().unwrap();
        c.press(10.0, 100.0, 1.0, 0.0, 0.0); // above 서브컴퓨터 1 (it starts at y 180): nothing to drag
        assert!(c.drag.is_none());
        c.press(10.0, 200.0, 1.0, 0.0, 0.0);
        c.drag_to(10.0, 100.0, true);
        c.release();
        assert!(s.dirty());
        let saved = s.save().expect("valid");
        let n = &saved.config;
        assert_eq!(n.role, Role::Host);
        assert_eq!(n.pcs, [pc("서브컴퓨터", "10.0.0.2")]);
        assert_eq!(n.port, 5000);
        assert_eq!(n.password, "longpassword");
        assert!(n.enhanced_security && !n.hide_receiver_cursor && n.start_locked && !n.edge_assist && n.auto_start && n.stream_deck_plugin);
        assert_eq!((n.lock_hotkey.as_str(), n.quick_switch_hotkey.as_str()), ("F8", ""));
        assert_eq!((n.file_size_limit_mb, n.file_speed_limit_mbps), (800, 0));
        assert!(saved.uac_helper);
        assert_eq!(saved.theme, ThemeChoice::Light);
        let moved = n.placements.iter().find(|p| p.key == "stream/D1").unwrap();
        assert_eq!((moved.x, moved.y), (0, 80));
        assert_eq!(n.placements.len(), 3);
    }

    /// The real window, drawn offscreen (no OS window).
    fn view(c: &AppConfig, live: SettingsLive) -> View {
        crate::render::offscreen().unwrap();
        View::new(c, live).unwrap()
    }

    fn saved(v: &View) -> Saved {
        match v.outcome() {
            Outcome::Saved(s) => s,
            o => panic!("not saved: {o:?}"),
        }
    }

    #[test]
    fn cancel_changes_nothing() {
        let original = cfg();
        let edit = |v: &View| {
            v.ui.set_password("other".into());
            v.ui.set_role(1);
            v.ui.set_file_limit("9".into());
            v.ui.invoke_changed();
            assert!(v.ui.get_dirty());
        };
        let v = view(&original, host_live());
        edit(&v);
        v.ui.invoke_cancel();
        assert!(matches!(v.outcome(), Outcome::Cancelled));
        // The window's X.
        let v = view(&original, host_live());
        edit(&v);
        v.ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
        assert!(matches!(v.outcome(), Outcome::Cancelled));
        assert_eq!(original, cfg());
        // Against 저장 with the same edits.
        let v = view(&original, host_live());
        edit(&v);
        v.ui.invoke_save();
        let n = saved(&v).config;
        assert_eq!((n.password.as_str(), n.role, n.file_size_limit_mb), ("other", Role::Receiver, 9));
    }

    #[test]
    fn theme_preview_reverts_on_cancel() {
        let v = view(&cfg(), SettingsLive { theme: ThemeChoice::Dark, ..Default::default() });
        assert!(v.ui.global::<Theme>().get_dark());
        v.ui.set_theme(1);
        v.ui.invoke_changed();
        assert!(!v.ui.global::<Theme>().get_dark()); // previewed at once in this window
        assert!(v.ui.get_dirty());
        v.ui.invoke_cancel();
        assert!(matches!(v.outcome(), Outcome::Cancelled));
        assert_eq!(v.live.theme, ThemeChoice::Dark); // what the rest of the app uses
        let again = view(&cfg(), SettingsLive { theme: ThemeChoice::Dark, ..Default::default() });
        assert!(again.ui.global::<Theme>().get_dark() && !again.ui.get_dirty());
    }

    #[test]
    fn form_round_trips_through_the_window() {
        let v = view(&cfg(), host_live());
        let mut f = v.state.borrow().form.clone();
        f.host = false;
        f.port = "7".into();
        f.password = "p".into();
        f.enhanced = true;
        f.hide_cursor = !f.hide_cursor;
        f.start_locked = true;
        f.edge_assist = false;
        f.file_limit = "8".into();
        f.speed = "9".into();
        f.fast_speed = "90".into();
        f.auto_start = true;
        f.stream_deck = true;
        f.uac_helper = true;
        f.theme = ThemeChoice::System;
        write_form(&v.ui, &f);
        let mut back = v.state.borrow().form.clone();
        read_form(&v.ui, &mut back);
        assert_eq!(back, f);
    }

    #[test]
    fn empty_numbers_keep_their_value() {
        let v = view(&with(|c| c.file_size_limit_mb = 800), host_live());
        v.ui.set_port("".into());
        v.ui.set_file_limit("".into());
        v.ui.set_speed("x".into());
        v.ui.set_fast_speed("".into());
        v.ui.invoke_numbers_finished();
        assert_eq!((v.ui.get_port().as_str(), v.ui.get_file_limit().as_str(), v.ui.get_speed().as_str()), ("24850", "800", "30"));
        assert_eq!(v.ui.get_fast_speed().as_str(), "0");
        v.ui.set_port("".into()); // still being typed when 저장 is pressed
        v.ui.invoke_changed();
        v.ui.invoke_save();
        let n = saved(&v).config;
        assert_eq!((n.port, n.file_size_limit_mb, n.file_speed_limit_mbps), (24850, 800, 30));
    }

    #[test]
    fn stored_numpad_hotkey_survives_save() {
        // Slint cannot tell NumPad5 from 5, so only a new capture may change it.
        let v = view(&with(|c| c.lock_hotkey = "NumPad5".into()), host_live());
        assert_eq!(v.ui.get_lock_key().as_str(), "NumPad5");
        v.ui.set_password("other".into());
        v.ui.invoke_changed();
        v.ui.invoke_save();
        assert_eq!(saved(&v).config.lock_hotkey, "NumPad5");
    }

    #[test]
    fn limits_validated_like_csharp() {
        let mut s = Settings::new(&with(|c| c.file_size_limit_mb = 500_000), &host_live());
        assert_eq!(s.form.file_limit, "100000"); // NumericUpDown clamps what it is given
        s.form.file_limit = "200000".into();
        s.form.speed = "5000".into();
        s.form.port = "0".into();
        let n = s.save().unwrap().config;
        assert_eq!((n.file_size_limit_mb, n.file_speed_limit_mbps, n.port), (MAX_FILE_LIMIT_MB, MAX_SPEED_MBPS, 1));
        s.form.file_limit = "0".into();
        assert_eq!(s.limit(), 1);
        s.normalize_numbers();
        assert_eq!(s.form.file_limit, "1");

        s.form.password = "  ".into();
        assert_eq!(s.problem().as_deref(), Some("비밀번호를 입력해 주세요."));
        s.form.password = "short".into();
        s.form.enhanced = true;
        assert_eq!(
            s.problem().as_deref(),
            Some("향상된 보안 모드에서는 비밀번호를 8자 이상으로 정해 주세요. 상대 PC도 같은 비밀번호로 바꿔 주세요.")
        );
        assert!(s.save().is_none());
        s.form.password = "12345678".into();
        s.form.lock_key = "Scroll".into();
        s.form.quick_key = "Scroll".into();
        assert_eq!(s.problem().as_deref(), Some(KEY_CLASH));
        s.form.lock_key = "".into();
        s.form.quick_key = "".into();
        assert_eq!(s.problem(), None); // both unused is fine
        let c = s.canvas.as_mut().unwrap();
        c.items[0].x = c.items[2].x; // stream 1 onto the game PC monitor
        assert_eq!(s.problem().as_deref(), Some("모니터가 겹쳐 있어요. 빨간 테두리 모니터를 옆으로 옮겨 주세요."));

        let mut s = Settings::new(&with(|c| c.file_size_limit_mb = 100_000), &host_live());
        assert_eq!(s.limit_warning(Some(500)), "상대 PC 한도는 500MB예요. 작은 쪽(500MB)까지만 보낼 수 있어요.");
        s.form.file_limit = "500".into();
        assert_eq!(s.limit_warning(Some(80_000)), "상대 PC 한도는 80,000MB예요. 작은 쪽(500MB)까지만 보낼 수 있어요.");
        assert_eq!(s.limit_warning(Some(500)), "");
        assert_eq!(s.limit_warning(None), "");
        assert_eq!(s.speed_warning(Some(10), false), "상대 PC 설정은 10MB/s, 실제 전송 속도는 10MB/s예요.");
        assert_eq!(s.speed_warning(Some(0), false), "상대 PC 설정은 제한 없음, 실제 전송 속도는 30MB/s예요.");
        assert_eq!(s.speed_warning(Some(30), false), "");
    }

    #[test]
    fn receiver_hides_host_fields() {
        let mut s = Settings::new(&with(|c| { c.role = Role::Receiver; c.pcs.clear(); }), &SettingsLive::default());
        assert_eq!(s.visible(), Visible { address: false, hotkeys: false, layout: false, hide_cursor: true, uac: true });
        s.form.lock_key = "F1".into();
        s.form.quick_key = "F1".into();
        assert_eq!(s.problem(), None); // no address, clashing keys: not checked on the stream PC
        let n = s.save().unwrap().config;
        assert_eq!(n.role, Role::Receiver);
        assert_eq!(n.placements, cfg().placements);

        let s = Settings::new(&cfg(), &host_live());
        assert_eq!(s.visible(), Visible { address: true, hotkeys: true, layout: true, hide_cursor: false, uac: false });
    }

    #[test]
    fn canvas_labels_snap_and_overlap_like_csharp() {
        let mut c = Canvas::new(&layout(), "game", &|_| ("서브컴퓨터".into(), 1), &[]);
        let labels: Vec<_> = c.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["서브컴퓨터 1", "서브컴퓨터 2", "메인컴 1"]); // grouped per PC in first-seen order, like C# GroupBy
        assert!(!c.has_overlap());
        // Drag 서브컴퓨터 2 5 px into the game monitor: snaps back flush (threshold 8 at scale 1).
        c.press(4500.0, 200.0, 1.0, 0.0, 0.0);
        c.drag_to(4500.0 - 5.0, 200.0, true);
        assert_eq!(c.items[1].x, 4480);
        c.drag_to(4500.0 - 100.0, 200.0, true);
        assert_eq!(c.items[1].x, 4380);
        assert!(c.has_overlap() && c.tiles().last().unwrap().bad); // dragged one drawn last, marked
        assert!(c.release());
        assert!(!c.release());
    }

    #[test]
    fn canvas_selection_stays_and_arrow_keys_move_it() {
        let mut c = Canvas::new(&layout(), "game", &|_| ("서브컴퓨터".into(), 1), &[]);
        assert!(!c.nudge(1, 0)); // nothing chosen yet
        assert_eq!(c.position(), "");
        c.press(4500.0, 200.0, 1.0, 0.0, 0.0);
        c.release();
        assert!(c.nudge(1, -10)); // 1 px from the game monitor: no snapping back
        assert_eq!((c.items[1].x, c.items[1].y), (4481, 170));
        assert_eq!(c.position(), "서브컴퓨터 2 · 가로 4481 · 세로 170");
        assert_eq!(c.tiles().iter().filter(|t| t.selected).map(|t| t.label.as_str()).collect::<Vec<_>>(), ["서브컴퓨터 2"]);
        c.press(10.0, 100.0, 1.0, 0.0, 0.0); // empty desk
        assert!(!c.nudge(1, 0) && c.tiles().iter().all(|t| !t.selected));
    }

    #[test]
    fn canvas_drag_without_snap_stops_where_it_is_put() {
        let mut c = Canvas::new(&layout(), "game", &|_| ("서브컴퓨터".into(), 1), &[]);
        c.press(4500.0, 200.0, 1.0, 0.0, 0.0);
        c.drag_to(4503.0, 202.0, false);
        assert_eq!((c.items[1].x, c.items[1].y), (4483, 182));
    }

    #[test]
    fn canvas_zoom_keeps_the_point_under_the_mouse_and_stops_at_its_limits() {
        let mut c = Canvas::new(&layout(), "game", &|_| ("서브컴퓨터".into(), 1), &[]);
        assert_eq!((c.zoom, c.center), (1.0, (3200.0, 720.0))); // the whole desk: 0..6400 × 0..1440
        // View 600 × 400 at scale 0.1, as the window draws it: origin = middle - center × scale.
        let origin = |c: &Canvas| (300.0 - c.center.0 * 0.1 * c.zoom, 200.0 - c.center.1 * 0.1 * c.zoom);
        let under = |c: &Canvas| ((500.0 - origin(c).0) / (0.1 * c.zoom), (90.0 - origin(c).1) / (0.1 * c.zoom));
        let before = under(&c);
        for _ in 0..3 {
            let (ox, oy) = origin(&c);
            c.wheel(60.0, 500.0, 90.0, 0.1 * c.zoom, ox, oy);
        }
        assert!(c.zoom > 1.5);
        let after = under(&c);
        assert!((after.0 - before.0).abs() < 0.5 && (after.1 - before.1).abs() < 0.5, "{before:?} {after:?}");
        for _ in 0..50 {
            c.wheel(60.0, 500.0, 90.0, 1.0, 0.0, 0.0);
        }
        assert_eq!(c.zoom, 20.0);
        for _ in 0..50 {
            c.wheel(-60.0, 500.0, 90.0, 1.0, 0.0, 0.0);
        }
        assert_eq!((c.zoom, c.center), (1.0, (3200.0, 720.0))); // all the way out: the whole desk again
    }

    #[test]
    fn canvas_empty_drag_pans_and_show_all_refits() {
        let mut c = Canvas::new(&layout(), "game", &|_| ("서브컴퓨터".into(), 1), &[]);
        let before = c.placements();
        c.press(10.0, 100.0, 0.5, 0.0, 0.0); // above 서브컴퓨터 1? y 200 is on it at 0.5
        assert_eq!(c.selected, Some(0));
        c.release();
        c.press(10.0, 50.0, 0.5, 0.0, 0.0);
        c.drag_to(30.0, 40.0, true);
        assert_eq!(c.center, (3160.0, 740.0)); // the desk follows the mouse
        assert!(!c.release()); // no monitor moved
        c.drag_to(90.0, 90.0, true);
        assert_eq!(c.center, (3160.0, 740.0));
        assert_eq!(c.placements(), before);
        c.items[1].x += 1000;
        c.show_all();
        assert_eq!((c.zoom, c.center, c.bounds), (1.0, (3700.0, 720.0), (0, 0, 7400, 1440)));
    }

    #[test]
    fn layout_page_takes_mouse_wheel_and_arrow_keys() {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        let v = view(&cfg(), host_live());
        let window = crate::render::offscreen().unwrap();
        window.set_size(slint::PhysicalSize::new(780, 660));
        v.ui.show().unwrap();
        v.ui.set_page(4);
        window.draw_if_needed(|r| {
            r.render(&mut vec![slint::Rgb8Pixel::default(); 780 * 660], 780);
        });
        let send = |e: WindowEvent| v.ui.window().dispatch_event(e);
        let at = |x: f32, y: f32| slint::LogicalPosition::new(x, y);
        let click = |x: f32, y: f32| {
            send(WindowEvent::PointerMoved { position: at(x, y) });
            send(WindowEvent::PointerPressed { position: at(x, y), button: PointerEventButton::Left });
            send(WindowEvent::PointerReleased { position: at(x, y), button: PointerEventButton::Left });
        };
        let key = |k: Key| {
            send(WindowEvent::KeyPressed { text: k.into() });
            send(WindowEvent::KeyReleased { text: k.into() });
        };
        let game = || v.state.borrow().canvas.as_ref().unwrap().placements().into_iter().find(|p| p.key == "game/D1").map(|p| (p.x, p.y)).unwrap();

        click(458.0, 370.0); // the game monitor is in the middle
        assert_eq!(v.ui.get_layout_position().as_str(), "메인컴 1 · 가로 1920 · 세로 0");
        key(Key::DownArrow);
        assert_eq!(game(), (1920, 1));
        send(WindowEvent::KeyPressed { text: Key::Shift.into() });
        key(Key::UpArrow);
        send(WindowEvent::KeyReleased { text: Key::Shift.into() });
        assert_eq!(game(), (1920, -9));
        assert!(v.ui.get_dirty());

        // Alt while dragging: a few pixels stay a few pixels. Without it the same drag snaps back.
        let drag = |alt: bool| {
            if alt {
                send(WindowEvent::KeyPressed { text: Key::Alt.into() });
            }
            send(WindowEvent::PointerMoved { position: at(458.0, 370.0) });
            send(WindowEvent::PointerPressed { position: at(458.0, 370.0), button: PointerEventButton::Left });
            send(WindowEvent::PointerMoved { position: at(458.0, 372.0) });
            send(WindowEvent::PointerReleased { position: at(458.0, 372.0), button: PointerEventButton::Left });
            if alt {
                send(WindowEvent::KeyReleased { text: Key::Alt.into() });
            }
        };
        drag(true);
        assert!(game().1 > 0 && game().1 != 180, "{:?}", game());
        drag(false);
        assert_eq!(game().0, 1920);

        send(WindowEvent::PointerScrolled { position: at(458.0, 370.0), delta_x: 0.0, delta_y: 60.0 });
        assert!(v.ui.get_zoom() > 1.0);
        for _ in 0..2 {
            click(200.0, 560.0); // empty desk
        }
        assert_eq!(v.ui.get_zoom(), 1.0);
        assert_eq!(v.ui.get_layout_position().as_str(), "");
        v.ui.hide().unwrap();
    }

    #[test]
    fn layout_names_and_colours_each_pc_and_keeps_away_ones() {
        let three = with(|c| c.pcs = vec![pc("거실", "192.168.0.10"), pc("편집컴", "10.0.0.7"), pc("채팅컴", "10.0.0.8:24850")]);
        let away = PlacedMonitor { info: mon("chat", "D1", 1280, 720, 0), x: 1920, y: 1440 };
        let live = SettingsLive {
            pc_statuses: Box::new(|| vec![("192.168.0.10".into(), PcStatus::Connected, Some("stream".into())), ("10.0.0.8".into(), PcStatus::NoAnswer, Some("chat".into()))]),
            away: vec![away],
            ..host_live()
        };
        let mut s = Settings::new(&three, &live);
        let c = s.canvas.as_ref().unwrap();
        let t: Vec<_> = c.tiles().into_iter().map(|t| (t.label.to_string(), t.pc, t.offline, t.size.to_string())).collect();
        assert_eq!(t[0], ("거실 1".into(), 1, false, "1920×1080".into()));
        assert_eq!(t[2], ("메인컴 1".into(), 0, false, "2560×1440".into()));
        assert_eq!(t[3], ("채팅컴 1".into(), 3, true, "연결 안 됨".into())); // dashed at its last spot
        assert!(!c.has_overlap());
        // Saving keeps the away monitor's spot and any spot not on the canvas.
        s.source.placements.push(Placement { key: "old/D1".into(), x: 9, y: 9 });
        let saved = s.save().unwrap().config.placements;
        assert!(saved.contains(&Placement { key: "chat/D1".into(), x: 1920, y: 1440 }));
        assert!(saved.contains(&Placement { key: "old/D1".into(), x: 9, y: 9 }));
        // The PC rows and the connection map follow the statuses.
        let rows = s.rows(&(live.pc_statuses)());
        let st: Vec<_> = rows.iter().map(|r| (r.status.to_string(), r.status_kind, r.pc)).collect();
        assert_eq!(st, [("연결됨".into(), 1, 1), ("-".into(), 0, 2), ("응답 없음".into(), 0, 3)]);
        let map: Vec<_> = s.map_pcs(&(live.pc_statuses)()).into_iter().map(|m| (m.name.to_string(), m.connected)).collect();
        assert_eq!(map, [("거실".into(), true), ("편집컴".into(), false), ("채팅컴".into(), false)]);
    }

    #[test]
    fn speed_values_and_key_save_and_clash() {
        let mut s = Settings::new(&with(|c| (c.file_speed_fast_mbps, c.speed_hotkey) = (80, "Ctrl+F11".into())), &host_live());
        assert_eq!((s.form.fast_speed.as_str(), s.form.speed_key.as_str()), ("80", "Ctrl+F11"));
        s.form.speed = "20".into();
        s.form.fast_speed = "5000".into();
        s.set_key(SPEED_KEY, "F9".into());
        let n = s.save().unwrap().config;
        assert_eq!((n.file_speed_limit_mbps, n.file_speed_fast_mbps, n.speed_hotkey.as_str()), (20, MAX_SPEED_MBPS, "F9"));
        // Any two of the lock, quick-switch and speed keys that are set and equal block saving.
        for (lock, quick) in [("F9", ""), ("", "F9"), ("F8", "F8")] {
            (s.form.lock_key, s.form.quick_key) = (lock.into(), quick.into());
            assert_eq!(s.problem().as_deref(), Some(KEY_CLASH), "{lock} {quick}");
            assert!(s.save().is_none());
        }
        (s.form.lock_key, s.form.quick_key) = ("F8".into(), "F7".into());
        assert_eq!(s.problem(), None);
        s.set_key(SPEED_KEY, String::new());
        (s.form.lock_key, s.form.quick_key) = (String::new(), String::new());
        assert_eq!(s.problem(), None); // three unused keys are fine
        // A PC row's key may not equal those three or another row's key.
        s.form.pcs.push(PcConfig { name: "편집컴".into(), address: "192.168.0.11".into(), hotkey: String::new() });
        s.form.pcs[0].hotkey = "F6".into();
        assert_eq!(s.problem(), None);
        for clash in [(0, "F6"), (1, "F6"), (2, "F6")] {
            (s.form.lock_key, s.form.quick_key, s.form.speed_key) = Default::default();
            let k = [&mut s.form.lock_key, &mut s.form.quick_key, &mut s.form.speed_key];
            *k[clash.0] = clash.1.into();
            assert_eq!(s.problem().as_deref(), Some(KEY_CLASH), "{clash:?}");
        }
        (s.form.lock_key, s.form.quick_key, s.form.speed_key) = Default::default();
        s.form.pcs[1].hotkey = "F6".into();
        assert_eq!(s.problem().as_deref(), Some(KEY_CLASH), "two rows");
        s.form.pcs[1].hotkey = "F5".into();
        assert_eq!(s.problem(), None);
        (s.form.pcs[0].hotkey, s.form.pcs[1].hotkey) = (String::new(), String::new());
        // The warning compares the peer with the value of the mode in use.
        s.form.fast_speed = "0".into();
        assert_eq!(s.speed_warning(Some(0), true), "");
        assert_eq!(s.speed_warning(Some(0), false), "상대 PC 설정은 제한 없음, 실제 전송 속도는 20MB/s예요.");
    }

    #[test]
    fn speed_key_shows_in_the_window_and_clears() {
        let v = view(&with(|c| c.speed_hotkey = "F9".into()), host_live());
        assert_eq!(v.ui.get_speed_key().as_str(), "F9");
        v.ui.invoke_hotkey_clear(SPEED_KEY);
        assert_eq!(v.ui.get_speed_key().as_str(), "");
        v.ui.invoke_save();
        assert_eq!(saved(&v).config.speed_hotkey, "");
    }

    #[test]
    fn hotkey_capture_like_csharp() {
        assert_eq!(capture("\u{F72F}", false, false, false), Capture::Set("Scroll".into()));
        assert_eq!(capture("`", true, true, false), Capture::Set("Ctrl+Alt+Oem3".into()));
        assert_eq!(capture("a", true, false, true), Capture::Set("Ctrl+Shift+A".into()));
        assert_eq!(capture("!", false, false, true), Capture::Set("Shift+D1".into()));
        assert_eq!(capture("\u{F70B}", false, false, false), Capture::Set("F8".into()));
        assert_eq!(capture("\u{1b}", true, false, false), Capture::Cancel);
        assert_eq!(capture("\u{8}", false, false, false), Capture::Clear);
        assert_eq!(capture("\u{7f}", true, false, false), Capture::Set("Ctrl+Delete".into()));
        assert_eq!(capture("\u{11}", true, false, false), Capture::Wait);
        assert_eq!(capture("[", false, false, false), Capture::Unusable("[ 키는 쓸 수 없어요".into()));
        assert_eq!(pretty("Ctrl+Alt+Oem3"), "Ctrl+Alt+`");
        assert_eq!(pretty("Scroll"), "Scroll Lock");
        assert_eq!(pretty("Shift+D1"), "Shift+1");
    }

    #[test]
    fn file_tab_shows_the_list_and_remove_calls_back() {
        let got = Rc::new(RefCell::new(Vec::new()));
        let g = got.clone();
        let live = SettingsLive {
            list: Box::new(|| Some(crate::render::sample_list(2, false))),
            remove: Box::new(move |owner, id, i| g.borrow_mut().push((owner.map(String::from), id, i))),
            ..Default::default()
        };
        let v = view(&cfg(), live);
        let p = v.ui.get_pending();
        assert_eq!(p.rows.row_count(), 2);
        assert_eq!(p.summary, "편집 PC에서 복사함 · 2개 · 1.2GB");
        assert!(p.can_remove);
        v.ui.invoke_remove_pending(1);
        assert_eq!(*got.borrow(), [(Some("EDIT".to_string()), [7u8; 16], 1)]);
        // Nothing copied: the tab says how to fill it.
        let v = view(&cfg(), SettingsLive::default());
        assert_eq!(v.ui.get_pending().summary, "복사한 파일이 없어요. 파일을 복사(Ctrl+C)하면 여기에 보여요.");
        assert_eq!(v.ui.get_pending().rows.row_count(), 0);
    }

    #[test]
    fn n0_groups_thousands() {
        assert_eq!((n0(0), n0(999), n0(1000), n0(100_000), n0(1_234_567)), ("0".into(), "999".into(), "1,000".into(), "100,000".into(), "1,234,567".into()));
    }
}
