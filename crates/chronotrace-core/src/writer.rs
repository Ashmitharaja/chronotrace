//! `TraceWriter`: chunking, dedup, block encoding, Merkle accumulation and copy-on-write forks.
use crate::cdc;
use crate::codec::{Compressor, DictChoice};
use crate::event::{leaf_hash, EventIn};
use crate::hash::{self, Hash, MerkleAcc};
use crate::reader::TraceReader;
use crate::redact::Redactor;
use crate::varint::{put_bytes, put_i64, put_u64};
use crate::wire::{self, flags, ft, BlockIdx, ChunkFrameIdx, Footer, Header, ParentRef};
use crate::{Error, Result};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct WriterOptions {
    /// zstd level (1..=22). 3 is the default speed/size trade-off.
    pub level: i32,
    pub dict: DictChoice,
    /// Flush an event block after this many events...
    pub block_events: usize,
    /// ...or once this many bytes are pending.
    pub block_bytes: usize,
    /// Content-defined chunking (dedup inside payloads). Off = one chunk per payload.
    pub chunking: bool,
    pub redactor: Option<Redactor>,
    pub meta: Vec<(String, String)>,
    pub trace_id: Option<[u8; 16]>,
    pub created_ns: Option<u64>,
    /// fsync the file in `finish()`.
    pub sync_on_finish: bool,
}

