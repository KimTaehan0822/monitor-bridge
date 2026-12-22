//! One input command from Monitor Bridge to the UAC helper: `[op][flag1][flag2][0][x i32 LE][y i32 LE]` (C# `UacCommand`).

use crate::protocol::messages::MouseButtonKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum UacOp {
    Move = 1,
    Button = 2,
    Wheel = 3,
    Key = 4,
    ReleaseAll = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UacCommand {
    pub op: UacOp,
    pub flag1: bool,
    pub flag2: bool,
    pub x: i32,
    pub y: i32,
}

impl UacCommand {
    pub const SIZE: usize = 12;

    pub fn move_to(x: i32, y: i32) -> Self {
        Self { op: UacOp::Move, flag1: false, flag2: false, x, y }
    }

    pub fn button(b: MouseButtonKind, down: bool) -> Self {
        Self { op: UacOp::Button, flag1: down, flag2: false, x: b as i32, y: 0 }
    }

    pub fn wheel(horizontal: bool, delta: i32) -> Self {
        Self { op: UacOp::Wheel, flag1: horizontal, flag2: false, x: delta, y: 0 }
    }

    pub fn key(scan: u16, extended: bool, down: bool, vk: u16) -> Self {
        Self { op: UacOp::Key, flag1: extended, flag2: down, x: scan as i32, y: vk as i32 }
    }

    pub fn release_all() -> Self {
        Self { op: UacOp::ReleaseAll, flag1: false, flag2: false, x: 0, y: 0 }
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0] = self.op as u8;
        b[1] = self.flag1 as u8;
        b[2] = self.flag2 as u8;
        b[4..8].copy_from_slice(&self.x.to_le_bytes());
        b[8..12].copy_from_slice(&self.y.to_le_bytes());
        b
    }

    /// None for a bad frame: wrong size, unknown op, flag not 0/1, button or key out of range.
    pub fn try_read(frame: &[u8]) -> Option<Self> {
        if frame.len() != Self::SIZE || frame[3] != 0 || frame[1] > 1 || frame[2] > 1 {
            return None;
        }
        let x = i32::from_le_bytes(frame[4..8].try_into().ok()?);
        let y = i32::from_le_bytes(frame[8..12].try_into().ok()?);
        let op = match frame[0] {
            1 => UacOp::Move,
            2 => {
                if !(0..=MouseButtonKind::X2 as i32).contains(&x) {
                    return None;
                }
                UacOp::Button
            }
            3 => UacOp::Wheel,
            4 => {
                if !(0..=u16::MAX as i32).contains(&x) || !(0..=u16::MAX as i32).contains(&y) {
                    return None;
                }
                UacOp::Key
            }
            5 => UacOp::ReleaseAll,
            _ => return None,
        };
        Some(Self { op, flag1: frame[1] == 1, flag2: frame[2] == 1, x, y })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(c: UacCommand) -> UacCommand {
        let bytes = c.to_bytes();
        assert_eq!(bytes.len(), UacCommand::SIZE);
        UacCommand::try_read(&bytes).unwrap()
    }

    #[test]
    fn key_round_trips() {
        let c = round_trip(UacCommand::key(0x1E, true, false, 0x41));
        assert_eq!((c.op, c.flag1, c.flag2, c.x, c.y), (UacOp::Key, true, false, 0x1E, 0x41));
    }

    #[test]
    fn move_keeps_negative_coordinates() {
        let c = round_trip(UacCommand::move_to(-1920, -5));
        assert_eq!((c.op, c.x, c.y), (UacOp::Move, -1920, -5));
    }

    #[test]
    fn button_round_trips() {
        let c = round_trip(UacCommand::button(MouseButtonKind::X2, true));
        assert_eq!((c.op, c.x, c.flag1), (UacOp::Button, MouseButtonKind::X2 as i32, true));
    }

    #[test]
    fn wheel_round_trips() {
        let c = round_trip(UacCommand::wheel(true, -120));
        assert_eq!((c.op, c.flag1, c.x), (UacOp::Wheel, true, -120));
    }

    #[test]
    fn release_all_round_trips() {
        assert_eq!(round_trip(UacCommand::release_all()).op, UacOp::ReleaseAll);
    }

    #[test]
    fn same_bytes_as_csharp() {
        // C#: Key(0x1E, extended, up, vk 0x41) -> [4,1,0,0, 1E 00 00 00, 41 00 00 00]
        assert_eq!(UacCommand::key(0x1E, true, false, 0x41).to_bytes(), [4, 1, 0, 0, 0x1E, 0, 0, 0, 0x41, 0, 0, 0]);
        assert_eq!(UacCommand::move_to(-2, 1).to_bytes(), [1, 0, 0, 0, 0xFE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0]);
    }

    #[test]
    fn rejects_bad_frames() {
        // unknown op, missing button, key out of range, flag not 0/1, short frame
        let frames: [&[u8]; 6] = [
            &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[2, 1, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0],
            &[4, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0],
            &[1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            &[1, 0, 0],
        ];
        for f in frames {
            assert!(UacCommand::try_read(f).is_none(), "{f:?}");
        }
    }
}
