//! Low-overhead recording hot path: producers copy into a pooled buffer and enqueue on a bounded
//! crossbeam channel; a background thread owns the `TraceWriter` (chunking, hashing, zstd, I/O).
use crate::event::{Dir, EventIn, Kind};
use crate::writer::{TraceWriter, WriteSummary};
use crate::{Error, Result};
use crossbeam_channel::{bounded, Receiver, Sender, TrySendError};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backpressure {
    /// Lossless (default): `record` blocks when the queue is full.
    Block,
    /// Never block: drop the event, count it, and mark the trace INCOMPLETE.
    DropNewest,
}

#[derive(Debug)]
enum Msg {
    Event(Ev),
    Shutdown,
}

#[derive(Debug)]
struct Ev {
    ts: i64,
    kind: Kind,
    dir: Dir,
    corr: u64,
    lens: [u32; 3],
    buf: Vec<u8>,
}

#[derive(Debug)]
pub struct Recorder {
    tx: Sender<Msg>,
    pool_rx: Receiver<Vec<u8>>,
    join: Mutex<Option<JoinHandle<Result<WriteSummary>>>>,
    dropped: Arc<AtomicU64>,
    policy: Backpressure,
    t0: Instant,
    wall0: i64,
}

impl Recorder {
    pub fn spawn(mut writer: TraceWriter, capacity: usize, policy: Backpressure) -> Self {
        let (tx, rx) = bounded::<Msg>(capacity.max(1));
        let (pool_tx, pool_rx) = bounded::<Vec<u8>>(capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped2 = dropped.clone();
        let join = std::thread::Builder::new()
            .name("chronotrace-writer".into())
            .spawn(move || -> Result<WriteSummary> {
                for m in rx {
                    let Msg::Event(m) = m else { break };
                    let (a, b, c) = (m.lens[0] as usize, m.lens[1] as usize, m.lens[2] as usize);
                    let s =
                        |r: std::ops::Range<usize>| std::str::from_utf8(&m.buf[r]).unwrap_or("");
                    writer.append(EventIn {
                        ts_ns: m.ts,
                        kind: m.kind,
                        dir: m.dir,
                        channel: s(0..a),
                        name: s(a..a + b),
                        corr: m.corr,
                        handle: s(a + b..a + b + c),
                        payload: &m.buf[a + b + c..],
                    })?;
                    let _ = pool_tx.try_send(m.buf);
                }
                if dropped2.load(Ordering::Relaxed) > 0 {
                    writer.mark_incomplete();
                }
                writer.finish()
            })
            .expect("spawn writer thread");
        let wall0 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        Self {
            tx,
            pool_rx,
            join: Mutex::new(Some(join)),
            dropped,
            policy,
            t0: Instant::now(),
            wall0,
        }
    }

    /// Monotonic timestamp anchored to wall-clock time at spawn.
    #[inline]
    pub fn now_ns(&self) -> i64 {
        self.wall0 + self.t0.elapsed().as_nanos() as i64
    }

    /// Enqueue one event. Returns `false` if it was dropped (only under `DropNewest`).
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        kind: Kind,
        dir: Dir,
        channel: &str,
        name: &str,
        corr: u64,
        handle: &str,
        payload: &[u8],
    ) -> bool {
        let ts = self.now_ns();
        let mut buf = self.pool_rx.try_recv().unwrap_or_default();
        buf.clear();
        buf.reserve(channel.len() + name.len() + handle.len() + payload.len());
        buf.extend_from_slice(channel.as_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(handle.as_bytes());
        buf.extend_from_slice(payload);
        let msg = Msg::Event(Ev {
            ts,
            kind,
            dir,
            corr,
            lens: [channel.len() as u32, name.len() as u32, handle.len() as u32],
            buf,
        });
        let tx = &self.tx;
        match self.policy {
            Backpressure::Block => tx.send(msg).is_ok(),
            Backpressure::DropNewest => match tx.try_send(msg) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    false
                }
            },
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Stop the writer after everything already queued, and return its summary and the drop
    /// count. Safe to call while other threads still hold the recorder: events they record
    /// afterwards are discarded. Calling it twice is an error.
    pub fn finish(&self) -> Result<(WriteSummary, u64)> {
        let j = self
            .join
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| Error::Invalid("recorder already finished".into()))?;
        let _ = self.tx.send(Msg::Shutdown);
        let summary = j
            .join()
            .map_err(|_| Error::Invalid("writer thread panicked".into()))??;
        Ok((summary, self.dropped()))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some(j) = self.join.get_mut().ok().and_then(|j| j.take()) {
            let _ = self.tx.send(Msg::Shutdown);
            let _ = j.join();
        }
    }
}
