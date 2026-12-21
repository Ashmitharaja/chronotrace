//! Format compatibility (docs/STABILITY.md). The files in tests/fixtures/v1 were written by
//! chronotrace 0.1.0 and are committed as bytes. Every later release must still read them and
//! get the same events and Merkle roots. Never regenerate them to make this test pass: a failure
//! here means a release would break existing traces.
//!
//! To add fixtures for a NEW format version, write them into a new folder (fixtures/v2) with
//! `CHRONOTRACE_WRITE_FIXTURES=1 cargo test -p chronotrace-core --test format_compat -- --ignored`
//! after pointing `FIXTURE_DIR` at it; keep every older folder and its test.
mod common;
use chronotrace_core::approx::TraceSketch;
use chronotrace_core::codec::{DictChoice, BUILTIN_DICT_V1};
use chronotrace_core::hash::hex;
use chronotrace_core::redact::Redactor;
use chronotrace_core::{Event, TraceReader, TraceWriter, WriterOptions};
use common::*;
use std::path::PathBuf;
use std::sync::Arc;

const FIXTURE_DIR: &str = "tests/fixtures/v1";

// Merkle roots recorded when the fixtures were written.
const ROOT_PLAIN: &str = "fb4ac8c0810fccdf768ae9c67c5f3008f248d5e1c4643a2a8000237c86a07c69";
const ROOT_REDACTED: &str = "caaff9d534aaa1cfef5aa937ade7a07ddc92c295c9da089e9794cb043692b44a";
// Same events as plain: the root covers events, not how they were compressed.
const ROOT_CUSTOM_DICT: &str = ROOT_PLAIN;
const ROOT_FORK: &str = "52cf7e29d851ed9943c0d62749497b8f76d72b65e2a86cd7916c6a566151e3a0";

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_DIR)
}

fn opts() -> WriterOptions {
    WriterOptions {
        trace_id: Some(*b"chronotrace-fixt"),
        created_ns: Some(1_766_275_200_000_000_000),
        ..Default::default()
    }
}

fn plain_events() -> Vec<Event> {
    synth(20, 42)
}

fn secret_events() -> Vec<Event> {
    let mut evs = golden_events();
    evs[0].payload = br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"email","arguments":{"to":"alice@example.com","key":"sk-live-0123456789abcdef0123"}}}"#.to_vec();
    evs
}

// Same three events as tests/golden.rs (kept local so this file stands alone).
fn golden_events() -> Vec<Event> {
    use chronotrace_core::{Dir, Kind};
    let mk = |step, kind, dir, payload: &str| Event {
        step,
        ts_ns: 1_000 + step as i64,
        kind,
        dir,
        channel: "mcp".into(),
        name: "tools/call:search".into(),
        corr: 7,
        handle: "h_1".into(),
        payload: payload.as_bytes().to_vec(),
    };
    vec![
        mk(
            0,
            Kind::Request,
            Dir::ClientToServer,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call"}"#,
        ),
        mk(
            1,
            Kind::Notification,
            Dir::ServerToClient,
            r#"{"jsonrpc":"2.0","method":"notifications/progress"}"#,
        ),
        mk(
            2,
            Kind::Response,
            Dir::ServerToClient,
            r#"{"jsonrpc":"2.0","id":7,"result":{}}"#,
        ),
    ]
}

fn fork_suffix() -> Vec<Event> {
    synth(20, 43)[..5].to_vec()
}
const FORK_AT: u64 = 10;

#[test]
#[ignore = "writes fixture files; only for creating a new fixture folder"]
fn write_fixtures() {
    if std::env::var("CHRONOTRACE_WRITE_FIXTURES").as_deref() != Ok("1") {
        eprintln!("set CHRONOTRACE_WRITE_FIXTURES=1 to write fixtures");
        return;
    }
    let d = dir();
    std::fs::create_dir_all(&d).unwrap();
    let s = write(&d.join("plain.ctrace"), &plain_events(), opts());
    println!("ROOT_PLAIN {}", hex(&s.root));

    let mut o = opts();
    o.dict = DictChoice::None;
    o.redactor = Some(Redactor::pseudonymize(b"fixture"));
    let s = write(&d.join("redacted.ctrace"), &secret_events(), o);
    println!("ROOT_REDACTED {}", hex(&s.root));

    let mut o = opts();
    o.dict = DictChoice::Custom(Arc::new(BUILTIN_DICT_V1.to_vec()));
    let s = write(&d.join("custom-dict.ctrace"), &plain_events(), o);
    println!("ROOT_CUSTOM_DICT {}", hex(&s.root));

    let mut w = TraceWriter::fork(
        d.join("plain.ctrace"),
        FORK_AT,
        d.join("fork.ctrace"),
        opts(),
    )
    .unwrap();
    for e in fork_suffix() {
        w.append(e.as_in()).unwrap();
    }
    println!("ROOT_FORK {}", hex(&w.finish().unwrap().root));

    // A crash-truncated file: same as plain but without the trailer.
    let full = std::fs::read(d.join("plain.ctrace")).unwrap();
    std::fs::write(
        d.join("no-trailer.ctrace"),
        &full[..full.len() - chronotrace_core::wire::TRAILER_LEN],
    )
    .unwrap();

    let sk = TraceSketch::from_trace(&TraceReader::open(d.join("plain.ctrace")).unwrap()).unwrap();
    std::fs::write(d.join("plain.ctsk"), sk.encode()).unwrap();
}

fn check(name: &str, root: &str) -> TraceReader {
    let r = TraceReader::open(dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
    let v = r.verify().unwrap();
    assert!(v.ok, "{name}: {v:?}");
    assert_eq!(hex(&v.recomputed_root), root, "{name}: Merkle root changed");
    r
}

#[test]
fn v1_plain() {
    let r = check("plain.ctrace", ROOT_PLAIN);
    assert_eq!(read_all(r.path()), plain_events());
}

#[test]
fn v1_redacted_without_dictionary() {
    let r = check("redacted.ctrace", ROOT_REDACTED);
    let evs = read_all(r.path());
    assert_eq!(evs.len(), 3);
    let first = String::from_utf8_lossy(&evs[0].payload);
    assert!(
        first.contains("ct-h:") && !first.contains("alice@example.com"),
        "{first}"
    );
}

#[test]
fn v1_custom_dictionary() {
    let r = check("custom-dict.ctrace", ROOT_CUSTOM_DICT);
    assert_eq!(read_all(r.path()), plain_events());
}

#[test]
fn v1_fork() {
    let r = check("fork.ctrace", ROOT_FORK);
    assert_eq!(r.verify().unwrap().fork_prefix_ok, Some(true));
    let mut want = plain_events()[..FORK_AT as usize].to_vec();
    want.extend(fork_suffix());
    for (i, e) in want.iter_mut().enumerate() {
        e.step = i as u64;
    }
    assert_eq!(read_all(r.path()), want);
}

#[test]
fn v1_crash_truncated_file_is_recovered() {
    let r = TraceReader::open(dir().join("no-trailer.ctrace")).unwrap();
    assert!(r.is_recovered());
    assert_eq!(read_all(r.path()), plain_events());
}

#[test]
fn v1_sketch() {
    let sk = TraceSketch::decode(&std::fs::read(dir().join("plain.ctsk")).unwrap()).unwrap();
    assert_eq!(sk.events, plain_events().len() as u64);
}
