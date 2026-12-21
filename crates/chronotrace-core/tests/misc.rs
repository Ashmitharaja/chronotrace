mod common;
use chronotrace_core::approx::{drift, TraceSketch};
use chronotrace_core::otel::{export, OtelOptions};
use chronotrace_core::recorder::{Backpressure, Recorder};
use chronotrace_core::{Dir, Kind, TraceReader, TraceWriter, WriterOptions};
use common::*;
use std::sync::Arc;

#[test]
fn recorder_from_many_threads_is_lossless() {
    let d = tmp();
    let f = p(&d, "rec.ctrace");
    let rec = Arc::new(Recorder::spawn(
        TraceWriter::create(&f, WriterOptions::default()).unwrap(),
        64,
        Backpressure::Block,
    ));
    let threads: Vec<_> = (0..4u64)
        .map(|t| {
            let rec = rec.clone();
            std::thread::spawn(move || {
                for i in 0..2500u64 {
                    let payload = format!("{{\"thread\":{t},\"i\":{i}}}");
                    assert!(rec.record(
                        Kind::Notification,
                        Dir::Internal,
                        "bench",
                        "tick",
                        t * 10_000 + i,
                        "",
                        payload.as_bytes()
                    ));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let (s, dropped) = Arc::try_unwrap(rec).unwrap().finish().unwrap();
    assert_eq!((s.events, dropped), (10_000, 0));
    let r = TraceReader::open(&f).unwrap();
    assert!(r.verify().unwrap().ok);
    let mut seen: Vec<u64> = r.iter().map(|e| e.unwrap().corr).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 10_000);
}

#[test]
fn otel_export_has_genai_attributes() {
    let d = tmp();
    let evs = synth(20, 40);
    let f = p(&d, "o.ctrace");
    write(&f, &evs, WriterOptions::default());
    let v = export(&TraceReader::open(&f).unwrap(), &OtelOptions::default()).unwrap();
    let spans = v["resourceSpans"][0]["scopeSpans"][0]["spans"]
        .as_array()
        .unwrap();
    let pairs = evs.iter().filter(|e| e.kind == Kind::Request).count();
    assert_eq!(spans.len(), pairs);
    let s = serde_json::to_string(&v).unwrap();
    for key in [
        "gen_ai.operation.name",
        "gen_ai.tool.name",
        "gen_ai.usage.input_tokens",
        "gen_ai.provider.name",
        "mcp.method.name",
        "mcp.protocol.version",
    ] {
        assert!(s.contains(key), "missing {key}");
    }
    assert!(
        !s.contains("gen_ai.input.messages"),
        "content must be opt-in"
    );
}

#[test]
fn sketches_are_close_to_exact_counts() {
    let evs = synth(300, 41);
    let s = TraceSketch::from_events(&evs);
    let exact_handles: std::collections::HashSet<_> = evs
        .iter()
        .filter(|e| !e.handle.is_empty())
        .map(|e| e.handle.clone())
        .collect();
    let est = s.distinct_handles.estimate();
    assert!(
        (est.estimate - exact_handles.len() as f64).abs() <= est.error_bound.max(2.0),
        "{est} vs {}",
        exact_handles.len()
    );
    let same = drift(&s, &s);
    assert!(same.call_jaccard.estimate > 0.99);
    let other = TraceSketch::from_events(&synth(300, 999));
    assert!(drift(&s, &other).call_jaccard.estimate < 0.5);
}
