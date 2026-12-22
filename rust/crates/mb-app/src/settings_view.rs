//! The settings window (C# `SettingsForm` in the new look). Nothing is applied before 저장; `show` returns the new
//! settings and the tray saves them (ruling R10). Only the theme is previewed live, and only in this window.

use crate::ui::{SettingsWindow, Theme, Tile};
use mb_core::config::{AppConfig, Hotkey, PcConfig, Role};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::layout::monitor_info::{MonitorInfo, PlacedMonitor, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

pub const MAX_FILE_LIMIT_MB: i32 = 100_000;
pub const MAX_SPEED_MBPS: i32 = 1_000;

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
    pub progress: Box<dyn Fn() -> Option<TransferProgress>>,
    pub connected: Box<dyn Fn() -> bool>,
    /// True while a hotkey box waits for a key: the game PC must not act on its own hotkeys then.
    pub capturing: Box<dyn Fn(bool)>,
    pub is_admin: bool,
    /// The game PC's layout including the stream PC's monitors (`HostService::layout`); `None` on the stream PC.
    pub layout: Option<VirtualLayout>,
    pub host_pc_id: String,
    /// The UAC helper service is installed (it lives outside AppConfig).
    pub uac_helper: bool,
    pub stream_deck_present: bool,
    pub theme: ThemeChoice,
    /// Stream PC: "이 PC의 IP: …" so the user can type it on the game PC. Empty hides it.
    pub local_addresses: String,
    pub version: String,
}

impl Default for SettingsLive {
    fn default() -> Self {
        Self {
            peer_limit_mb: Box::new(|| None),
            peer_speed_mbps: Box::new(|| None),
            progress: Box::new(|| None),
            connected: Box::new(|| false),
            capturing: Box::new(|_| {}),
            is_admin: true,
            layout: None,
            host_pc_id: String::new(),
            uac_helper: false,
            stream_deck_present: false,
            theme: ThemeChoice::Dark,
            local_addresses: String::new(),
            version: String::new(),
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
    address: String,
    port: String,
    password: String,
    enhanced: bool,
    hide_cursor: bool,
    lock_key: String,
    quick_key: String,
    start_locked: bool,
    file_limit: String,
    speed: String,
    auto_start: bool,
    stream_deck: bool,
    uac_helper: bool,
    theme: ThemeChoice,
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
}

impl Item {
    fn intersects(&self, o: &Item) -> bool {
        self.x < o.x + o.info.width && o.x < self.x + self.info.width && self.y < o.y + o.info.height && o.y < self.y + self.info.height
    }
}

/// Layout editor state (C# `LayoutCanvas`): drag, snap, overlap.
struct Canvas {
    items: Vec<Item>,
    host_pc_id: String,
    /// (item, pointer at press, item position at press, scale)
    drag: Option<(usize, (f32, f32), (i32, i32), f32)>,
    bounds: (i32, i32, i32, i32),
}

impl Canvas {
    fn new(layout: &VirtualLayout, host_pc_id: &str) -> Canvas {
        let mut groups: Vec<(String, Vec<&PlacedMonitor>)> = Vec::new();
        for m in &layout.monitors {
            match groups.iter_mut().find(|(id, _)| *id == m.info.pc_id) {
                Some((_, g)) => g.push(m),
                None => groups.push((m.info.pc_id.clone(), vec![m])),
            }
        }
        let mut items = Vec::new();
        for (id, mut g) in groups {
            g.sort_by_key(|m| (m.info.os_x, m.info.os_y));
            let name = if id == host_pc_id { "게임컴" } else { "송출컴" };
            for (n, m) in g.into_iter().enumerate() {
                items.push(Item { info: m.info.clone(), label: format!("{name} {}", n + 1), x: m.x, y: m.y });
            }
        }
        let mut c = Canvas { items, host_pc_id: host_pc_id.to_string(), drag: None, bounds: (0, 0, 1, 1) };
        // shortcut: fitted once at open; C# also refits on resize. Refit there if monitors get dragged off view.
        c.bounds = c.fit();
        c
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
        let hit = self.items.iter().rposition(|i| {
            vx >= i.x as f32 && vx < (i.x + i.info.width) as f32 && vy >= i.y as f32 && vy < (i.y + i.info.height) as f32
        });
        self.drag = hit.map(|i| (i, (mx, my), (self.items[i].x, self.items[i].y), scale));
    }

    fn drag_to(&mut self, mx: f32, my: f32) -> bool {
        let Some((i, (px, py), (sx, sy), scale)) = self.drag else { return false };
        let x = sx + ((mx - px) / scale).round() as i32;
        let y = sy + ((my - py) / scale).round() as i32;
        let others: Vec<PlacedMonitor> = self
            .items
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, o)| PlacedMonitor { info: o.info.clone(), x: o.x, y: o.y })
            .collect();
        let it = &self.items[i];
        // Snap distance is ~8 screen pixels whatever the zoom.
        let (x, y) = VirtualLayout::snap(x, y, it.info.width, it.info.height, &others, (8.0 / scale) as i32);
        self.items[i].x = x;
        self.items[i].y = y;
        true
    }

