//! Little-endian encoding of persisted blobs (NVS values).

use alloc::string::String;
use alloc::vec::Vec;

use crate::text::cut;

/// Builds a blob.
#[derive(Debug, Default)]
pub struct Writer(Vec<u8>);

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.0.push(v);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }

    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.bytes(&v.to_le_bytes())
    }

    pub fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.0.extend_from_slice(b);
        self
    }

    /// A string with a u8 length (cut to 255 bytes rather than wrapping).
    pub fn str8(&mut self, s: &str) -> &mut Self {
        let s = cut(s, u8::MAX as usize);
        self.u8(s.len() as u8).bytes(s.as_bytes())
    }

    /// A string with a u16 length (cut to 65535 bytes rather than wrapping).
    pub fn str16(&mut self, s: &str) -> &mut Self {
        let s = cut(s, u16::MAX as usize);
        self.u16(s.len() as u16).bytes(s.as_bytes())
    }

    pub fn finish(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.0)
    }
}

/// Reads a blob; every read is `None` past the end.
#[derive(Debug, Clone)]
pub struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Self(b)
    }

    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn i32(&mut self) -> Option<i32> {
        self.array().map(i32::from_le_bytes)
    }

    /// `Some` if the next byte is `version`.
    pub fn version(&mut self, version: u8) -> Option<()> {
        (self.u8()? == version).then_some(())
    }

    pub fn str8(&mut self) -> Option<String> {
        let n = self.u8()? as usize;
        self.string(n)
    }

    pub fn str16(&mut self) -> Option<String> {
        let n = self.u16()? as usize;
        self.string(n)
    }

    fn string(&mut self, n: usize) -> Option<String> {
        core::str::from_utf8(self.take(n)?).ok().map(String::from)
    }

    /// The unread bytes.
    pub fn rest(self) -> &'a [u8] {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_short_input() {
        let long = "ż".repeat(200);
        let b = Writer::new().u8(1).u16(500).u32(7).i32(-3600).str8("żółw").str8(&long).str16("x").finish();
        let mut r = Reader::new(&b);
        assert_eq!(r.version(1), Some(()));
        assert_eq!((r.u16(), r.u32(), r.i32()), (Some(500), Some(7), Some(-3600)));
        assert_eq!(r.str8().as_deref(), Some("żółw"));
        assert_eq!(r.str8().map(|s| s.len()), Some(254), "cut on a char boundary, not wrapped");
        assert_eq!(r.str16().as_deref(), Some("x"));
        assert_eq!(r.u8(), None);
        assert_eq!(Reader::new(&[2]).version(1), None);
        assert_eq!(Reader::new(&[5, b'a']).str8(), None);
    }
}
