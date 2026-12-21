# Limitations

What ChronoTrace does not do, does not guarantee, or has not been tested against. If something here matters for your use, read the code it points to.

## Determinism

- **Replay is deterministic only for what passed through ChronoTrace.** A tool that writes a file, sends an email or reads the clock directly is not mocked. Replaying the agent will not repeat or undo those side effects, and the agent's own code may still read wall-clock time, random numbers or environment variables unless you route them through a `Cassette` (`Clock::Logical` exists for this).
- **Live LLM and tool APIs are not deterministic.** Recording captures one sample. Re-running *live* against the same provider can return different output even at temperature 0; ChronoTrace detects that divergence (`ctrace diff`, strict replay) but cannot prevent it.
- **Matching is semantic, not byte-exact.** Replay matches on channel, method, tool name and canonicalized params with the JSON-RPC `id` and every `_meta` key except `io.modelcontextprotocol/protocolVersion` removed (`mcp::normalize`); that includes `traceparent`, client info and log level. Two requests that differ only in an ignored field are treated as the same request. If your server depends on one of those fields, use `--channel` filtering or record it as a separate channel.
- **Handles are found by naming convention.** `mcp::find_handle` takes the first top-level argument named `handle` or ending in `_handle` / `Handle`. Servers that thread state through other fields (`cursor`, `taskId`, URIs) still replay correctly, since the field is part of the matched params, but `ctrace stats` will not count them as handles.
- **Identical requests are answered in recorded order.** If an agent sends the same request twice and the recorded replies differ, replay serves them first-recorded first. With concurrent requests that may not be the order the agent expects.

## MCP

- Targets the MCP `2026-07-28` changelog: no `initialize`, no sessions, `_meta` keys under `io.modelcontextprotocol/`, `server/discover`, required `resultType`. **Not validated against an official conformance suite**; none was run.
- Only the **stdio** transport is proxied by `ctrace record`. Streamable HTTP is not proxied; record those calls through a binding (`Cassette`) or import JSONL.
- Replay divergence returns JSON-RPC error `-32010`, inside the implementation-defined range (`-32000`..`-32019`). Another tool could use the same code.
- `ctrace info` lint flags a few pre-2026-07-28 patterns (an `initialize` handshake, `ping`, `logging/setLevel`, requests without `protocolVersion` in `_meta`). It is not a validator.

## OpenTelemetry

- The `gen_ai.*` semantic conventions are in **development** status (now maintained in `open-telemetry/semantic-conventions-genai`) and may change. The export follows the attributes as of December 2026 and has not been tested against a collector's schema validation.
- Content (`gen_ai.input.messages` etc.) is exported only with `--with-content`. Without it, spans carry metadata only.
- Export is OTLP/JSON to a file. There is no live OTLP exporter.

## Redaction

- **Detectors catch formats, not meaning.** Built-in detectors find emails, `Bearer` tokens, common API-key prefixes (`sk-`, `ghp_`, `AKIA`, `xoxb-`…) and Luhn-valid card numbers, plus any key you name. Names, addresses, free-text secrets, and keys in unknown formats are **not** detected. Use `--schema-lock-mcp` or a schema lock to keep only fields you list.
- **Pseudonyms are linkable.** Equal values map to equal tokens under the same secret. That is what makes redacted replay work, and it also means someone with the trace can tell that two events carried the same value. Use `--mask` when linkability is unacceptable; masked traces cannot replay requests whose matching fields were masked.
- **Redacted payloads are re-serialized JSON**, so they are not byte-identical to what was on the wire (key order is preserved; whitespace is not). Unredacted traces keep bytes exactly.
- **Replies are redacted too.** A replayed reply contains the tokens, not the original values. An agent that needs a real value from a reply will see a token.
- The secret never enters the trace; a fingerprint does. Lose the secret and the trace still reads and verifies, but redacted replay is refused.
- Payloads that are not JSON are scanned as text by the detectors only.

## Format and storage

- **Files you write stay readable.** Every later release must read v1 files with the same events and roots, enforced by committed fixtures (docs/STABILITY.md). What is *not* promised before 1.0: that new releases keep writing v1, or that APIs and CLI flags stay the same.
- **Fork cost is O(prefix).** A fork stores no copy of the prefix, but creating it re-reads the prefix to rebuild the Merkle accumulator and dedup map (8 ms at 824 events in one run). Forks of forks chain parent references; there is no compaction command yet.
- **Forks reference the parent by relative path and verify its root.** Moving the parent breaks the child until it is moved back; a changed parent is detected, not silently used.
- The reader caches up to 512 decompressed chunk frames. Memory use was not measured.
- Traces are not encrypted. Merkle roots give tamper evidence, not secrecy or signatures: anyone who can rewrite the whole file can recompute the root. Sign the root externally if you need authenticity.
- Recovery after a crash keeps the prefix up to the last complete frame. Events still in the writer's buffer at the time of the crash are lost (default block: 512 events or 1 MiB).

## Recorder

- The default backpressure policy **blocks** the caller when the queue is full. `--drop-on-full` drops events instead, counts them, and marks the trace `INCOMPLETE` (shown by `ctrace info`). Replay does not refuse an incomplete trace; strict replay will fail at the first request whose recording was dropped.
- One writer thread per trace. Throughput beyond that has not been measured.

## Approximate telemetry

- Count-Min, HyperLogLog and Bloom outputs are estimates with stated error bounds and are printed with `≈ … APPROXIMATE`. They are stored in separate `.ctsk` files that `ctrace info`, `verify` and `replay` refuse to open. Do not use them for billing, audits or replay decisions; use `ctrace stats --exact`.

## Benchmarks

- All workloads are synthetic (`chronotrace_core::synth`), and the chunking parameters were tuned on them. See [BENCHMARKS.md](BENCHMARKS.md) for the tuning history.
- The author's numbers come from one Windows laptop with uncontrolled background load; latencies varied 30–170% between runs.
- The replay-parity baseline (byte-exact JSONL lookup) was written for this repository. No existing replay tool has been benchmarked against.
- The built-in zstd dictionary currently makes traces 3–4% larger on both benchmark workloads.

## Platforms and bindings

- Fuzz targets need nightly Rust and libFuzzer, so they run on Linux and macOS, not on Windows MSVC.
- Python wheels are abi3 for CPython ≥ 3.9; PyPy is not built. Node binaries are built for x86_64/aarch64 Linux (glibc), macOS and x86_64 Windows; musl and Windows ARM are not.
- The bindings expose writing, reading, verification, forks, cassettes, parity and OTLP export. The stdio proxy and the bench suite are CLI-only.
