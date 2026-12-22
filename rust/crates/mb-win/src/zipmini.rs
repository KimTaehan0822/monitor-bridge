//! Reads a .zip held in memory (stored or deflate entries, zip64 sizes allowed): enough for the packed Stream Deck plugin.
//! Keeps the exe small: no zip crate. CRCs are not checked; the package comes from inside this exe.

use std::io::{Error, ErrorKind, Result};

fn bad(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, msg.to_string())
}

fn slice(b: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    start.checked_add(len).and_then(|end| b.get(start..end)).ok_or_else(|| bad("zip truncated"))
}

const MAX_ENTRY: usize = 64 << 20;

fn u16_at(b: &[u8], i: usize) -> Result<usize> {
    slice(b, i, 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
}

fn u32_at(b: &[u8], i: usize) -> Result<usize> {
    slice(b, i, 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

fn u64_at(b: &[u8], i: usize) -> Result<u64> {
    slice(b, i, 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// The data of the zip64 extra block (id 1) inside an extra field.
fn zip64_field(mut extra: &[u8]) -> Option<&[u8]> {
    while extra.len() >= 4 {
        let (id, len) = (u16::from_le_bytes([extra[0], extra[1]]), u16::from_le_bytes([extra[2], extra[3]]) as usize);
        let data = extra.get(4..4 + len)?;
        if id == 1 {
            return Some(data);
        }
        extra = &extra[4 + len..];
    }
    None
}

/// All entries as (name with '/' separators, content); directory entries (name ends with '/') have empty content.
pub fn read_all(zip: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let eocd = (0..=zip.len().saturating_sub(22))
        .rev()
        .take(65_557)
        .find(|&i| zip.get(i..i + 4) == Some(&[0x50, 0x4b, 0x05, 0x06]))
        .ok_or_else(|| bad("not a zip"))?;
    let count = u16_at(zip, eocd + 10)?;
    let mut pos = u32_at(zip, eocd + 16)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if slice(zip, pos, 4)? != &[0x50, 0x4b, 0x01, 0x02] {
            return Err(bad("bad central directory"));
        }
        let (method, mut csize, mut usize_) = (u16_at(zip, pos + 10)?, u32_at(zip, pos + 20)?, u32_at(zip, pos + 24)?);
        let (nlen, xlen, clen, mut local) = (u16_at(zip, pos + 28)?, u16_at(zip, pos + 30)?, u16_at(zip, pos + 32)?, u32_at(zip, pos + 42)?);
        // Zip64 (the packer writes it): a size or offset of 0xFFFFFFFF lives in the extra field, in this order.
        let extra = slice(zip, pos + 46 + nlen, xlen)?;
        if let Some(mut z) = zip64_field(extra) {
            for v in [&mut usize_, &mut csize, &mut local] {
                if *v == 0xFFFF_FFFF {
                    *v = u64_at(z, 0)? as usize;
                    z = &z[8..];
                }
            }
        }
        let name = String::from_utf8_lossy(slice(zip, pos + 46, nlen)?).into_owned();
        pos += 46 + nlen + xlen + clen;
        if slice(zip, local, 4)? != &[0x50, 0x4b, 0x03, 0x04] {
            return Err(bad("bad local header"));
        }
        let start = (local.checked_add(30))
            .and_then(|v| v.checked_add(u16_at(zip, local.checked_add(26)?).ok()?))
            .and_then(|v| v.checked_add(u16_at(zip, local.checked_add(28)?).ok()?))
            .ok_or_else(|| bad("zip truncated"))?;
        let raw = slice(zip, start, csize)?;
        if usize_ > MAX_ENTRY {
            return Err(bad("zip entry too large"));
        }
        let data = match method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, usize_.max(1)).map_err(|_| bad("bad deflate data"))?,
            _ => return Err(bad("unsupported zip method")),
        };
        out.push((name, data));
    }
    Ok(out)
}

/// Test helper: builds a zip with deflate entries.
#[cfg(test)]
pub fn build(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let comp = if data.is_empty() { Vec::new() } else { miniz_oxide::deflate::compress_to_vec(data, 6) };
        let method: u16 = if data.is_empty() { 0 } else { 8 };
        let offset = out.len() as u32;
        let mut common = Vec::new();
        common.extend_from_slice(&20u16.to_le_bytes()); // version
        common.extend_from_slice(&0u16.to_le_bytes()); // flags
        common.extend_from_slice(&method.to_le_bytes());
        common.extend_from_slice(&[0; 4]); // time, date
        common.extend_from_slice(&0u32.to_le_bytes()); // crc (not checked)
        common.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        common.extend_from_slice(&(data.len() as u32).to_le_bytes());
        common.extend_from_slice(&(name.len() as u16).to_le_bytes());
        common.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        out.extend_from_slice(&common);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&comp);
        central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 0]);
        central.extend_from_slice(&common);
        central.extend_from_slice(&[0; 10]); // comment length, disk, internal and external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_deflate_and_directories() {
        let zip = build(&[("a/", b""), ("a/b.txt", b"hello hello hello hello"), ("c.bin", &[0u8, 1, 2, 3])]);
        let e = read_all(&zip).unwrap();
        assert_eq!(e.len(), 3);
        assert_eq!((e[0].0.as_str(), e[0].1.len()), ("a/", 0));
        assert_eq!(e[1].1, b"hello hello hello hello");
        assert_eq!(e[2].1, [0u8, 1, 2, 3]);
    }

    #[test]
    fn huge_offset_is_an_error_not_an_overflow() {
        let mut zip = build(&[("a", b"hello hello")]);
        let cd = zip.windows(4).position(|w| w == [0x50, 0x4b, 0x01, 0x02]).unwrap();
        zip[cd + 42..cd + 46].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_all(&zip).is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(read_all(b"not a zip at all, definitely not").is_err());
        assert!(read_all(&[]).is_err());
    }
}
