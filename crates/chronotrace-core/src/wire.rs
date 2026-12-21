//! Header, frame, footer and trailer codecs for `.ctrace` v1 (docs/DESIGN.md §3).
use crate::hash::Hash;
use crate::varint::{get_len, get_str, get_u64, put_bytes, put_u64};
use crate::{corrupt, Error, Result};
use std::io::Write;

pub const MAGIC: &[u8; 4] = b"CTRC";
pub const TRAILER_MAGIC: &[u8; 4] = b"CTRE";
pub const SKETCH_MAGIC: &[u8; 4] = b"CTSK";
pub const VERSION: u16 = 1;
/// Version of the `.ctsk` sketch format (independent of the trace format version).
pub const SKETCH_VERSION: u16 = 1;
pub const HEADER_LEN: usize = 32;
pub const FRAME_HDR_LEN: usize = 9;
pub const TRAILER_LEN: usize = 48;

pub mod flags {
    pub const REDACTED: u16 = 0x1;
    pub const FORK: u16 = 0x2;
    pub const INCOMPLETE: u16 = 0x4;
}

pub mod ft {
    pub const DICT: u8 = 0x01;
    pub const CHUNKS: u8 = 0x02;
    pub const EVENTS: u8 = 0x03;
    pub const PARENT: u8 = 0x04;
    pub const META: u8 = 0x05;
    pub const FOOTER: u8 = 0x7F;
}

/// Hard cap on counts read from disk, so corrupt input cannot trigger huge allocations.
pub const MAX_COUNT: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub flags: u16,
    pub created_ns: u64,
    pub trace_id: [u8; 16],
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut b = [0u8; HEADER_LEN];
        b[0..4].copy_from_slice(MAGIC);
        b[4..6].copy_from_slice(&VERSION.to_le_bytes());
        b[6..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8..16].copy_from_slice(&self.created_ns.to_le_bytes());
        b[16..32].copy_from_slice(&self.trace_id);
        b
    }

    pub fn decode(b: &[u8]) -> Result<Header> {
        if b.len() >= 4 && &b[0..4] == SKETCH_MAGIC {
            return Err(Error::Format(
                "this is an approximate sketch file (.ctsk), not a bit-exact trace; it cannot be replayed".into(),
            ));
        }
        if b.len() < HEADER_LEN || &b[0..4] != MAGIC {
            return Err(Error::Format("bad magic (expected CTRC)".into()));
        }
        let version = u16::from_le_bytes([b[4], b[5]]);
        if version != VERSION {
            return Err(Error::Format(format!(
                "unsupported format version {version}"
            )));
        }
        Ok(Header {
            flags: u16::from_le_bytes([b[6], b[7]]),
            created_ns: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            trace_id: b[16..32].try_into().unwrap(),
        })
    }
}

pub fn write_frame(w: &mut impl Write, ty: u8, body: &[u8]) -> std::io::Result<u64> {
    let len =
        u32::try_from(body.len()).map_err(|_| std::io::Error::other("frame larger than 4 GiB"))?;
    let mut hdr = [0u8; FRAME_HDR_LEN];
    hdr[0] = ty;
    hdr[1..5].copy_from_slice(&len.to_le_bytes());
    hdr[5..9].copy_from_slice(&crc32fast::hash(body).to_le_bytes());
    w.write_all(&hdr)?;
    w.write_all(body)?;
    Ok((FRAME_HDR_LEN + body.len()) as u64)
}

/// A frame located inside a buffer.
#[derive(Clone, Copy, Debug)]
pub struct FrameRef {
    pub ty: u8,
    pub offset: usize,
    pub body_start: usize,
    pub body_end: usize,
}

