//! Deterministic fault injection. The property under test: ChronoTrace never *silently* returns
//! content that differs from what was written.
mod common;
use chronotrace_core::fault::{self, Fault};
use chronotrace_core::replay::{parity_events, Mode, ReplayOutcome, Replayer};
use chronotrace_core::{Event, TraceReader, WriterOptions};
use common::*;

fn outcome(bytes: &[u8], original: &[Event], dir: &tempfile::TempDir) -> &'static str {
    let f = p(dir, "x.ctrace");
    std::fs::write(&f, bytes).unwrap();
    let Ok(r) = TraceReader::open(&f) else {
        return "detected:open";
    };
    let Ok(v) = r.verify() else {
        return "detected:verify-err";
    };
    let evs: Result<Vec<_>, _> = r.iter().collect();
    match evs {
        Err(_) => "detected:decode",
        Ok(evs) if !v.ok => {
            let _ = evs;
            "detected:verify"
        }
        Ok(evs) if evs == original => "harmless",
        Ok(evs) if v.recovered && original.starts_with(&evs) => "recovered-prefix",
        Ok(_) => "SILENT",
    }
}

#[test]
fn truncation_recovers_a_verified_prefix() {
    let d = tmp();
    let evs = synth(60, 20);
    let f = p(&d, "a.ctrace");
    write(
        &f,
        &evs,
        WriterOptions {
            block_events: 16,
            ..Default::default()
        },
    );
    let bytes = std::fs::read(&f).unwrap();
    for seed in 0..200 {
        let o = outcome(&fault::truncate_bytes(&bytes, seed), &evs, &d);
        assert!(
            o == "recovered-prefix" || o == "harmless",
            "seed {seed}: {o}"
        );
    }
}

#[test]
fn bit_flips_are_never_silent() {
    let d = tmp();
    let evs = synth(30, 21);
    let f = p(&d, "a.ctrace");
    write(
        &f,
        &evs,
        WriterOptions {
            block_events: 16,
            ..Default::default()
        },
    );
    let bytes = std::fs::read(&f).unwrap();
    for seed in 0..300 {
        let o = outcome(&fault::flip_bit(&bytes, seed), &evs, &d);
        assert_ne!(o, "SILENT", "seed {seed}");
    }
}

#[test]
fn swapped_frames_are_never_silent() {
    let d = tmp();
    let evs = synth(40, 22);
    let f = p(&d, "a.ctrace");
    write(
        &f,
        &evs,
        WriterOptions {
            block_events: 8,
            ..Default::default()
        },
    );
    let bytes = std::fs::read(&f).unwrap();
    for seed in 0..50 {
        let o = outcome(&fault::swap_frames(&bytes, seed).unwrap(), &evs, &d);
        assert_ne!(o, "SILENT", "seed {seed}");
    }
}

#[test]
fn crash_without_footer_is_readable() {
    let d = tmp();
    let evs = synth(30, 23);
    let f = p(&d, "crash.ctrace");
    let mut w = chronotrace_core::TraceWriter::create(
        &f,
        WriterOptions {
            block_events: 10,
            ..Default::default()
        },
    )
    .unwrap();
    for e in &evs {
        w.append(e.as_in()).unwrap();
    }
    w.abandon().unwrap();
    let r = TraceReader::open(&f).unwrap();
    assert!(r.is_recovered());
    assert_eq!(r.len(), evs.len() as u64);
    assert!(r.verify().unwrap().ok);
    assert_eq!(read_all(&f), evs);
}

#[test]
fn event_level_faults_are_detected_by_parity_and_strict_replay() {
    let evs = synth(40, 24);
    for (fault, expect_parity_diff) in [
        (Fault::Drop { p: 0.05 }, true),
        (Fault::Reorder { window: 4 }, true),
        (Fault::SchemaMismatch { p: 0.1 }, true),
        (
            Fault::ClockSkew {
                max_ns: 5_000_000_000,
            },
            false,
        ),
    ] {
        for seed in 0..10 {
            let (bad, affected) = fault::inject(&evs, fault, seed);
            if affected == 0 {
                continue;
            }
            let rep = parity_events(&evs, &bad);
            assert_eq!(
                !rep.identical, expect_parity_diff,
                "{fault:?} seed {seed}: {rep:?}"
            );
            if fault.name() == "clock_skew" {
                // timestamps are part of the Merkle leaf even though parity ignores them
                let ra: Vec<_> = evs.iter().map(|e| e.leaf_hash()).collect();
                let rb: Vec<_> = bad.iter().map(|e| e.leaf_hash()).collect();
                assert_ne!(ra, rb);
            }
        }
    }
    // strict replay of a schema-mismatched run diverges on the mutated request
    let (bad, _) = fault::inject(&evs, Fault::SchemaMismatch { p: 0.3 }, 3);
    let mut rp = Replayer::from_events(&evs, Mode::Strict);
    let mut diverged = false;
    for e in bad
        .iter()
        .filter(|e| e.channel == "mcp" && e.kind == chronotrace_core::Kind::Request)
    {
        if let ReplayOutcome::Divergence { .. } = rp.respond_mcp("mcp", &e.payload) {
            diverged = true;
            break;
        }
    }
    assert!(diverged);
}
