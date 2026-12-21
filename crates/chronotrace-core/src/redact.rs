//! Streaming redaction applied by the writer *before* chunking, hashing and disk write.
//!
//! Modes:
//! * `Pseudonymize`: values become `ct-h:<16 hex>` = keyed BLAKE3 (a PRF/MAC, used here the way HMAC
//!   is used) of the value under a key derived from your secret. Equal inputs give equal outputs, so
//!   joins and replay matching still work, but the value cannot be read back.
//! * `Mask`: values become `[REDACTED]`.
//!
//! Selection: sensitive key names (case-insensitive, `-` == `_`), built-in detectors for emails,
//! bearer tokens, well-known API-key prefixes and Luhn-valid card numbers inside any string, and an
//! optional *schema lock*: an allow-list of keys whose scalar values are kept; every other scalar
//! value is redacted. Trade-offs are listed in LIMITATIONS.md.
use serde_json::Value;
use std::borrow::Cow;
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub enum Mode {
    Pseudonymize { key: [u8; 32] },
    Mask,
}

#[derive(Clone, Debug)]
pub struct Redactor {
    mode: Mode,
    keys: HashSet<String>,
    extra_keys: Vec<String>,
    allow: Option<HashSet<String>>,
    pub detect_strings: bool,
}

pub const DEFAULT_SENSITIVE_KEYS: &[&str] = &[
    "authorization",
    "proxy_authorization",
    "api_key",
    "apikey",
    "x_api_key",
    "password",
    "passwd",
    "secret",
    "client_secret",
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "cookie",
    "set_cookie",
    "private_key",
    "ssn",
    "credit_card",
    "card_number",
];

/// JSON-RPC / MCP envelope keys kept by [`Redactor::schema_locked_mcp`].
pub const MCP_ENVELOPE_KEYS: &[&str] = &[
    "jsonrpc",
    "id",
    "method",
    "name",
    "type",
    "resultType",
    "isError",
    "code",
    "message",
    "uri",
    "mimeType",
    "progressToken",
    "progress",
    "total",
    "cacheScope",
    "ttlMs",
    "level",
    "role",
    "model",
    "stop_reason",
    "finish_reason",
    "input_tokens",
    "output_tokens",
    "prompt_tokens",
    "completion_tokens",
    "total_tokens",
    "io.modelcontextprotocol/protocolVersion",
    "version",
];

fn norm_key(k: &str) -> String {
    k.to_ascii_lowercase().replace('-', "_")
}

impl Redactor {
    /// Pseudonymize with a key derived from `secret` (never stored in the trace).
    pub fn pseudonymize(secret: &[u8]) -> Self {
        let key = blake3::derive_key("chronotrace 2026 redaction key v1", secret);
        Self::with_mode(Mode::Pseudonymize { key })
    }

    pub fn mask() -> Self {
        Self::with_mode(Mode::Mask)
    }

    fn with_mode(mode: Mode) -> Self {
        Self {
            mode,
            keys: DEFAULT_SENSITIVE_KEYS.iter().map(|k| norm_key(k)).collect(),
            extra_keys: Vec::new(),
            allow: None,
            detect_strings: true,
        }
    }

    pub fn add_keys<I: IntoIterator<Item = S>, S: AsRef<str>>(mut self, keys: I) -> Self {
        for k in keys {
            let k = norm_key(k.as_ref());
            if !k.is_empty() && self.keys.insert(k.clone()) {
                self.extra_keys.push(k);
            }
        }
        self
    }

    /// Keep scalar values only under these keys; redact every other scalar.
    pub fn schema_locked<I: IntoIterator<Item = S>, S: AsRef<str>>(mut self, allow: I) -> Self {
        self.allow = Some(allow.into_iter().map(|k| k.as_ref().to_string()).collect());
        self
    }

    pub fn schema_locked_mcp(self) -> Self {
        self.schema_locked(MCP_ENVELOPE_KEYS.iter().copied())
    }

