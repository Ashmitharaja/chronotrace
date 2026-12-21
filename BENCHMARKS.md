# Benchmarks

Every number here was produced by one of the commands below on the machine described. Rerun them on your own hardware before relying on any figure; the CI job publishes a fresh report from a GitHub-hosted Linux runner on every release.

| what | command | output |
|---|---|---|
| End-to-end suite + 18 pass/fail checks | `ctrace bench --verify --out-json bench-results/bench.json --out-md bench-results/bench.md` | JSON + Markdown |
| Microbenchmarks | `cargo bench -p chronotrace-core` then `python scripts/criterion_summary.py` | `bench-results/criterion.{json,md}` |
| CLI process timings | `scripts/hyperfine.sh target/release/ctrace` | `bench-results/hyperfine.{json,md}` |

**Machine for the numbers below**: Windows 11 Home (10.0.26100), x86_64, 12 logical CPUs, laptop on AC power, release build (`lto = "fat"`, `codegen-units = 1`), rustc 1.100.1 (MSVC). Not an isolated benchmark host: background load was not controlled. Linux and macOS numbers have not been measured by the author yet.

## Run-to-run variance

Two full runs of `ctrace bench --verify` on the same build, minutes apart:

| metric | run A | run B |
|---|---|---|
| write throughput (ev/s) | 67,705 | 50,328 |
| read throughput (ev/s) | 206,714 | 148,261 |
| proxy round trip direct p50 / p99 (µs) | 18 / 55 | 49 / 130 |
| proxy round trip via `ctrace record` p50 / p99 (µs) | 36 / 109 | 78.8 / 217 |
| fork at 50% (ms) | 5.76 | 8.20 |
| `ctrace version` process start (ms) | 6.0 | 9.4 |

Timings moved by 30–170% between runs on this laptop. Treat single-run latency numbers as order of magnitude only. Sizes, parity rates and fault outcomes are deterministic and did not change.

## Size (deterministic)

Synthetic agent workloads from `chronotrace_core::synth` (seeded; `ctrace gen` writes the same data as JSONL):

- **agent_loop_redundant**: 400 turns; each LLM request resends a growing context of up to 24 prior messages, as chat-completion APIs require. This is where content-defined dedup matters.
- **low_redundancy**: the same calls with fresh context per turn.

Bytes per event:

| workload | events | JSONL | JSONL + zstd-3 | JSONL + zstd-19 | **ctrace (default)** | ctrace, no dict | ctrace, no chunking | ctrace zstd-19 |
|---|---|---|---|---|---|---|---|---|
| agent_loop_redundant | 1649 | 7198 | 182 | 142 | **178** | 172 | 217 | 157 |
| low_redundancy | 1634 | 1203 | 164 | 129 | **163** | 157 | 161 | 147 |

What this does and does not show:

- ctrace is **40.5x smaller than raw JSONL** on the redundant workload and 7.4x on the other.
- Against **JSONL piped through zstd** it is only **1–2% smaller** at the same level (3), and **larger than JSONL + zstd-19** (142 vs 178 B). A large-window compressor already removes most of the repeated context. What ctrace adds over `jsonl | zstd` is random access by step, per-event integrity, forks without copying, and replay indexes, not a big size win.
- **The built-in dictionary costs 3–4%** on both workloads (178 vs 172, 163 vs 157). It was meant to help short traces; that has not been measured, and the default may change to no dictionary.
- **Chunking parameters were tuned on these synthetic workloads.** The first version, with larger chunks and smaller compression blocks, came out larger than JSONL + zstd-3 on the redundant workload (205 vs 174 B/event, 0.85x). A small grid search then picked 256 B / 1 KiB / 8 KiB chunks with 1 MiB blocks. Real agent traffic may behave differently; `ctrace info` reports the dedup ratio on your own traces.

## Throughput, cold start, fork (run B)

| write | read | verify |
|---|---|---|
| 50,328 ev/s (354 MB/s raw payload) | 148,261 ev/s (1,044 MB/s) | 167,180 ev/s |

| open + get(last event), in process | `ctrace version` | `ctrace info` |
|---|---|---|
| 0.24 ms | 9.4 ms | 16.5 ms |

| fork at step (of 1649) | latency | child file before appending |
|---|---|---|
| 164 | 2.4 ms | 280 B |
| 824 | 8.2 ms | 280 B |
| 1484 | 13.8 ms | 280 B |

Fork latency grows with the prefix length: the writer re-reads the prefix to rebuild the Merkle accumulator and dedup map. It does not copy the prefix.

