//! LEB128 varints, zigzag signed integers and length-prefixed byte strings.
use crate::{corrupt, Result};

#[inline]
pub fn put_u64(buf: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        buf.push((v as u8) | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

#[inline]
pub fn get_u64(b: &[u8], pos: &mut usize) -> Result<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    loop {
        let Some(&byte) = b.get(*pos) else {
            return corrupt("varint: unexpected end of input");
        };
        *pos += 1;
        if shift == 63 && byte > 1 {
            return corrupt("varint: overflows u64");
        }
        out |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(out);
        }
        shift += 7;
        if shift > 63 {
            return corrupt("varint: too long");
        }
    }
}

#[inline]
pub fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
pub fn unzigzag(u: u64) -> i64 {
    ((u >> 1) as i64) ^ -((u & 1) as i64)
}

#[inline]
pub fn put_i64(buf: &mut Vec<u8>, v: i64) {
    put_u64(buf, zigzag(v));
}

#[inline]
pub fn get_i64(b: &[u8], pos: &mut usize) -> Result<i64> {
    Ok(unzigzag(get_u64(b, pos)?))
}

#[inline]
pub fn put_bytes(buf: &mut Vec<u8>, data: &[u8]) {
    put_u64(buf, data.len() as u64);
    buf.extend_from_slice(data);
}

#[inline]
pub fn get_bytes<'a>(b: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let len = get_u64(b, pos)?;
    let remaining = (b.len() - *pos) as u64;
    if len > remaining {
        return corrupt(format!(
            "length prefix {len} exceeds remaining {remaining} bytes"
        ));
    }
    let start = *pos;
    *pos += len as usize;
    Ok(&b[start..*pos])
}

#[inline]
pub fn get_str<'a>(b: &'a [u8], pos: &mut usize) -> Result<&'a str> {
    let bytes = get_bytes(b, pos)?;
    std::str::from_utf8(bytes).or_else(|_| corrupt("string is not valid UTF-8"))
}

/// Read a varint that must fit in `usize` and be at most `max` (guards allocations on corrupt input).
#[inline]
pub fn get_len(b: &[u8], pos: &mut usize, max: u64) -> Result<usize> {
    let v = get_u64(b, pos)?;
    if v > max {
        return corrupt(format!("count {v} exceeds limit {max}"));
    }
    Ok(v as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_edges() {
        for v in [
            0u64,
            1,
            127,
            128,
            255,
            16383,
            16384,
            u32::MAX as u64,
            u64::MAX - 1,
            u64::MAX,
        ] {
            let mut b = Vec::new();
            put_u64(&mut b, v);
            let mut p = 0;
            assert_eq!(get_u64(&b, &mut p).unwrap(), v);
            assert_eq!(p, b.len());
        }
        for v in [0i64, -1, 1, i64::MIN, i64::MAX, -64, 63] {
            assert_eq!(unzigzag(zigzag(v)), v);
        }
    }

    #[test]
    fn rejects_overflow_and_truncation() {
        let mut p = 0;
        assert!(get_u64(&[0xff; 11], &mut p).is_err());
        let mut p = 0;
        assert!(get_u64(&[0x80], &mut p).is_err());
        let mut p = 0;
        assert!(get_bytes(&[5, 1, 2], &mut p).is_err());
    }
}
