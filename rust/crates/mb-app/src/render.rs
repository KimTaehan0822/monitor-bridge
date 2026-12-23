//! Window pictures for checking the look without opening a window (C# `--render-*`). Drawn by Slint's software
//! renderer into memory and written as PNG. Task 15 wires these to the command line (ruling R4).

use crate::host::{HostStatus, PcStatus};
use crate::settings_view::{SettingsLive, ThemeChoice, View};
use crate::tray_app;
use crate::ui::{PasteConfirmWindow, Theme, TransferWindow, TrayMenu};
use crate::windows_view;
use mb_core::files::transfer::{FileListOffer, ListView};
use mb_core::protocol::messages::FileItem;
use mb_core::config::{AppConfig, PcConfig, Role};
use mb_core::files::progress::{TransferProgress, TransferState};
use mb_core::layout::monitor_info::{MonitorInfo, PlacedMonitor, Placement};
use mb_core::layout::virtual_layout::VirtualLayout;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The C# render switches: peer has the same limit, speed guide open, enhanced security on.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RenderOpts {
    pub same_limit: bool,
    pub speed_guide: bool,
    pub enhanced: bool,
}

const MENUS: [&str; 5] = ["connection", "hotkeys", "files", "this-pc", "layout"];
const SIZE: (u32, u32) = (780, 660);
const FILES_TALL: u32 = 1000;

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
    draw_sized(window, path, SIZE.0, SIZE.1)
}

fn draw_sized(window: &MinimalSoftwareWindow, path: &Path, w: u32, h: u32) -> io::Result<()> {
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
    cfg.pcs = vec![PcConfig { name: "서브컴퓨터".into(), address: "192.168.0.10".into(), hotkey: String::new() }];
    cfg.file_size_limit_mb = 80_000;
    cfg.quick_switch_hotkey = String::new();
    (cfg.file_speed_fast_mbps, cfg.speed_hotkey) = (0, "Ctrl+F11".into());
    cfg.role = if receiver { Role::Receiver } else { Role::Host };
    let progress = TransferProgress {
        sending: false,
        peer_name: "서브컴퓨터".into(),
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
        pc_statuses: Box::new(|| vec![("192.168.0.10".into(), PcStatus::Connected, Some("stream".into()))]),
        stream_deck_present: true,
        local_addresses: if receiver { "이 PC의 IP: 172.30.1.5 (메인컴 설정의 '연결할 PC'에 넣으세요)".into() } else { String::new() },
        version: "0.7.0".into(),
        list: Box::new(|| Some(sample_list(3, false))),
        ..Default::default()
    };
    (cfg, live)
}

/// The game PC with three receiving PCs: 서브컴퓨터 (two monitors) and 편집컴 connected, 채팅컴 away with the wrong
/// password (its monitor dashed below the game monitor), and a search that found one PC already in the table.
fn sample_three() -> (AppConfig, SettingsLive) {
    let (mut cfg, mut live) = sample(false, RenderOpts::default());
    let pc = |name: &str, address: &str, hotkey: &str| PcConfig { name: name.into(), address: address.into(), hotkey: hotkey.into() };
    cfg.pcs = vec![pc("서브컴퓨터", "192.168.0.10", "Ctrl+Alt+D2"), pc("편집컴", "192.168.0.21", "Ctrl+Alt+D3"), pc("채팅컴", "192.168.0.30", "")];
    let mon = |pc: &str, dev: &str, w, h| MonitorInfo { pc_id: pc.into(), device_name: dev.into(), width: w, height: h, os_x: 0, os_y: 0, scale: 1.0 };
    let (game, s1, s2, edit, chat) = (mon("game", "D1", 2560, 1440), mon("stream", "D1", 1920, 1080), mon("stream", "D2", 1920, 1080), mon("edit", "D1", 1920, 1080), mon("chat", "D1", 1920, 1080));
    let p = |m: &MonitorInfo, x, y| Placement { key: m.key(), x, y };
    let placements = vec![p(&s1, 0, 180), p(&game, 1920, 0), p(&s2, 4480, 180), p(&edit, 6400, 180), p(&chat, 2240, 1440)];
    live.layout = Some(VirtualLayout::new(vec![s1, game, s2, edit], placements));
    live.away = vec![PlacedMonitor { info: chat, x: 2240, y: 1440 }];
    live.pc_statuses = Box::new(|| {
        vec![
            ("192.168.0.10".into(), PcStatus::Connected, Some("stream".into())),
            ("192.168.0.21".into(), PcStatus::Connected, Some("edit".into())),
            ("192.168.0.30".into(), PcStatus::WrongPassword, Some("chat".into())),
        ]
    });
    (cfg, live)
}

