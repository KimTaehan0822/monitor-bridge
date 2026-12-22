//! Stops a clipboard item we just received from being sent straight back (C# `ClipboardEcho`).

use sha2::{Digest, Sha256};
use std::sync::Mutex;

#[derive(Default)]
pub struct ClipboardEcho {
    last: Mutex<Option<[u8; 32]>>,
}

impl ClipboardEcho {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_received(&self, content: &[u8]) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(Sha256::digest(content).into());
    }

    pub fn is_echo(&self, content: &[u8]) -> bool {
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let h: [u8; 32] = Sha256::digest(content).into();
        *last == Some(h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_content_is_echo() {
        let e = ClipboardEcho::new();
        e.mark_received(b"hi");
        assert!(e.is_echo(b"hi"));
    }

    #[test]
    fn different_content_is_not_echo() {
        let e = ClipboardEcho::new();
        e.mark_received(b"hi");
        assert!(!e.is_echo(b"bye"));
        assert!(!ClipboardEcho::new().is_echo(b""));
    }
}
