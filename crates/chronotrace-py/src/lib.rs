//! Python bindings (module `chronotrace._native`). Kept thin on purpose: all logic is in
//! `chronotrace-core`.
use chronotrace_core as core;
use chronotrace_core::codec::DictChoice;
use chronotrace_core::redact::Redactor;
use chronotrace_core::replay::{self, Clock, Mode, ReplayOutcome};
use pyo3::exceptions::{PyException, PyIndexError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

pyo3::create_exception!(_native, ChronoTraceError, PyException);
pyo3::create_exception!(_native, DivergenceError, ChronoTraceError);

fn to_py(e: core::Error) -> PyErr {
    match e {
        core::Error::Divergence { .. } => DivergenceError::new_err(e.to_string()),
        other => ChronoTraceError::new_err(other.to_string()),
    }
}

fn now_ns() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn event_dict<'py>(py: Python<'py>, e: &core::Event) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("step", e.step)?;
    d.set_item("ts_ns", e.ts_ns)?;
    d.set_item("kind", e.kind.as_str())?;
    d.set_item("dir", e.dir.as_str())?;
    d.set_item("channel", &e.channel)?;
    d.set_item("name", &e.name)?;
    d.set_item("corr", e.corr)?;
    d.set_item("handle", &e.handle)?;
    d.set_item("payload", PyBytes::new(py, &e.payload))?;
    Ok(d)
}

#[allow(clippy::too_many_arguments)]
fn options(
    level: i32,
    dict: &str,
    chunking: bool,
    redact: bool,
    mask: bool,
    secret: Option<&[u8]>,
    redact_keys: Vec<String>,
    schema_lock_mcp: bool,
) -> PyResult<core::WriterOptions> {
    let dict = match dict {
        "builtin" => DictChoice::Builtin,
        "none" => DictChoice::None,
        path => DictChoice::Custom(std::sync::Arc::new(
            std::fs::read(path).map_err(|e| PyValueError::new_err(format!("dict {path}: {e}")))?,
        )),
    };
    let mut redactor = None;
    if redact || mask || schema_lock_mcp || !redact_keys.is_empty() {
        let mut r = if mask {
            Redactor::mask()
        } else {
            Redactor::pseudonymize(secret.ok_or_else(|| {
                PyValueError::new_err("redaction needs secret=... (or mask=True)")
            })?)
        };
        r = r.add_keys(redact_keys);
        if schema_lock_mcp {
            r = r.schema_locked_mcp();
        }
        redactor = Some(r);
    }
    Ok(core::WriterOptions {
        level,
        dict,
        chunking,
        redactor,
        ..Default::default()
    })
}

fn kind_dir(kind: &str, dir: &str) -> PyResult<(core::Kind, core::Dir)> {
    Ok((
        core::Kind::parse(kind)
            .ok_or_else(|| PyValueError::new_err(format!("bad kind {kind:?}")))?,
        core::Dir::parse(dir)
            .ok_or_else(|| PyValueError::new_err(format!("bad dir {dir:?} (c2s|s2c|internal)")))?,
    ))
}

#[pyclass(unsendable, module = "chronotrace._native")]
pub struct TraceWriter {
    inner: Option<core::TraceWriter>,
}

#[pymethods]
impl TraceWriter {
    #[new]
    #[pyo3(signature = (path, level=3, dict="builtin", chunking=true, redact=false, mask=false, secret=None, redact_keys=vec![], schema_lock_mcp=false))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        level: i32,
        dict: &str,
        chunking: bool,
        redact: bool,
        mask: bool,
        secret: Option<&[u8]>,
        redact_keys: Vec<String>,
        schema_lock_mcp: bool,
    ) -> PyResult<Self> {
        let o = options(
            level,
            dict,
            chunking,
            redact,
            mask,
            secret,
            redact_keys,
            schema_lock_mcp,
        )?;
        Ok(Self {
            inner: Some(core::TraceWriter::create(path, o).map_err(to_py)?),
        })
    }

    /// Fork `parent` at step `at` into `child` (copy-on-write).
    #[staticmethod]
    #[pyo3(signature = (parent, at, child, level=3))]
    fn fork(parent: &str, at: u64, child: &str, level: i32) -> PyResult<Self> {
        let o = core::WriterOptions {
            level,
            ..Default::default()
        };
        Ok(Self {
            inner: Some(core::TraceWriter::fork(parent, at, child, o).map_err(to_py)?),
        })
    }

    #[pyo3(signature = (kind, channel, name, payload, dir="c2s", corr=0, handle="", ts_ns=None))]
    #[allow(clippy::too_many_arguments)]
    fn append(
        &mut self,
        kind: &str,
        channel: &str,
        name: &str,
        payload: &[u8],
        dir: &str,
        corr: u64,
        handle: &str,
        ts_ns: Option<i64>,
    ) -> PyResult<u64> {
        let (kind, dir) = kind_dir(kind, dir)?;
        let w = self
            .inner
            .as_mut()
            .ok_or_else(|| ChronoTraceError::new_err("writer is finished"))?;
        w.append(core::EventIn {
            ts_ns: ts_ns.unwrap_or_else(now_ns),
            kind,
            dir,
            channel,
            name,
            corr,
            handle,
            payload,
        })
        .map_err(to_py)
    }

    #[getter]
    fn root(&self) -> Option<String> {
        self.inner.as_ref().map(|w| core::hash::hex(&w.root()))
    }

    /// Write footer and trailer. Returns a summary dict. Idempotent.
    fn finish<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let mut w = self
            .inner
            .take()
            .ok_or_else(|| ChronoTraceError::new_err("writer is finished"))?;
        let s = w.finish().map_err(to_py)?;
        let d = PyDict::new(py);
        d.set_item("events", s.events)?;
        d.set_item("bytes", s.bytes)?;
        d.set_item("root", core::hash::hex(&s.root))?;
        d.set_item("unique_chunks", s.unique_chunks)?;
        d.set_item("dedup_hits", s.dedup_hits)?;
        d.set_item("raw_payload_bytes", s.raw_payload_bytes)?;
        Ok(d)
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(&mut self, _a: Py<PyAny>, _b: Py<PyAny>, _c: Py<PyAny>) -> PyResult<bool> {
        if let Some(mut w) = self.inner.take() {
            w.finish().map_err(to_py)?;
        }
        Ok(false)
    }
}

