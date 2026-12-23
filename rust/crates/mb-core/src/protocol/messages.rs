//! Every message on the link (C# `Messages.cs`). Type numbers are in `codec`.

use crate::layout::monitor_info::MonitorInfo;

/// A C# `Guid.ToByteArray()` as it goes on the wire; never interpreted.
pub type Guid16 = [u8; 16];

/// Most items one `FileListItems` carries; the rest are only counted in `more`.
pub const MAX_ITEMS: usize = 200;

/// C# `MouseButtonKind`: the byte value is the wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseButtonKind {
    Left = 0,
    Right = 1,
    Middle = 2,
    X1 = 3,
    X2 = 4,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    MonitorList(Vec<MonitorInfo>),
    CursorEnter { os_x: i32, os_y: i32 },
    CursorMove { os_x: i32, os_y: i32 },
    CursorLeave,
    MouseButton { button: MouseButtonKind, down: bool },
    MouseWheel { horizontal: bool, delta: i32 },
    /// `vk` is for keys a scan code cannot express (한/영, 한자, Pause); 0 = use the scan code.
    Key { scan_code: u16, extended: bool, down: bool, vk: u16 },
    ReleaseAll,
    ClipboardText(String),
    ClipboardImage(Vec<u8>),
    FileOfferStart { id: Guid16, total_bytes: i64, count: i32 },
    FileEntry { id: Guid16, relative_path: String, is_directory: bool, length: i64 },
    FileChunk { id: Guid16, data: Vec<u8> },
    FileOfferEnd(Guid16),
    FileCancel(Guid16),
    Ping,
    Highlight,
    PeerSettings { file_limit_mb: i32 },
    FileListOffer { id: Guid16, count: i32, total_bytes: i64, first_name: String },
    FileRequest(Guid16),
    Hello { build: String },
    PeerSpeed { mbps: i32 },
    /// Game PC tells the stream PC which keys lock and quick-switch (empty = not used).
    HotkeyConfig(HotkeyConfig),
    HotkeyRequest(HotkeyRequest),
    PeerState { locked: bool, remote: bool },
    /// Game PC tells new-build receivers every PC; the game PC itself comes first.
    PcList(Vec<PcEntry>),
    /// Receiver asks the game PC to move to `pc_id` (empty = cycle, like quick switch).
    SwitchRequest { pc_id: String },
    /// Game PC tells which PC has the cursor.
    ActivePc { pc_id: String },
    /// Game PC passes on the file list another receiver copied.
    RelayedOffer { from_pc_id: String, id: Guid16, count: i32, total_bytes: i64, first_name: String },
    /// First message each way on a file-only link between receivers.
    LinkHello { pc_id: String, build: String },
    /// New-build receiver names itself to the game PC, before `Hello`.
    PeerName { pc_id: String },
    /// The items of a pending `FileListOffer`/`RelayedOffer`; `from_pc_id` is who copied them.
    FileListItems { from_pc_id: String, id: Guid16, items: Vec<FileItem>, more: i32 },
    /// Take item `index` off the pending list (the file itself stays).
    FileListRemove { owner_pc_id: String, id: Guid16, index: i32 },
    /// Both speed values, shared by every PC; MB/s, 0 = no limit.
    SpeedValues { base_mbps: i32, fast_mbps: i32 },
    /// Which of the two is in use.
    SpeedMode { fast: bool },
    /// A type number from a newer build; decoded and ignored so the link stays up.
    Unknown(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub lock: String,
    pub quick: String,
}

/// One top-level file or folder of a pending list.
#[derive(Debug, Clone, PartialEq)]
pub struct FileItem {
    pub name: String,
    pub bytes: i64,
    pub folder: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcEntry {
    pub pc_id: String,
    pub name: String,
    /// Empty = no hotkey.
    pub hotkey: String,
    /// Host part of the address the game PC dials for it (the game PC itself: empty), so receivers can link directly.
    pub address: String,
}

/// Stream PC asks the game PC to lock (`quick == false`) or quick-switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyRequest {
    pub quick: bool,
}
