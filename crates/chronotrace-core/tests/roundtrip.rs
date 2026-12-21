mod common;
use chronotrace_core::codec::DictChoice;
use chronotrace_core::hash::{merkle_root_ref, MerkleAcc};
use chronotrace_core::redact::Redactor;
use chronotrace_core::{Dir, EventIn, Kind, TraceReader, TraceWriter, WriterOptions};
use common::*;

#[test]
fn roundtrip_synthetic_run() {
    let d = tmp();
    let evs = synth(60, 1);
    let f = p(&d, "a.ctrace");
    let s = write(&f, &evs, WriterOptions::default());
    assert_eq!(s.events, evs.len() as u64);
    assert_eq!(read_all(&f), evs);
    let r = TraceReader::open(&f).unwrap();
    let v = r.verify().unwrap();
    assert!(v.ok, "{:?}", v.errors);
    let leaves: Vec<_> = evs.iter().map(|e| e.leaf_hash()).collect();
    assert_eq!(v.recomputed_root, merkle_root_ref(&leaves));
    assert_eq!(r.stored_root(), Some(s.root));
}

#[test]
fn root_is_independent_of_encoding_choices() {
    let d = tmp();
    let evs = synth(25, 2);
    let mut roots = Vec::new();
    for (i, (dict, chunking, level, block)) in [
        (DictChoice::Builtin, true, 3, 512),
        (DictChoice::None, true, 1, 7),
        (DictChoice::None, false, 19, 1),
        (DictChoice::Builtin, false, 3, 100_000),
    ]
    .into_iter()
    .enumerate()
    {
        let f = p(&d, &format!("{i}.ctrace"));
        let s = write(
            &f,
            &evs,
            WriterOptions {
                dict,
                chunking,
                level,
                block_events: block,
                ..Default::default()
            },
        );
        assert_eq!(read_all(&f), evs);
        roots.push(s.root);
    }
    assert!(roots.windows(2).all(|w| w[0] == w[1]));
}

#[test]
fn time_travel_get_and_ranges() {
    let d = tmp();
    let evs = synth(40, 3);
    let f = p(&d, "t.ctrace");
    write(
        &f,
        &evs,
        WriterOptions {
            block_events: 9,
            ..Default::default()
        },
    );
    let r = TraceReader::open(&f).unwrap();
    for step in [0, 1, 8, 9, 10, 77, evs.len() as u64 - 1] {
        assert_eq!(r.get(step).unwrap(), evs[step as usize]);
    }
    assert_eq!(r.events(13..31).unwrap(), evs[13..31].to_vec());
    assert!(r.get(evs.len() as u64).is_err());
}

#[test]
fn empty_trace() {
    let d = tmp();
    let f = p(&d, "e.ctrace");
    let s = write(&f, &[], WriterOptions::default());
    assert_eq!(s.root, MerkleAcc::new().root());
    let r = TraceReader::open(&f).unwrap();
    assert_eq!(r.len(), 0);
    assert!(r.verify().unwrap().ok);
}

#[test]
fn dedup_stores_repeated_context_once() {
    let d = tmp();
    let evs = synth(80, 4);
    let f = p(&d, "dd.ctrace");
    let s = write(&f, &evs, WriterOptions::default());
    assert!(s.dedup_hits > 0);
    assert!(s.stored_chunk_bytes < s.raw_payload_bytes / 2, "{s:?}");
}

#[test]
fn redaction_happens_before_disk() {
    let d = tmp();
    let f = p(&d, "r.ctrace");
    let secret = b"{\"params\":{\"arguments\":{\"api_key\":\"sk-ant-REALSECRETVALUE1234567890\",\"email\":\"jane@corp.example\"}}}";
    let opts = WriterOptions {
        redactor: Some(Redactor::pseudonymize(b"k")),
        dict: DictChoice::None,
        level: 1,
        chunking: false,
        ..Default::default()
    };
    let mut w = TraceWriter::create(&f, opts).unwrap();
    w.append(EventIn {
        ts_ns: 0,
        kind: Kind::Request,
        dir: Dir::ClientToServer,
        channel: "mcp",
        name: "x",
        corr: 0,
        handle: "",
        payload: secret,
    })
    .unwrap();
    w.finish().unwrap();
    let ev = &read_all(&f)[0];
    let text = String::from_utf8_lossy(&ev.payload);
    assert!(
        !text.contains("REALSECRET") && !text.contains("jane@corp"),
        "{text}"
    );
    let raw = std::fs::read(&f).unwrap();
    assert!(!raw.windows(10).any(|w| w == b"REALSECRET"));
    let r = TraceReader::open(&f).unwrap();
    assert!(r.header.flags & chronotrace_core::wire::flags::REDACTED != 0);
    assert!(r
        .meta()
        .iter()
        .any(|(k, _)| k == "chronotrace.redaction.key_fingerprint"));
}

#[test]
fn custom_trained_dictionary_is_embedded() {
    let d = tmp();
    let evs = synth(120, 5);
    let samples: Vec<Vec<u8>> = evs.iter().map(|e| e.payload.clone()).collect();
    let dict = chronotrace_core::codec::train_dict(&samples, 16 * 1024).unwrap();
    let f = p(&d, "c.ctrace");
    write(
        &f,
        &evs,
        WriterOptions {
            dict: DictChoice::Custom(std::sync::Arc::new(dict)),
            ..Default::default()
        },
    );
    assert_eq!(read_all(&f), evs);
}
