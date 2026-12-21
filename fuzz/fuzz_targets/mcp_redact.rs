//! MCP classification, matching keys and redaction on arbitrary payloads.
//! Invariant: redaction is idempotent on its own output.
#![no_main]
use chronotrace_core::{mcp, redact::Redactor};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = mcp::parse(data);
    let _ = mcp::match_key("mcp", "x", data);
    let r = Redactor::pseudonymize(b"fuzz");
    let once = r.apply(data).into_owned();
    let twice = r.apply(&once).into_owned();
    assert_eq!(once, twice, "redaction must be idempotent");
});