    /// The configuration (never the key) as META entries, so replay can rebuild the same redactor.
    pub fn meta(&self) -> Vec<(String, String)> {
        let mode = match self.mode {
            Mode::Pseudonymize { .. } => "pseudonymize",
            Mode::Mask => "mask",
        };
        let mut allow: Vec<&String> = self.allow.iter().flatten().collect();
        allow.sort();
        vec![
            ("chronotrace.redaction.mode".into(), mode.into()),
            (
                "chronotrace.redaction.key_fingerprint".into(),
                self.fingerprint(),
            ),
            (
                "chronotrace.redaction.extra_keys".into(),
                serde_json::to_string(&self.extra_keys).unwrap(),
            ),
            (
                "chronotrace.redaction.schema_lock".into(),
                if self.allow.is_some() {
                    serde_json::to_string(&allow).unwrap()
                } else {
                    "null".into()
                },
            ),
            (
                "chronotrace.redaction.detect_strings".into(),
                self.detect_strings.to_string(),
            ),
        ]
    }

    /// Rebuild the redactor a trace was recorded with. `Ok(None)` if the trace is not redacted.
    /// Pseudonymized traces need the same secret; a wrong secret is rejected via the fingerprint.
    pub fn from_meta(
        meta: &[(String, String)],
        secret: Option<&[u8]>,
    ) -> crate::Result<Option<Redactor>> {
        let get = |k: &str| meta.iter().find(|(m, _)| m == k).map(|(_, v)| v.as_str());
        let Some(mode) = get("chronotrace.redaction.mode") else {
            return Ok(None);
        };
        let mut r = match mode {
            "mask" => Redactor::mask(),
            "pseudonymize" => {
                let s = secret.ok_or_else(|| crate::Error::Invalid("trace was recorded with pseudonymizing redaction: set the same secret ($CTRACE_REDACT_SECRET) to replay it".into()))?;
                let r = Redactor::pseudonymize(s);
                let want = get("chronotrace.redaction.key_fingerprint").unwrap_or("");
                if r.fingerprint() != want {
                    return Err(crate::Error::Invalid(format!(
                        "redaction secret does not match the recording (fingerprint {} vs {want})",
                        r.fingerprint()
                    )));
                }
                r
            }
            m => return Err(crate::Error::Invalid(format!("unknown redaction mode {m}"))),
        };
        if let Some(k) = get("chronotrace.redaction.extra_keys") {
            r = r.add_keys(serde_json::from_str::<Vec<String>>(k)?);
        }
        if let Some(a) = get("chronotrace.redaction.schema_lock").filter(|a| *a != "null") {
            r = r.schema_locked(serde_json::from_str::<Vec<String>>(a)?);
        }
        r.detect_strings = get("chronotrace.redaction.detect_strings") != Some("false");
        Ok(Some(r))
    }

    /// Public fingerprint of the key (safe to store): lets you check two traces used the same key.
    pub fn fingerprint(&self) -> String {
        match &self.mode {
            Mode::Pseudonymize { key } => crate::hash::hex(
                &blake3::keyed_hash(key, b"chronotrace key fingerprint").as_bytes()[..8],
            ),
            Mode::Mask => "mask".into(),
        }
    }

    pub fn token(&self, value: &str) -> String {
        match &self.mode {
            Mode::Pseudonymize { key } => {
                format!(
                    "ct-h:{}",
                    crate::hash::hex(&blake3::keyed_hash(key, value.as_bytes()).as_bytes()[..8])
                )
            }
            Mode::Mask => "[REDACTED]".into(),
        }
    }

