//! **Approximate** telemetry: Count-Min, HyperLogLog and Bloom sketches.
//!
//! Nothing in this module is ground truth. Every estimate is returned as an [`Approx`] that
//! carries its error bound, and sketches are saved in `.ctsk` files (magic `CTSK`) that
//! `TraceReader` refuses to open. Use the exact counters in `ctrace stats --exact` when you need
//! real numbers.
use crate::reader::TraceReader;
use crate::varint::{get_len, get_u64, put_u64};
use crate::wire::{SKETCH_MAGIC, SKETCH_VERSION};
use crate::{corrupt, Event, Result};
use std::fmt;

/// An estimate with its guarantee. `Display` always marks it as approximate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Approx {
    pub estimate: f64,
    /// Additive (absolute) error bound that holds with probability `confidence`.
    pub error_bound: f64,
    pub confidence: f64,
    pub method: &'static str,
}

impl fmt::Display for Approx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "≈{:.1} (±{:.1} @ {:.0}% confidence, {}, APPROXIMATE)",
            self.estimate,
            self.error_bound,
            self.confidence * 100.0,
            self.method
        )
    }
}

#[inline]
fn h128(data: &[u8]) -> (u64, u64) {
    let h = blake3::hash(data);
    let b = h.as_bytes();
    (
        u64::from_le_bytes(b[0..8].try_into().unwrap()),
        u64::from_le_bytes(b[8..16].try_into().unwrap()) | 1,
    )
}

/// Count-Min sketch: `estimate(x) >= true(x)`, and `estimate(x) <= true(x) + eps*N` with
/// probability `1 - delta`, where `eps = e / width`, `delta = e^-depth`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountMin {
    pub width: usize,
    pub depth: usize,
    table: Vec<u32>,
    total: u64,
}

impl CountMin {
    pub fn new(width: usize, depth: usize) -> Self {
        assert!(width > 0 && depth > 0);
        Self {
            width,
            depth,
            table: vec![0; width * depth],
            total: 0,
        }
    }

    pub fn add(&mut self, item: &[u8], n: u32) {
        let (a, b) = h128(item);
        for d in 0..self.depth {
            let i = (a.wrapping_add((d as u64).wrapping_mul(b)) % self.width as u64) as usize;
            let c = &mut self.table[d * self.width + i];
            *c = c.saturating_add(n);
        }
        self.total += n as u64;
    }

    pub fn estimate(&self, item: &[u8]) -> Approx {
        let (a, b) = h128(item);
        let mut m = u32::MAX;
        for d in 0..self.depth {
            let i = (a.wrapping_add((d as u64).wrapping_mul(b)) % self.width as u64) as usize;
            m = m.min(self.table[d * self.width + i]);
        }
        let eps = std::f64::consts::E / self.width as f64;
        Approx {
            estimate: m as f64,
            error_bound: eps * self.total as f64,
            confidence: 1.0 - (-(self.depth as f64)).exp(),
            method: "count-min",
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }
}

/// HyperLogLog with `2^p` registers (standard error ≈ 1.04 / sqrt(2^p)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HyperLogLog {
    pub p: u8,
    regs: Vec<u8>,
}

impl HyperLogLog {
    pub fn new(p: u8) -> Self {
        assert!((4..=18).contains(&p));
        Self {
            p,
            regs: vec![0; 1 << p],
        }
    }

    pub fn add(&mut self, item: &[u8]) {
        let (x, _) = h128(item);
        let idx = (x >> (64 - self.p)) as usize;
        let rest = (x << self.p) | (1 << (self.p - 1));
        let rank = rest.leading_zeros() as u8 + 1;
        if rank > self.regs[idx] {
            self.regs[idx] = rank;
        }
    }

    pub fn merge(&mut self, other: &HyperLogLog) {
        assert_eq!(self.p, other.p);
        for (a, b) in self.regs.iter_mut().zip(&other.regs) {
            *a = (*a).max(*b);
        }
    }

    pub fn estimate(&self) -> Approx {
        let m = self.regs.len() as f64;
        let alpha = match self.regs.len() {
            16 => 0.673,
            32 => 0.697,
            64 => 0.709,
            _ => 0.7213 / (1.0 + 1.079 / m),
        };
        let sum: f64 = self.regs.iter().map(|&r| 2f64.powi(-(r as i32))).sum();
        let mut e = alpha * m * m / sum;
        let zeros = self.regs.iter().filter(|&&r| r == 0).count();
        if e <= 2.5 * m && zeros > 0 {
            e = m * (m / zeros as f64).ln();
        }
        let se = 1.04 / m.sqrt();
        Approx {
            estimate: e,
            error_bound: 2.0 * se * e,
            confidence: 0.95,
            method: "hyperloglog",
        }
    }