#[pyclass(unsendable, module = "chronotrace._native")]
pub struct TraceReader {
    inner: core::TraceReader,
}

#[pymethods]
impl TraceReader {
    #[new]
    fn new(path: &str) -> PyResult<Self> {
        Ok(Self {
            inner: core::TraceReader::open(path).map_err(to_py)?,
        })
    }

    fn __len__(&self) -> usize {
        self.inner.len() as usize
    }

    /// Time travel: the event at `step`.
    fn get<'py>(&self, py: Python<'py>, step: u64) -> PyResult<Bound<'py, PyDict>> {
        if step >= self.inner.len() {
            return Err(PyIndexError::new_err(format!("step {step} out of range")));
        }
        event_dict(py, &self.inner.get(step).map_err(to_py)?)
    }

    #[pyo3(signature = (start=0, end=None))]
    fn events<'py>(
        &self,
        py: Python<'py>,
        start: u64,
        end: Option<u64>,
    ) -> PyResult<Vec<Bound<'py, PyDict>>> {
        let evs = self
            .inner
            .events(start..end.unwrap_or(self.inner.len()))
            .map_err(to_py)?;
        evs.iter().map(|e| event_dict(py, e)).collect()
    }

    fn verify<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let v = self.inner.verify().map_err(to_py)?;
        let d = PyDict::new(py);
        d.set_item("ok", v.ok)?;
        d.set_item("events", v.events)?;
        d.set_item("root", core::hash::hex(&v.recomputed_root))?;
        d.set_item("recovered", v.recovered)?;
        d.set_item("fork_prefix_ok", v.fork_prefix_ok)?;
        d.set_item("errors", v.errors)?;
        Ok(d)
    }

    #[getter]
    fn root(&self) -> Option<String> {
        self.inner.stored_root().map(|h| core::hash::hex(&h))
    }

    #[getter]
    fn prefix_len(&self) -> u64 {
        self.inner.prefix_len()
    }

    #[getter]
    fn file_size(&self) -> u64 {
        self.inner.file_size()
    }

    #[getter]
    fn meta(&self) -> Vec<(String, String)> {
        self.inner.meta().to_vec()
    }

    /// OTLP/JSON export (string). Message content only with `with_content=True`.
    #[pyo3(signature = (with_content=false, service_name="chronotrace"))]
    fn export_otlp(&self, with_content: bool, service_name: &str) -> PyResult<String> {
        let v = core::otel::export(
            &self.inner,
            &core::otel::OtelOptions {
                with_content,
                service_name: service_name.into(),
            },
        )
        .map_err(to_py)?;
        Ok(v.to_string())
    }
}

/// Record-or-replay wrapper for arbitrary calls.
#[pyclass(unsendable, module = "chronotrace._native")]
pub struct Cassette {
    inner: replay::Cassette,
}

#[pymethods]
impl Cassette {
    #[staticmethod]
    #[pyo3(signature = (path, logical_clock=false, level=3, redact=false, mask=false, secret=None, redact_keys=vec![]))]
    #[allow(clippy::too_many_arguments)]
    fn record(
        path: &str,
        logical_clock: bool,
        level: i32,
        redact: bool,
        mask: bool,
        secret: Option<&[u8]>,
        redact_keys: Vec<String>,
    ) -> PyResult<Self> {
        let o = options(
            level,
            "builtin",
            true,
            redact,
            mask,
            secret,
            redact_keys,
            false,
        )?;
        let clock = if logical_clock {
            Clock::Logical(0)
        } else {
            Clock::System
        };
        Ok(Self {
            inner: replay::Cassette::record(path, o, clock).map_err(to_py)?,
        })
    }

