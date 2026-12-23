//! Binary wire format: one type byte, then the fields in declaration order (C# `MessageCodec`).

use super::messages::{HotkeyConfig as HkConfig, HotkeyRequest as HkRequest, FileItem, Message, MouseButtonKind, PcEntry, MAX_ITEMS};
use super::wire::{Reader, Writer};
pub use super::wire::DecodeError;
use crate::layout::monitor_info::MonitorInfo;

pub fn encode(m: &Message) -> Vec<u8> {
    use Message::*;
    let mut w = Writer::default();
    match m {
        MonitorList(list) => {
            w.u8(1);
            w.i32(list.len() as i32);
            for i in list {
                w.string(&i.pc_id); w.string(&i.device_name);
                w.i32(i.width); w.i32(i.height); w.i32(i.os_x); w.i32(i.os_y); w.f64(i.scale);
            }
        }
        CursorEnter { os_x, os_y } => { w.u8(2); w.i32(*os_x); w.i32(*os_y); }
        CursorMove { os_x, os_y } => { w.u8(3); w.i32(*os_x); w.i32(*os_y); }
        CursorLeave => w.u8(4),
        MouseButton { button, down } => { w.u8(5); w.u8(*button as u8); w.bool(*down); }
        MouseWheel { horizontal, delta } => { w.u8(6); w.bool(*horizontal); w.i32(*delta); }
        Key { scan_code, extended, down, vk } => { w.u8(7); w.u16(*scan_code); w.bool(*extended); w.bool(*down); w.u16(*vk); }
        ReleaseAll => w.u8(8),
        ClipboardText(t) => { w.u8(9); w.string(t); }
        ClipboardImage(png) => { w.u8(10); w.bytes(png); }
        FileOfferStart { id, total_bytes, count } => { w.u8(11); w.raw(id); w.i64(*total_bytes); w.i32(*count); }
        FileEntry { id, relative_path, is_directory, length } => {
            w.u8(12); w.raw(id); w.string(relative_path); w.bool(*is_directory); w.i64(*length);
        }
        FileChunk { id, data } => { w.u8(13); w.raw(id); w.bytes(data); }
        FileOfferEnd(id) => { w.u8(14); w.raw(id); }
        FileCancel(id) => { w.u8(15); w.raw(id); }
        Ping => w.u8(16),
        Highlight => w.u8(17),
        PeerSettings { file_limit_mb } => { w.u8(18); w.i32(*file_limit_mb); }
        FileListOffer { id, count, total_bytes, first_name } => {
            w.u8(19); w.raw(id); w.i32(*count); w.i64(*total_bytes); w.string(first_name);
        }
        FileRequest(id) => { w.u8(20); w.raw(id); }
        Hello { build } => { w.u8(21); w.string(build); }
        PeerSpeed { mbps } => { w.u8(22); w.i32(*mbps); }
        HotkeyConfig(c) => { w.u8(23); w.string(&c.lock); w.string(&c.quick); }
        HotkeyRequest(r) => { w.u8(24); w.bool(r.quick); }
        PeerState { locked, remote } => { w.u8(25); w.bool(*locked); w.bool(*remote); }
        PcList(list) => {
            w.u8(26);
            w.i32(list.len() as i32);
            for p in list { w.string(&p.pc_id); w.string(&p.name); w.string(&p.hotkey); w.string(&p.address); }
        }
        SwitchRequest { pc_id } => { w.u8(27); w.string(pc_id); }
        ActivePc { pc_id } => { w.u8(28); w.string(pc_id); }
        RelayedOffer { from_pc_id, id, count, total_bytes, first_name } => {
            w.u8(29); w.string(from_pc_id); w.raw(id); w.i32(*count); w.i64(*total_bytes); w.string(first_name);
        }
        LinkHello { pc_id, build } => { w.u8(30); w.string(pc_id); w.string(build); }
        PeerName { pc_id } => { w.u8(31); w.string(pc_id); }
        FileListItems { from_pc_id, id, items, more } => {
            w.u8(32); w.string(from_pc_id); w.raw(id);
            w.i32(items.len() as i32);
            for i in items { w.string(&i.name); w.i64(i.bytes); w.bool(i.folder); }
            w.i32(*more);
        }
        FileListRemove { owner_pc_id, id, index } => { w.u8(33); w.string(owner_pc_id); w.raw(id); w.i32(*index); }
        SpeedValues { base_mbps, fast_mbps } => { w.u8(34); w.i32(*base_mbps); w.i32(*fast_mbps); }
        SpeedMode { fast } => { w.u8(35); w.bool(*fast); }
        Unknown(t) => w.u8(*t),
    }
    w.0
}

