//! `TraceReader`: memory-mapped reads, footer index, crash recovery, verification, time travel.
use crate::codec::{Decompressor, BUILTIN_DICT_V1, DICT_BUILTIN_V1, DICT_CUSTOM, DICT_NONE};
use crate::event::{leaf_hash_with_digest, Dir, Event, EventIn, Kind};
use crate::hash::{self, Hash, MerkleAcc};
use crate::varint::{get_i64, get_len, get_str, get_u64};
use crate::wire::{self, ft, BlockIdx, ChunkFrameIdx, Footer, Header, ParentRef, MAX_COUNT};
use crate::{corrupt, Error, Result};
use memmap2::Mmap;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// A decompressed CHUNKS frame.
#[derive(Debug)]
pub struct ChunkFrame {
    pub first: u64,
    pub data: Vec<u8>,
    offs: Vec<usize>,
}

#[derive(Debug, Clone, Copy)]
struct Row {
    ts: i64,
    kind: Kind,
    dir: Dir,
    ch: u32,
    name: u32,
    handle: u32,
    corr: u64,
    chunks: (u32, u32),
}

#[derive(Debug)]
struct DecodedBlock {
    first_step: u64,
    buf: Vec<u8>,
    strs: Vec<(usize, usize)>,
    rows: Vec<Row>,
    chunk_ids: Vec<u64>,
}

impl DecodedBlock {
    fn s(&self, i: u32) -> &str {
        let (a, b) = self.strs[i as usize];
        // validated as UTF-8 during decode
        std::str::from_utf8(&self.buf[a..b]).unwrap_or("")
    }
}

/// A borrowed view of one event. `payload` borrows decompressed chunk data when the payload is a
/// single chunk and is assembled otherwise.
#[derive(Debug)]
pub struct EventView<'a> {
    pub step: u64,
    pub ts_ns: i64,
    pub kind: Kind,
    pub dir: Dir,
    pub channel: &'a str,
    pub name: &'a str,
    pub corr: u64,
    pub handle: &'a str,
    pub payload: Cow<'a, [u8]>,
    pub chunk_ids: &'a [u64],
}

impl EventView<'_> {
    pub fn as_in(&self) -> EventIn<'_> {
        EventIn {
            ts_ns: self.ts_ns,
            kind: self.kind,
            dir: self.dir,
            channel: self.channel,
            name: self.name,
            corr: self.corr,
            handle: self.handle,
            payload: &self.payload,
        }
    }
    pub fn to_event(&self) -> Event {
        Event {
            step: self.step,
            ts_ns: self.ts_ns,
            kind: self.kind,
            dir: self.dir,
            channel: self.channel.to_string(),
            name: self.name.to_string(),
            corr: self.corr,
            handle: self.handle.to_string(),
            payload: self.payload.to_vec(),
        }
    }
}

#[derive(Debug)]
struct FrameCache {
    map: HashMap<usize, Rc<ChunkFrame>>,
    order: VecDeque<usize>,
    cap: usize,
}

/// Result of [`TraceReader::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    pub events: u64,
    pub recomputed_root: Hash,
    pub stored_root: Option<Hash>,
    pub recovered: bool,
    pub fork_prefix_ok: Option<bool>,
    pub ok: bool,
    pub errors: Vec<String>,
}

#[derive(Debug)]
pub struct TraceReader {
    path: PathBuf,
    map: Mmap,
    pub header: Header,
    footer: Footer,
    stored_root: Option<Hash>,
    recovered: bool,
    dict_kind: u8,
    dec: RefCell<Decompressor>,
    parent: Option<Box<TraceReader>>,
    parent_ref: Option<ParentRef>,
    meta: Vec<(String, String)>,
    cache: RefCell<FrameCache>,
}