    #[staticmethod]
    #[pyo3(signature = (path, strict=true, secret=None))]
    fn replay(path: &str, strict: bool, secret: Option<&[u8]>) -> PyResult<Self> {
        let mode = if strict { Mode::Strict } else { Mode::Lenient };
        Ok(Self {
            inner: replay::Cassette::replay_with_secret(path, mode, secret).map_err(to_py)?,
        })
    }

    #[getter]
    fn is_replay(&self) -> bool {
        self.inner.is_replay()
    }

    /// Replay: recorded response bytes (raises DivergenceError on mismatch). Record: None.
    fn lookup<'py>(
        &mut self,
        py: Python<'py>,
        channel: &str,
        name: &str,
        request: &[u8],
    ) -> PyResult<Option<(Bound<'py, PyBytes>, bool)>> {
        Ok(self
            .inner
            .lookup(channel, name, request)
            .map_err(to_py)?
            .map(|(r, e)| (PyBytes::new(py, &r), e)))
    }

    #[pyo3(signature = (channel, name, request, response, is_error=false))]
    fn record_call(
        &mut self,
        channel: &str,
        name: &str,
        request: &[u8],
        response: &[u8],
        is_error: bool,
    ) -> PyResult<u64> {
        self.inner
            .record_call(channel, name, request, response, is_error)
            .map_err(to_py)
    }

    fn mark(&mut self, name: &str, payload: &[u8]) -> PyResult<()> {
        self.inner.mark(name, payload).map_err(to_py)
    }

    fn finish(&mut self) -> PyResult<Option<String>> {
        Ok(self
            .inner
            .finish()
            .map_err(to_py)?
            .map(|s| core::hash::hex(&s.root)))
    }
}

/// Stdio-style MCP replayer: feed raw JSON-RPC lines, get the recorded replies.
#[pyclass(unsendable, module = "chronotrace._native")]
pub struct Replayer {
    inner: replay::Replayer,
    channel: String,
}

#[pymethods]
impl Replayer {
    #[new]
    #[pyo3(signature = (path, channel="mcp", strict=true))]
    fn new(path: &str, channel: &str, strict: bool) -> PyResult<Self> {
        let r = core::TraceReader::open(path).map_err(to_py)?;
        let mode = if strict { Mode::Strict } else { Mode::Lenient };
        Ok(Self {
            inner: replay::Replayer::from_reader(&r, Some(channel), mode).map_err(to_py)?,
            channel: channel.into(),
        })
    }

    /// Returns the list of messages to send back; raises DivergenceError on mismatch.
    fn respond<'py>(
        &mut self,
        py: Python<'py>,
        message: &[u8],
    ) -> PyResult<Vec<Bound<'py, PyBytes>>> {
        match self.inner.respond_mcp(&self.channel, message) {
            ReplayOutcome::Reply(m) => Ok(m.iter().map(|b| PyBytes::new(py, b)).collect()),
            ReplayOutcome::NoReply => Ok(vec![]),
            ReplayOutcome::Divergence { detail, .. } => Err(DivergenceError::new_err(detail)),
        }
    }
}

/// Semantic parity between two traces.
#[pyfunction]
fn parity<'py>(py: Python<'py>, a: &str, b: &str) -> PyResult<Bound<'py, PyDict>> {
    let ra = core::TraceReader::open(a).map_err(to_py)?;
    let rb = core::TraceReader::open(b).map_err(to_py)?;
    let p = replay::parity(&ra, &rb).map_err(to_py)?;
    let d = PyDict::new(py);
    d.set_item("identical", p.identical)?;
    d.set_item("a_events", p.a_events)?;
    d.set_item("b_events", p.b_events)?;
    d.set_item("matching", p.matching)?;
    d.set_item("first_divergence", p.first_divergence)?;
    Ok(d)
}

#[pymodule]
mod _native {
    #[pymodule_export]
    use super::{
        parity, Cassette, ChronoTraceError, DivergenceError, Replayer, TraceReader, TraceWriter,
    };

    #[pymodule_init]
    fn init(m: &pyo3::Bound<'_, pyo3::types::PyModule>) -> pyo3::PyResult<()> {
        use pyo3::types::PyModuleMethods;
        m.add("__version__", chronotrace_core::VERSION)?;
        m.add(
            "MCP_PROTOCOL_VERSION",
            chronotrace_core::mcp::PROTOCOL_VERSION,
        )?;
        Ok(())
    }
}
