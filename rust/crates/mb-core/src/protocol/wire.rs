//! .NET `BinaryWriter`/`BinaryReader` formats: little endian, 7-bit length prefixed UTF-8 strings.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    Truncated,
    Invalid(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Truncated => write!(f, "Truncated message"),
            DecodeError::Invalid(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for DecodeError {}

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn u8(&mut self, v: u8) { self.0.push(v); }
    pub fn bool(&mut self, v: bool) { self.0.push(v as u8); }
    pub fn u16(&mut self, v: u16) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub fn i32(&mut self, v: i32) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub fn i64(&mut self, v: i64) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub fn f64(&mut self, v: f64) { self.0.extend_from_slice(&v.to_le_bytes()); }
    pub fn raw(&mut self, v: &[u8]) { self.0.extend_from_slice(v); }
    pub fn string(&mut self, s: &str) {
        let mut n = s.len() as u32;
        while n >= 0x80 {
            self.0.push((n | 0x80) as u8);
            n >>= 7;
        }
        self.0.push(n as u8);
        self.0.extend_from_slice(s.as_bytes());
    }
    /// `i32` length, then the bytes.
    pub fn bytes(&mut self, b: &[u8]) { self.i32(b.len() as i32); self.raw(b); }
}

pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self { Reader(data) }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.0.len() < n { return Err(DecodeError::Truncated); }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn arr<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> { Ok(self.take(1)?[0]) }
    pub fn bool(&mut self) -> Result<bool, DecodeError> { Ok(self.u8()? != 0) }
    pub fn u16(&mut self) -> Result<u16, DecodeError> { Ok(u16::from_le_bytes(self.arr()?)) }
    pub fn i32(&mut self) -> Result<i32, DecodeError> { Ok(i32::from_le_bytes(self.arr()?)) }
    pub fn i64(&mut self) -> Result<i64, DecodeError> { Ok(i64::from_le_bytes(self.arr()?)) }
    pub fn f64(&mut self) -> Result<f64, DecodeError> { Ok(f64::from_le_bytes(self.arr()?)) }
    pub fn guid(&mut self) -> Result<[u8; 16], DecodeError> { self.arr() }

    pub fn string(&mut self) -> Result<String, DecodeError> {
        let (mut n, mut shift) = (0usize, 0u32);
        loop {
            if shift == 35 { return Err(DecodeError::Invalid("Bad string length")); }
            let b = self.u8()?;
            n |= ((b & 0x7f) as usize) << shift;
            if b & 0x80 == 0 { break; }
            shift += 7;
        }
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    /// `i32` length (must fit in what is left), then the bytes.
    pub fn bytes(&mut self) -> Result<Vec<u8>, DecodeError> {
        let n = self.i32()?;
        if n < 0 || n as usize > self.0.len() { return Err(DecodeError::Invalid("Bad length")); }
        Ok(self.take(n as usize)?.to_vec())
    }
}
