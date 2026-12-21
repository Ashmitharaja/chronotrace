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