    /// Estimated Jaccard similarity |A∩B| / |A∪B| via inclusion–exclusion.
    pub fn jaccard(&self, other: &HyperLogLog) -> Approx {
        let a = self.estimate().estimate;
        let b = other.estimate().estimate;
        let mut u = self.clone();
        u.merge(other);
        let un = u.estimate();
        let inter = (a + b - un.estimate).max(0.0);
        let j = if un.estimate > 0.0 {
            (inter / un.estimate).min(1.0)
        } else {
            1.0
        };
        // error propagates from three estimates; report a conservative bound
        let rel = 3.0 * 1.04 / (self.regs.len() as f64).sqrt();
        Approx {
            estimate: j,
            error_bound: (rel * (a + b + un.estimate) / un.estimate.max(1.0)).min(1.0),
            confidence: 0.95,
            method: "hll-inclusion-exclusion",
        }
    }
}

/// Bloom filter: no false negatives; false-positive rate ≈ (1 - e^{-kn/m})^k.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bloom {
    bits: Vec<u64>,
    m: u64,
    k: u32,
    n: u64,
}

impl Bloom {
    pub fn with_rate(expected: usize, fp_rate: f64) -> Self {
        let n = expected.max(1) as f64;
        let m = (-(n * fp_rate.ln()) / (std::f64::consts::LN_2.powi(2)))
            .ceil()
            .max(64.0) as u64;
        let k = ((m as f64 / n) * std::f64::consts::LN_2)
            .round()
            .clamp(1.0, 16.0) as u32;
        Self {
            bits: vec![0; m.div_ceil(64) as usize],
            m,
            k,
            n: 0,
        }
    }

    /// Insert; returns `true` if the item was (probably) already present.
    pub fn insert(&mut self, item: &[u8]) -> bool {
        let (a, b) = h128(item);
        let mut present = true;
        for i in 0..self.k as u64 {
            let bit = a.wrapping_add(i.wrapping_mul(b)) % self.m;
            let w = &mut self.bits[(bit / 64) as usize];
            let mask = 1u64 << (bit % 64);
            if *w & mask == 0 {
                present = false;
                *w |= mask;
            }
        }
        if !present {
            self.n += 1;
        }
        present
    }

    pub fn contains(&self, item: &[u8]) -> bool {
        let (a, b) = h128(item);
        (0..self.k as u64).all(|i| {
            let bit = a.wrapping_add(i.wrapping_mul(b)) % self.m;
            self.bits[(bit / 64) as usize] & (1u64 << (bit % 64)) != 0
        })
    }

    pub fn false_positive_rate(&self) -> f64 {
        (1.0 - (-(self.k as f64) * self.n as f64 / self.m as f64).exp()).powi(self.k as i32)
    }
}

/// Fingerprint of a call: channel, name and the normalized request (ids and volatile `_meta` removed).
pub fn call_fingerprint(channel: &str, name: &str, payload: &[u8]) -> [u8; 32] {
    crate::mcp::match_key(channel, name, payload)
}

/// Sketch summary of one trace (the content of a `.ctsk` file).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSketch {
    pub events: u64,
    pub distinct_handles: HyperLogLog,
    pub distinct_calls: HyperLogLog,
    pub call_freq: CountMin,
}

impl TraceSketch {
    pub fn new() -> Self {
        Self {
            events: 0,
            distinct_handles: HyperLogLog::new(12),
            distinct_calls: HyperLogLog::new(12),
            call_freq: CountMin::new(2048, 5),
        }
    }

    pub fn add(
        &mut self,
        kind: crate::Kind,
        channel: &str,
        name: &str,
        handle: &str,
        payload: &[u8],
    ) {
        self.events += 1;
        if !handle.is_empty() {
            self.distinct_handles.add(handle.as_bytes());
        }
        if kind == crate::Kind::Request {
            self.distinct_calls
                .add(&call_fingerprint(channel, name, payload));
            self.call_freq.add(name.as_bytes(), 1);
        }
    }

    pub fn from_trace(r: &TraceReader) -> Result<Self> {
        let mut s = Self::new();
        r.visit(0..r.len(), &mut |e| {
            s.add(e.kind, e.channel, e.name, e.handle, &e.payload);
            Ok(())
        })?;
        Ok(s)
    }

