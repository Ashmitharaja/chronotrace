//! Arbitrary bytes as a trace file: open/verify/read must return Ok or Err, never panic or hang.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let dir = std::env::temp_dir().join(format!("ctrace-fuzz-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join("in.ctrace");
    if std::fs::write(&p, data).is_err() {
        return;
    }
    if let Ok(r) = chronotrace_core::TraceReader::open(&p) {
        let _ = r.verify();
        let n = r.len().min(64);
        let _ = r.events(0..n);
        let _ = r.get(r.len().saturating_sub(1));
    }
});
