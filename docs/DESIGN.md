# ChronoTrace design

This document fixes the crate boundaries and the on-disk wire format (`.ctrace`, version 1).
Everything here is implemented; where the implementation is weaker than the idea, `LIMITATIONS.md` says so.

## 1. Crate and module boundaries

```
chronotrace/
├── crates/chronotrace-core     Rust library. All format, hashing, replay, redaction, sketch logic.
│   └── src/
│       ├── varint.rs     LEB128 + zigzag primitives
│       ├── hash.rs       BLAKE3 content ids, RFC 6962-style Merkle tree (streaming accumulator)
│       ├── cdc.rs        Gear-hash content-defined chunking (FastCDC-style, normalized)
│       ├── codec.rs      Zstd with built-in raw-content dictionary or a trained dictionary
│       ├── event.rs      Event model + canonical leaf encoding
│       ├── wire.rs       Header / frame / footer / trailer codecs
│       ├── writer.rs     TraceWriter: dedup, block encoding, Merkle, copy-on-write forks
│       ├── reader.rs     TraceReader: mmap, footer index, crash recovery scan, verify, time travel
│       ├── recorder.rs   Hot path: bounded MPSC queue + buffer pool + background writer thread
│       ├── mcp.rs        JSON-RPC / MCP 2026-07-28 classification, `_meta` handling, match keys
│       ├── replay.rs     Replayer (strict / lenient), Cassette (record|replay any call), parity
│       ├── redact.rs     Keyed-BLAKE3 (HMAC-equivalent) pseudonymization, masking, schema lock
│       ├── approx.rs     Count-Min, HyperLogLog, Bloom, `.ctsk` sketch files  (LOSSY ONLY)
│       ├── otel.rs       OTLP/JSON export with gen_ai.* / mcp.* attributes
│       ├── jsonl.rs      Envelope JSONL import/export (the baseline format)
│       ├── synth.rs      Deterministic synthetic agent workloads (benchmarks, golden tests)
│       └── fault.rs      Deterministic fault injection (drop, reorder, schema, skew, truncate, bitflip)
├── crates/ctrace               Single static CLI binary. Only depends on chronotrace-core.
├── crates/chronotrace-py       PyO3 extension (maturin) + thin pure-Python helpers
├── crates/chronotrace-node     napi-rs addon + TypeScript declarations
└── fuzz/                       cargo-fuzz targets (reader, varint, mcp parser)
```

Dependency rule: bindings and the CLI are thin. No format logic lives outside `chronotrace-core`,
so a trace written from Python is byte-identical to the same trace written from Rust or Node.

Two modes are kept apart in the type system and on disk:

| | Bit-exact replay mode | Lossy / sketch mode |
|---|---|---|
| File | `.ctrace`, magic `CTRC` | `.ctsk`, magic `CTSK` |
| Types | `Event`, `TraceReader`, `Replayer` | `approx::*`, values wrapped in `Approx { estimate, error_bound, confidence }` |
| Integrity | Merkle root over every event | none: it is a summary |
| Can replay? | yes | no: `TraceReader::open` on a `.ctsk` fails with an explicit error |

## 2. Event model

```
Event {
  step:    u64        assigned by the writer, dense from 0
  ts_ns:   i64        caller clock (wall or synthetic); may go backwards (clock skew is recorded, not fixed)
  kind:    Request | Response | Error | Notification | Mark
  dir:     ClientToServer | ServerToClient | Internal
  channel: str        "mcp", "llm:anthropic", "tool:search", ...
  name:    str        method, "tools/call:<tool>", or model name
  corr:    u64        pairs a request with its response (JSON-RPC ids are remapped to dense integers)
  handle:  str        explicit stateless-MCP handle, if one was found in the arguments
  payload: bytes      the exact message bytes (after redaction, if enabled)
}
```

Leaf hash (what the Merkle tree commits to):

```
leaf = BLAKE3( 0x00 ‖ varint(step) ‖ zigzag(ts_ns) ‖ kind ‖ dir ‖ lp(channel) ‖ lp(name)
               ‖ varint(corr) ‖ lp(handle) ‖ varint(len(payload)) ‖ BLAKE3(payload) )
node = BLAKE3( 0x01 ‖ left ‖ right )
root = RFC 6962 Merkle tree hash over leaves in step order; empty tree = BLAKE3("")
```

`lp(x)` = varint length followed by bytes. Because the leaf commits to the payload digest and not to
compressed bytes, the root is independent of zstd version, level, dictionary and chunking.

## 3. Wire format (`.ctrace` v1)

All fixed-width integers are little-endian.

