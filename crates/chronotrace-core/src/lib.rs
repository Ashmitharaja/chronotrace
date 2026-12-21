//! # chronotrace-core
//!
//! Deterministic record / replay / time-travel for AI agents and multi-step inference.
//!
//! * [`writer::TraceWriter`] / [`reader::TraceReader`]: the bit-exact `.ctrace` format
//!   (content-defined chunking, BLAKE3 dedup, zstd, varint event blocks, Merkle root).
//! * [`recorder::Recorder`]: background-thread hot path with a bounded MPSC queue and buffer pool.
//! * [`replay`]: strict / lenient replay of recorded exchanges and a generic [`replay::Cassette`].
//! * [`approx`]: Count-Min / HyperLogLog / Bloom sketches. These are **approximate** and live in
//!   separate `.ctsk` files that can never be opened as replayable traces.
//!
//! The wire format is specified in `docs/DESIGN.md`.
#![forbid(unsafe_op_in_unsafe_fn)]
#![warn(missing_debug_implementations)]

pub mod approx;
pub mod cdc;
pub mod codec;
pub mod event;
pub mod fault;
pub mod hash;
pub mod jsonl;
pub mod mcp;
pub mod otel;
pub mod reader;
pub mod recorder;
pub mod redact;
pub mod replay;
pub mod synth;
pub mod varint;
pub mod wire;
pub mod writer;

pub use event::{Dir, Event, EventIn, Kind};
pub use hash::Hash;
pub use reader::TraceReader;
pub use writer::{TraceWriter, WriterOptions};

/// Library version (also written into every trace's META frame).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Errors returned by ChronoTrace.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt trace: {0}")]
    Corrupt(String),
    #[error("not a ChronoTrace trace: {0}")]
    Format(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("replay divergence at request #{index}: {detail}")]
    Divergence { index: u64, detail: String },
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn corrupt<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Corrupt(msg.into()))
}