impl TraceReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_depth(path.as_ref(), 0)
    }

    fn open_depth(path: &Path, depth: u32) -> Result<Self> {
        if depth > 64 {
            return Err(Error::Invalid("fork chain deeper than 64".into()));
        }
        let file = File::open(path)?;
        // SAFETY: the file is opened read-only. ChronoTrace never mutates a finished trace in
        // place; if another process truncates it underneath us, reads are bounds-checked against
        // the mapping length taken here, and CRCs catch modified bytes.
        let map = unsafe { Mmap::map(&file)? };
        let header = Header::decode(&map)?;

        let mut pos = wire::HEADER_LEN;
        let mut dict_kind = DICT_NONE;
        let mut custom: Option<Vec<u8>> = None;
        let mut parent_ref = None;
        let mut meta = Vec::new();
        while let Ok(Some(f)) = wire::read_frame(&map, pos) {
            let body = &map[f.body_start..f.body_end];
            match f.ty {
                ft::DICT => {
                    dict_kind = *body.first().unwrap_or(&DICT_NONE);
                    if dict_kind == DICT_CUSTOM {
                        custom = Some(body[1..].to_vec());
                    }
                }
                ft::PARENT => parent_ref = Some(ParentRef::decode(body)?),
                ft::META => meta = wire::decode_meta(body)?,
                _ => break,
            }
            pos = f.body_end;
        }
        let dict: Option<&[u8]> = match dict_kind {
            DICT_NONE => None,
            DICT_BUILTIN_V1 => Some(BUILTIN_DICT_V1),
            DICT_CUSTOM => custom.as_deref(),
            k => return Err(Error::Format(format!("unknown dictionary kind {k}"))),
        };
        let dec = Decompressor::new(dict)?;

        let from_trailer = wire::decode_trailer(&map).and_then(|(off, root)| {
            let f = wire::read_frame(&map, usize::try_from(off).ok()?).ok()??;
            (f.ty == ft::FOOTER)
                .then(|| Footer::decode(&map[f.body_start..f.body_end]).map(|ft| (ft, root)))
        });
        let (footer, stored_root, recovered) = match from_trailer {
            Some(Ok((f, root))) => (f, Some(root), false),
            Some(Err(e)) => return Err(e),
            None => (scan_frames(&map, pos, parent_ref.as_ref())?, None, true),
        };

        let parent = match &parent_ref {
            Some(pr) => {
                let p = Path::new(&pr.parent_path);
                let resolved = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    path.parent().unwrap_or(Path::new(".")).join(p)
                };
                let parent = TraceReader::open_depth(&resolved, depth + 1).map_err(|e| {
                    Error::Invalid(format!(
                        "cannot open fork parent {}: {e}",
                        resolved.display()
                    ))
                })?;
                if parent.stored_root != Some(pr.parent_root) {
                    return corrupt(format!(
                        "fork parent {} has changed (Merkle root does not match the one recorded at fork time)",
                        resolved.display()
                    ));
                }
                if parent.len() < pr.prefix_len || parent.total_chunks() != pr.parent_chunks {
                    return corrupt("fork parent is shorter than the recorded prefix");
                }
                Some(Box::new(parent))
            }
            None => None,
        };

        Ok(Self {
            path: path.to_path_buf(),
            map,
            header,
            footer,
            stored_root,
            recovered,
            dict_kind,
            dec: RefCell::new(dec),
            parent,
            parent_ref,
            meta,
            cache: RefCell::new(FrameCache {
                map: HashMap::new(),
                order: VecDeque::new(),
                cap: 512,
            }),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    /// Total events, including a fork prefix.
    pub fn len(&self) -> u64 {
        self.footer.event_count
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn prefix_len(&self) -> u64 {
        self.footer.prefix_len
    }
    pub fn own_events(&self) -> u64 {
        self.len() - self.prefix_len()
    }
    pub fn file_size(&self) -> u64 {
        self.map.len() as u64
    }
    pub fn stored_root(&self) -> Option<Hash> {
        self.stored_root
    }
    /// True when the trailer was missing or damaged and the index was rebuilt by scanning frames.
    pub fn is_recovered(&self) -> bool {
        self.recovered
    }
    pub fn parent_ref(&self) -> Option<&ParentRef> {
        self.parent_ref.as_ref()
    }
    pub fn parent(&self) -> Option<&TraceReader> {
        self.parent.as_deref()
    }
    pub fn meta(&self) -> &[(String, String)] {
        &self.meta
    }
    pub fn dict_kind(&self) -> u8 {
        self.dict_kind
    }
    pub fn total_chunks(&self) -> u64 {
        self.footer.parent_chunks + self.footer.own_chunks
    }
    pub fn own_chunks(&self) -> u64 {
        self.footer.own_chunks
    }
    pub fn block_count(&self) -> usize {
        self.footer.blocks.len()
    }

    fn load_chunk_frame(&self, fi: usize) -> Result<Rc<ChunkFrame>> {
        if let Some(fr) = self.cache.borrow().map.get(&fi) {
            return Ok(fr.clone());
        }
        let idx = &self.footer.chunk_frames[fi];
        let f = match wire::read_frame(&self.map, idx.offset as usize)? {
            Some(f) if f.ty == ft::CHUNKS => f,
            _ => return corrupt(format!("no CHUNKS frame at offset {}", idx.offset)),
        };
        let body = &self.map[f.body_start..f.body_end];
        let (first, lens, p) = wire::decode_chunks_header(body)?;
        if first != idx.first_chunk || lens.len() as u64 != idx.count {
            return corrupt("CHUNKS frame does not match index");
        }
        let raw: usize = lens.iter().map(|&l| l as usize).sum();
        let data = self.dec.borrow_mut().decompress(&body[p..], raw)?;
        let mut offs = Vec::with_capacity(lens.len() + 1);
        let mut acc = 0usize;
        offs.push(0);
        for l in lens {
            acc += l as usize;
            offs.push(acc);
        }
        let fr = Rc::new(ChunkFrame { first, data, offs });
        let mut c = self.cache.borrow_mut();
        if c.order.len() >= c.cap {
            if let Some(old) = c.order.pop_front() {
                c.map.remove(&old);
            }
        }
        c.order.push_back(fi);
        c.map.insert(fi, fr.clone());
        Ok(fr)
    }

    /// Locate chunk `id`: `(frame, start, end)` into `frame.data`.
    pub fn chunk(&self, id: u64) -> Result<(Rc<ChunkFrame>, usize, usize)> {
        if id < self.footer.parent_chunks {
            return match &self.parent {
                Some(p) => p.chunk(id),
                None => corrupt(format!("chunk {id} belongs to a missing parent")),
            };
        }
        let cf = &self.footer.chunk_frames;
        let i = cf.partition_point(|c| c.first_chunk <= id);
        if i == 0 || id >= cf[i - 1].first_chunk + cf[i - 1].count {
            return corrupt(format!("chunk {id} not found"));
        }
        let fr = self.load_chunk_frame(i - 1)?;
        let k = (id - fr.first) as usize;
        let (a, b) = (fr.offs[k], fr.offs[k + 1]);
        Ok((fr, a, b))
    }

    fn decode_block(&self, idx: &BlockIdx) -> Result<DecodedBlock> {
        let f = match wire::read_frame(&self.map, idx.offset as usize)? {
            Some(f) if f.ty == ft::EVENTS => f,
            _ => return corrupt(format!("no EVENTS frame at offset {}", idx.offset)),
        };
        let body = &self.map[f.body_start..f.body_end];
        let (first, count, raw, p) = wire::decode_events_header(body)?;
        if first != idx.first_step || count != idx.count {
            return corrupt("EVENTS frame does not match index");
        }
        let buf = self.dec.borrow_mut().decompress(&body[p..], raw)?;
        let mut p = 0;
        let ns = get_len(&buf, &mut p, MAX_COUNT)?;
        let mut strs = Vec::with_capacity(ns);
        for _ in 0..ns {
            let s = get_str(&buf, &mut p)?;
            let end = p;
            strs.push((end - s.len(), end));
        }
        let count = usize::try_from(count).map_err(|_| Error::Corrupt("count".into()))?;
        let mut rows = Vec::with_capacity(count.min(1 << 20));
        let mut chunk_ids = Vec::new();
        let (mut ts, mut corr, mut chunk) = (0i64, 0u64, 0u64);
        for _ in 0..count {
            ts = ts.wrapping_add(get_i64(&buf, &mut p)?);
            let Some(&kd) = buf.get(p) else {
                return corrupt("truncated row");
            };
            p += 1;
            let (Some(kind), Some(dir)) = (Kind::from_u8(kd >> 2), Dir::from_u8(kd & 3)) else {
                return corrupt(format!("bad kind/dir byte {kd:#x}"));
            };
            let mut sidx = || -> Result<u32> {
                let v = get_u64(&buf, &mut p)?;
                if v as usize >= strs.len() {
                    return corrupt("string index out of range");
                }
                Ok(v as u32)
            };
            let (ch, name, handle) = (sidx()?, sidx()?, sidx()?);
            corr = corr.wrapping_add(get_i64(&buf, &mut p)? as u64);
            let n = get_len(&buf, &mut p, MAX_COUNT)?;
            let start = chunk_ids.len() as u32;
            for _ in 0..n {
                chunk = chunk.wrapping_add(get_i64(&buf, &mut p)? as u64);
                chunk_ids.push(chunk);
            }
            rows.push(Row {
                ts,
                kind,
                dir,
                ch,
                name,
                handle,
                corr,
                chunks: (start, chunk_ids.len() as u32),
            });
        }
        Ok(DecodedBlock {
            first_step: first,
            buf,
            strs,
            rows,
            chunk_ids,
        })
    }

    /// Visit events in `range` in step order (fork prefixes are read from the parent).
    pub fn visit(
        &self,
        range: Range<u64>,
        f: &mut dyn FnMut(&EventView<'_>) -> Result<()>,
    ) -> Result<()> {
        let end = range.end.min(self.len());
        let mut start = range.start;
        if start >= end {
            return Ok(());
        }
        let pl = self.prefix_len();
        if start < pl {
            let parent = self
                .parent
                .as_ref()
                .ok_or_else(|| Error::Corrupt("missing fork parent".into()))?;
            parent.visit(start..end.min(pl), f)?;
            start = pl;
        }
        let blocks = &self.footer.blocks;
        let mut bi = blocks.partition_point(|b| b.first_step + b.count <= start);
        let mut payload_buf = Vec::new();
        while bi < blocks.len() && blocks[bi].first_step < end {
            let blk = self.decode_block(&blocks[bi])?;
            for (i, row) in blk.rows.iter().enumerate() {
                let step = blk.first_step + i as u64;
                if step < start {
                    continue;
                }
                if step >= end {
                    break;
                }
                let ids = &blk.chunk_ids[row.chunks.0 as usize..row.chunks.1 as usize];
                let holder;
                let payload: Cow<'_, [u8]> = match ids.len() {
                    0 => Cow::Borrowed(&[]),
                    1 => {
                        holder = self.chunk(ids[0])?;
                        Cow::Borrowed(&holder.0.data[holder.1..holder.2])
                    }
                    _ => {
                        payload_buf.clear();
                        for &id in ids {
                            let (fr, a, b) = self.chunk(id)?;
                            payload_buf.extend_from_slice(&fr.data[a..b]);
                        }
                        Cow::Borrowed(&payload_buf[..])
                    }
                };
                f(&EventView {
                    step,
                    ts_ns: row.ts,
                    kind: row.kind,
                    dir: row.dir,
                    channel: blk.s(row.ch),
                    name: blk.s(row.name),
                    corr: row.corr,
                    handle: blk.s(row.handle),
                    payload,
                    chunk_ids: ids,
                })?;
            }
            bi += 1;
        }
        Ok(())
    }

    /// End (exclusive) of the storage segment containing `step`: lets iterators decode each block once.
    fn segment_end(&self, step: u64) -> u64 {
        if step < self.prefix_len() {
            return match &self.parent {
                Some(p) => p.segment_end(step).min(self.prefix_len()),
                None => self.prefix_len(),
            };
        }
        let b = &self.footer.blocks;
        let i = b.partition_point(|x| x.first_step + x.count <= step);
        b.get(i)
            .map(|x| x.first_step + x.count)
            .unwrap_or(self.len())
    }

    /// Owned events in `range`.
    pub fn events(&self, range: Range<u64>) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        self.visit(range, &mut |v| {
            out.push(v.to_event());
            Ok(())
        })?;
        Ok(out)
    }

    /// Time travel: the event at `step`.
    pub fn get(&self, step: u64) -> Result<Event> {
        if step >= self.len() {
            return Err(Error::Invalid(format!(
                "step {step} out of range (trace has {} events)",
                self.len()
            )));
        }
        Ok(self.events(step..step + 1)?.remove(0))
    }

    pub fn iter(&self) -> EventIter<'_> {
        EventIter {
            r: self,
            next: 0,
            buf: VecDeque::new(),
        }
    }

    /// Recompute every leaf and the Merkle root and compare with the trailer (and fork prefix).
    pub fn verify(&self) -> Result<VerifyReport> {
        let mut acc = MerkleAcc::new();
        let mut errors = Vec::new();
        let mut fork_prefix_ok = None;
        let pl = self.prefix_len();
        let pref = self.parent_ref.clone();
        let res = self.visit(0..self.len(), &mut |v| {
            if v.step == pl {
                if let Some(pr) = &pref {
                    fork_prefix_ok = Some(acc.root() == pr.prefix_root);
                }
            }
            acc.push(leaf_hash_with_digest(
                v.step,
                &v.as_in(),
                &hash::hash(&v.payload),
            ));
            Ok(())
        });
        if let Err(e) = res {
            errors.push(e.to_string());
        }
        if let (Some(pr), None) = (&pref, fork_prefix_ok) {
            // empty child: prefix root is the whole root
            fork_prefix_ok = Some(acc.root() == pr.prefix_root);
        }
        let root = acc.root();
        if acc.len() != self.len() {
            errors.push(format!(
                "decoded {} events, index says {}",
                acc.len(),
                self.len()
            ));
        }
        if let Some(s) = self.stored_root {
            if s != root {
                errors
                    .push("Merkle root mismatch: trace content does not match its trailer".into());
            }
        }
        if fork_prefix_ok == Some(false) {
            errors.push("fork prefix root mismatch".into());
        }
        Ok(VerifyReport {
            events: acc.len(),
            recomputed_root: root,
            stored_root: self.stored_root,
            recovered: self.recovered,
            fork_prefix_ok,
            ok: errors.is_empty(),
            errors,
        })
    }
}

