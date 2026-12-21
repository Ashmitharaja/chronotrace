//! Deterministic replay: serve recorded responses instead of calling live servers, models or tools.
//!
//! * [`Replayer`] pairs recorded requests with their responses and answers live requests.
//!   `Strict` requires requests to arrive in the recorded order (bit-exact sequence parity);
//!   `Lenient` matches by key (FIFO per key), which tolerates reordering of independent calls.
//! * [`Cassette`] is the SDK-facing record-or-replay wrapper for arbitrary calls.
//! * [`parity`] compares two traces event by event, ignoring timestamps and correlation ids.
use crate::event::{Dir, Event, EventIn, Kind};
use crate::hash::Hash;
use crate::mcp;
use crate::reader::{EventView, TraceReader};
use crate::writer::{TraceWriter, WriteSummary, WriterOptions};
use crate::{Error, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Strict,
    Lenient,
}

#[derive(Debug, Clone)]
pub struct Exchange {
    pub step: u64,
    pub channel: String,
    pub name: String,
    pub key: Hash,
    pub request: Vec<u8>,
    /// Server-to-client notifications recorded between the request and its response.
    pub pre: Vec<Vec<u8>>,
    pub response: Option<Vec<u8>>,
    pub is_error: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayStats {
    pub hits: u64,
    pub divergences: u64,
    pub ignored: u64,
}

#[derive(Debug)]
pub struct Replayer {
    ex: Vec<Exchange>,
    by_key: HashMap<Hash, VecDeque<usize>>,
    used: Vec<bool>,
    cursor: usize,
    mode: Mode,
    pub stats: ReplayStats,
}

/// What to send back for one live message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayOutcome {
    /// Recorded notifications (if any) followed by the recorded response, id rewritten.
    Reply(Vec<Vec<u8>>),
    /// Notifications and responses from the client need no answer.
    NoReply,
    /// No recorded exchange matches; `reply` is a JSON-RPC error (code -32010).
    Divergence { reply: Vec<u8>, detail: String },
}

impl Replayer {
    pub fn from_reader(r: &TraceReader, channel: Option<&str>, mode: Mode) -> Result<Self> {
        let mut b = Builder::default();
        r.visit(0..r.len(), &mut |v| {
            if channel.is_none_or(|c| c == v.channel) {
                b.push(v);
            }
            Ok(())
        })?;
        Ok(Self::new(b.ex, mode))
    }