pub fn decode(data: &[u8]) -> Result<Message, DecodeError> {
    use Message::*;
    let mut r = Reader::new(data);
    Ok(match r.u8()? {
        1 => MonitorList(read_monitors(&mut r)?),
        2 => CursorEnter { os_x: r.i32()?, os_y: r.i32()? },
        3 => CursorMove { os_x: r.i32()?, os_y: r.i32()? },
        4 => CursorLeave,
        5 => MouseButton { button: read_button(&mut r)?, down: r.bool()? },
        6 => MouseWheel { horizontal: r.bool()?, delta: r.i32()? },
        7 => Key { scan_code: r.u16()?, extended: r.bool()?, down: r.bool()?, vk: r.u16()? },
        8 => ReleaseAll,
        9 => ClipboardText(r.string()?),
        10 => ClipboardImage(r.bytes()?),
        11 => FileOfferStart { id: r.guid()?, total_bytes: r.i64()?, count: r.i32()? },
        12 => FileEntry { id: r.guid()?, relative_path: r.string()?, is_directory: r.bool()?, length: r.i64()? },
        13 => FileChunk { id: r.guid()?, data: r.bytes()? },
        14 => FileOfferEnd(r.guid()?),
        15 => FileCancel(r.guid()?),
        16 => Ping,
        17 => Highlight,
        18 => PeerSettings { file_limit_mb: r.i32()? },
        19 => FileListOffer { id: r.guid()?, count: r.i32()?, total_bytes: r.i64()?, first_name: r.string()? },
        20 => FileRequest(r.guid()?),
        21 => Hello { build: r.string()? },
        22 => PeerSpeed { mbps: r.i32()? },
        23 => HotkeyConfig(HkConfig { lock: r.string()?, quick: r.string()? }),
        24 => HotkeyRequest(HkRequest { quick: r.bool()? }),
        25 => PeerState { locked: r.bool()?, remote: r.bool()? },
        26 => PcList(read_pcs(&mut r)?),
        27 => SwitchRequest { pc_id: r.string()? },
        28 => ActivePc { pc_id: r.string()? },
        29 => RelayedOffer { from_pc_id: r.string()?, id: r.guid()?, count: r.i32()?, total_bytes: r.i64()?, first_name: r.string()? },
        30 => LinkHello { pc_id: r.string()?, build: r.string()? },
        31 => PeerName { pc_id: r.string()? },
        32 => {
            let (from_pc_id, id, items) = (r.string()?, r.guid()?, read_items(&mut r)?);
            let more = r.i32()?;
            if more < 0 { return Err(DecodeError::Invalid("Bad item count")); }
            FileListItems { from_pc_id, id, items, more }
        }
        33 => FileListRemove { owner_pc_id: r.string()?, id: r.guid()?, index: r.i32()? },
        34 => {
            let (base_mbps, fast_mbps) = (r.i32()?, r.i32()?);
            if ![base_mbps, fast_mbps].iter().all(|v| (0..=1000).contains(v)) { return Err(DecodeError::Invalid("Bad speed")); }
            SpeedValues { base_mbps, fast_mbps }
        }
        35 => SpeedMode { fast: r.bool()? },
        // A newer build: skip it instead of dropping the link (and with it mouse and keyboard).
        t => Unknown(t),
    })
}

fn read_button(r: &mut Reader) -> Result<MouseButtonKind, DecodeError> {
    Ok(match r.u8()? {
        0 => MouseButtonKind::Left,
        1 => MouseButtonKind::Right,
        2 => MouseButtonKind::Middle,
        3 => MouseButtonKind::X1,
        4 => MouseButtonKind::X2,
        _ => return Err(DecodeError::Invalid("Bad button")),
    })
}

fn read_monitors(r: &mut Reader) -> Result<Vec<MonitorInfo>, DecodeError> {
    let n = r.i32()?;
    if !(0..=64).contains(&n) { return Err(DecodeError::Invalid("Bad monitor count")); }
    (0..n)
        .map(|_| Ok(MonitorInfo {
            pc_id: r.string()?, device_name: r.string()?,
            width: r.i32()?, height: r.i32()?, os_x: r.i32()?, os_y: r.i32()?, scale: r.f64()?,
        }))
        .collect()
}

