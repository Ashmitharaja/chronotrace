mod common;
use chronotrace_core::hash::{merkle_root_ref, MerkleAcc};
use chronotrace_core::varint;
use chronotrace_core::{Dir, Event, Kind, TraceReader, WriterOptions};
use common::*;
use proptest::prelude::*;

fn arb_event() -> impl Strategy<Value = Event> {
    (
        any::<i64>(),
        1u8..=5,
        0u8..=2,
        "[a-z:/]{0,12}",
        "\\PC{0,16}",
        any::<u64>(),
        "[a-z0-9_]{0,8}",
        prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..64),
            proptest::collection::vec(any::<u8>(), 0..6000)
        ],
    )
        .prop_map(|(ts, k, d, channel, name, corr, handle, payload)| Event {
            step: 0,
            ts_ns: ts,
            kind: Kind::from_u8(k).unwrap(),
            dir: Dir::from_u8(d).unwrap(),
            channel,
            name,
            corr,
            handle,
            payload,
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn arbitrary_events_roundtrip(mut evs in proptest::collection::vec(arb_event(), 0..60), block in 1usize..40, chunking: bool) {
        for (i, e) in evs.iter_mut().enumerate() { e.step = i as u64; }
        let d = tmp();
        let f = p(&d, "p.ctrace");
        let s = write(&f, &evs, WriterOptions { block_events: block, chunking, ..Default::default() });
        prop_assert_eq!(read_all(&f), evs.clone());
        let v = TraceReader::open(&f).unwrap().verify().unwrap();
        prop_assert!(v.ok);
        prop_assert_eq!(v.recomputed_root, s.root);
    }

    #[test]
    fn varints_roundtrip(u: u64, i: i64) {
        let mut b = Vec::new();
        varint::put_u64(&mut b, u);
        varint::put_i64(&mut b, i);
        let mut pos = 0;
        prop_assert_eq!(varint::get_u64(&b, &mut pos).unwrap(), u);
        prop_assert_eq!(varint::get_i64(&b, &mut pos).unwrap(), i);
        prop_assert_eq!(pos, b.len());
    }

    #[test]
    fn merkle_accumulator_matches_reference(n in 0usize..300) {
        let leaves: Vec<_> = (0..n as u32).map(|i| chronotrace_core::hash::hash(&i.to_be_bytes())).collect();
        let mut acc = MerkleAcc::new();
        for l in &leaves { acc.push(*l); }
        prop_assert_eq!(acc.root(), merkle_root_ref(&leaves));
    }

    #[test]
    fn reader_never_panics_on_garbage(mutations in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..8), cut in any::<usize>()) {
        let d = tmp();
        let f = p(&d, "g.ctrace");
        write(&f, &synth(6, 9), WriterOptions { block_events: 5, ..Default::default() });
        let mut bytes = std::fs::read(&f).unwrap();
        for (i, b) in mutations { let n = bytes.len(); bytes[i % n] = b; }
        let n = bytes.len();
        bytes.truncate(cut % (n + 1));
        std::fs::write(&f, &bytes).unwrap();
        if let Ok(r) = TraceReader::open(&f) {
            let _ = r.verify();
            let _ = r.iter().collect::<Vec<_>>();
        }
    }
}
