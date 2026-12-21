//! Content-defined chunking with a Gear rolling hash (FastCDC-style normalized chunking).
//!
//! Boundaries depend on content, not offsets, so an insertion or deletion only changes the
//! chunks around it. That is what lets a growing LLM conversation (each request repeats the
//! previous one plus a few new messages) be stored once.

pub const MIN_SIZE: usize = 256;
pub const NORMAL_SIZE: usize = 1024;
pub const MAX_SIZE: usize = 8192;

// Stricter mask before NORMAL_SIZE, looser after it (normalized chunking). High bits are used
// because the gear hash shifts left, so the high bits carry the most recent 64 bytes.
const MASK_S: u64 = ((1u64 << 12) - 1) << (64 - 12);
const MASK_L: u64 = ((1u64 << 8) - 1) << (64 - 8);

const fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

const fn gear_table() -> [u64; 256] {
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = splitmix(0xC4_7A_CE_00 + i as u64);
        i += 1;
    }
    t
}

static GEAR: [u64; 256] = gear_table();

/// Length of the first chunk of `data`.
#[inline]
pub fn next_cut(data: &[u8]) -> usize {
    let n = data.len();
    if n <= MIN_SIZE {
        return n;
    }
    let normal = n.min(NORMAL_SIZE);
    let max = n.min(MAX_SIZE);
    let mut h = 0u64;
    let mut i = MIN_SIZE;
    while i < normal {
        h = (h << 1).wrapping_add(GEAR[data[i] as usize]);
        if h & MASK_S == 0 {
            return i + 1;
        }
        i += 1;
    }
    while i < max {
        h = (h << 1).wrapping_add(GEAR[data[i] as usize]);
        if h & MASK_L == 0 {
            return i + 1;
        }
        i += 1;
    }
    max
}

/// Iterator over `(start, end)` chunk ranges.
#[derive(Debug, Clone)]
pub struct Chunks<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Iterator for Chunks<'_> {
    type Item = (usize, usize);
    fn next(&mut self) -> Option<(usize, usize)> {
        if self.pos >= self.data.len() {
            return None;
        }
        let start = self.pos;
        self.pos += next_cut(&self.data[start..]);
        Some((start, self.pos))
    }
}

pub fn chunks(data: &[u8]) -> Chunks<'_> {
    Chunks { data, pos: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_input_exactly() {
        let data: Vec<u8> = (0..100_000u32)
            .map(|i| (splitmix(i as u64) & 0xff) as u8)
            .collect();
        let mut end = 0;
        for (s, e) in chunks(&data) {
            assert_eq!(s, end);
            assert!(e - s <= MAX_SIZE);
            end = e;
        }
        assert_eq!(end, data.len());
        assert_eq!(chunks(&[]).count(), 0);
    }

    #[test]
    fn insertion_only_disturbs_nearby_chunks() {
        let data: Vec<u8> = (0..200_000u32)
            .map(|i| (splitmix(i as u64 * 7) & 0xff) as u8)
            .collect();
        let mut edited = data.clone();
        edited.splice(1000..1000, b"inserted text".iter().copied());
        let a: std::collections::HashSet<&[u8]> = chunks(&data).map(|(s, e)| &data[s..e]).collect();
        let b: Vec<&[u8]> = chunks(&edited).map(|(s, e)| &edited[s..e]).collect();
        let shared = b.iter().filter(|c| a.contains(*c)).count();
        assert!(shared + 3 >= b.len(), "shared {shared} of {}", b.len());
    }
}
