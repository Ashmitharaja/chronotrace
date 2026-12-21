//! Criterion microbenchmarks. Run: `cargo bench -p chronotrace-core`
//! Machine-readable output lands in target/criterion/**/new/estimates.json;
//! `scripts/criterion_summary.py` turns it into JSON + Markdown.
use chronotrace_core::cdc;
use chronotrace_core::hash::{hash, MerkleAcc};
use chronotrace_core::recorder::{Backpressure, Recorder};
use chronotrace_core::redact::Redactor;
use chronotrace_core::synth::{agent_run, SynthConfig};
use chronotrace_core::varint;
use chronotrace_core::{mcp, Dir, Kind, TraceReader, TraceWriter, WriterOptions};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use std::hint::black_box;

fn primitives(c: &mut Criterion) {
    let mut g = c.benchmark_group("primitives");
    let vals: Vec<u64> = (0..1024u64)
        .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (i % 64))
        .collect();
    g.throughput(Throughput::Elements(vals.len() as u64));
    g.bench_function("varint_encode_decode_1024", |b| {
        let mut buf = Vec::with_capacity(10 * 1024);
        b.iter(|| {
            buf.clear();
            for &v in &vals {
                varint::put_u64(&mut buf, v);
            }
            let mut p = 0;
            let mut s = 0u64;
            while p < buf.len() {
                s = s.wrapping_add(varint::get_u64(&buf, &mut p).unwrap());
            }
            black_box(s)
        })
    });
    let data: Vec<u8> = agent_run(SynthConfig {
        turns: 30,
        ..Default::default()
    })
    .into_iter()
    .flat_map(|e| e.payload)
    .collect();
    g.throughput(Throughput::Bytes(data.len() as u64));
    g.bench_function("cdc_chunking", |b| {
        b.iter(|| black_box(cdc::chunks(&data).count()))
    });
    g.bench_function("blake3_hash", |b| b.iter(|| black_box(hash(&data))));
    g.throughput(Throughput::Elements(4096));
    g.bench_function("merkle_push_4096", |b| {
        let leaves: Vec<_> = (0..4096u32).map(|i| hash(&i.to_le_bytes())).collect();
        b.iter(|| {
            let mut acc = MerkleAcc::new();
            for l in &leaves {
                acc.push(*l);
            }
            black_box(acc.root())
        })
    });
    g.finish();
}

fn mcp_and_redaction(c: &mut Criterion) {
    let mut g = c.benchmark_group("mcp");
    let req = br#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"search_docs","arguments":{"query":"replay determinism","limit":10,"handle":"h_00ff"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","traceparent":"00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01"}}}"#;
    g.throughput(Throughput::Bytes(req.len() as u64));
    g.bench_function("classify", |b| {
        b.iter(|| black_box(mcp::parse(black_box(req))))
    });
    g.bench_function("match_key", |b| {
        b.iter(|| {
            black_box(mcp::match_key(
                "mcp",
                "tools/call:search_docs",
                black_box(req),
            ))
        })
    });
    let r = Redactor::pseudonymize(b"bench");
    g.bench_function("redact_clean_payload", |b| {
        b.iter(|| black_box(r.apply(black_box(req))))
    });
    let dirty = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"x","arguments":{"api_key":"sk-ant-0123456789abcdefghij","note":"mail me at jane@example.com"}}}"#;
    g.bench_function("redact_dirty_payload", |b| {
        b.iter(|| black_box(r.apply(black_box(dirty))))
    });
    g.finish();
}

fn trace_io(c: &mut Criterion) {
    let evs = agent_run(SynthConfig {
        turns: 100,
        ..Default::default()
    });
    let raw: usize = evs.iter().map(|e| e.payload.len()).sum();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bench.ctrace");
    let mut g = c.benchmark_group("trace");
    g.sample_size(20);
    g.throughput(Throughput::Bytes(raw as u64));
    for (name, opts) in [
        ("default", WriterOptions::default()),
        (
            "no_chunking",
            WriterOptions {
                chunking: false,
                ..Default::default()
            },
        ),
    ] {
        g.bench_with_input(BenchmarkId::new("write", name), &opts, |b, opts| {
            b.iter(|| {
                let mut w = TraceWriter::create(&path, opts.clone()).unwrap();
                for e in &evs {
                    w.append(e.as_in()).unwrap();
                }
                black_box(w.finish().unwrap())
            })
        });
    }
    {
        let mut w = TraceWriter::create(&path, WriterOptions::default()).unwrap();
        for e in &evs {
            w.append(e.as_in()).unwrap();
        }
        w.finish().unwrap();
    }
    g.bench_function("read_all", |b| {
        b.iter(|| {
            let r = TraceReader::open(&path).unwrap();
            let mut n = 0usize;
            r.visit(0..r.len(), &mut |e| {
                n += e.payload.len();
                Ok(())
            })
            .unwrap();
            black_box(n)
        })
    });
    g.bench_function("verify", |b| {
        b.iter(|| black_box(TraceReader::open(&path).unwrap().verify().unwrap().ok))
    });
    g.throughput(Throughput::Elements(1));
    g.bench_function("open_and_get_last", |b| {
        b.iter(|| {
            let r = TraceReader::open(&path).unwrap();
            black_box(r.get(r.len() - 1).unwrap())
        })
    });
    let child = dir.path().join("child.ctrace");
    let n = evs.len() as u64;
    g.bench_function("fork_at_half", |b| {
        b.iter(|| {
            black_box(
                TraceWriter::fork(&path, n / 2, &child, WriterOptions::default())
                    .unwrap()
                    .finish()
                    .unwrap(),
            )
        })
    });
    g.finish();
}

fn recorder_hot_path(c: &mut Criterion) {
    let dir = tempfile::tempdir().unwrap();
    let payload = br#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"search_docs","arguments":{"query":"replay determinism","limit":10}}}"#;
    let mut g = c.benchmark_group("recorder");
    g.throughput(Throughput::Elements(1));
    let rec = Recorder::spawn(
        TraceWriter::create(dir.path().join("hot.ctrace"), WriterOptions::default()).unwrap(),
        1 << 16,
        Backpressure::Block,
    );
    g.bench_function("record_call_latency", |b| {
        b.iter(|| {
            black_box(rec.record(
                Kind::Request,
                Dir::ClientToServer,
                "mcp",
                "tools/call:search_docs",
                1,
                "",
                payload,
            ))
        })
    });
    g.finish();
    rec.finish().unwrap();
}

criterion_group!(
    benches,
    primitives,
    mcp_and_redaction,
    trace_io,
    recorder_hot_path
);
criterion_main!(benches);
