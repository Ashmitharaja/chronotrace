# ChronoTrace

Deterministic record, replay and time travel for AI agents and multi-step inference.

ChronoTrace sits between an agent and its tools (MCP servers, LLM APIs, anything with a request and a response), writes every message into a compact, tamper-evident binary trace, and later plays those messages back so the same run can be reproduced without live calls, inspected step by step, forked at any point and compared with other runs.

- **Rust core** (`chronotrace-core`), a single **`ctrace` CLI** with no runtime dependencies, thin **Python** and **TypeScript** bindings.
- **MCP `2026-07-28` semantics**: stateless requests, explicit handles, `_meta` routing; no hidden session state is assumed or invented.
- **Bit-exact replay** is kept apart from **approximate telemetry**: sketches (Count-Min, HyperLogLog, Bloom) live in separate `.ctsk` files, are labelled `APPROXIMATE` everywhere they are printed, and are never read as a trace.
- **OpenTelemetry**: exports OTLP/JSON spans with `gen_ai.*` and `mcp.*` attributes next to the binary trace.

Every performance number in this repository comes from a command you can run; see [BENCHMARKS.md](BENCHMARKS.md). What it does not do is in [LIMITATIONS.md](LIMITATIONS.md).

## Install

```sh
cargo install ctrace            # CLI
pip install chronotrace-ai      # Python >= 3.9 (abi3 wheels); then `import chronotrace`
npm install chronotrace         # Node >= 18 (prebuilt N-API binaries)
docker run --rm -v "$PWD:/w" -w /w ghcr.io/ashmitharaja/chronotrace:latest version
```

## 60-second check

```sh
ctrace bench --verify
```

Runs 18 checks (golden Merkle root, round trips, forks, a real stdio proxy, replay parity, fault injection, sketch error bounds), prints measured sizes and latencies, and exits non-zero if any check fails. About 10 s in a release build on a laptop. `--quick` is smaller still; `--out-json` / `--out-md` write the report.

## Record and replay an MCP server

```sh
# Record: ctrace proxies stdio and writes every JSON-RPC message
ctrace record -o run.ctrace -- npx -y @modelcontextprotocol/server-everything

# Replay: ctrace acts as the server, answering from the trace; no process is started
ctrace replay run.ctrace            # strict: any unrecorded request is a JSON-RPC error -32010
ctrace replay run.ctrace --lenient  # skip unmatched requests instead of failing

# Inspect and time travel
ctrace info run.ctrace              # sizes, dedup ratio, MCP 2026-07-28 lint
ctrace verify run.ctrace            # recompute every leaf hash and the Merkle root
ctrace log run.ctrace --from 40 --to 60
ctrace show run.ctrace --step 52

# Branch at step 52 and try something else (copy-on-write: the child shares the prefix)
ctrace fork run.ctrace --at 52 -o alt.ctrace --append alt-tail.jsonl
ctrace diff run.ctrace alt.ctrace   # semantic parity; ignores ids, timestamps, volatile _meta

# Interop
ctrace export run.ctrace --format otlp -o spans.json
ctrace export run.ctrace --format jsonl -o run.jsonl   # round-trips byte-identically
ctrace import run.jsonl -o again.ctrace
```

Redaction happens before anything reaches disk:

```sh
CTRACE_REDACT_SECRET=$(openssl rand -hex 32) \
  ctrace record --redact --redact-keys customer_id,ssn -o run.ctrace -- ./my-server
```

Values are replaced by keyed BLAKE3 pseudonyms (`ct-h:4691cf54f0b13840`): equal inputs give equal tokens, so replay still matches. Replaying a redacted trace needs the same secret, and a wrong secret is rejected.

## Python

```python
import chronotrace as ct

with ct.Cassette.record("llm.ctrace") as cas:   # runs the real call and stores both sides
    reply = cas.call("llm:anthropic", "messages", request_bytes, lambda: real_client(request_bytes))

with ct.Cassette.replay("llm.ctrace") as cas:   # never calls fn; DivergenceError on a mismatch
    reply = cas.call("llm:anthropic", "messages", request_bytes, lambda: real_client(request_bytes))

r = ct.TraceReader("llm.ctrace")
print(len(r), r.verify()["ok"], r.get(3)["payload"])
```

## TypeScript

```ts
import { TraceWriter, TraceReader, Cassette } from 'chronotrace'

const w = new TraceWriter('run.ctrace', { secret: Buffer.from(process.env.KEY!) })
w.append('request', 'mcp', 'tools/call:search', Buffer.from(json), { corr: 1 })
console.log(w.finish().root)

const cas = Cassette.replay('run.ctrace')       // throws CHRONOTRACE_DIVERGENCE on a mismatch
```

The same three events written from Rust, Python and Node produce the same Merkle root; a test in each language pins it.

## How it works

One `.ctrace` file is a header, a series of CRC-checked frames and a trailer. Payloads are split by content-defined chunking (Gear hash, 256 B / 1 KiB / 8 KiB) and stored once per distinct BLAKE3 hash, so repeated context across agent turns costs a reference instead of a copy. Event metadata is delta- and varint-encoded, blocks are zstd-compressed, and every event is a leaf of an RFC 6962-style Merkle tree whose root is in the trailer. A crash leaves a readable prefix: the reader scans frames forward and stops at the first bad CRC. A fork stores only a parent reference plus its own events.

Full format and module boundaries: [docs/DESIGN.md](docs/DESIGN.md). What stays compatible across releases: [docs/STABILITY.md](docs/STABILITY.md).

## Repository layout

```
crates/chronotrace-core   format, writer/reader, replay engine, MCP, redaction, sketches, OTel
crates/ctrace             CLI, stdio proxy, bench/verify suite
crates/chronotrace-py     PyO3 binding (maturin, abi3)
crates/chronotrace-node   napi-rs binding
fuzz/                     cargo-fuzz targets (reader, wire decoders, MCP + redaction)
scripts/                  hyperfine and Criterion summary scripts
docs/                     design, release runbook
```

## Development

```sh
cargo test --workspace                     # unit, property, golden, fault and CLI tests
cargo bench -p chronotrace-core            # Criterion microbenchmarks
python scripts/criterion_summary.py        # -> bench-results/criterion.{json,md}
scripts/hyperfine.sh target/release/ctrace # -> bench-results/hyperfine.{json,md}
cargo +nightly fuzz run reader             # Linux/macOS
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