    pub fn from_events<'a>(events: impl IntoIterator<Item = &'a Event>, mode: Mode) -> Self {
        let mut b = Builder::default();
        for e in events {
            let v = EventView {
                step: e.step,
                ts_ns: e.ts_ns,
                kind: e.kind,
                dir: e.dir,
                channel: &e.channel,
                name: &e.name,
                corr: e.corr,
                handle: &e.handle,
                payload: std::borrow::Cow::Borrowed(&e.payload),
                chunk_ids: &[],
            };
            b.push(&v);
        }
        Self::new(b.ex, mode)
    }

    fn new(ex: Vec<Exchange>, mode: Mode) -> Self {
        let mut by_key: HashMap<Hash, VecDeque<usize>> = HashMap::new();
        for (i, e) in ex.iter().enumerate() {
            by_key.entry(e.key).or_default().push_back(i);
        }
        let used = vec![false; ex.len()];
        Self {
            ex,
            by_key,
            used,
            cursor: 0,
            mode,
            stats: ReplayStats::default(),
        }
    }

    pub fn exchanges(&self) -> &[Exchange] {
        &self.ex
    }

    pub fn remaining(&self) -> usize {
        self.used.iter().filter(|u| !**u).count()
    }

    /// Find the recorded exchange for a live call. `Err(detail)` on divergence.
    pub fn take(
        &mut self,
        channel: &str,
        name: &str,
        request: &[u8],
    ) -> std::result::Result<&Exchange, String> {
        let key = mcp::match_key(channel, name, request);
        let idx = match self.mode {
            Mode::Strict => {
                while self.cursor < self.ex.len() && self.used[self.cursor] {
                    self.cursor += 1;
                }
                match self.ex.get(self.cursor) {
                    Some(e) if e.key == key => Some(self.cursor),
                    Some(e) => {
                        self.stats.divergences += 1;
                        return Err(format!(
                            "strict replay expected `{}` on `{}` (recorded step {}), got `{name}` on `{channel}`{}",
                            e.name,
                            e.channel,
                            e.step,
                            if e.name == name { " with different arguments" } else { "" }
                        ));
                    }
                    None => None,
                }
            }
            Mode::Lenient => self.by_key.get_mut(&key).and_then(|q| q.pop_front()),
        };
        match idx {
            Some(i) => {
                self.used[i] = true;
                if self.mode == Mode::Lenient {
                    // keep strict cursor semantics coherent if modes are mixed later
                    while self.cursor < self.ex.len() && self.used[self.cursor] {
                        self.cursor += 1;
                    }
                } else {
                    if let Some(q) = self.by_key.get_mut(&key) {
                        q.retain(|&x| x != i);
                    }
                }
                self.stats.hits += 1;
                Ok(&self.ex[i])
            }
            None => {
                self.stats.divergences += 1;
                Err(format!(
                    "no unused recorded exchange matches `{name}` on `{channel}`"
                ))
            }
        }
    }

    /// Answer one live JSON-RPC line on `channel` (stdio MCP replay).
    pub fn respond_mcp(&mut self, channel: &str, raw: &[u8]) -> ReplayOutcome {
        let msg = mcp::parse(raw);
        if msg.kind != Kind::Request {
            self.stats.ignored += 1;
            return ReplayOutcome::NoReply;
        }
        let id = msg.id.clone().unwrap_or(Value::Null);
        let diverge = |detail: String| ReplayOutcome::Divergence {
            reply: mcp::error_response(
                &id,
                mcp::ERR_REPLAY_DIVERGENCE,
                "ChronoTrace replay divergence",
                Some(json!({ "detail": detail })),
            ),
            detail,
        };
        match self.take(channel, &msg.name, raw) {
            Ok(ex) => match &ex.response {
                Some(resp) => {
                    let mut out = ex.pre.clone();
                    out.push(mcp::rewrite_id(resp, &id).into_owned());
                    ReplayOutcome::Reply(out)
                }
                None => diverge(format!(
                    "recorded request at step {} has no recorded response (truncated trace?)",
                    ex.step
                )),
            },
            Err(detail) => diverge(detail),
        }
    }
}

#[derive(Default)]
struct Builder {
    ex: Vec<Exchange>,
    pending: HashMap<(String, u64), usize>,
    open: HashMap<String, usize>,
}

impl Builder {
    fn push(&mut self, v: &EventView<'_>) {
        match (v.kind, v.dir) {
            (Kind::Request, Dir::ClientToServer) => {
                let i = self.ex.len();
                self.ex.push(Exchange {
                    step: v.step,
                    channel: v.channel.to_string(),
                    name: v.name.to_string(),
                    key: mcp::match_key(v.channel, v.name, &v.payload),
                    request: v.payload.to_vec(),
                    pre: Vec::new(),
                    response: None,
                    is_error: false,
                });
                self.pending.insert((v.channel.to_string(), v.corr), i);
                self.open.insert(v.channel.to_string(), i);
            }
            (Kind::Response | Kind::Error, Dir::ServerToClient) => {
                if let Some(i) = self.pending.remove(&(v.channel.to_string(), v.corr)) {
                    self.ex[i].response = Some(v.payload.to_vec());
                    self.ex[i].is_error = v.kind == Kind::Error;
                    if self.open.get(v.channel) == Some(&i) {
                        self.open.remove(v.channel);
                    }
                }
            }
            (Kind::Notification, Dir::ServerToClient) => {
                if let Some(&i) = self.open.get(v.channel) {
                    self.ex[i].pre.push(v.payload.to_vec());
                }
            }
            _ => {}
        }
    }
}