impl Default for WriterOptions {
    fn default() -> Self {
        Self {
            level: 3,
            dict: DictChoice::Builtin,
            block_events: 512,
            block_bytes: 1024 * 1024,
            chunking: true,
            redactor: None,
            meta: Vec::new(),
            trace_id: None,
            created_ns: None,
            sync_on_finish: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WriteSummary {
    pub events: u64,
    pub own_events: u64,
    pub bytes: u64,
    pub root: Hash,
    pub unique_chunks: u64,
    pub dedup_hits: u64,
    pub raw_payload_bytes: u64,
    pub stored_chunk_bytes: u64,
}

#[derive(Default, Debug)]
struct Interner {
    map: HashMap<Box<str>, u32>,
    list: Vec<Box<str>>,
}

impl Interner {
    fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.map.get(s) {
            return i;
        }
        let i = self.list.len() as u32;
        self.list.push(s.into());
        self.map.insert(s.into(), i);
        i
    }
    fn encode(&self, out: &mut Vec<u8>) {
        put_u64(out, self.list.len() as u64);
        for s in &self.list {
            put_bytes(out, s.as_bytes());
        }
    }
    fn clear(&mut self) {
        self.map.clear();
        self.list.clear();
    }
}

/// Writes a `.ctrace` file. Call [`TraceWriter::finish`]; dropping without it finishes best-effort.
#[derive(Debug)]
pub struct TraceWriter {
    out: BufWriter<File>,
    path: PathBuf,
    pos: u64,
    comp: Compressor,
    opts: WriterOptions,
    header: Header,
    next_step: u64,
    prefix_len: u64,
    acc: MerkleAcc,
    chunk_map: HashMap<Hash, u64>,
    next_chunk: u64,
    parent_chunks: u64,
    pend_data: Vec<u8>,
    pend_lens: Vec<u32>,
    pend_first: u64,
    rows: Vec<u8>,
    strings: Interner,
    blk_count: u64,
    blk_first: u64,
    prev_ts: i64,
    prev_corr: u64,
    prev_chunk: u64,
    footer: Footer,
    summary: WriteSummary,
    finished: bool,
    scratch_ids: Vec<u64>,
    incomplete: bool,
}

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn fresh_trace_id(path: &Path) -> [u8; 16] {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0);
    let mut h = blake3::Hasher::new();
    h.update(&now_ns().to_le_bytes());
    h.update(&std::process::id().to_le_bytes());
    h.update(&CTR.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    h.update(path.to_string_lossy().as_bytes());
    h.finalize().as_bytes()[..16].try_into().unwrap()
}

struct ForkSeed {
    parent: ParentRef,
    acc: MerkleAcc,
    chunk_map: HashMap<Hash, u64>,
}

impl TraceWriter {
    pub fn create(path: impl AsRef<Path>, opts: WriterOptions) -> Result<Self> {
        Self::create_inner(path.as_ref(), opts, None, 0)
    }

    fn create_inner(
        path: &Path,
        opts: WriterOptions,
        fork: Option<ForkSeed>,
        extra_flags: u16,
    ) -> Result<Self> {
        let file = File::create(path)?;
        let mut out = BufWriter::with_capacity(256 * 1024, file);
        let mut fl = extra_flags;
        if opts.redactor.is_some() {
            fl |= flags::REDACTED;
        }
        if fork.is_some() {
            fl |= flags::FORK;
        }
        let header = Header {
            flags: fl,
            created_ns: opts.created_ns.unwrap_or_else(now_ns),
            trace_id: opts.trace_id.unwrap_or_else(|| fresh_trace_id(path)),
        };
        out.write_all(&header.encode())?;
        let mut pos = wire::HEADER_LEN as u64;
        let mut dict_body = vec![opts.dict.kind()];
        if let DictChoice::Custom(d) = &opts.dict {
            dict_body.extend_from_slice(d);
        }
        pos += wire::write_frame(&mut out, ft::DICT, &dict_body)?;
        let (prefix_len, parent_chunks, acc, chunk_map) = match fork {
            Some(seed) => {
                pos += wire::write_frame(&mut out, ft::PARENT, &seed.parent.encode())?;
                (
                    seed.parent.prefix_len,
                    seed.parent.parent_chunks,
                    seed.acc,
                    seed.chunk_map,
                )
            }
            None => (0, 0, MerkleAcc::new(), HashMap::new()),
        };
        let mut meta = vec![(
            "chronotrace.version".to_string(),
            crate::VERSION.to_string(),
        )];
        if let Some(r) = &opts.redactor {
            meta.extend(r.meta());
        }
        meta.extend(opts.meta.iter().cloned());
        pos += wire::write_frame(&mut out, ft::META, &wire::encode_meta(&meta))?;
        let comp = Compressor::new(opts.level, opts.dict.bytes())?;
        Ok(Self {
            out,
            path: path.to_path_buf(),
            pos,
            comp,
            opts,
            header,
            next_step: prefix_len,
            prefix_len,
            acc,
            chunk_map,
            next_chunk: parent_chunks,
            parent_chunks,
            pend_data: Vec::new(),
            pend_lens: Vec::new(),
            pend_first: 0,
            rows: Vec::with_capacity(16 * 1024),
            strings: Interner::default(),
            blk_count: 0,
            blk_first: prefix_len,
            prev_ts: 0,
            prev_corr: 0,
            prev_chunk: 0,
            footer: Footer::default(),
            summary: WriteSummary::default(),
            finished: false,
            scratch_ids: Vec::with_capacity(16),
            incomplete: false,
        })
    }

    /// Fork `parent` at step `at`: the child shares the parent's first `at` events (copy-on-write)
    /// and stores only what is appended afterwards.
    pub fn fork(
        parent_path: impl AsRef<Path>,
        at: u64,
        child_path: impl AsRef<Path>,
        opts: WriterOptions,
    ) -> Result<Self> {
        let parent_path = parent_path.as_ref();
        let child_path = child_path.as_ref();
        let parent = TraceReader::open(parent_path)?;
        if at > parent.len() {
            return Err(Error::Invalid(format!(
                "fork point {at} is past the end of the parent ({} events)",
                parent.len()
            )));
        }
        let parent_root = parent.stored_root().ok_or_else(|| {
            Error::Invalid(
                "parent has no valid trailer (crash-recovered file); run `ctrace repair` first"
                    .into(),
            )
        })?;
        let mut acc = MerkleAcc::new();
        let mut chunk_map = HashMap::new();
        let mut seen: HashSet<u64> = HashSet::new();
        parent.visit(0..at, &mut |ev| {
            acc.push(crate::event::leaf_hash_with_digest(
                ev.step,
                &ev.as_in(),
                &hash::hash(&ev.payload),
            ));
            for &id in ev.chunk_ids {
                if seen.insert(id) {
                    let (fr, a, b) = parent.chunk(id)?;
                    chunk_map.insert(hash::hash(&fr.data[a..b]), id);
                }
            }
            Ok(())
        })?;
        let parent_ref = ParentRef {
            parent_root,
            prefix_root: acc.root(),
            prefix_len: at,
            parent_chunks: parent.total_chunks(),
            parent_trace_id: parent.header.trace_id,
            parent_path: relative_parent_path(parent_path, child_path),
        };
        let extra = parent.header.flags & flags::REDACTED;
        drop(parent);
        Self::create_inner(
            child_path,
            opts,
            Some(ForkSeed {
                parent: parent_ref,
                acc,
                chunk_map,
            }),
            extra,
        )
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn trace_id(&self) -> [u8; 16] {
        self.header.trace_id
    }

    /// Next step number that `append` will assign.
    pub fn next_step(&self) -> u64 {
        self.next_step
    }

    /// Current Merkle root over everything appended so far (including a fork prefix).
    pub fn root(&self) -> Hash {
        self.acc.root()
    }

    pub fn append(&mut self, ev: EventIn<'_>) -> Result<u64> {
        if self.finished {
            return Err(Error::Invalid("writer already finished".into()));
        }
        let redacted;
        let payload: &[u8] = match &self.opts.redactor {
            Some(r) => {
                redacted = r.apply(ev.payload);
                &redacted
            }
            None => ev.payload,
        };
        let ev = EventIn { payload, ..ev };
        let step = self.next_step;
        self.acc.push(leaf_hash(step, &ev));
        if self.blk_count == 0 {
            self.blk_first = step;
        }
        put_i64(&mut self.rows, ev.ts_ns.wrapping_sub(self.prev_ts));
        self.prev_ts = ev.ts_ns;
        self.rows.push(((ev.kind as u8) << 2) | ev.dir as u8);
        let c = self.strings.id(ev.channel);
        let n = self.strings.id(ev.name);
        let h = self.strings.id(ev.handle);
        put_u64(&mut self.rows, c as u64);
        put_u64(&mut self.rows, n as u64);
        put_u64(&mut self.rows, h as u64);
        put_i64(&mut self.rows, ev.corr.wrapping_sub(self.prev_corr) as i64);
        self.prev_corr = ev.corr;

        let mut ids = std::mem::take(&mut self.scratch_ids);
        ids.clear();
        if self.opts.chunking {
            for (s, e) in cdc::chunks(payload) {
                ids.push(self.chunk_id(&payload[s..e]));
            }
        } else if !payload.is_empty() {
            ids.push(self.chunk_id(payload));
        }
        put_u64(&mut self.rows, ids.len() as u64);
        for &id in &ids {
            put_i64(&mut self.rows, id.wrapping_sub(self.prev_chunk) as i64);
            self.prev_chunk = id;
        }
        self.scratch_ids = ids;
        self.summary.raw_payload_bytes += payload.len() as u64;
        self.blk_count += 1;
        self.next_step += 1;
        if self.blk_count as usize >= self.opts.block_events
            || self.rows.len() + self.pend_data.len() >= self.opts.block_bytes
        {
            self.flush_block()?;
        }
        Ok(step)
    }

    fn chunk_id(&mut self, data: &[u8]) -> u64 {
        let h = hash::hash(data);
        if let Some(&id) = self.chunk_map.get(&h) {
            self.summary.dedup_hits += 1;
            return id;
        }
        let id = self.next_chunk;
        self.next_chunk += 1;
        if self.pend_lens.is_empty() {
            self.pend_first = id;
        }
        self.pend_data.extend_from_slice(data);
        self.pend_lens.push(data.len() as u32);
        self.chunk_map.insert(h, id);
        id
    }

    /// Flush pending chunks and the current event block to the OS (not fsync).
    pub fn flush(&mut self) -> Result<()> {
        self.flush_block()?;
        self.out.flush()?;
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if !self.pend_lens.is_empty() {
            let mut body =
                Vec::with_capacity(self.pend_data.len() / 3 + 16 + 3 * self.pend_lens.len());
            put_u64(&mut body, self.pend_first);
            put_u64(&mut body, self.pend_lens.len() as u64);
            for &l in &self.pend_lens {
                put_u64(&mut body, l as u64);
            }
            body.extend_from_slice(&self.comp.compress(&self.pend_data)?);
            let offset = self.pos;
            self.pos += wire::write_frame(&mut self.out, ft::CHUNKS, &body)?;
            self.footer.chunk_frames.push(ChunkFrameIdx {
                offset,
                first_chunk: self.pend_first,
                count: self.pend_lens.len() as u64,
            });
            self.summary.stored_chunk_bytes += self.pend_data.len() as u64;
            self.pend_data.clear();
            self.pend_lens.clear();
        }
        if self.blk_count > 0 {
            let mut inner = Vec::with_capacity(self.rows.len() + 256);
            self.strings.encode(&mut inner);
            inner.extend_from_slice(&self.rows);
            let mut body = Vec::with_capacity(inner.len() / 3 + 32);
            put_u64(&mut body, self.blk_first);
            put_u64(&mut body, self.blk_count);
            put_u64(&mut body, inner.len() as u64);
            body.extend_from_slice(&self.comp.compress(&inner)?);
            let offset = self.pos;
            self.pos += wire::write_frame(&mut self.out, ft::EVENTS, &body)?;
            self.footer.blocks.push(BlockIdx {
                offset,
                first_step: self.blk_first,
                count: self.blk_count,
            });
            self.rows.clear();
            self.strings.clear();
            self.blk_count = 0;
            self.prev_ts = 0;
            self.prev_corr = 0;
            self.prev_chunk = 0;
        }
        Ok(())
    }

    /// Write the footer and trailer. Idempotent.
    pub fn finish(&mut self) -> Result<WriteSummary> {
        if self.finished {
            return Ok(self.summary.clone());
        }
        self.flush_block()?;
        self.footer.event_count = self.next_step;
        self.footer.prefix_len = self.prefix_len;
        self.footer.parent_chunks = self.parent_chunks;
        self.footer.own_chunks = self.next_chunk - self.parent_chunks;
        let footer_off = self.pos;
        self.pos += wire::write_frame(&mut self.out, ft::FOOTER, &self.footer.encode())?;
        let root = self.acc.root();
        self.out
            .write_all(&wire::encode_trailer(footer_off, &root))?;
        self.pos += wire::TRAILER_LEN as u64;
        self.out.flush()?;
        if self.incomplete {
            use std::io::{Seek, SeekFrom};
            let f = self.out.get_mut();
            f.seek(SeekFrom::Start(6))?;
            f.write_all(&(self.header.flags | flags::INCOMPLETE).to_le_bytes())?;
            f.seek(SeekFrom::End(0))?;
        }
        if self.opts.sync_on_finish {
            self.out.get_ref().sync_all()?;
        }
        self.finished = true;
        self.summary.events = self.next_step;
        self.summary.own_events = self.next_step - self.prefix_len;
        self.summary.bytes = self.pos;
        self.summary.root = root;
        self.summary.unique_chunks = self.next_chunk - self.parent_chunks;
        Ok(self.summary.clone())
    }

    /// Mark the trace INCOMPLETE (events were dropped upstream). Patched into the header on finish.
    pub fn mark_incomplete(&mut self) {
        self.incomplete = true;
    }

    /// Stop without writing a footer (simulates a crash; used by fault-injection tests).
    pub fn abandon(mut self) -> Result<()> {
        self.flush_block()?;
        self.out.flush()?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for TraceWriter {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.finish();
        }
    }
}

fn relative_parent_path(parent: &Path, child: &Path) -> String {
    let pc = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    let child_dir = child
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let cd = std::fs::canonicalize(child_dir).unwrap_or_else(|_| child_dir.to_path_buf());
    if pc.parent() == Some(cd.as_path()) {
        if let Some(name) = pc.file_name() {
            return name.to_string_lossy().into_owned();
        }
    }
    pc.to_string_lossy().into_owned()
}
