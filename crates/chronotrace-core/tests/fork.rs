mod common;
use chronotrace_core::{TraceReader, TraceWriter, WriterOptions};
use common::*;

#[test]
fn fork_shares_prefix_and_verifies() {
    let d = tmp();
    let base = synth(100, 10);
    let alt = synth(100, 11);
    let parent = p(&d, "parent.ctrace");
    write(&parent, &base, WriterOptions::default());
    let at = 300u64;
    let child = p(&d, "child.ctrace");
    let mut w = TraceWriter::fork(&parent, at, &child, WriterOptions::default()).unwrap();
    for e in &alt[at as usize..] {
        w.append(e.as_in()).unwrap();
    }
    let s = w.finish().unwrap();
    let got = read_all(&child);
    let mut want = base[..at as usize].to_vec();
    want.extend(alt[at as usize..].iter().cloned());
    for (i, e) in want.iter_mut().enumerate() {
        e.step = i as u64;
    }
    assert_eq!(got, want);
    let r = TraceReader::open(&child).unwrap();
    let v = r.verify().unwrap();
    assert!(v.ok && v.fork_prefix_ok == Some(true), "{v:?}");
    assert_eq!(s.root, v.recomputed_root);
    // copy-on-write: the child stores only its suffix
    let full = p(&d, "full.ctrace");
    write(&full, &want, WriterOptions::default());
    assert!(std::fs::metadata(&child).unwrap().len() < std::fs::metadata(&full).unwrap().len());
}

#[test]
fn fork_chain_and_edge_points() {
    let d = tmp();
    let base = synth(30, 12);
    let a = p(&d, "a.ctrace");
    write(&a, &base, WriterOptions::default());
    // fork at 0 and at end
    for at in [0u64, base.len() as u64] {
        let c = p(&d, &format!("c{at}.ctrace"));
        TraceWriter::fork(&a, at, &c, WriterOptions::default())
            .unwrap()
            .finish()
            .unwrap();
        let r = TraceReader::open(&c).unwrap();
        assert_eq!(r.len(), at);
        assert!(r.verify().unwrap().ok);
    }
    // chain: a -> b -> c
    let b = p(&d, "b.ctrace");
    let mut w = TraceWriter::fork(&a, 50, &b, WriterOptions::default()).unwrap();
    w.append(base[60].as_in()).unwrap();
    w.finish().unwrap();
    let c = p(&d, "c.ctrace");
    let mut w = TraceWriter::fork(&b, 51, &c, WriterOptions::default()).unwrap();
    w.append(base[70].as_in()).unwrap();
    w.finish().unwrap();
    let got = read_all(&c);
    assert_eq!(got.len(), 52);
    assert_eq!(got[50].payload, base[60].payload);
    assert_eq!(got[51].payload, base[70].payload);
    assert!(TraceReader::open(&c).unwrap().verify().unwrap().ok);
    assert!(TraceWriter::fork(
        &a,
        base.len() as u64 + 1,
        p(&d, "bad.ctrace"),
        WriterOptions::default()
    )
    .is_err());
}

#[test]
fn child_refuses_a_modified_parent() {
    let d = tmp();
    let a = p(&d, "a.ctrace");
    write(&a, &synth(10, 13), WriterOptions::default());
    let c = p(&d, "c.ctrace");
    TraceWriter::fork(&a, 5, &c, WriterOptions::default())
        .unwrap()
        .finish()
        .unwrap();
    write(&a, &synth(10, 14), WriterOptions::default());
    let err = TraceReader::open(&c).unwrap_err().to_string();
    assert!(err.contains("changed"), "{err}");
}
