//! Golden values. If one of these changes, the wire format or the leaf encoding changed: bump the
//! format version and document it in CHANGELOG.md.
mod common;
use chronotrace_core::hash::hex;
use chronotrace_core::redact::Redactor;
use chronotrace_core::WriterOptions;
use common::*;

pub const GOLDEN_ROOT_SEED42_TURNS50: &str =
    "9c426e0aa11ff5a39a072cf46e10605e7f1b5af9259eab63340799b6ada48821";

#[test]
fn synthetic_root_is_stable() {
    let d = tmp();
    let s = write(&p(&d, "g.ctrace"), &synth(50, 42), WriterOptions::default());
    let got = hex(&s.root);
    assert_eq!(got, GOLDEN_ROOT_SEED42_TURNS50);
}

#[test]
fn redaction_tokens_are_stable() {
    let r = Redactor::pseudonymize(b"golden-secret");
    assert_eq!(r.token("alice@example.com"), "ct-h:4691cf54f0b13840");
}

/// The same three events are written by the Python and Node test suites; all must agree.
pub const CROSS_LANGUAGE_ROOT: &str =
    "3f2659f3ef76360da600cd65799c63fa323cd55a2a5f26a400eb3f5bd5acc218";

pub fn cross_language_events() -> Vec<chronotrace_core::Event> {
    use chronotrace_core::{Dir, Event, Kind};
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
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search","arguments":{"handle":"h_1"}}}"#,
        ),
        mk(
            1,
            Kind::Notification,
            Dir::ServerToClient,
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#,
        ),
        mk(
            2,
            Kind::Response,
            Dir::ServerToClient,
            r#"{"jsonrpc":"2.0","id":7,"result":{"resultType":"complete"}}"#,
        ),
    ]
}

#[test]
fn cross_language_root() {
    let d = tmp();
    let s = write(
        &p(&d, "x.ctrace"),
        &cross_language_events(),
        WriterOptions::default(),
    );
    assert_eq!(hex(&s.root), CROSS_LANGUAGE_ROOT);
}

#[test]
fn builtin_dictionary_bytes_are_pinned() {
    // Fails if the embedded dictionary changed (e.g. CRLF conversion on checkout).
    assert_eq!(
        hex(&chronotrace_core::hash::hash(
            chronotrace_core::codec::BUILTIN_DICT_V1
        )),
        "51442ee4dd034751ff80e1cecb34343a905c5961038be6bcb897ae231b5b591a"
    );
}