    pub fn from_events(evs: &[Event]) -> Self {
        let mut s = Self::new();
        for e in evs {
            s.add(e.kind, &e.channel, &e.name, &e.handle, &e.payload);
        }
        s
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut b = SKETCH_MAGIC.to_vec();
        b.extend_from_slice(&SKETCH_VERSION.to_le_bytes());
        put_u64(&mut b, self.events);
        for h in [&self.distinct_handles, &self.distinct_calls] {
            b.push(h.p);
            b.extend_from_slice(&h.regs);
        }
        put_u64(&mut b, self.call_freq.width as u64);
        put_u64(&mut b, self.call_freq.depth as u64);
        put_u64(&mut b, self.call_freq.total);
        for c in &self.call_freq.table {
            put_u64(&mut b, *c as u64);
        }
        b
    }

    pub fn decode(b: &[u8]) -> Result<Self> {
        if b.len() < 6 || &b[0..4] != SKETCH_MAGIC {
            return corrupt("not a .ctsk sketch file");
        }
        let version = u16::from_le_bytes([b[4], b[5]]);
        if version != SKETCH_VERSION {
            return Err(crate::Error::Format(format!(
                "unsupported sketch format version {version}"
            )));
        }
        let mut p = 6;
        let events = get_u64(b, &mut p)?;
        let hll = |p: &mut usize| -> Result<HyperLogLog> {
            let Some(&bits) = b.get(*p) else {
                return corrupt("truncated sketch");
            };
            if !(4..=18).contains(&bits) {
                return corrupt("bad HLL precision");
            }
            *p += 1;
            let n = 1usize << bits;
            let Some(regs) = b.get(*p..*p + n) else {
                return corrupt("truncated sketch");
            };
            *p += n;
            Ok(HyperLogLog {
                p: bits,
                regs: regs.to_vec(),
            })
        };
        let distinct_handles = hll(&mut p)?;
        let distinct_calls = hll(&mut p)?;
        let width = get_len(b, &mut p, 1 << 24)?;
        let depth = get_len(b, &mut p, 64)?;
        let total = get_u64(b, &mut p)?;
        // Every table entry takes at least one byte: never trust the declared size beyond the input.
        let cells = width * depth;
        if cells > b.len().saturating_sub(p) {
            return corrupt("sketch table larger than the file");
        }
        let mut table = Vec::with_capacity(cells);
        for _ in 0..cells {
            table.push(get_u64(b, &mut p)?.min(u32::MAX as u64) as u32);
        }
        Ok(Self {
            events,
            distinct_handles,
            distinct_calls,
            call_freq: CountMin {
                width,
                depth,
                table,
                total,
            },
        })
    }
}

impl Default for TraceSketch {
    fn default() -> Self {
        Self::new()
    }
}

/// Approximate drift between two runs.
#[derive(Debug, Clone)]
pub struct DriftReport {
    pub call_jaccard: Approx,
    pub handles_a: Approx,
    pub handles_b: Approx,
    pub calls_a: Approx,
    pub calls_b: Approx,
}

pub fn drift(a: &TraceSketch, b: &TraceSketch) -> DriftReport {
    DriftReport {
        call_jaccard: a.distinct_calls.jaccard(&b.distinct_calls),
        handles_a: a.distinct_handles.estimate(),
        handles_b: b.distinct_handles.estimate(),
        calls_a: a.distinct_calls.estimate(),
        calls_b: b.distinct_calls.estimate(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hll_within_bound() {
        let mut h = HyperLogLog::new(12);
        for i in 0..50_000u32 {
            h.add(&i.to_le_bytes());
        }
        let e = h.estimate();
        assert!((e.estimate - 50_000.0).abs() < e.error_bound, "{e}");
    }

    #[test]
    fn cms_never_underestimates() {
        let mut c = CountMin::new(256, 4);
        for i in 0..5000u32 {
            c.add(&(i % 97).to_le_bytes(), 1);
        }
        for k in 0..97u32 {
            let truth = (0..5000u32).filter(|i| i % 97 == k).count() as f64;
            let e = c.estimate(&k.to_le_bytes());
            assert!(e.estimate >= truth);
        }
    }

    #[test]
    fn bloom_no_false_negatives() {
        let mut b = Bloom::with_rate(1000, 0.01);
        for i in 0..1000u32 {
            b.insert(&i.to_le_bytes());
        }
        assert!((0..1000u32).all(|i| b.contains(&i.to_le_bytes())));
    }

    #[test]
    fn sketch_file_roundtrip_and_cannot_be_opened_as_trace() {
        let mut s = TraceSketch::new();
        s.add(crate::Kind::Request, "mcp", "tools/call:x", "h1", b"{}");
        let bytes = s.encode();
        assert_eq!(TraceSketch::decode(&bytes).unwrap(), s);
        let err = crate::wire::Header::decode(&bytes).unwrap_err().to_string();
        assert!(err.contains("approximate sketch"), "{err}");
    }
}