/// Writes `settings-<host|receiver>-<dark|light>-<n>-<menu>.png` for every menu, theme and role into `dir`, and
/// `settings-three-<dark|light>-<n>-<menu>.png` (connection, layout) for a game PC with three receiving PCs.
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
            // The 파일 page whole: its copied-file list sits below the first screen.
            view.ui.set_page(2);
            window.set_size(PhysicalSize::new(SIZE.0, FILES_TALL));
            let path = dir.join(format!("settings-{}-{}-3-files-whole.png", if receiver { "receiver" } else { "host" }, if theme == ThemeChoice::Dark { "dark" } else { "light" }));
            draw_sized(&window, &path, SIZE.0, FILES_TALL)?;
            out.push(path);
            window.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
            view.ui.hide().map_err(|e| io::Error::other(e.to_string()))?;
        }
    }
    for theme in [ThemeChoice::Dark, ThemeChoice::Light] {
        let (cfg, mut live) = sample_three();
        live.theme = theme;
        let view = View::new(&cfg, live).map_err(err)?;
        view.picture_found(vec![("STREAM-PC".into(), "192.168.0.10".into()), ("LAPTOP".into(), "192.168.0.44".into())]);
        view.ui.show().map_err(err)?;
        for i in [0, 4] {
            view.ui.set_page(i as i32);
            let name = format!("settings-three-{}-{}-{}.png", if theme == ThemeChoice::Dark { "dark" } else { "light" }, i + 1, MENUS[i]);
            let path = dir.join(name);
            draw(&window, &path)?;
            out.push(path);
        }
        view.ui.hide().map_err(err)?;
    }
    Ok(out)
}

fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Shows `ui` offscreen at `width` × its natural height (logical = physical here) and writes it to `path`.
fn snap<C: ComponentHandle>(ui: &C, width: u32, natural_height: impl Fn(&C) -> f32, path: &Path) -> io::Result<()> {
    let window = offscreen()?;
    window.set_size(PhysicalSize::new(width, 100));
    ui.show().map_err(err)?;
    let h = natural_height(ui).ceil() as u32;
    window.set_size(PhysicalSize::new(width, h));
    let r = draw_sized(&window, path, width, h);
    ui.hide().map_err(err)?;
    r
}

const THEMES: [(bool, &str); 2] = [(true, "dark"), (false, "light")];

/// The mockup's sample: three files going from the game PC to the stream PC, 62% done.
fn sample_transfer() -> TransferProgress {
    let total = 1_288_490_189; // 1.2GB
    TransferProgress {
        sending: true,
        peer_name: "서브컴퓨터".into(),
        name: "방송_오프닝_2026.mp4 외 2개".into(),
        total,
        done: total * 62 / 100,
        elapsed_ms: 28_000,
        state: TransferState::Running,
    }
}

/// A list 편집 PC copied: `n` items from three, repeated (a video, a long-named sound file, a folder), 1.2GB in all.
pub(crate) fn sample_list(n: usize, locked: bool) -> ListView {
    let item = |name: &str, bytes: i64, folder| FileItem { name: name.into(), bytes, folder };
    let items = vec![
        item("방송_오프닝_2026.mp4", 1_073_741_824, false),
        item("배경음악_로파이_플레이리스트_2026년_12월_방송용_최종본_진짜최종.wav", 157_286_400, false),
        item("썸네일 모음", 307_200, true),
    ];
    ListView { owner: Some("EDIT".into()), from_label: "편집 PC".into(), id: [7; 16], items: items.into_iter().cycle().take(n).collect(), more: 0, count: n as i32, total_bytes: 1_288_490_189, known: true, locked }
}