```
File    := Header Frame* Trailer?
Header  := "CTRC" u16:version(=1) u16:flags u64:created_unix_ns [16]:trace_id          (32 bytes)
Frame   := u8:type u32:body_len u32:crc32(body) body                                   (9 + n bytes)
Trailer := u64:footer_offset [32]:merkle_root "CTRE" u32:reserved                       (48 bytes)
```

Header flags: `0x1 REDACTED`, `0x2 FORK`, `0x4 INCOMPLETE` (the recorder dropped events under the
`DropNewest` back-pressure policy; never set in the default lossless policy).

Frame types, in the order a writer emits them:

| type | name | body |
|---|---|---|
| `0x01` | DICT | `u8 dict_kind (1 = built-in v1, 2 = custom)` then custom dict bytes |
| `0x04` | PARENT | `[32] parent_root [32] prefix_root varint prefix_len varint parent_chunks [16] parent_trace_id lp(parent_path)` |
| `0x05` | META | `varint n` then n × `lp(key) lp(value)` |
| `0x02` | CHUNKS | `varint first_chunk varint count varint raw_len[count] ‖ zstd(concat(chunks))` |
| `0x03` | EVENTS | `varint first_step varint count varint raw_len ‖ zstd(block)` |
| `0x7F` | FOOTER | index, see below |

EVENTS block (before compression):

```
varint n_strings, n × lp(str)                 block-local string table (channel, name, handle)
then per event (step = first_step + i):
  zigzag(ts_ns - prev_ts)                     first event: prev_ts = 0
  u8 (kind << 2 | dir)
  varint channel_idx, varint name_idx, varint handle_idx
  zigzag(corr - prev_corr)
  varint n_chunks, n × zigzag(chunk_id - prev_chunk_id)
```

Each EVENTS block is self-contained (no state carried from the previous block), so any block can be
decoded alone: `get(step)` costs one binary search over the footer index and one block decode.

Payloads are cut into content-defined chunks (Gear hash, min 256 B, normal 1 KiB, max 8 KiB;
payloads ≤ 256 B are one chunk). Each chunk is identified by BLAKE3; a chunk already stored in this
file, or in the fork prefix of the parent, is referenced by its global id and not stored again.
Chunk ids are global across a fork chain: a child's first new chunk id is the parent's chunk count.

FOOTER body:

```
varint event_count (including fork prefix)   varint prefix_len
varint parent_chunks                          varint own_chunks
varint n_blocks,  n × (varint offset, varint first_step, varint count)
varint n_cframes, n × (varint offset, varint first_chunk, varint count)
```

Crash recovery: if the trailer is missing or its magic is wrong (process killed, disk full, stream
cut), the reader scans frames forward from byte 32 and keeps every frame whose CRC checks. The
recovered prefix is readable and verifiable (root is recomputed and reported as `recovered`).

## 4. Copy-on-write forks

`fork(parent, at=k)` writes a child file containing only `PARENT` + new frames. The child references
the parent's first `k` events and all chunks they use, so an ablation that branches at step 900 of a
1000-step run stores only the steps after 900. Reading a child opens the parent (path stored
relative to the child), checks the parent's Merkle root against the one recorded in `PARENT`, and
presents the concatenation. Forks can be chained.

Fork cost is O(prefix bytes) once: the prefix leaves are rehashed to seed the Merkle accumulator and
the prefix chunk ids are loaded for dedup. Measured numbers are in `BENCHMARKS.md`.

## 5. MCP 2026-07-28 semantics

The adapter assumes the stateless revision (no `initialize`, no `Mcp-Session-Id`):

* Every request is self-contained; replay matching keys on `method`, `params` and only
  `_meta["io.modelcontextprotocol/protocolVersion"]`. Other `_meta` keys (`traceparent`,
  `clientInfo`, `logLevel`, ...) and the JSON-RPC `id` are excluded from the key.
* Handles are server-minted values passed as ordinary tool arguments. ChronoTrace records them in the
  `handle` field (heuristic: argument keys named `handle`, `*_handle`, `*Handle`) so traces can be
  filtered and sketched by handle. No hidden session state is kept by the recorder or the replayer.
* `ctrace info` reports legacy-protocol signals (an `initialize` call, requests with no
  `protocolVersion` in `_meta`, `ping`).
* Replay divergence is reported as JSON-RPC error `-32010` (the implementation-defined range
  `-32000..-32019`; `-32020..-32099` is reserved by the spec).

## 6. Hot path

`Recorder` runs the writer on a background thread. Producers copy `channel‖name‖handle‖payload`
into one pooled buffer and push it on a bounded crossbeam channel; buffers come back through a return
channel, so steady state does no allocation. Back-pressure policy is `Block` (lossless, default) or
`DropNewest` (never blocks, counts drops, sets `INCOMPLETE`). The stdio proxy forwards each line
first and records it second.

Redaction runs inside the writer before chunking and hashing, so unredacted bytes never reach disk.