    /// Redact one payload. Returns `Cow::Borrowed` (bit-identical) when nothing matched.
    pub fn apply<'a>(&self, payload: &'a [u8]) -> Cow<'a, [u8]> {
        if let Ok(mut v) = serde_json::from_slice::<Value>(payload) {
            if self.walk(&mut v, None) {
                return Cow::Owned(serde_json::to_vec(&v).expect("re-serialize JSON"));
            }
            return Cow::Borrowed(payload);
        }
        if self.detect_strings {
            if let Ok(s) = std::str::from_utf8(payload) {
                if let Some(out) = self.scrub_text(s) {
                    return Cow::Owned(out.into_bytes());
                }
            }
        }
        Cow::Borrowed(payload)
    }

    fn redact_scalar(&self, v: &mut Value) -> bool {
        let text = match &*v {
            Value::Null => return false,
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        *v = Value::String(self.token(&text));
        true
    }

    fn redact_all(&self, v: &mut Value) -> bool {
        match v {
            Value::Object(m) => m
                .values_mut()
                .fold(false, |acc, x| self.redact_all(x) | acc),
            Value::Array(a) => a.iter_mut().fold(false, |acc, x| self.redact_all(x) | acc),
            _ => self.redact_scalar(v),
        }
    }

    fn walk(&self, v: &mut Value, key: Option<&str>) -> bool {
        if let Some(k) = key {
            if self.keys.contains(&norm_key(k)) {
                return self.redact_all(v);
            }
        }
        match v {
            Value::Object(m) => {
                let mut changed = false;
                for (k, x) in m.iter_mut() {
                    changed |= self.walk(x, Some(k));
                }
                changed
            }
            Value::Array(a) => {
                let mut changed = false;
                for x in a.iter_mut() {
                    changed |= self.walk(x, key);
                }
                changed
            }
            Value::Null | Value::Bool(_) => false,
            _ => {
                if let Some(allow) = &self.allow {
                    if !key.is_some_and(|k| allow.contains(k)) {
                        return self.redact_scalar(v);
                    }
                }
                // Stringified JSON (tool results, `function.arguments`) is redacted recursively.
                if let Value::String(s) = &*v {
                    let t = s.trim_start();
                    if t.starts_with('{') || t.starts_with('[') {
                        if let Ok(mut inner) = serde_json::from_str::<Value>(s) {
                            if self.walk(&mut inner, None) {
                                *v = Value::String(
                                    serde_json::to_string(&inner).expect("serialize"),
                                );
                                return true;
                            }
                            return false;
                        }
                    }
                }
                if let (true, Value::String(s)) = (self.detect_strings, &*v) {
                    if let Some(out) = self.scrub_text(s) {
                        *v = Value::String(out);
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Replace detected secrets/PII inside free text. `None` when nothing was found.
    pub fn scrub_text(&self, s: &str) -> Option<String> {
        // Repeat until nothing new is detected. Replacing one span can expose another (e.g. a
        // card number hidden inside a longer digit run), so a single pass is not idempotent.
        // Each pass only shrinks unredacted text and tokens are never re-detected, so this ends
        // quickly; the cap is a safety net.
        let mut cur: Option<String> = None;
        for _ in 0..16 {
            let text = cur.as_deref().unwrap_or(s);
            let spans = detect(text);
            if spans.is_empty() {
                break;
            }
            let mut out = String::with_capacity(text.len());
            let mut last = 0;
            for (a, b) in spans {
                out.push_str(&text[last..a]);
                out.push_str(&self.token(&text[a..b]));
                last = b;
            }
            out.push_str(&text[last..]);
            cur = Some(out);
        }
        cur
    }
}

fn is_email_local(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"._%+-".contains(&c)
}
fn is_email_domain(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'.' || c == b'-'
}
fn is_token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"-_.~+/=".contains(&c)
}

const KEY_PREFIXES: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "sk-",
    "ghp_",
    "gho_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
];

/// Non-overlapping, sorted byte spans that look like secrets or PII.
pub fn detect(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    // emails
    for (i, _) in s.match_indices('@') {
        let mut a = i;
        while a > 0 && is_email_local(b[a - 1]) {
            a -= 1;
        }
        let mut e = i + 1;
        while e < b.len() && is_email_domain(b[e]) {
            e += 1;
        }
        while e > i + 1 && b[e - 1] == b'.' {
            e -= 1;
        }
        let domain = &s[i + 1..e];
        if a < i && domain.contains('.') && !domain.starts_with('.') {
            spans.push((a, e));
        }
    }
    // bearer tokens
    for (i, m) in s.match_indices("Bearer ") {
        let start = i + m.len();
        let mut e = start;
        while e < b.len() && is_token_char(b[e]) {
            e += 1;
        }
        if e - start >= 16 {
            spans.push((start, e));
        }
    }
    // API key prefixes
    for p in KEY_PREFIXES {
        for (i, _) in s.match_indices(p) {
            if i > 0 && is_token_char(b[i - 1]) && b[i - 1] != b'/' {
                continue;
            }
            let mut e = i;
            while e < b.len() && is_token_char(b[e]) {
                e += 1;
            }
            if e - i >= 20 {
                spans.push((i, e));
            }
        }
    }
    // card numbers: 13-19 digits, optional single spaces/dashes, Luhn-valid
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            let mut j = i;
            let mut digits = Vec::new();
            while j < b.len()
                && (b[j].is_ascii_digit()
                    || ((b[j] == b' ' || b[j] == b'-')
                        && j + 1 < b.len()
                        && b[j + 1].is_ascii_digit()))
            {
                if b[j].is_ascii_digit() {
                    digits.push(b[j] - b'0');
                }
                j += 1;
            }
            if (13..=19).contains(&digits.len())
                && luhn(&digits)
                && (j == b.len() || !b[j].is_ascii_alphanumeric())
            {
                spans.push((i, j));
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    // Never re-redact our own pseudonyms ("ct-h:" + 16 hex). Their hex can be all digits and
    // Luhn-valid, which would make redaction non-idempotent (found by fuzzing).
    let own: Vec<(usize, usize)> = s
        .match_indices("ct-h:")
        .map(|(i, m)| (i, i + m.len()))
        .filter_map(|(i, h)| {
            let n = b[h..]
                .iter()
                .take(16)
                .take_while(|c| c.is_ascii_hexdigit())
                .count();
            (n == 16).then_some((i, h + 16))
        })
        .collect();
    if !own.is_empty() {
        spans.retain(|&(a, e)| !own.iter().any(|&(oa, oe)| a < oe && oa < e));
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (a, e) in spans {
        match merged.last_mut() {
            Some(last) if a < last.1 => last.1 = last.1.max(e),
            _ => merged.push((a, e)),
        }
    }
    merged
}

fn luhn(d: &[u8]) -> bool {
    let mut sum = 0u32;
    for (i, &x) in d.iter().rev().enumerate() {
        let mut v = x as u32;
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum % 10 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_detectors() {
        let r = Redactor::pseudonymize(b"s3cret");
        let p = br#"{"params":{"arguments":{"api_key":"abc","note":"mail bob@example.com card 4111 1111 1111 1111","auth":"Bearer abcdefghijklmnopqrstuvwxyz"}}}"#;
        let out = String::from_utf8(r.apply(p).into_owned()).unwrap();
        assert!(!out.contains("abc\""), "{out}");
        assert!(!out.contains("bob@example.com"), "{out}");
        assert!(!out.contains("4111"), "{out}");
        assert!(!out.contains("abcdefghijklmnop"), "{out}");
        assert!(out.contains("ct-h:"));
        // deterministic
        assert_eq!(r.apply(p), Redactor::pseudonymize(b"s3cret").apply(p));
        assert_ne!(r.apply(p), Redactor::pseudonymize(b"other").apply(p));
    }

    #[test]
    fn untouched_payload_is_bit_identical() {
        let r = Redactor::mask();
        let p = br#"{ "b": 1,  "a": "plain text" }"#;
        assert!(matches!(r.apply(p), Cow::Borrowed(_)));
    }

    #[test]
    fn schema_lock_redacts_unknown_keys() {
        let r = Redactor::mask().schema_locked_mcp();
        let p = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":{"city":"Paris"}}}"#;
        let v: Value = serde_json::from_slice(&r.apply(p)).unwrap();
        assert_eq!(v["method"], "tools/call");
        assert_eq!(v["params"]["arguments"]["city"], "[REDACTED]");
    }

    #[test]
    fn meta_roundtrip_rebuilds_identical_redactor() {
        let r = Redactor::pseudonymize(b"k")
            .add_keys(["customer_id"])
            .schema_locked_mcp();
        let back = Redactor::from_meta(&r.meta(), Some(b"k")).unwrap().unwrap();
        let p = br#"{"params":{"arguments":{"customer_id":"c-1","other":"x"}}}"#;
        assert_eq!(r.apply(p), back.apply(p));
        assert!(Redactor::from_meta(&r.meta(), Some(b"wrong")).is_err());
        assert!(Redactor::from_meta(&r.meta(), None).is_err());
    }

    #[test]
    fn stringified_json_is_redacted_recursively() {
        let r = Redactor::mask();
        let p = br#"{"result":{"content":[{"type":"text","text":"{\"user\":\"bob\",\"password\":\"hunter2\"}"}]}}"#;
        let out = String::from_utf8(r.apply(p).into_owned()).unwrap();
        assert!(!out.contains("hunter2"), "{out}");
        assert!(out.contains("bob"), "{out}");
    }

    #[test]
    fn luhn_rejects_random_digits() {
        assert!(detect("order 1234567890123").is_empty());
    }
}