/// `transfer-<dark|light>.png` (a running transfer), `transfer-idle-dark.png`, `transfer-failed-light.png`, and with
/// a copied-file list `transfer-<list|locked|old|many>-<dark|light>.png`; `-fast-` ones are in fast transfer.
pub fn render_transfer(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    offscreen()?;
    let mut failed = sample_transfer();
    failed.state = TransferState::Failed;
    let cases = [
        (true, "dark", Some(sample_transfer())),
        (false, "light", Some(sample_transfer())),
        (true, "idle-dark", None),
        (false, "failed-light", Some(failed)),
        (true, "fast-dark", Some(sample_transfer())),
        (false, "fast-light", Some(sample_transfer())),
    ];
    let mut many = sample_list(200, false);
    (many.count, many.more) = (391, 191);
    let old = ListView { known: false, items: Vec::new(), ..sample_list(3, false) };
    let lists = [("list", None, sample_list(3, false)), ("locked", Some(sample_transfer()), sample_list(3, true)), ("old", None, old), ("many", None, many)];
    let mut out = Vec::new();
    let with_lists = lists.into_iter().flat_map(|(n, p, l)| THEMES.map(|(dark, t)| (dark, format!("{n}-{t}"), p.clone(), Some(l.clone()))));
    for (dark, name, p, list) in cases.into_iter().map(|(d, n, p)| (d, n.to_string(), p, None)).chain(with_lists) {
        let ui = TransferWindow::new().map_err(err)?;
        ui.global::<Theme>().set_dark(dark);
        let fill = windows_view::wire_pending(&ui, move || list.clone(), |_, _, _| {});
        windows_view::fill_transfer(&ui, p.as_ref(), None, fill(&ui));
        let fast = name.starts_with("fast");
        windows_view::fill_speed(&ui, fast, if fast { 0 } else { 30 });
        let path = dir.join(format!("transfer-{name}.png"));
        snap(&ui, 400, |u| u.get_natural_height(), &path)?;
        out.push(path);
    }
    Ok(out)
}

/// `confirm-<dark|light>.png` with the C# sample (three files from the stream PC into a recording folder).
pub fn render_confirm(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    offscreen()?;
    let offer = FileListOffer { id: Default::default(), count: 3, total_bytes: 74_732_929_434, first_name: "2026-11-08 23-00-51.mkv".into() };
    let mut out = Vec::new();
    for (dark, name) in THEMES {
        let ui = PasteConfirmWindow::new().map_err(err)?;
        ui.global::<Theme>().set_dark(dark);
        windows_view::fill_paste(&ui, "서브컴퓨터", &offer, Path::new(r"D:\녹화폴더\편집용"));
        let path = dir.join(format!("confirm-{name}.png"));
        snap(&ui, 420, |u| u.get_natural_height(), &path)?;
        out.push(path);
    }
    Ok(out)
}

/// `tray-menu-<dark|light>.png` (connected, same settings, admin) and `tray-menu-problems-dark.png` (no admin
/// rights, the PCs differ, a transfer running).
pub fn render_tray_menu(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    offscreen()?;
    let same = || tray_app::info_lines("0.8.0", Some("0.8.0"), 500, Some(500), 30, Some(30));
    let cases = [
        (true, "dark", Role::Host, HostStatus::Connected, (1, 1), true, same(), None),
        (false, "light", Role::Host, HostStatus::Connected, (1, 1), true, same(), None),
        (true, "problems-dark", Role::Receiver, HostStatus::Locked, (0, 0), false, tray_app::info_lines("0.8.0", Some("0.7.0"), 500, Some(80_000), 30, Some(10)), Some(sample_transfer())),
        (false, "waiting-light", Role::Receiver, HostStatus::Disconnected, (0, 0), true, tray_app::info_lines("0.8.0", None, 500, None, 30, None), None),
        (true, "three-dark", Role::Host, HostStatus::Connected, (2, 3), true, same(), None),
        (false, "fast-light", Role::Host, HostStatus::Connected, (1, 1), true, tray_app::info_lines("0.8.0", Some("0.8.0"), 500, Some(500), 0, Some(0)), None),
    ];
    let mut out = Vec::new();
    for (dark, name, role, status, pcs, admin, info, p) in cases {
        let ui = TrayMenu::new().map_err(err)?;
        tray_app::fill_menu(&ui, dark, role, status, pcs, admin, info, p.as_ref(), name.starts_with("fast"));
        ui.set_current(if admin { 0 } else { 1 }); // the first item under the mouse, as it looks when pointed at
        let path = dir.join(format!("tray-menu-{name}.png"));
        snap(&ui, 300, |u| u.get_natural_height(), &path)?;
        out.push(path);
    }
    Ok(out)
}