fn read_pcs(r: &mut Reader) -> Result<Vec<PcEntry>, DecodeError> {
    let n = r.i32()?;
    // The game PC and up to 3 receivers today; 8 leaves room.
    if !(0..=8).contains(&n) { return Err(DecodeError::Invalid("Bad PC count")); }
    (0..n).map(|_| Ok(PcEntry { pc_id: r.string()?, name: r.string()?, hotkey: r.string()?, address: r.string()? })).collect()
}

fn read_items(r: &mut Reader) -> Result<Vec<FileItem>, DecodeError> {
    let n = r.i32()?;
    if !(0..=MAX_ITEMS as i32).contains(&n) { return Err(DecodeError::Invalid("Bad item count")); }
    (0..n).map(|_| Ok(FileItem { name: r.string()?, bytes: r.i64()?, folder: r.bool()? })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: [u8; 16] = [0x11, 0x11, 0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55];

    fn a() -> MonitorInfo { MonitorInfo { pc_id: "stream".into(), device_name: r"\\.\DISPLAY1".into(), width: 1920, height: 1080, os_x: 0, os_y: 0, scale: 1.0 } }
    fn b() -> MonitorInfo { MonitorInfo { pc_id: "game".into(), device_name: r"\\.\DISPLAY1".into(), width: 2560, height: 1440, os_x: 0, os_y: 0, scale: 1.25 } }

    fn all() -> Vec<Message> {
        use Message::*;
        vec![
            MonitorList(vec![a(), b()]),
            CursorEnter { os_x: -5, os_y: 1079 },
            CursorMove { os_x: 1920, os_y: 7 },
            CursorLeave,
            MouseButton { button: MouseButtonKind::X2, down: true },
            MouseWheel { horizontal: true, delta: -120 },
            Key { scan_code: 0x1D, extended: true, down: false, vk: 0 },
            Key { scan_code: 0x72, extended: false, down: true, vk: 0x15 },
            ReleaseAll,
            Highlight,
            PeerSettings { file_limit_mb: 500 },
            PeerSpeed { mbps: 30 },
            PeerSpeed { mbps: 0 },
            HotkeyConfig(crate::protocol::messages::HotkeyConfig { lock: "Scroll".into(), quick: "Ctrl+Alt+Oem3".into() }),
            HotkeyRequest(crate::protocol::messages::HotkeyRequest { quick: true }),
            HotkeyRequest(crate::protocol::messages::HotkeyRequest { quick: false }),
            PeerState { locked: true, remote: false },
            PeerState { locked: false, remote: true },
            FileListOffer { id: ID, count: 3, total_bytes: 74_732_929_434, first_name: "녹화.mkv".into() },
            FileRequest(ID),
            Hello { build: "0.1.0+202611140030".into() },
            ClipboardText("한글 text 😀".into()),
            ClipboardImage(vec![0x89, 0x50, 0x4E, 0x47]),
            FileOfferStart { id: ID, total_bytes: 123_456_789_012, count: 3 },
            FileEntry { id: ID, relative_path: r"a\b\c.txt".into(), is_directory: false, length: 42 },
            FileChunk { id: ID, data: vec![1, 2, 3] },
            FileOfferEnd(ID),
            FileCancel(ID),
            Ping,
            PcList(vec![]),
            PcList(vec![entry("game", ""), entry("송출", "Ctrl+Alt+D1")]),
            PcList(vec![entry("a", ""); 8]),
            SwitchRequest { pc_id: "stream".into() },
            SwitchRequest { pc_id: String::new() },
            ActivePc { pc_id: "stream".into() },
            RelayedOffer { from_pc_id: "stream".into(), id: ID, count: 3, total_bytes: 74_732_929_434, first_name: "녹화.mkv".into() },
            LinkHello { pc_id: "stream".into(), build: "0.8.0".into() },
            PeerName { pc_id: "stream".into() },
            FileListItems {
                from_pc_id: "RX1".into(),
                id: ID,
                items: vec![FileItem { name: "a.mp4".into(), bytes: 5, folder: false }, FileItem { name: "썸네일".into(), bytes: 0, folder: true }],
                more: 3,
            },
            FileListRemove { owner_pc_id: String::new(), id: ID, index: 1 },
            SpeedValues { base_mbps: 0, fast_mbps: 1000 },
            SpeedMode { fast: true },
            SpeedMode { fast: false },
        ]
    }

    fn entry(pc: &str, hotkey: &str) -> PcEntry { PcEntry { pc_id: pc.into(), name: "방송 PC".into(), hotkey: hotkey.into(), address: "192.168.0.5".into() } }

    #[test]
    fn new_type_numbers_and_field_order() {
        let e = PcEntry { pc_id: "a".into(), name: "b".into(), hotkey: "c".into(), address: "d".into() };
        assert_eq!(encode(&Message::PcList(vec![e])), [26, 1, 0, 0, 0, 1, b'a', 1, b'b', 1, b'c', 1, b'd']);
        let s = || "a".to_string();
        assert_eq!(encode(&Message::SwitchRequest { pc_id: s() }), [27, 1, b'a']);
        assert_eq!(encode(&Message::ActivePc { pc_id: s() }), [28, 1, b'a']);
        let offer = Message::RelayedOffer { from_pc_id: s(), id: ID, count: 2, total_bytes: 3, first_name: "b".into() };
        let want = [&[29, 1, b'a'][..], &ID, &[2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 1, b'b']].concat();
        assert_eq!(encode(&offer), want);
        assert_eq!(encode(&Message::LinkHello { pc_id: s(), build: "b".into() }), [30, 1, b'a', 1, b'b']);
        assert_eq!(encode(&Message::PeerName { pc_id: s() }), [31, 1, b'a']);
    }

    #[test]
    fn items_count_over_200_is_refused() {
        let item = FileItem { name: "a".into(), bytes: 1, folder: false };
        let list = |n| Message::FileListItems { from_pc_id: String::new(), id: ID, items: vec![item.clone(); n], more: 0 };
        assert_eq!(decode(&encode(&list(MAX_ITEMS))).unwrap(), list(MAX_ITEMS));
        assert_eq!(decode(&encode(&list(201))), Err(DecodeError::Invalid("Bad item count")));
        let head = [&[32, 0][..], &ID].concat();
        assert!(decode(&[&head[..], &[0xff; 4]].concat()).is_err());
        assert!(decode(&[&head[..], &[0; 4], &[0xff; 4]].concat()).is_err()); // more < 0
    }

    #[test]
    fn speed_values_out_of_range_is_refused() {
        for (base_mbps, fast_mbps) in [(1001, 0), (0, 1001), (-1, 0), (0, -1)] {
            let bytes = encode(&Message::SpeedValues { base_mbps, fast_mbps });
            assert_eq!(decode(&bytes), Err(DecodeError::Invalid("Bad speed")));
        }
    }

    #[test]
    fn bad_pc_list_counts_are_errors() {
        assert!(decode(&encode(&Message::PcList(vec![entry("a", ""); 9]))).is_err());
        assert!(decode(&[26, 0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn round_trip() {
        for m in all() {
            assert_eq!(decode(&encode(&m)).unwrap(), m);
        }
    }

    #[test]
    fn truncated_is_error() {
        let full = encode(&Message::CursorMove { os_x: 1, os_y: 2 });
        assert!(decode(&full[..full.len() - 1]).is_err());
    }

    #[test]
    fn empty_is_error() {
        assert_eq!(decode(&[]), Err(DecodeError::Truncated));
    }

    #[test]
    fn unknown_type_decodes_to_unknown() {
        assert_eq!(decode(&[200, 9, 9, 9]), Ok(Message::Unknown(200)));
    }

    #[test]
    fn bad_button_and_counts_are_errors() {
        assert!(decode(&[5, 5, 1]).is_err());
        assert!(decode(&[1, 65, 0, 0, 0]).is_err());
        assert!(decode(&[1, 0xff, 0xff, 0xff, 0xff]).is_err());
        // chunk length longer than what is left
        let mut bad = vec![13];
        bad.extend_from_slice(&ID);
        bad.extend_from_slice(&[9, 0, 0, 0, 1]);
        assert!(decode(&bad).is_err());
    }

    #[test]
    fn long_strings_use_seven_bit_length() {
        for n in [127usize, 128, 16384] {
            let m = Message::ClipboardText("a".repeat(n));
            let bytes = encode(&m);
            assert_eq!(bytes.len(), 1 + n + if n < 128 { 1 } else if n < 16384 { 2 } else { 3 });
            assert_eq!(decode(&bytes).unwrap(), m);
        }
    }
}
