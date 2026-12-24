//! Variable-length integer encoding for the compact file formats.
//!
//! LEB128: 7 bits per byte, high bit set on every byte but the last, so
//! values below 128 take one byte. Signed values go through zigzag first
//! (0, -1, 1, -2 ... -> 0, 1, 2, 3 ...) so small negatives stay small.

use std::io;

#[inline]
pub fn put(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
pub fn put_i(out: &mut Vec<u8>, v: i64) {
    put(out, ((v << 1) ^ (v >> 63)) as u64);
}

pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

fn eof() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "truncated file")
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8], p: usize) -> Self {
        Rd { b, p }
    }

    #[inline]
    pub fn get(&mut self) -> io::Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let byte = *self.b.get(self.p).ok_or_else(eof)?;
            self.p += 1;
            v |= ((byte & 0x7f) as u64) << shift;
            if byte < 0x80 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad varint"));
            }
        }
    }

    #[inline]
    pub fn get_i(&mut self) -> io::Result<i64> {
        let u = self.get()?;
        Ok(((u >> 1) as i64) ^ -((u & 1) as i64))
    }

    pub fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n).ok_or_else(eof)?;
        self.p += n;
        Ok(s)
    }

    pub fn u64_raw(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
}
