//! Inputs found by cargo-fuzz (fuzz/). Each must keep passing.
use base64_free::decode;
use chronotrace_core::{approx::TraceSketch, redact::Redactor};

/// Tiny standard base64 decoder so the inputs stay copy-pasteable from libFuzzer output.
mod base64_free {
    pub fn decode(s: &str) -> Vec<u8> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        } as u32;
        let s: Vec<u8> = s.bytes().filter(|&c| c != b'=').collect();
        let mut out = Vec::new();
        for ch in s.chunks(4) {
            let mut n = 0u32;
            for (i, &c) in ch.iter().enumerate() {
                n |= val(c) << (18 - 6 * i);
            }
            for i in 0..ch.len().saturating_sub(1) {
                out.push((n >> (16 - 8 * i)) as u8);
            }
        }
        out
    }
}

#[test]
fn sketch_decode_does_not_trust_table_size() {
    let input = decode("Q1RTSyz//wAEAAAAACoAAAAAAAAAo///AAQACmgK0QAAAAD/////kv//////BioAQ1RTSyz/////AP////+S//////8GAAAA/wAAgwAIAP8=");
    assert!(TraceSketch::decode(&input).is_err());
}

#[test]
fn redaction_is_idempotent_on_fuzz_input() {
    let input =
        decode("HXsiTEwre294cC1pZC5fdG9rQDMuMUBoAAA5VFRUVFRUVFRUVFRUVFRUVFRUVFRUVFRUVFQiIVRUVA==");
    let r = Redactor::pseudonymize(b"fuzz");
    let once = r.apply(&input).into_owned();
    let twice = r.apply(&once).into_owned();
    assert_eq!(
        String::from_utf8_lossy(&once),
        String::from_utf8_lossy(&twice)
    );
}

#[test]
fn redaction_is_idempotent_when_a_card_hides_in_a_longer_digit_run() {
    let input = decode("Li4uLi4tLjg4cC04ODg4ODg4LX4tGDgtOC44OHAtODg3Nzc3Ni1jfi0YOC04ODMuMzY4OC1+LS0tUQB4b3hwLTg4OC4uLi4uLi42PS4uLi4uLi4uLi4uLi4uLi4uLi4uLi4uLi4uLjY2Ni42NjY2IDYzNjY2NjY2NjY2NjY2");
    let r = Redactor::pseudonymize(b"fuzz");
    let once = r.apply(&input).into_owned();
    let twice = r.apply(&once).into_owned();
    assert_eq!(
        String::from_utf8_lossy(&once),
        String::from_utf8_lossy(&twice)
    );
}
