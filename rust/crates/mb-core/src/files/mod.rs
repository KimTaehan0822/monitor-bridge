pub mod bundle;
pub mod pacer;
pub mod progress;
pub mod receiver;
pub mod tracker;
pub mod transfer;

use crate::protocol::messages::Guid16;

/// The id as C# `Guid.ToString("N")` writes it (first three groups are little-endian on the wire).
pub fn guid_n(id: &Guid16) -> String {
    let o = [3, 2, 1, 0, 5, 4, 7, 6, 8, 9, 10, 11, 12, 13, 14, 15];
    o.iter().map(|&i| format!("{:02x}", id[i])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_n_matches_csharp_layout() {
        // new Guid("00112233-4455-6677-8899-aabbccddeeff").ToByteArray()
        let b = [0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        assert_eq!(guid_n(&b), "00112233445566778899aabbccddeeff");
    }
}

/// A fresh temp directory for a test.
#[cfg(test)]
pub(crate) fn temp_dir(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let p = std::env::temp_dir().join(format!("mb-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&p).unwrap();
    p
}
