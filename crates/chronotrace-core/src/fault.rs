//! Deterministic fault injection: every fault is a pure function of `(input, seed)`.
use crate::event::Event;
use crate::wire;
use serde_json::Value;

/// SplitMix64: tiny, fast, deterministic across platforms.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x5EED_C0DE_CAFE_F00D)
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next_u64() % n
        }
    }
    pub fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fault {
    /// Drop each event with probability `p` (a lossy stream).
    Drop { p: f64 },
    /// Shuffle events inside consecutive windows (out-of-order delivery).
    Reorder { window: usize },
    /// Mutate JSON payloads with probability `p` (renamed key or changed value type).
    SchemaMismatch { p: f64 },
    /// Shift timestamps of ~30% of events by up to ±`max_ns` (clock skew; may go backwards).
    ClockSkew { max_ns: i64 },
}

impl Fault {
    pub fn name(&self) -> &'static str {
        match self {
            Fault::Drop { .. } => "dropped_events",
            Fault::Reorder { .. } => "out_of_order",
            Fault::SchemaMismatch { .. } => "schema_mismatch",
            Fault::ClockSkew { .. } => "clock_skew",
        }
    }
}

/// Apply `fault` to a copy of `events`. Returns the new events and how many were affected.
/// Steps are renumbered densely so the result is a valid event sequence.
pub fn inject(events: &[Event], fault: Fault, seed: u64) -> (Vec<Event>, usize) {
    let mut rng = Rng::new(seed);
    let mut out: Vec<Event> = events.to_vec();
    let mut affected = 0usize;
    match fault {
        Fault::Drop { p } => {
            let before = out.len();
            out.retain(|_| !rng.chance(p));
            affected = before - out.len();
        }
        Fault::Reorder { window } => {
            let w = window.max(2);
            for chunk in out.chunks_mut(w) {
                for i in (1..chunk.len()).rev() {
                    let j = rng.below(i as u64 + 1) as usize;
                    if i != j {
                        chunk.swap(i, j);
                        affected += 1;
                    }
                }
            }
        }
        Fault::SchemaMismatch { p } => {
            for e in out.iter_mut() {
                if !rng.chance(p) {
                    continue;
                }
                if let Ok(mut v) = serde_json::from_slice::<Value>(&e.payload) {
                    if mutate(&mut v, &mut rng) {
                        e.payload = serde_json::to_vec(&v).expect("serialize");
                        affected += 1;
                    }
                } else {
                    e.payload.push(b'!');
                    affected += 1;
                }
            }
        }
        Fault::ClockSkew { max_ns } => {
            for e in out.iter_mut() {
                if rng.chance(0.3) {
                    let span = (2 * max_ns.max(1)) as u64;
                    e.ts_ns = e.ts_ns.wrapping_add(rng.below(span + 1) as i64 - max_ns);
                    affected += 1;
                }
            }
        }
    }
    for (i, e) in out.iter_mut().enumerate() {
        e.step = i as u64;
    }
    (out, affected)
}

fn mutate(v: &mut Value, rng: &mut Rng) -> bool {
    // descend into params / result / arguments when present, then mutate one field
    let target = ["params", "result"]
        .iter()
        .find_map(|k| v.get(*k).is_some().then_some(*k));
    let obj = match target {
        Some(k) => {
            let inner = v.get_mut(k).unwrap();
            if inner.get("arguments").is_some_and(Value::is_object) {
                inner.get_mut("arguments").unwrap()
            } else {
                inner
            }
        }
        None => v,
    };
    let Some(m) = obj.as_object_mut() else {
        return false;
    };
    if m.is_empty() {
        m.insert("unexpected_field".into(), Value::Bool(true));
        return true;
    }
    let keys: Vec<String> = m.keys().cloned().collect();
    let k = keys[rng.below(keys.len() as u64) as usize].clone();
    if rng.chance(0.5) {
        let val = m.remove(&k).unwrap();
        m.insert(format!("{k}_v2"), val);
    } else {
        let val = m.get_mut(&k).unwrap();
        *val = match val {
            Value::String(s) => Value::from(s.len() as u64),
            Value::Number(_) => Value::String("NaN".into()),
            _ => Value::Null,
        };
    }
    true
}

/// Cut a file at a random point after the header (a dropped stream / crash mid-write).
pub fn truncate_bytes(bytes: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let lo = wire::HEADER_LEN as u64;
    let cut = lo + rng.below((bytes.len() as u64).saturating_sub(lo).max(1));
    bytes[..cut as usize].to_vec()
}

/// Flip one bit after the header (silent corruption).
pub fn flip_bit(bytes: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = bytes.to_vec();
    let lo = wire::HEADER_LEN as u64;
    let i = (lo + rng.below(out.len() as u64 - lo)) as usize;
    out[i] ^= 1 << rng.below(8);
    out
}

/// Swap two data frames of the same length class (out-of-order chunks on disk). Returns `None`
/// if the file has fewer than two data frames.
pub fn swap_frames(bytes: &[u8], seed: u64) -> Option<Vec<u8>> {
    let mut frames = Vec::new();
    let mut pos = wire::HEADER_LEN;
    while let Ok(Some(f)) = wire::read_frame(bytes, pos) {
        if f.ty == wire::ft::CHUNKS || f.ty == wire::ft::EVENTS {
            frames.push((f.offset, f.body_end));
        }
        if f.ty == wire::ft::FOOTER {
            break;
        }
        pos = f.body_end;
    }
    if frames.len() < 2 {
        return None;
    }
    let mut rng = Rng::new(seed);
    let i = rng.below(frames.len() as u64 - 1) as usize;
    let (a, b) = (frames[i], frames[i + 1]);
    let mut out = bytes[..a.0].to_vec();
    out.extend_from_slice(&bytes[b.0..b.1]);
    out.extend_from_slice(&bytes[a.0..a.1]);
    out.extend_from_slice(&bytes[b.1..]);
    Some(out)
}
