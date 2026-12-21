//! Zstd compression with an optional dictionary.
//!
//! The built-in dictionary (`dict/mcp_v1.txt`) is a *raw-content* dictionary: representative
//! JSON-RPC / MCP 2026-07-28 / chat-completion text, written by hand. It is not trained on real
//! user traffic. `ctrace dict train` builds a trained dictionary from your own traces; a custom
//! dictionary is stored inside the trace (DICT frame) so files stay self-contained.
use crate::{Error, Result};
use std::sync::Arc;

pub const BUILTIN_DICT_V1: &[u8] = include_bytes!("dict/mcp_v1.txt");

pub const DICT_NONE: u8 = 0;
pub const DICT_BUILTIN_V1: u8 = 1;
pub const DICT_CUSTOM: u8 = 2;

/// Dictionary selection for a writer.
#[derive(Clone, Debug, Default)]
pub enum DictChoice {
    None,
    #[default]
    Builtin,
    Custom(Arc<Vec<u8>>),
}

impl DictChoice {
    pub fn kind(&self) -> u8 {
        match self {
            DictChoice::None => DICT_NONE,
            DictChoice::Builtin => DICT_BUILTIN_V1,
            DictChoice::Custom(_) => DICT_CUSTOM,
        }
    }
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            DictChoice::None => None,
            DictChoice::Builtin => Some(BUILTIN_DICT_V1),
            DictChoice::Custom(d) => Some(d),
        }
    }
}

pub struct Compressor {
    inner: zstd::bulk::Compressor<'static>,
}

impl std::fmt::Debug for Compressor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compressor")
    }
}

impl Compressor {
    pub fn new(level: i32, dict: Option<&[u8]>) -> Result<Self> {
        let inner = match dict {
            Some(d) => zstd::bulk::Compressor::with_dictionary(level, d)?,
            None => zstd::bulk::Compressor::new(level)?,
        };
        Ok(Self { inner })
    }

    pub fn compress(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        Ok(self.inner.compress(data)?)
    }
}

pub struct Decompressor {
    inner: zstd::bulk::Decompressor<'static>,
}

impl std::fmt::Debug for Decompressor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Decompressor")
    }
}

/// Upper bound on a single decompressed frame (guards allocations on corrupt input).
pub const MAX_FRAME_RAW: usize = 1 << 30;

impl Decompressor {
    pub fn new(dict: Option<&[u8]>) -> Result<Self> {
        let inner = match dict {
            Some(d) => zstd::bulk::Decompressor::with_dictionary(d)?,
            None => zstd::bulk::Decompressor::new()?,
        };
        Ok(Self { inner })
    }

    pub fn decompress(&mut self, data: &[u8], raw_len: usize) -> Result<Vec<u8>> {
        if raw_len > MAX_FRAME_RAW {
            return Err(Error::Corrupt(format!("frame claims {raw_len} raw bytes")));
        }
        let out = self
            .inner
            .decompress(data, raw_len)
            .map_err(|e| Error::Corrupt(format!("zstd: {e}")))?;
        if out.len() != raw_len {
            return Err(Error::Corrupt(format!(
                "zstd produced {} bytes, expected {raw_len}",
                out.len()
            )));
        }
        Ok(out)
    }
}

/// Train a zstd dictionary from sample payloads (`ctrace dict train`).
pub fn train_dict(samples: &[Vec<u8>], max_size: usize) -> Result<Vec<u8>> {
    zstd::dict::from_samples(samples, max_size).map_err(|e| {
        Error::Invalid(format!(
            "dictionary training failed: {e} (need more / larger samples)"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_with_each_dict() {
        let data = br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search","arguments":{"q":"rust"}}}"#;
        for d in [DictChoice::None, DictChoice::Builtin] {
            let mut c = Compressor::new(3, d.bytes()).unwrap();
            let mut dz = Decompressor::new(d.bytes()).unwrap();
            let z = c.compress(data).unwrap();
            assert_eq!(dz.decompress(&z, data.len()).unwrap(), data);
        }
    }

    #[test]
    fn builtin_dict_helps_small_messages() {
        let data = br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search","arguments":{"query":"rust"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
        let plain = Compressor::new(3, None)
            .unwrap()
            .compress(data)
            .unwrap()
            .len();
        let dict = Compressor::new(3, Some(BUILTIN_DICT_V1))
            .unwrap()
            .compress(data)
            .unwrap()
            .len();
        assert!(dict < plain, "dict {dict} vs plain {plain}");
    }
}
