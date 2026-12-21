//! Node.js bindings (napi-rs). Thin: all logic lives in `chronotrace-core`.
#![deny(clippy::all)]
use chronotrace_core as core;
use chronotrace_core::replay::{self, Clock, Mode};
use napi::bindgen_prelude::{BigInt, Buffer};
use napi::{Error, Result};
use napi_derive::napi;

fn e(err: core::Error) -> Error {
    let code = if matches!(err, core::Error::Divergence { .. }) {
        "CHRONOTRACE_DIVERGENCE"
    } else {
        "CHRONOTRACE_ERROR"
    };
    Error::from_reason(format!("{code}: {err}"))
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

#[napi(object)]
pub struct Event {
    pub step: i64,
    /// Nanoseconds; BigInt because Unix-epoch nanoseconds exceed 2^53.
    pub ts_ns: BigInt,
    pub kind: String,
    pub dir: String,
    pub channel: String,
    pub name: String,
    pub corr: i64,
    pub handle: String,
    pub payload: Buffer,
}

fn to_js(ev: core::Event) -> Event {
    Event {
        step: ev.step as i64,
        ts_ns: BigInt::from(ev.ts_ns),
        kind: ev.kind.as_str().into(),
        dir: ev.dir.as_str().into(),
        channel: ev.channel,
        name: ev.name,
        corr: ev.corr as i64,
        handle: ev.handle,
        payload: ev.payload.into(),
    }
}

#[napi(object)]
#[derive(Default)]
pub struct WriterOptions {
    pub level: Option<i32>,
    /// "builtin" (default), "none", or a path to a trained dictionary.
    pub dict: Option<String>,
    pub mask: Option<bool>,
    /// Pseudonymizing redaction key. Never stored in the trace.
    pub secret: Option<Buffer>,
    pub redact_keys: Option<Vec<String>>,
}

fn options(o: Option<WriterOptions>) -> Result<core::WriterOptions> {
    let o = o.unwrap_or_default();
    let mut w = core::WriterOptions {
        level: o.level.unwrap_or(3),
        ..Default::default()
    };
    match o.dict.as_deref() {
        None | Some("builtin") => {}
        Some("none") => w.dict = core::codec::DictChoice::None,
        Some(p) => {
            w.dict = core::codec::DictChoice::Custom(std::sync::Arc::new(
                std::fs::read(p).map_err(|x| Error::from_reason(x.to_string()))?,
            ))
        }
    }
    let keys = o.redact_keys.unwrap_or_default();
    if o.mask == Some(true) || o.secret.is_some() || !keys.is_empty() {
        let r = match (&o.secret, o.mask) {
            (_, Some(true)) => core::redact::Redactor::mask(),
            (Some(s), _) => core::redact::Redactor::pseudonymize(s),
            (None, _) => {
                return Err(Error::from_reason(
                    "redactKeys need either secret or mask: true",
                ))
            }
        };
        w.redactor = Some(r.add_keys(keys));
    }
    Ok(w)
}

#[napi(object)]
pub struct AppendOptions {
    /// "c2s" (default), "s2c" or "internal".
    pub dir: Option<String>,
    pub corr: Option<i64>,
    pub handle: Option<String>,
    pub ts_ns: Option<BigInt>,
}

#[napi(object)]
pub struct WriteSummary {
    pub events: i64,
    pub bytes: i64,
    pub root: String,
    pub unique_chunks: i64,
    pub dedup_hits: i64,
}

#[napi]
pub struct TraceWriter {
    inner: Option<core::TraceWriter>,
}

#[napi]
impl TraceWriter {
    #[napi(constructor)]
    pub fn new(path: String, opts: Option<WriterOptions>) -> Result<Self> {
        Ok(Self {
            inner: Some(core::TraceWriter::create(path, options(opts)?).map_err(e)?),
        })
    }

    /// Copy-on-write fork of `parent` at step `at`.
    #[napi(factory)]
    pub fn fork(parent: String, at: i64, child: String) -> Result<Self> {
        Ok(Self {
            inner: Some(
                core::TraceWriter::fork(parent, at.max(0) as u64, child, Default::default())
                    .map_err(e)?,
            ),
        })
    }

    #[napi]
    pub fn append(
        &mut self,
        kind: String,
        channel: String,
        name: String,
        payload: Buffer,
        opts: Option<AppendOptions>,
    ) -> Result<i64> {
        let k = core::Kind::parse(&kind)
            .ok_or_else(|| Error::from_reason(format!("bad kind {kind}")))?;
        let (dir, corr, handle, ts) = match opts {
            Some(o) => (
                o.dir.unwrap_or_else(|| "c2s".into()),
                o.corr.unwrap_or(0),
                o.handle.unwrap_or_default(),
                o.ts_ns.map(|b| b.get_i64().0).unwrap_or_else(now_ns),
            ),
            None => ("c2s".into(), 0, String::new(), now_ns()),
        };
        let d =
            core::Dir::parse(&dir).ok_or_else(|| Error::from_reason(format!("bad dir {dir}")))?;
        let w = self
            .inner
            .as_mut()
            .ok_or_else(|| Error::from_reason("writer is finished"))?;
        let step = w
            .append(core::EventIn {
                ts_ns: ts,
                kind: k,
                dir: d,
                channel: &channel,
                name: &name,
                corr: corr as u64,
                handle: &handle,
                payload: &payload,
            })
            .map_err(e)?;
        Ok(step as i64)
    }

    #[napi]
    pub fn finish(&mut self) -> Result<WriteSummary> {
        let mut w = self
            .inner
            .take()
            .ok_or_else(|| Error::from_reason("writer is finished"))?;
        let s = w.finish().map_err(e)?;
        Ok(WriteSummary {
            events: s.events as i64,
            bytes: s.bytes as i64,
            root: core::hash::hex(&s.root),
            unique_chunks: s.unique_chunks as i64,
            dedup_hits: s.dedup_hits as i64,
        })
    }
}

#[napi(object)]
pub struct VerifyReport {
    pub ok: bool,
    pub events: i64,
    pub root: String,
    pub recovered: bool,
    pub errors: Vec<String>,
}

#[napi]
pub struct TraceReader {
    inner: core::TraceReader,
}

#[napi]
impl TraceReader {
    #[napi(constructor)]
    pub fn new(path: String) -> Result<Self> {
        Ok(Self {
            inner: core::TraceReader::open(path).map_err(e)?,
        })
    }

    #[napi(getter)]
    pub fn length(&self) -> i64 {
        self.inner.len() as i64
    }

    #[napi(getter)]
    pub fn root(&self) -> Option<String> {
        self.inner.stored_root().map(|h| core::hash::hex(&h))
    }

    /// Time travel: the event at `step`.
    #[napi]
    pub fn get(&self, step: i64) -> Result<Event> {
        Ok(to_js(self.inner.get(step.max(0) as u64).map_err(e)?))
    }

    #[napi]
    pub fn events(&self, start: Option<i64>, end: Option<i64>) -> Result<Vec<Event>> {
        let s = start.unwrap_or(0).max(0) as u64;
        let t = end.map(|x| x.max(0) as u64).unwrap_or(self.inner.len());
        Ok(self
            .inner
            .events(s..t)
            .map_err(e)?
            .into_iter()
            .map(to_js)
            .collect())
    }

    #[napi]
    pub fn verify(&self) -> Result<VerifyReport> {
        let v = self.inner.verify().map_err(e)?;
        Ok(VerifyReport {
            ok: v.ok,
            events: v.events as i64,
            root: core::hash::hex(&v.recomputed_root),
            recovered: v.recovered,
            errors: v.errors,
        })
    }

    /// OTLP/JSON export as a string. Content is opt-in.
    #[napi]
    pub fn export_otlp(&self, with_content: Option<bool>) -> Result<String> {
        let o = core::otel::OtelOptions {
            with_content: with_content.unwrap_or(false),
            ..Default::default()
        };
        Ok(core::otel::export(&self.inner, &o).map_err(e)?.to_string())
    }
}

#[napi(object)]
pub struct Recorded {
    pub response: Buffer,
    pub is_error: bool,
}

/// Record-or-replay wrapper for arbitrary calls.
#[napi]
pub struct Cassette {
    inner: replay::Cassette,
}

#[napi]
impl Cassette {
    #[napi(factory)]
    pub fn record(path: String, logical_clock: Option<bool>) -> Result<Self> {
        let clock = if logical_clock == Some(true) {
            Clock::Logical(0)
        } else {
            Clock::System
        };
        Ok(Self {
            inner: replay::Cassette::record(path, Default::default(), clock).map_err(e)?,
        })
    }

    #[napi(factory)]
    pub fn replay(path: String, strict: Option<bool>, secret: Option<Buffer>) -> Result<Self> {
        let mode = if strict == Some(false) {
            Mode::Lenient
        } else {
            Mode::Strict
        };
        Ok(Self {
            inner: replay::Cassette::replay_with_secret(path, mode, secret.as_deref())
                .map_err(e)?,
        })
    }

    #[napi(getter)]
    pub fn is_replay(&self) -> bool {
        self.inner.is_replay()
    }

    /// Replay mode: the recorded response (throws `CHRONOTRACE_DIVERGENCE` on mismatch). Record mode: null.
    #[napi]
    pub fn lookup(
        &mut self,
        channel: String,
        name: String,
        request: Buffer,
    ) -> Result<Option<Recorded>> {
        Ok(self
            .inner
            .lookup(&channel, &name, &request)
            .map_err(e)?
            .map(|(r, is_error)| Recorded {
                response: r.into(),
                is_error,
            }))
    }

    #[napi]
    pub fn record_call(
        &mut self,
        channel: String,
        name: String,
        request: Buffer,
        response: Buffer,
        is_error: Option<bool>,
    ) -> Result<i64> {
        Ok(self
            .inner
            .record_call(
                &channel,
                &name,
                &request,
                &response,
                is_error.unwrap_or(false),
            )
            .map_err(e)? as i64)
    }

    #[napi]
    pub fn finish(&mut self) -> Result<Option<String>> {
        Ok(self
            .inner
            .finish()
            .map_err(e)?
            .map(|s| core::hash::hex(&s.root)))
    }
}

#[napi(object)]
pub struct Parity {
    pub identical: bool,
    pub a_events: i64,
    pub b_events: i64,
    pub matching: i64,
    pub first_divergence: Option<i64>,
}

/// Semantic parity of two traces (ignores ids, timestamps and volatile `_meta`).
#[napi]
pub fn parity(a: String, b: String) -> Result<Parity> {
    let p = replay::parity(
        &core::TraceReader::open(a).map_err(e)?,
        &core::TraceReader::open(b).map_err(e)?,
    )
    .map_err(e)?;
    Ok(Parity {
        identical: p.identical,
        a_events: p.a_events as i64,
        b_events: p.b_events as i64,
        matching: p.matching as i64,
        first_divergence: p.first_divergence.map(|x| x as i64),
    })
}

#[napi]
pub const MCP_PROTOCOL_VERSION: &str = core::mcp::PROTOCOL_VERSION;

#[napi]
pub fn version() -> String {
    core::VERSION.to_string()
}