/// Timestamp source for a [`Cassette`]. `Logical` makes recordings byte-reproducible.
#[derive(Debug, Clone, Copy)]
pub enum Clock {
    System,
    Logical(i64),
}

impl Clock {
    fn tick(&mut self) -> i64 {
        match self {
            Clock::System => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as i64)
                .unwrap_or(0),
            Clock::Logical(t) => {
                *t += 1;
                *t
            }
        }
    }
}

#[derive(Debug)]
enum Inner {
    Record(Box<TraceWriter>),
    Replay(Replayer),
}

/// Record-or-replay wrapper for arbitrary calls (LLM requests, tool calls, HTTP, ...).
#[derive(Debug)]
pub struct Cassette {
    inner: Inner,
    clock: Clock,
    next_corr: u64,
    redactor: Option<crate::redact::Redactor>,
}

impl Cassette {
    pub fn record(path: impl AsRef<Path>, opts: WriterOptions, clock: Clock) -> Result<Self> {
        Ok(Self {
            inner: Inner::Record(Box::new(TraceWriter::create(path, opts)?)),
            clock,
            next_corr: 0,
            redactor: None,
        })
    }

    pub fn replay(path: impl AsRef<Path>, mode: Mode) -> Result<Self> {
        Self::replay_with_secret(path, mode, None)
    }

    /// Replay a trace that may have been recorded with redaction: live requests are redacted the
    /// same way before matching (pseudonymized traces need the same secret).
    pub fn replay_with_secret(
        path: impl AsRef<Path>,
        mode: Mode,
        secret: Option<&[u8]>,
    ) -> Result<Self> {
        let r = TraceReader::open(path)?;
        let redactor = crate::redact::Redactor::from_meta(r.meta(), secret)?;
        Ok(Self {
            inner: Inner::Replay(Replayer::from_reader(&r, None, mode)?),
            clock: Clock::Logical(0),
            next_corr: 0,
            redactor,
        })
    }

    pub fn is_replay(&self) -> bool {
        matches!(self.inner, Inner::Replay(_))
    }

    /// Replay mode: the recorded `(response, is_error)` or a divergence error.
    /// Record mode: `Ok(None)`; the caller performs the real call and then calls [`Cassette::record_call`].
    pub fn lookup(
        &mut self,
        channel: &str,
        name: &str,
        request: &[u8],
    ) -> Result<Option<(Vec<u8>, bool)>> {
        match &mut self.inner {
            Inner::Record(_) => Ok(None),
            Inner::Replay(r) => {
                let index = r.stats.hits + r.stats.divergences;
                let redacted;
                let request = match &self.redactor {
                    Some(red) => {
                        redacted = red.apply(request);
                        &redacted[..]
                    }
                    None => request,
                };
                match r.take(channel, name, request) {
                    Ok(ex) => match &ex.response {
                        Some(resp) => Ok(Some((resp.clone(), ex.is_error))),
                        None => Err(Error::Divergence {
                            index,
                            detail: format!("recorded call at step {} has no response", ex.step),
                        }),
                    },
                    Err(detail) => Err(Error::Divergence { index, detail }),
                }
            }
        }
    }

