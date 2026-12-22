//! Window pictures for checking the look without opening a window (C# `--render-*`). Drawn by Slint's software
//! renderer into memory and written as PNG. Task 15 wires these to the command line.

use crate::settings_view::{SettingsLive, ThemeChoice, View};
use mb_core::config::{AppConfig, Role};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::layout::monitor_info::{MonitorInfo, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The C# render switches: peer has the same limit, speed guide open, enhanced security on.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderOpts {
    pub same_limit: bool,
    pub speed_guide: bool,
    pub enhanced: bool,
}

const MENUS: [&str; 5] = ["connection", "hotkeys", "files", "this-pc", "layout"];
const SIZE: (u32, u32) = (780, 600);

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

thread_local! {
    static WINDOW: std::cell::OnceCell<Rc<MinimalSoftwareWindow>> = const { std::cell::OnceCell::new() };
}

/// Offscreen drawing on this thread (Slint's platform is per thread). Fails if real windows already run here.
pub(crate) fn offscreen() -> io::Result<Rc<MinimalSoftwareWindow>> {
    WINDOW.with(|cell| {
        if let Some(w) = cell.get() {
            return Ok(w.clone());
        }
        let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(w.clone()))).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(cell.get_or_init(|| w).clone())
    })
}

fn write_png(path: &Path, w: u32, h: u32, px: &[Rgb8Pixel]) -> io::Result<()> {
    let data: Vec<u8> = px.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let mut enc = png::Encoder::new(io::BufWriter::new(std::fs::File::create(path)?), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().map_err(io::Error::other)?.write_image_data(&data).map_err(io::Error::other)
}

fn draw(window: &MinimalSoftwareWindow, path: &Path) -> io::Result<()> {
    let (w, h) = SIZE;
    let mut px = vec![Rgb8Pixel::default(); (w * h) as usize];
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut px, w as usize);
    });
    write_png(path, w, h, &px)
}

/// Sample data like C# `RenderSettings`: a 2560×1440 game monitor between two 1920×1080 stream monitors,
/// a big file being received.
fn sample(receiver: bool, opts: RenderOpts) -> (AppConfig, SettingsLive) {
    let mon = |pc: &str, dev: &str, w, h, x| MonitorInfo { pc_id: pc.into(), device_name: dev.into(), width: w, height: h, os_x: x, os_y: 0, scale: 1.0 };
    let (game, s1, s2) = (mon("game", r"\\.\DISPLAY1", 2560, 1440, 0), mon("stream", r"\\.\DISPLAY1", 1920, 1080, 0), mon("stream", r"\\.\DISPLAY2", 1920, 1080, 1920));
    let p = |m: &MonitorInfo, x, y| Placement { key: m.key(), x, y };
    let layout = VirtualLayout::new(vec![s1.clone(), game.clone(), s2.clone()], vec![p(&s1, 0, 180), p(&game, 1920, 0), p(&s2, 4480, 180)]);
    let mut cfg = AppConfig::default();
    cfg.password = "x".into();
    cfg.enhanced_security = opts.enhanced;
    cfg.receiver_address = "192.168.0.10".into();
    cfg.file_size_limit_mb = 80_000;
    cfg.quick_switch_hotkey = String::new();
    cfg.role = if receiver { Role::Receiver } else { Role::Host };
    let progress = TransferProgress {
        sending: false,
        peer_name: "송출컴".into(),
        name: "2026-11-08 23-00-51.mkv".into(),
        total: 74_732_929_434,
        done: 18_683_232_358,
        elapsed_ms: 165_000,
        state: TransferState::Running,
    };
    let same = opts.same_limit;
    let live = SettingsLive {
        peer_limit_mb: Box::new(move || Some(if same { 80_000 } else { 500 })),
        peer_speed_mbps: Box::new(move || Some(if same { 30 } else { 10 })),
        progress: Box::new(move || Some(progress.clone())),
        connected: Box::new(|| true),
        is_admin: false,
        layout: (!receiver).then_some(layout),
        host_pc_id: "game".into(),
        stream_deck_present: true,
        local_addresses: if receiver { "이 PC의 IP: 172.30.1.5  (게임컴 설정의 '송출컴 IP'에 넣으세요)".into() } else { String::new() },
        version: "0.7.0".into(),
        ..Default::default()
    };
    (cfg, live)
}

/// Writes `settings-<host|receiver>-<dark|light>-<n>-<menu>.png` for every menu, theme and role into `dir`.
pub fn render_settings(dir: &Path, opts: RenderOpts) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let window = offscreen()?;
    window.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    let mut out = Vec::new();
    for receiver in [false, true] {
        for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
            let (cfg, mut live) = sample(receiver, opts);
            live.theme = theme;
            let view = View::new(&cfg, live).map_err(|e| io::Error::other(e.to_string()))?;
            view.ui.set_guide_open(opts.speed_guide);
            view.ui.show().map_err(|e| io::Error::other(e.to_string()))?;
            for (i, menu) in MENUS.iter().enumerate() {
                view.ui.set_page(i as i32);
                let name = format!("settings-{}-{}-{}-{menu}.png", if receiver { "receiver" } else { "host" }, if theme == ThemeChoice::Dark { "dark" } else { "light" }, i + 1);
                let path = dir.join(name);
                draw(&window, &path)?;
                out.push(path);
            }
            view.ui.hide().map_err(|e| io::Error::other(e.to_string()))?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_every_menu_theme_and_role() {
        // MB_RENDER_DIR keeps the pictures for looking at them.
        let keep = std::env::var_os("MB_RENDER_DIR");
        let dir = keep.clone().map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("mb-render-{}", std::process::id())));
        let files = render_settings(&dir, RenderOpts::default()).unwrap();
        assert_eq!(files.len(), 20);
        for f in &files {
            let d = png::Decoder::new(io::BufReader::new(std::fs::File::open(f).unwrap()));
            let r = d.read_info().unwrap();
            assert_eq!((r.info().width, r.info().height), SIZE);
        }
        if keep.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