    fn release(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// Drawing order puts the dragged monitor on top.
    fn tiles(&self) -> Vec<Tile> {
        let dragged = self.drag.map(|d| d.0);
        let mut order: Vec<usize> = (0..self.items.len()).filter(|i| Some(*i) != dragged).collect();
        order.extend(dragged);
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
                    size: format!("{}×{}", it.info.width, it.info.height).into(),
                    host: it.info.pc_id == self.host_pc_id,
                    bad: self.overlaps(i),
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
}

impl Settings {
    fn new(cfg: &AppConfig, live: &SettingsLive) -> Settings {
        let form = Form {
            host: cfg.role == Role::Host,
            address: cfg.pcs.first().map(|p| p.address.clone()).unwrap_or_default(),
            port: cfg.port.clamp(1, 65535).to_string(),
            password: cfg.password.clone(),
            enhanced: cfg.enhanced_security,
            hide_cursor: cfg.hide_receiver_cursor,
            lock_key: cfg.lock_hotkey.clone(),
            quick_key: cfg.quick_switch_hotkey.clone(),
            start_locked: cfg.start_locked,
            file_limit: cfg.file_size_limit_mb.clamp(1, MAX_FILE_LIMIT_MB).to_string(),
            speed: cfg.file_speed_limit_mbps.clamp(0, MAX_SPEED_MBPS).to_string(),
            auto_start: cfg.auto_start,
            stream_deck: cfg.stream_deck_plugin,
            uac_helper: live.uac_helper,
            theme: live.theme,
        };
        let canvas = live.layout.as_ref().map(|l| Canvas::new(l, &live.host_pc_id));
        let original_placements = canvas.as_ref().map(|c| c.placements()).unwrap_or_default();
        Settings { source: cfg.clone(), original: form.clone(), form, canvas, original_placements }
    }

    fn port(&self) -> i32 {
        num(&self.form.port, 1, 65535, &self.original.port)
    }

    fn limit(&self) -> i32 {
        num(&self.form.file_limit, 1, MAX_FILE_LIMIT_MB, &self.original.file_limit)
    }

    fn speed(&self) -> i32 {
        num(&self.form.speed, 0, MAX_SPEED_MBPS, &self.original.speed)
    }

    /// Writes numbers back as the window will keep them (after Enter or leaving the box).
    fn normalize_numbers(&mut self) {
        self.form.port = self.port().to_string();
        self.form.file_limit = self.limit().to_string();
        self.form.speed = self.speed().to_string();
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
        if f.host && f.address.trim().is_empty() {
            return Some("송출컴 IP를 입력해 주세요. 송출컴 설정 창 맨 아래에 나와 있어요.".into());
        }
        // Both empty is fine: "not used" twice is not a clash.
        if f.host && !f.lock_key.is_empty() && f.lock_key == f.quick_key {
            return Some("가두기 키와 빠른 전환 키를 다르게 정해 주세요.".into());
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

    fn speed_warning(&self, peer: Option<i32>) -> String {
        let own = self.speed();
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
        // One field until the PC table: it edits the first PC; an untouched field changes nothing.
        if f.address != self.original.address {
            let address = f.address.trim().to_string();
            match c.pcs.first_mut() {
                _ if address.is_empty() => c.pcs.clear(),
                Some(pc) => pc.address = address,
                None => c.pcs.push(PcConfig { name: "송출컴".into(), address, hotkey: String::new() }),
            }
        }
        c.receiver_address = c.pcs.first().map(|p| p.address.clone()).unwrap_or_default();
        c.port = self.port();
        c.password = f.password.clone();
        c.enhanced_security = f.enhanced;
        c.hide_receiver_cursor = f.hide_cursor;
        c.lock_hotkey = f.lock_key.clone();
        c.quick_switch_hotkey = f.quick_key.clone();
        c.file_size_limit_mb = self.limit();
        c.file_speed_limit_mbps = self.speed();
        c.auto_start = f.auto_start;
        c.stream_deck_plugin = f.stream_deck;
        c.start_locked = f.start_locked;
        if let Some(canvas) = &self.canvas {
            c.placements = canvas.placements();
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
    f.address = ui.get_address().into();
    f.port = ui.get_port().into();
    f.password = ui.get_password().into();
    f.enhanced = ui.get_enhanced();
    f.start_locked = ui.get_start_locked();
    f.file_limit = ui.get_file_limit().into();
    f.speed = ui.get_speed().into();
    f.theme = ThemeChoice::from_index(ui.get_theme());
    f.hide_cursor = ui.get_hide_cursor();
    f.stream_deck = ui.get_stream_deck();
    f.auto_start = ui.get_auto_start();
    f.uac_helper = ui.get_uac_helper();
}

fn write_form(ui: &SettingsWindow, f: &Form) {
    ui.set_role(if f.host { 0 } else { 1 });
    ui.set_address(f.address.as_str().into());
    ui.set_port(f.port.as_str().into());
    ui.set_password(f.password.as_str().into());
    ui.set_enhanced(f.enhanced);
    ui.set_start_locked(f.start_locked);
    ui.set_file_limit(f.file_limit.as_str().into());
    ui.set_speed(f.speed.as_str().into());
    ui.set_theme(f.theme.index());
    ui.set_hide_cursor(f.hide_cursor);
    ui.set_stream_deck(f.stream_deck);
    ui.set_auto_start(f.auto_start);
    ui.set_uac_helper(f.uac_helper);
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

/// Everything shown that follows from the state (problem, warnings, visibility, keys, layout).
fn refresh(ui: &SettingsWindow, st: &Settings, live: &SettingsLive) {
    let v = st.visible();
    ui.set_show_host(v.address && v.hotkeys);
    ui.set_show_receiver(v.hide_cursor && v.uac);
    ui.set_lock_key(pretty(&st.form.lock_key).into());
    ui.set_quick_key(pretty(&st.form.quick_key).into());
    ui.set_error(st.problem().unwrap_or_default().into());
    ui.set_dirty(st.dirty());
    ui.set_admin_text(if live.is_admin { String::new() } else { mb_win::admin::settings(if st.form.host { Role::Host } else { Role::Receiver }) }.into());
    if let Some(c) = &st.canvas {
        ui.set_tiles(ModelRc::new(VecModel::from(c.tiles())));
    }
    apply_theme(ui, st.form.theme.is_dark());
    refresh_live(ui, st, live);
}

/// Values that change while the window is open (C# `UpdateLive`, once a second).
fn refresh_live(ui: &SettingsWindow, st: &Settings, live: &SettingsLive) {
    ui.set_limit_warn(st.limit_warning((live.peer_limit_mb)()).into());
    ui.set_speed_warn(st.speed_warning((live.peer_speed_mbps)()).into());
    let p = (live.progress)();
    ui.set_transfer_active(p.is_some());
    ui.set_transfer_bad(p.as_ref().is_some_and(|p| p.state == TransferState::Failed));
    ui.set_transfer_done(p.as_ref().map_or(0.0, |p| if p.total <= 0 { 0.0 } else { (p.done as f64 / p.total as f64) as f32 }));
    ui.set_transfer_text(p.map_or("전송 중인 파일이 없어요".to_string(), |p| p.describe()).into());
    ui.set_connected((live.connected)());
}

impl View {
    pub(crate) fn new(cfg: &AppConfig, live: SettingsLive) -> Result<View, slint::PlatformError> {
        let ui = SettingsWindow::new()?;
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
            ui.set_import_hint(import_hint().into());
            ui.set_version_text(format!("버전 {}", live.version).into());
            if let Some(c) = &st.canvas {
                let (a, b, x, y) = c.bounds;
                ui.set_min_x(a);
                ui.set_min_y(b);
                ui.set_max_x(x);
                ui.set_max_y(y);
            }
            ui.set_empty_hint(if (live.connected)() { "" } else { "송출컴과 연결되면 송출컴 모니터도 여기에 나타나요." }.into());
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
            let set_msg = |m: &str| if which == 0 { ui.set_lock_message(m.into()) } else { ui.set_quick_message(m.into()) };
            let done = match capture(&text, ctrl, alt, shift) {
                Capture::Wait => return false,
                Capture::Unusable(m) => {
                    set_msg(&m);
                    return false;
                }
                Capture::Cancel => true,
                Capture::Clear => set_key(&s, which, String::new()),
                Capture::Set(k) => set_key(&s, which, k),
            };
            set_msg("");
            refresh(&ui, &s.borrow(), &l);
            done
        });
        let w = ui.as_weak();
        let (s, l) = (state.clone(), live.clone());
        ui.on_hotkey_clear(move |which| {
            set_key(&s, which, String::new());
            refresh(&w.unwrap(), &s.borrow(), &l);
        });
        let (w, l) = (ui.as_weak(), live.clone());
        ui.on_capturing(move |on| {
            if !on {
                // Leaving the box shows the chosen key again (C# OnLeave).
                let ui = w.unwrap();
                ui.set_lock_message("".into());
                ui.set_quick_message("".into());
            }
            (l.capturing)(on)
        });

        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_press(move |x, y, scale, ox, oy| {
            let mut st = s.borrow_mut();
            if let Some(c) = &mut st.canvas {
                c.press(x, y, scale, ox, oy);
                w.unwrap().set_tiles(ModelRc::new(VecModel::from(c.tiles())));
            }
        });
        let w = ui.as_weak();
        let s = state.clone();
        ui.on_canvas_drag(move |x, y| {
            let mut st = s.borrow_mut();
            if let Some(c) = st.canvas.as_mut().filter(|c| c.drag.is_some()) {
                c.drag_to(x, y);
                w.unwrap().set_tiles(ModelRc::new(VecModel::from(c.tiles())));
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

fn set_key(s: &Rc<RefCell<Settings>>, which: i32, key: String) -> bool {
    let mut st = s.borrow_mut();
    if which == 0 {
        st.form.lock_key = key;
    } else {
        st.form.quick_key = key;
    }
    true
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
    fn address_field_edits_the_pc_list() {
        let saved = |cfg: &AppConfig, address: &str| {
            let mut s = Settings::new(cfg, &SettingsLive::default());
            s.form.address = address.into();
            let c = s.save().expect("valid").config;
            assert_eq!(c.receiver_address, c.pcs.first().map_or("", |p| p.address.as_str()));
            c.pcs
        };
        assert_eq!(saved(&with(|c| c.pcs.clear()), " 10.0.0.2 "), [pc("송출컴", "10.0.0.2")]);
        let two = with(|c| c.pcs = vec![PcConfig { hotkey: "F9".into(), ..pc("거실", "a") }, pc("노트북", "b")]);
        assert_eq!(saved(&two, "a"), two.pcs); // untouched field: nothing is lost
        assert_eq!(saved(&two, "c")[0], PcConfig { hotkey: "F9".into(), ..pc("거실", "c") });
        assert_eq!(saved(&two, "c")[1], two.pcs[1]);
        assert!(saved(&with(|c| c.role = Role::Receiver), "").is_empty());
    }

    fn cfg() -> AppConfig {
        with(|_| {})
    }

    /// AppConfig has private fields, so tests change a default one.
    fn with(f: impl FnOnce(&mut AppConfig)) -> AppConfig {
        let mut c = AppConfig::default();
        c.password = "pw".into();
        c.pcs = vec![pc("송출컴", "192.168.0.10")];
        f(&mut c);
        c
    }

    fn host_live() -> SettingsLive {
        SettingsLive { layout: Some(layout()), host_pc_id: "game".into(), ..Default::default() }
    }

    #[test]
    fn save_applies_all_fields() {
        let mut s = Settings::new(&cfg(), &host_live());
        assert!(!s.dirty());
        let f = &mut s.form;
        f.address = " 10.0.0.2 ".into();
        f.port = "5000".into();
        f.password = "longpassword".into();
        f.enhanced = true;
        f.hide_cursor = false;
        f.lock_key = "F8".into();
        f.quick_key = "".into();
        f.start_locked = true;
        f.file_limit = "800".into();
        f.speed = "0".into();
        f.auto_start = true;
        f.stream_deck = true;
        f.uac_helper = true;
        f.theme = ThemeChoice::Light;
        let c = s.canvas.as_mut().unwrap();
        c.press(10.0, 100.0, 1.0, 0.0, 0.0); // above 송출컴 1 (it starts at y 180): nothing to drag
        assert!(c.drag.is_none());
        c.press(10.0, 200.0, 1.0, 0.0, 0.0);
        c.drag_to(10.0, 100.0);
        c.release();
        assert!(s.dirty());
        let saved = s.save().expect("valid");
        let n = &saved.config;
        assert_eq!(n.role, Role::Host);
        assert_eq!(n.pcs, [pc("송출컴", "10.0.0.2")]);
        assert_eq!(n.port, 5000);
        assert_eq!(n.password, "longpassword");
        assert!(n.enhanced_security && !n.hide_receiver_cursor && n.start_locked && n.auto_start && n.stream_deck_plugin);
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
        f.address = "a".into();
        f.port = "7".into();
        f.password = "p".into();
        f.enhanced = true;
        f.hide_cursor = !f.hide_cursor;
        f.start_locked = true;
        f.file_limit = "8".into();
        f.speed = "9".into();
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
        v.ui.invoke_numbers_finished();
        assert_eq!((v.ui.get_port().as_str(), v.ui.get_file_limit().as_str(), v.ui.get_speed().as_str()), ("24850", "800", "30"));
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
        s.form.address = " ".into();
        assert_eq!(s.problem().as_deref(), Some("송출컴 IP를 입력해 주세요. 송출컴 설정 창 맨 아래에 나와 있어요."));
        s.form.address = "1.2.3.4".into();
        s.form.lock_key = "Scroll".into();
        s.form.quick_key = "Scroll".into();
        assert_eq!(s.problem().as_deref(), Some("가두기 키와 빠른 전환 키를 다르게 정해 주세요."));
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
        assert_eq!(s.speed_warning(Some(10)), "상대 PC 설정은 10MB/s, 실제 전송 속도는 10MB/s예요.");
        assert_eq!(s.speed_warning(Some(0)), "상대 PC 설정은 제한 없음, 실제 전송 속도는 30MB/s예요.");
        assert_eq!(s.speed_warning(Some(30)), "");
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
        let mut c = Canvas::new(&layout(), "game");
        let labels: Vec<_> = c.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["송출컴 1", "송출컴 2", "게임컴 1"]); // grouped per PC in first-seen order, like C# GroupBy
        assert!(!c.has_overlap());
        // Drag 송출컴 2 5 px into the game monitor: snaps back flush (threshold 8 at scale 1).
        c.press(4500.0, 200.0, 1.0, 0.0, 0.0);
        c.drag_to(4500.0 - 5.0, 200.0);
        assert_eq!(c.items[1].x, 4480);
        c.drag_to(4500.0 - 100.0, 200.0);
        assert_eq!(c.items[1].x, 4380);
        assert!(c.has_overlap() && c.tiles().last().unwrap().bad); // dragged one drawn last, marked
        assert!(c.release());
        assert!(!c.release());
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
    fn n0_groups_thousands() {
        assert_eq!((n0(0), n0(999), n0(1000), n0(100_000), n0(1_234_567)), ("0".into(), "999".into(), "1,000".into(), "100,000".into(), "1,234,567".into()));
    }
}