## Proxy overhead (run B)

2000 sequential `tools/call` round trips through a deterministic stdio MCP echo server (`ctrace _echo`), after 100 warm-up requests:

| | p50 | p95 | p99 |
|---|---|---|---|
| direct | 49.0 µs | 84.6 µs | 130 µs |
| via `ctrace record` | 78.8 µs | 149 µs | 217 µs |
| difference | 29.8 µs | 64.8 µs | 86.7 µs |

The difference row subtracts percentiles; it is not a percentile of per-request differences. Most of it is one extra process hop and pipe pair, which any stdio proxy pays. The echo server answers in microseconds, so this is the worst case for relative overhead; against a real tool or LLM call (milliseconds to seconds) it is negligible. Run A measured 18 µs added at p50.

## Replay parity

30 seeded runs, 900 requests. Each rerun issues the same calls with new JSON-RPC ids and a new `traceparent`, which is what a real rerun of an agent looks like.

| harness | requests answered with the recorded result |
|---|---|
| ChronoTrace strict replay | 900 / 900 (100%) |
| naive byte-exact JSONL lookup | 0 / 900 (0%) |

The baseline is written by us (`bench.rs`) to show why matching must ignore ids and volatile `_meta`. It is not a comparison with any existing record/replay tool; none has been benchmarked here.

Also checked: `ctrace replay` served 500/500 stdio replies byte-identical to the recording.

## Fault injection

Deterministic (seeded) faults. "Silent" means corrupted data read back as valid; it must be 0.

| fault | trials | outcome |
|---|---|---|
| truncate file at random offset | 150 | 149 recovered a valid prefix, 1 harmless, 0 silent |
| flip one random bit | 150 | 149 detected (CRC, hash or Merkle), 1 harmless, 0 silent |
| swap two frames | 150 | 150 detected |
| drop events | 30 | 30 flagged by semantic parity, 30 root changes |
| reorder events | 30 | 30 flagged, 30 root changes |
| schema mismatch (renamed fields) | 30 | 30 flagged, 30 root changes |
| clock skew | 30 | 0 flagged by parity (by design: timestamps are not semantics), 30 root changes |

"Harmless" means every event still read back bit-identical to the original, so the damage hit bytes that carry no event data. The bench does not record where those single cases landed.

## Sketches (approximate, never ground truth)

| quantity | exact | estimate | relative error |
|---|---|---|---|
| distinct handles | 104 | 105.3 | 1.3% |
| distinct calls | 1600 | 1611 | 0.7% |
| HLL, 1M distinct items | 1,000,000 | 999,198 | 0.08% (95% bound 3.2%) |

A sketch file for the whole trace is 18,477 bytes.

## Microbenchmarks (Criterion, 2 s measurement, run B machine)

| benchmark | median | throughput |
|---|---|---|
| varint encode+decode, 1024 values | 4.47 µs | 229 M values/s |
| content-defined chunking | 311 µs | 2.29 GiB/s |
| BLAKE3 | 176 µs | 4.06 GiB/s |
| Merkle push, 4096 leaves | 555 µs | 7.4 M leaves/s |
| MCP classify (one `tools/call` request) | 2.13 µs | |
| replay match key | 3.65 µs | |
| redaction, clean payload | 11.1 µs | |
| redaction, payload with secrets | 9.7 µs | |
| write 100 turns, default | 11.0 ms | 245 MiB/s |
| write 100 turns, no chunking | 7.7 ms | 350 MiB/s |
| read all events | 0.89 ms | 2.94 GiB/s |
| verify | 2.28 ms | 1.15 GiB/s |
| open + get last | 0.50 ms | |
| fork at half | 2.67 ms | |
| recorder enqueue (hot path, per call) | 1.85 µs | 540 k calls/s |

Redaction at ~10 µs per payload is the most expensive per-event step; it runs on the writer side, before the payload reaches disk. It parses JSON, including JSON nested inside strings, so that secrets cannot slip through stringified bodies.

## What is not benchmarked

- Real MCP servers or real LLM traffic: all workloads are synthetic.
- Other replay tools (VCR-style cassettes, LangSmith, OTel collectors): no head-to-head numbers exist here, so none are claimed.
- Linux, macOS, ARM: not yet measured by the author. CI runs `ctrace bench --verify --quick` on all three OSes as a correctness gate, not as a timing source.
- Memory use: not measured. The reader keeps an LRU of up to 512 decompressed chunk frames.
- Concurrency beyond the single-writer recorder thread.
