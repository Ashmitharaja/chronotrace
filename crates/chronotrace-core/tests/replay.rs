mod common;
use chronotrace_core::codec::DictChoice;
use chronotrace_core::replay::{parity, Cassette, Clock, Mode, ReplayOutcome, Replayer};
use chronotrace_core::{Error, Kind, TraceReader, WriterOptions};
use common::*;

#[test]
fn mcp_replay_returns_recorded_bytes() {
    let d = tmp();
    let evs = synth(50, 30);
    let f = p(&d, "a.ctrace");
    write(&f, &evs, WriterOptions::default());
    let r = TraceReader::open(&f).unwrap();
    let mut rp = Replayer::from_reader(&r, Some("mcp"), Mode::Strict).unwrap();
    let mut answered = 0;
    for (i, e) in evs.iter().enumerate() {
        if e.channel != "mcp" || e.kind != Kind::Request {
            continue;
        }
        let ReplayOutcome::Reply(msgs) = rp.respond_mcp("mcp", &e.payload) else {
            panic!("diverged at {i}")
        };
        let want = evs[i + 1..]
            .iter()
            .find(|x| x.corr == e.corr && matches!(x.kind, Kind::Response | Kind::Error))
            .unwrap();
        assert_eq!(msgs.last().unwrap(), &want.payload, "bit-exact response");
        answered += 1;
    }
    assert_eq!(rp.stats.hits, answered);
    assert_eq!(rp.remaining(), 0);
}

#[test]
fn strict_vs_lenient_ordering() {
    let evs = synth(10, 31);
    let reqs: Vec<_> = evs
        .iter()
        .filter(|e| e.channel == "mcp" && e.kind == Kind::Request)
        .collect();
    let mut strict = Replayer::from_events(&evs, Mode::Strict);
    assert!(matches!(
        strict.respond_mcp("mcp", &reqs[1].payload),
        ReplayOutcome::Divergence { .. }
    ));
    let mut lenient = Replayer::from_events(&evs, Mode::Lenient);
    for r in reqs.iter().rev() {
        assert!(matches!(
            lenient.respond_mcp("mcp", &r.payload),
            ReplayOutcome::Reply(_)
        ));
    }
    // a request with a new id is still matched; the reply carries the new id
    let mut l2 = Replayer::from_events(&evs, Mode::Lenient);
    let mut v: serde_json::Value = serde_json::from_slice(&reqs[0].payload).unwrap();
    v["id"] = serde_json::json!("fresh-id");
    let ReplayOutcome::Reply(out) = l2.respond_mcp("mcp", &serde_json::to_vec(&v).unwrap()) else {
        panic!()
    };
    let resp: serde_json::Value = serde_json::from_slice(out.last().unwrap()).unwrap();
    assert_eq!(resp["id"], "fresh-id");
}

/// A deterministic "agent" whose only non-determinism is its external calls.
fn agent(cas: &mut Cassette, live_seed: u64) -> Vec<u8> {
    let mut transcript = Vec::new();
    let mut state = 1u64;
    for step in 0..20u64 {
        let req = format!("{{\"model\":\"m\",\"messages\":[{{\"role\":\"user\",\"content\":\"step {step} state {state}\"}}]}}");
        let resp = match cas.lookup("llm:test", "m", req.as_bytes()).unwrap() {
            Some((r, _)) => r,
            None => {
                // "live" call: depends on live_seed, i.e. non-deterministic across runs
                let r = format!(
                    "{{\"content\":\"answer {}\"}}",
                    state.wrapping_mul(31).wrapping_add(live_seed) % 1000
                );
                cas.record_call("llm:test", "m", req.as_bytes(), r.as_bytes(), false)
                    .unwrap();
                r.into_bytes()
            }
        };
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(resp.len() as u64 + resp[resp.len() - 3] as u64);
        transcript.extend_from_slice(&resp);
    }
    transcript
}

#[test]
fn cassette_record_then_replay_is_bit_identical() {
    let d = tmp();
    let f = p(&d, "cas.ctrace");
    let mut rec = Cassette::record(
        &f,
        WriterOptions {
            dict: DictChoice::None,
            ..Default::default()
        },
        Clock::Logical(0),
    )
    .unwrap();
    let a = agent(&mut rec, 7);
    rec.finish().unwrap();
    let mut rep = Cassette::replay(&f, Mode::Strict).unwrap();
    let b = agent(&mut rep, 999); // a different "live" world: replay must not consult it
    assert_eq!(a, b);
    assert_eq!(rep.stats().unwrap().hits, 20);
    // record twice with the logical clock: identical traces
    let f2 = p(&d, "cas2.ctrace");
    let mut rec2 = Cassette::record(
        &f2,
        WriterOptions {
            dict: DictChoice::None,
            trace_id: Some([0; 16]),
            created_ns: Some(0),
            ..Default::default()
        },
        Clock::Logical(0),
    )
    .unwrap();
    agent(&mut rec2, 7);
    rec2.finish().unwrap();
    let rep = parity(
        &TraceReader::open(&f).unwrap(),
        &TraceReader::open(&f2).unwrap(),
    )
    .unwrap();
    assert!(rep.identical);
}

#[test]
fn cassette_reports_divergence() {
    let d = tmp();
    let f = p(&d, "cas.ctrace");
    let mut rec = Cassette::record(&f, WriterOptions::default(), Clock::Logical(0)).unwrap();
    rec.record_call("tool:x", "lookup", b"{\"q\":1}", b"{\"r\":1}", false)
        .unwrap();
    rec.finish().unwrap();
    let mut rep = Cassette::replay(&f, Mode::Strict).unwrap();
    match rep.lookup("tool:x", "lookup", b"{\"q\":2}") {
        Err(Error::Divergence { detail, .. }) => {
            assert!(detail.contains("different arguments"), "{detail}")
        }
        other => panic!("{other:?}"),
    }
}
