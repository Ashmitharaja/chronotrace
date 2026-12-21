# Changelog

All notable changes are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [Semantic Versioning](https://semver.org/). Before 1.0, APIs and CLI flags may change in a minor release, but files you have written stay readable; see docs/STABILITY.md.

## [Unreleased]

### Added
- docs/STABILITY.md: what stays compatible across releases, and what 1.0 requires.
- Format compatibility tests that read committed v1 fixture files (plain, redacted, custom dictionary, fork, crash-truncated, sketch).
- Nightly fuzz workflow: each target for 60 minutes, with the corpus kept between nights.

### Changed
- The Python package is published on PyPI as `chronotrace-ai` (`import chronotrace` is unchanged).
- `.ctsk` sketch files: the reader now checks the version field and rejects unknown versions.

### Fixed
- Text redaction runs until nothing new is detected, so redacting twice gives the same result (found by fuzzing).
- A corrupt sketch file could request a table larger than the file and exhaust memory (found by fuzzing).


## [0.1.0] - 2026-12-21

First release.

- Wire format v1: CRC-checked frames, content-defined chunk dedup (BLAKE3), zstd blocks with an optional dictionary, delta/varint event metadata, RFC 6962-style Merkle root, crash recovery to the last complete frame, copy-on-write forks.
- `ctrace` CLI: `record` (stdio MCP proxy), `replay`, `import`/`export` (JSONL, OTLP/JSON), `info`, `verify`, `log`, `show`, `fork`, `diff`, `stats`, `drift`, `dict train`, `gen`, `bench --verify`.
- MCP 2026-07-28 semantics: stateless matching that ignores JSON-RPC ids and volatile `_meta`; replay divergence returns JSON-RPC error -32010.
- Redaction before disk: keyed BLAKE3 pseudonyms or masking, schema locks, detectors for emails, bearer tokens, API-key prefixes and card numbers, recursive scanning of JSON inside strings. Redacted traces replay with the same secret.
- Approximate telemetry kept apart from replay: Count-Min, HyperLogLog and Bloom sketches in separate `.ctsk` files.
- Python (PyO3, abi3) and Node (napi-rs) bindings; a shared golden Merkle root is checked in Rust, Python and Node tests.
- Benchmarks and verification: 18-check `ctrace bench --verify`, Criterion microbenchmarks, hyperfine script, property tests, fault injection, golden tests, cargo-fuzz targets.

[Unreleased]: https://github.com/Ashmitharaja/chronotrace/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/Ashmitharaja/chronotrace/releases/tag/v0.1.0