/// `app.ico` (the exe icon) and `preview.png` (tray states at 16/32/64 on light and dark), like C# `--render-icon`.
pub fn render_icon(dir: &Path) -> io::Result<Vec<PathBuf>> {
    use mb_win::tray::icons;
    std::fs::create_dir_all(dir)?;
    let ico = dir.join("app.ico");
    std::fs::write(&ico, icons::ico(icons::TEAL))?;
    let states = [(icons::TEAL, false), (icons::AMBER, true), (icons::GRAY, false)];
    let (w, h) = (3 * 140u32, 2 * 90u32);
    let mut px = vec![Rgb8Pixel::default(); (w * h) as usize];
    for row in 0..2u32 {
        let bg = if row == 0 { 243u8 } else { 32 };
        for y in 0..90 {
            for x in 0..w {
                px[((row * 90 + y) * w + x) as usize] = Rgb8Pixel { r: bg, g: bg, b: bg };
            }
        }
        for (i, (color, locked)) in states.iter().enumerate() {
            let mut x0 = i as u32 * 140 + 8;
            for s in [16u32, 32, 64] {
                let icon = icons::render(s, color, *locked);
                let y0 = row * 90 + (90 - s) / 2;
                for y in 0..s {
                    for x in 0..s {
                        let p = &icon[((y * s + x) * 4) as usize..][..4];
                        let a = p[3] as f32 / 255.0;
                        let blend = |c: u8| (c as f32 * a + bg as f32 * (1.0 - a)).round() as u8;
                        px[((y0 + y) * w + x0 + x) as usize] = Rgb8Pixel { r: blend(p[0]), g: blend(p[1]), b: blend(p[2]) };
                    }
                }
                x0 += s + 8;
            }
        }
    }
    let preview = dir.join("preview.png");
    write_png(&preview, w, h, &px)?;
    Ok(vec![ico, preview])
}

/// The ripple at 0/33/66/90% on dark and light (C# `--render-ripple`).
pub fn render_ripple(path: &Path) -> io::Result<()> {
    let (w, h, rgb) = mb_win::ripple::preview();
    let px: Vec<Rgb8Pixel> = rgb.chunks(3).map(|c| Rgb8Pixel { r: c[0], g: c[1], b: c[2] }).collect();
    write_png(path, w, h, &px)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_size(f: &Path) -> (u32, u32) {
        let d = png::Decoder::new(io::BufReader::new(std::fs::File::open(f).unwrap()));
        let r = d.read_info().unwrap();
        (r.info().width, r.info().height)
    }

    #[test]
    fn renders_small_windows_menu_icon_and_ripple() {
        let keep = std::env::var_os("MB_RENDER_DIR");
        let dir = keep.clone().map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("mb-render-small-{}", std::process::id())));
        let t = render_transfer(&dir).unwrap();
        assert_eq!(t.len(), 14);
        assert!(t.iter().all(|f| png_size(f).0 == 400 && png_size(f).1 > 100));
        let c = render_confirm(&dir).unwrap();
        assert!(c.iter().all(|f| png_size(f).0 == 420 && png_size(f).1 > 100));
        let m = render_tray_menu(&dir).unwrap();
        assert!(m.iter().all(|f| png_size(f).0 == 300 && png_size(f).1 > 150));
        let i = render_icon(&dir).unwrap();
        assert_eq!(png_size(&i[1]), (420, 180));
        render_ripple(&dir.join("ripple.png")).unwrap();
        assert_eq!(png_size(&dir.join("ripple.png")), (640, 320));
        if keep.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn renders_every_menu_theme_and_role() {
        // MB_RENDER_DIR keeps the pictures for looking at them.
        let keep = std::env::var_os("MB_RENDER_DIR");
        let dir = keep.clone().map(PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join(format!("mb-render-{}", std::process::id())));
        let files = render_settings(&dir, RenderOpts::default()).unwrap();
        assert_eq!(files.len(), 28);
        for f in files.iter().filter(|f| !f.to_string_lossy().ends_with("-whole.png")) {
            let d = png::Decoder::new(io::BufReader::new(std::fs::File::open(f).unwrap()));
            let r = d.read_info().unwrap();
            assert_eq!((r.info().width, r.info().height), SIZE);
        }
        if keep.is_none() {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