/// Read the frame at `pos`. `Ok(None)` at end of buffer; `Err` on truncation or CRC mismatch.
pub fn read_frame(buf: &[u8], pos: usize) -> Result<Option<FrameRef>> {
    if pos >= buf.len() {
        return Ok(None);
    }
    if buf.len() - pos < FRAME_HDR_LEN {
        return corrupt(format!("truncated frame header at {pos}"));
    }
    let ty = buf[pos];
    let len = u32::from_le_bytes(buf[pos + 1..pos + 5].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(buf[pos + 5..pos + 9].try_into().unwrap());
    let body_start = pos + FRAME_HDR_LEN;
    let Some(body_end) = body_start.checked_add(len).filter(|&e| e <= buf.len()) else {
        return corrupt(format!("truncated frame body at {pos}"));
    };
    if crc32fast::hash(&buf[body_start..body_end]) != crc {
        return corrupt(format!("CRC mismatch in frame at {pos}"));
    }
    Ok(Some(FrameRef {
        ty,
        offset: pos,
        body_start,
        body_end,
    }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockIdx {
    pub offset: u64,
    pub first_step: u64,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkFrameIdx {
    pub offset: u64,
    pub first_chunk: u64,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Footer {
    pub event_count: u64,
    pub prefix_len: u64,
    pub parent_chunks: u64,
    pub own_chunks: u64,
    pub blocks: Vec<BlockIdx>,
    pub chunk_frames: Vec<ChunkFrameIdx>,
}

impl Footer {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(16 + 12 * (self.blocks.len() + self.chunk_frames.len()));
        put_u64(&mut b, self.event_count);
        put_u64(&mut b, self.prefix_len);
        put_u64(&mut b, self.parent_chunks);
        put_u64(&mut b, self.own_chunks);
        put_u64(&mut b, self.blocks.len() as u64);
        for x in &self.blocks {
            put_u64(&mut b, x.offset);
            put_u64(&mut b, x.first_step);
            put_u64(&mut b, x.count);
        }
        put_u64(&mut b, self.chunk_frames.len() as u64);
        for x in &self.chunk_frames {
            put_u64(&mut b, x.offset);
            put_u64(&mut b, x.first_chunk);
            put_u64(&mut b, x.count);
        }
        b
    }

    pub fn decode(b: &[u8]) -> Result<Footer> {
        let mut p = 0;
        let mut f = Footer {
            event_count: get_u64(b, &mut p)?,
            prefix_len: get_u64(b, &mut p)?,
            parent_chunks: get_u64(b, &mut p)?,
            own_chunks: get_u64(b, &mut p)?,
            ..Default::default()
        };
        let nb = get_len(b, &mut p, MAX_COUNT)?;
        for _ in 0..nb {
            f.blocks.push(BlockIdx {
                offset: get_u64(b, &mut p)?,
                first_step: get_u64(b, &mut p)?,
                count: get_u64(b, &mut p)?,
            });
        }
        let nc = get_len(b, &mut p, MAX_COUNT)?;
        for _ in 0..nc {
            f.chunk_frames.push(ChunkFrameIdx {
                offset: get_u64(b, &mut p)?,
                first_chunk: get_u64(b, &mut p)?,
                count: get_u64(b, &mut p)?,
            });
        }
        Ok(f)
    }
}

pub fn encode_trailer(footer_offset: u64, root: &Hash) -> [u8; TRAILER_LEN] {
    let mut t = [0u8; TRAILER_LEN];
    t[0..8].copy_from_slice(&footer_offset.to_le_bytes());
    t[8..40].copy_from_slice(root);
    t[40..44].copy_from_slice(TRAILER_MAGIC);
    t
}

/// Returns `(footer_offset, root)` if the buffer ends with a valid trailer.
pub fn decode_trailer(buf: &[u8]) -> Option<(u64, Hash)> {
    if buf.len() < HEADER_LEN + TRAILER_LEN {
        return None;
    }
    let t = &buf[buf.len() - TRAILER_LEN..];
    if &t[40..44] != TRAILER_MAGIC {
        return None;
    }
    let off = u64::from_le_bytes(t[0..8].try_into().unwrap());
    Some((off, t[8..40].try_into().unwrap()))
}

/// Reference from a forked child to its parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentRef {
    pub parent_root: Hash,
    pub prefix_root: Hash,
    pub prefix_len: u64,
    pub parent_chunks: u64,
    pub parent_trace_id: [u8; 16],
    pub parent_path: String,
}

impl ParentRef {
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(96 + self.parent_path.len());
        b.extend_from_slice(&self.parent_root);
        b.extend_from_slice(&self.prefix_root);
        put_u64(&mut b, self.prefix_len);
        put_u64(&mut b, self.parent_chunks);
        b.extend_from_slice(&self.parent_trace_id);
        put_bytes(&mut b, self.parent_path.as_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Result<ParentRef> {
        if b.len() < 64 {
            return corrupt("PARENT frame too short");
        }
        let mut p = 64;
        let prefix_len = get_u64(b, &mut p)?;
        let parent_chunks = get_u64(b, &mut p)?;
        if b.len() < p + 16 {
            return corrupt("PARENT frame too short");
        }
        let parent_trace_id: [u8; 16] = b[p..p + 16].try_into().unwrap();
        p += 16;
        let parent_path = get_str(b, &mut p)?.to_string();
        Ok(ParentRef {
            parent_root: b[0..32].try_into().unwrap(),
            prefix_root: b[32..64].try_into().unwrap(),
            prefix_len,
            parent_chunks,
            parent_trace_id,
            parent_path,
        })
    }
}

pub fn encode_meta(meta: &[(String, String)]) -> Vec<u8> {
    let mut b = Vec::new();
    put_u64(&mut b, meta.len() as u64);
    for (k, v) in meta {
        put_bytes(&mut b, k.as_bytes());
        put_bytes(&mut b, v.as_bytes());
    }
    b
}

pub fn decode_meta(b: &[u8]) -> Result<Vec<(String, String)>> {
    let mut p = 0;
    let n = get_len(b, &mut p, MAX_COUNT)?;
    let mut out = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        let k = get_str(b, &mut p)?.to_string();
        let v = get_str(b, &mut p)?.to_string();
        out.push((k, v));
    }
    Ok(out)
}

/// CHUNKS frame header: `(first_chunk, raw lengths, compressed payload range start)`.
pub fn decode_chunks_header(b: &[u8]) -> Result<(u64, Vec<u32>, usize)> {
    let mut p = 0;
    let first = get_u64(b, &mut p)?;
    let n = get_len(b, &mut p, MAX_COUNT)?;
    let mut lens = Vec::with_capacity(n.min(1 << 20));
    for _ in 0..n {
        let l = get_u64(b, &mut p)?;
        if l > u32::MAX as u64 {
            return corrupt("chunk length too large");
        }
        lens.push(l as u32);
    }
    Ok((first, lens, p))
}

/// EVENTS frame header: `(first_step, count, raw_len, compressed range start)`.
pub fn decode_events_header(b: &[u8]) -> Result<(u64, u64, usize, usize)> {
    let mut p = 0;
    let first = get_u64(b, &mut p)?;
    let count = get_u64(b, &mut p)?;
    let raw = get_len(b, &mut p, crate::codec::MAX_FRAME_RAW as u64)?;
    Ok((first, count, raw, p))
}
