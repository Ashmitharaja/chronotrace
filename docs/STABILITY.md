# Stability policy

ChronoTrace is at **0.x**. This page says what you can rely on today, what may still change, and what
changes once 1.0 ships. Where a promise is enforced by a test, the test is named.

## Summary

| Surface | Before 1.0 (now) | From 1.0 |
|---|---|---|
| `.ctrace` files you have already written | **Always readable** by every later release | Same |
| `.ctsk` sketch files | Always readable by every later release | Same |
| Merkle root of a given event sequence | Stable within format v1 | Stable within a format version |
| Redaction tokens (`ct-h:…`) for a given key | Stable | Stable |
| `ctrace` commands, flags, exit codes | May change in a minor release (0.x → 0.y), listed in CHANGELOG | SemVer: only in a major release |
| Rust API (`chronotrace-core`) | May change in a minor release | SemVer; only the items listed under *Rust API* below |
| Python (`chronotrace-ai`) and Node (`chronotrace`) APIs | May change in a minor release | SemVer |
| OpenTelemetry attribute names | Follow upstream `gen_ai` conventions, which are still in development | Same (see below) |
| MCP protocol version | 2026-07-28 | New versions added; old ones kept for at least one major release |

## 1. File formats

This is the strictest promise, because traces outlive the program that wrote them.

**Reading never breaks.** A `.ctrace` or `.ctsk` file written by any released version stays readable,
with the same events and the same Merkle root, by every later release. This holds before 1.0 too.

*Enforced by* `crates/chronotrace-core/tests/format_compat.rs`. It reads files committed in
`tests/fixtures/v1/`, written by 0.1.0: a plain trace, a redacted trace without a dictionary, a trace
with a custom dictionary, a copy-on-write fork, a crash-truncated file without its trailer, and a
sketch. It checks every event and every root. These fixtures are never regenerated. If that test
fails, the change breaks existing users' files and must not be released.

**Versions on disk.** Each file starts with a magic number and a little-endian `u16` version:

| File | Magic | Version field | Current |
|---|---|---|---|
| Trace | `CTRC` | bytes 4..6 | 1 (`wire::VERSION`) |
| Sketch | `CTSK` | bytes 4..6 | 1 (`wire::SKETCH_VERSION`) |

A reader rejects a version it does not know with `unsupported format version N`, and never guesses.

**What may change within version 1** (additive only, old readers keep working):

- New frame types. Readers skip frame types they do not know. A new frame must come after the
  DICT / PARENT / META frames at the start of the file, because the reader stops reading that
  opening section at the first frame type it does not recognise.
- New META keys. Readers ignore keys they do not use.
- New header flag bits. Bits 0x1 (redacted), 0x2 (fork) and 0x4 (incomplete) are taken. A new bit
  must be safe to ignore; if ignoring it would make a reader return wrong data, it needs version 2.

**What needs a new version (2):** any change to the header layout, frame header, existing frame
bodies, varint encoding, chunking boundaries recorded in the file, the built-in dictionary, or the
event leaf encoding that feeds the Merkle root. When that happens:

1. The writer writes version 2; the reader keeps full support for version 1.
2. New fixtures go in `tests/fixtures/v2/`; the `v1` folder and its tests stay.
3. CHANGELOG.md says so under a **Format** heading, and `ctrace` gains an upgrade command if one is
   useful.
4. Writing the old version is not guaranteed. Files written by a newer release may not open in an
   older one.

**Pinned values** (`tests/golden.rs`): the root of a fixed synthetic trace, the cross-language root
that Rust, Python and Node must agree on, the BLAKE3 hash of the built-in dictionary, and a fixed
redaction token. A change to any of them is a format change.

**Forks** store the path to their parent relative to the child, plus the parent's Merkle root. A
fork opens only while its parent exists unchanged at that relative path. Moving both files together
is fine; editing or replacing the parent makes the fork unreadable by design.

## 2. Redaction tokens

With the same key, the same secret always becomes the same token (`ct-h:` followed by 16 hex
characters), across releases and languages, so redacted traces from different runs still line up.
*Enforced by* `golden.rs::redaction_tokens_are_stable`.

What is **not** stable: which strings get detected. Detectors will be added and improved, so a later
release may redact text that an earlier one left alone. Redaction runs before data reaches disk, so
this never changes files you already have. Detection is pattern based and can miss secrets; see
LIMITATIONS.md.

## 3. Command line (`ctrace`)

Exit codes:

| Code | Meaning |
|---|---|
| 0 | Success |
| 1 | Error, `verify` found a problem, or `diff` found a difference |
| 2 | No command given |
| 3 | `replay` saw at least one divergence |

Before 1.0, commands and flags may be renamed or removed in a minor release, always listed in
CHANGELOG.md. From 1.0, removing or changing the meaning of a command, flag or exit code needs a
major release; new commands and flags may arrive in minor releases. Human-readable output (tables,
messages) is not part of the contract. JSON output (`--json`, `bench-report.json`) is: fields may be
added, but not removed or renamed, without a major release.

## 4. Library APIs

**Rust.** `chronotrace-core` exposes many modules publicly so the CLI, bindings and benchmarks can
use them. From 1.0 the stable API is the items re-exported at the crate root (`TraceWriter`,
`WriterOptions`, `TraceReader`, `Event`, `EventIn`, `Kind`, `Dir`, `Hash`, `Error`), plus
`replay`, `redact::Redactor`, `approx` and `otel`. The other modules (`wire`, `varint`, `cdc`, `codec`,
`hash`, `fault`, `synth`, `jsonl`, `recorder`, `mcp`) may change in a minor release; they will be
marked `#[doc(hidden)]` or made private before 1.0.

**Minimum Rust version** (MSRV): 1.85, tested in CI. Raising it is allowed in a minor release and is
listed in CHANGELOG.md.

**Python and Node.** Everything documented in the README is public. Names starting with `_` (for
example the Python `chronotrace._native` module) are internal. Error messages begin with
`CHRONOTRACE_DIVERGENCE` or `CHRONOTRACE_ERROR`; those prefixes are stable, and the text after them
is not.

**Versions.** The Rust crates, the Python package and the Node package are released together with
the same version number.

## 5. OpenTelemetry export

`ctrace export --format otlp` uses the OpenTelemetry `gen_ai` semantic conventions, which upstream
still marks as *development*. When upstream renames an attribute, ChronoTrace follows in a minor
release and says so in CHANGELOG.md. `chronotrace.*` attributes are ChronoTrace's own and follow
the CLI rules above.

## 6. MCP protocol versions

ChronoTrace implements MCP 2026-07-28 (`mcp::PROTOCOL_VERSION`). Support for newer protocol versions
is added in minor releases. From 1.0, support for an older protocol version is removed only in a
major release.

## 7. What 1.0 requires

1.0 ships when all of these are true. Until then, treat ChronoTrace as beta.

- External users have run it on real agent workloads, and the issues they found are fixed.
- The nightly fuzz workflow (`.github/workflows/fuzz-nightly.yml`) has run for at least 30
  consecutive nights with no new findings.
- Someone other than the author has reviewed the redaction code and the file format.
- The internal Rust modules listed in section 4 are hidden.
- The benchmarks have been reproduced on at least one machine other than the author's.

## Reporting a break

If a release cannot read a file an earlier release wrote, that is a bug of the highest priority.
Open an issue with the file (redacted if needed) and the versions involved.
