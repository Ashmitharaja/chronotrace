//! Envelope JSONL: one event per line. This is the "raw JSONL" baseline in BENCHMARKS.md and the
//! interchange format for `ctrace import` / `ctrace export`.
//!
//! `{"step":0,"ts_ns":1,"kind":"request","dir":"c2s","channel":"mcp","name":"tools/list","corr":0,"handle":"","payload":{...}}`
//!
//! The payload is embedded verbatim when it is single-line JSON (so the round trip is bit-exact),
//! and as `"payload_b64"` otherwise. Plain JSON-RPC lines (no envelope) are also accepted on import.
use crate::event::{Dir, Event, Kind};
use crate::{Error, Result};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::io::{BufRead, Write};

pub fn write_event(w: &mut impl Write, e: &Event) -> std::io::Result<()> {
    write!(
        w,
        "{{\"step\":{},\"ts_ns\":{},\"kind\":\"{}\",\"dir\":\"{}\",\"channel\":",
        e.step,
        e.ts_ns,
        e.kind.as_str(),
        e.dir.as_str()
    )?;
    serde_json::to_writer(&mut *w, &e.channel)?;
    w.write_all(b",\"name\":")?;
    serde_json::to_writer(&mut *w, &e.name)?;
    write!(w, ",\"corr\":{},\"handle\":", e.corr)?;
    serde_json::to_writer(&mut *w, &e.handle)?;
    let verbatim = !e.payload.contains(&b'\n')
        && !e.payload.contains(&b'\r')
        && serde_json::from_slice::<&RawValue>(&e.payload)
            .is_ok_and(|r| r.get().len() == e.payload.len());
    if verbatim {
        w.write_all(b",\"payload\":")?;
        w.write_all(&e.payload)?;
    } else {
        w.write_all(b",\"payload_b64\":\"")?;
        w.write_all(b64_encode(&e.payload).as_bytes())?;
        w.write_all(b"\"")?;
    }
    w.write_all(b"}\n")
}

/// Parse one line: an envelope, or a bare JSON-RPC message (classified with [`crate::mcp::parse`]).
pub fn parse_line(line: &str, step: u64, pairing: &mut Pairing) -> Result<Event> {
    let fields: BTreeMap<String, &RawValue> = serde_json::from_str(line)?;
    if !fields.contains_key("payload") && !fields.contains_key("payload_b64") {
        return Ok(pairing.bare(line.as_bytes(), step));
    }
    let s = |k: &str| -> Result<String> {
        match fields.get(k) {
            Some(r) => Ok(serde_json::from_str::<String>(r.get())?),
            None => Ok(String::new()),
        }
    };
    let n = |k: &str| -> Result<i128> {
        match fields.get(k) {
            Some(r) => Ok(serde_json::from_str::<i128>(r.get())?),
            None => Ok(0),
        }
    };
    let kind =
        Kind::parse(&s("kind")?).ok_or_else(|| Error::Invalid(format!("line {step}: bad kind")))?;
    let dir =
        Dir::parse(&s("dir")?).ok_or_else(|| Error::Invalid(format!("line {step}: bad dir")))?;
    let payload = match fields.get("payload") {
        Some(r) => r.get().as_bytes().to_vec(),
        None => b64_decode(&s("payload_b64")?)
            .ok_or_else(|| Error::Invalid(format!("line {step}: bad base64")))?,
    };
    Ok(Event {
        step,
        ts_ns: n("ts_ns")? as i64,
        kind,
        dir,
        channel: s("channel")?,
        name: s("name")?,
        corr: n("corr")? as u64,
        handle: s("handle")?,
        payload,
    })
}

/// Pairs bare JSON-RPC requests and responses by id (for imports without envelopes).
#[derive(Debug, Default)]
pub struct Pairing {
    ids: std::collections::HashMap<String, (u64, String)>,
    next: u64,
}

impl Pairing {
    fn bare(&mut self, raw: &[u8], step: u64) -> Event {
        let m = crate::mcp::parse(raw);
        let idkey = m.id.as_ref().map(|v| v.to_string());
        let (dir, corr, name) = match (m.kind, idkey) {
            (Kind::Request, Some(k)) => {
                let c = self.next;
                self.next += 1;
                self.ids.insert(k, (c, m.name.clone()));
                (Dir::ClientToServer, c, m.name.clone())
            }
            (Kind::Response | Kind::Error, Some(k)) => match self.ids.remove(&k) {
                Some((c, n)) => (Dir::ServerToClient, c, n),
                None => (Dir::ServerToClient, u64::MAX, String::new()),
            },
            (Kind::Notification, _) => (Dir::ServerToClient, 0, m.name.clone()),
            _ => (Dir::Internal, 0, m.name.clone()),
        };
        Event {
            step,
            ts_ns: step as i64,
            kind: m.kind,
            dir,
            channel: "mcp".into(),
            name,
            corr,
            handle: m.handle,
            payload: raw.to_vec(),
        }
    }
}

pub fn read_all(r: impl BufRead) -> Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut pairing = Pairing::default();
    for line in r.lines() {
        let line = line?;
        let t = line.trim_end_matches('\r');
        if t.trim().is_empty() {
            continue;
        }
        let step = out.len() as u64;
        out.push(parse_line(t, step, &mut pairing)?);
    }
    Ok(out)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = B64.iter().position(|&x| x == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_roundtrip() {
        for n in 0..40u8 {
            let d: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(b64_decode(&b64_encode(&d)).unwrap(), d);
        }
    }

    #[test]
    fn envelope_roundtrip_is_bit_exact() {
        let e = Event {
            step: 0,
            ts_ns: -5,
            kind: Kind::Request,
            dir: Dir::ClientToServer,
            channel: "mcp".into(),
            name: "tools/call:x".into(),
            corr: 3,
            handle: "h".into(),
            payload: br#"{"b":1.50,"a":[1e3]}"#.to_vec(),
        };
        let mut odd = e.clone();
        odd.payload = b"not json\nat all".to_vec();
        let mut buf = Vec::new();
        write_event(&mut buf, &e).unwrap();
        write_event(&mut buf, &odd).unwrap();
        let back = read_all(&buf[..]).unwrap();
        assert_eq!(back[0], e);
        assert_eq!(back[1].payload, odd.payload);
    }
}