/// Iterator over owned events. Decodes each storage block once.
#[derive(Debug)]
pub struct EventIter<'a> {
    r: &'a TraceReader,
    next: u64,
    buf: VecDeque<Event>,
}

impl Iterator for EventIter<'_> {
    type Item = Result<Event>;
    fn next(&mut self) -> Option<Result<Event>> {
        if let Some(e) = self.buf.pop_front() {
            return Some(Ok(e));
        }
        if self.next >= self.r.len() {
            return None;
        }
        let end = self.r.segment_end(self.next).max(self.next + 1);
        match self.r.events(self.next..end) {
            Ok(evs) => {
                self.next = end;
                self.buf.extend(evs);
                self.buf.pop_front().map(Ok)
            }
            Err(e) => {
                self.next = self.r.len();
                Some(Err(e))
            }
        }
    }
}

/// Rebuild an index by scanning frames (used when the trailer is missing: crash, cut stream).
fn scan_frames(map: &[u8], mut pos: usize, parent: Option<&ParentRef>) -> Result<Footer> {
    let prefix_len = parent.map(|p| p.prefix_len).unwrap_or(0);
    let parent_chunks = parent.map(|p| p.parent_chunks).unwrap_or(0);
    let mut f = Footer {
        prefix_len,
        parent_chunks,
        event_count: prefix_len,
        ..Default::default()
    };
    let mut next_chunk = parent_chunks;
    while let Ok(Some(fr)) = wire::read_frame(map, pos) {
        let body = &map[fr.body_start..fr.body_end];
        match fr.ty {
            ft::CHUNKS => {
                let Ok((first, lens, _)) = wire::decode_chunks_header(body) else {
                    break;
                };
                if first != next_chunk {
                    break;
                }
                f.chunk_frames.push(ChunkFrameIdx {
                    offset: fr.offset as u64,
                    first_chunk: first,
                    count: lens.len() as u64,
                });
                next_chunk += lens.len() as u64;
            }
            ft::EVENTS => {
                let Ok((first, count, _, _)) = wire::decode_events_header(body) else {
                    break;
                };
                if first != f.event_count {
                    break;
                }
                f.blocks.push(BlockIdx {
                    offset: fr.offset as u64,
                    first_step: first,
                    count,
                });
                f.event_count += count;
            }
            ft::FOOTER => break,
            _ => {}
        }
        pos = fr.body_end;
    }
    f.own_chunks = next_chunk - parent_chunks;
    Ok(f)
}