    pub fn record_call(
        &mut self,
        channel: &str,
        name: &str,
        request: &[u8],
        response: &[u8],
        is_error: bool,
    ) -> Result<u64> {
        let Inner::Record(w) = &mut self.inner else {
            return Err(Error::Invalid("cassette is in replay mode".into()));
        };
        let corr = self.next_corr;
        self.next_corr += 1;
        let handle = serde_json::from_slice::<Value>(request)
            .ok()
            .and_then(|v| {
                v.get("params")
                    .and_then(|p| p.get("arguments"))
                    .and_then(mcp::find_handle)
            })
            .unwrap_or_default();
        let base = EventIn {
            ts_ns: 0,
            kind: Kind::Request,
            dir: Dir::ClientToServer,
            channel,
            name,
            corr,
            handle: &handle,
            payload: request,
        };
        w.append(EventIn {
            ts_ns: self.clock.tick(),
            ..base
        })?;
        let kind = if is_error {
            Kind::Error
        } else {
            Kind::Response
        };
        w.append(EventIn {
            ts_ns: self.clock.tick(),
            kind,
            dir: Dir::ServerToClient,
            payload: response,
            ..base
        })?;
        Ok(corr)
    }

    pub fn mark(&mut self, name: &str, payload: &[u8]) -> Result<()> {
        if let Inner::Record(w) = &mut self.inner {
            let ts = self.clock.tick();
            w.append(EventIn {
                ts_ns: ts,
                kind: Kind::Mark,
                dir: Dir::Internal,
                channel: "mark",
                name,
                corr: 0,
                handle: "",
                payload,
            })?;
        }
        Ok(())
    }

    pub fn stats(&self) -> Option<&ReplayStats> {
        match &self.inner {
            Inner::Replay(r) => Some(&r.stats),
            Inner::Record(_) => None,
        }
    }

    pub fn finish(&mut self) -> Result<Option<WriteSummary>> {
        match &mut self.inner {
            Inner::Record(w) => Ok(Some(w.finish()?)),
            Inner::Replay(_) => Ok(None),
        }
    }
}

/// Hash of what an event *means*: kind, direction, channel, name, handle and the normalized
/// payload. Ignores step, timestamp and correlation id.
pub fn semantic_hash(
    kind: Kind,
    dir: Dir,
    channel: &str,
    name: &str,
    handle: &str,
    payload: &[u8],
) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(&[kind as u8, dir as u8]);
    for s in [channel, name, handle] {
        h.update(&(s.len() as u64).to_le_bytes());
        h.update(s.as_bytes());
    }
    h.update(&mcp::match_key("", "", payload));
    *h.finalize().as_bytes()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParityReport {
    pub a_events: u64,
    pub b_events: u64,
    pub compared: u64,
    pub matching: u64,
    pub first_divergence: Option<u64>,
    pub identical: bool,
}

fn semantic_hashes(r: &TraceReader) -> Result<Vec<Hash>> {
    let mut v = Vec::with_capacity(r.len() as usize);
    r.visit(0..r.len(), &mut |e| {
        v.push(semantic_hash(
            e.kind, e.dir, e.channel, e.name, e.handle, &e.payload,
        ));
        Ok(())
    })?;
    Ok(v)
}

fn compare(a: &[Hash], b: &[Hash]) -> ParityReport {
    let compared = a.len().min(b.len());
    let mut matching = 0u64;
    let mut first = None;
    for i in 0..compared {
        if a[i] == b[i] {
            matching += 1;
        } else if first.is_none() {
            first = Some(i as u64);
        }
    }
    if first.is_none() && a.len() != b.len() {
        first = Some(compared as u64);
    }
    ParityReport {
        a_events: a.len() as u64,
        b_events: b.len() as u64,
        compared: compared as u64,
        matching,
        first_divergence: first,
        identical: first.is_none(),
    }
}

pub fn parity(a: &TraceReader, b: &TraceReader) -> Result<ParityReport> {
    Ok(compare(&semantic_hashes(a)?, &semantic_hashes(b)?))
}

pub fn parity_events(a: &[Event], b: &[Event]) -> ParityReport {
    let h = |v: &[Event]| -> Vec<Hash> {
        v.iter()
            .map(|e| semantic_hash(e.kind, e.dir, &e.channel, &e.name, &e.handle, &e.payload))
            .collect()
    };
    compare(&h(a), &h(b))
}
