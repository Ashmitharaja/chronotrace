//! End-to-end tests that drive the real `ctrace` binary.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_ctrace");

fn run(args: &[&str], stdin: Option<&[u8]>, env: &[(&str, &str)]) -> Output {
    let mut c = Command::new(BIN);
    c.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        c.env(k, v);
    }
    let mut child = c.spawn().unwrap();
    if let Some(i) = stdin {
        child.stdin.take().unwrap().write_all(i).unwrap();
    }
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

const REQS: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo","arguments":{"text":"hi","handle":"h_1","password":"hunter2"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":99}}"#,
    "\n",
);

#[test]
fn record_then_replay_stdio_is_byte_identical() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("rec.ctrace");
    let rec = run(
        &["record", "-o", s(&t), "--", BIN, "_echo"],
        Some(REQS.as_bytes()),
        &[],
    );
    assert!(
        rec.status.success(),
        "{}",
        String::from_utf8_lossy(&rec.stderr)
    );
    let live = String::from_utf8(rec.stdout).unwrap();
    assert_eq!(live.lines().count(), 2);
    let rep = run(&["replay", s(&t)], Some(REQS.as_bytes()), &[]);
    assert!(
        rep.status.success(),
        "{}",
        String::from_utf8_lossy(&rep.stderr)
    );
    assert_eq!(
        String::from_utf8(rep.stdout).unwrap(),
        live,
        "replayed bytes equal live bytes"
    );
    let v = run(&["verify", s(&t), "--json"], None, &[]);
    assert!(v.status.success());
    let j: serde_json::Value = serde_json::from_slice(&v.stdout).unwrap();
    assert_eq!(j["ok"], true);
    assert_eq!(j["events"], 5);
}

#[test]
fn replay_divergence_returns_error_and_exit_code() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("rec.ctrace");
    run(
        &["record", "-o", s(&t), "--", BIN, "_echo"],
        Some(REQS.as_bytes()),
        &[],
    );
    let other = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"echo","arguments":{"text":"DIFFERENT"}}}"#.to_string() + "\n";
    let rep = run(&["replay", s(&t)], Some(other.as_bytes()), &[]);
    assert_eq!(rep.status.code(), Some(3));
    let out: serde_json::Value = serde_json::from_slice(&rep.stdout).unwrap();
    assert_eq!(out["id"], 7);
    assert_eq!(out["error"]["code"], -32010);
}

#[test]
fn redacted_recording_replays_only_with_the_same_secret() {
    let d = tempfile::tempdir().unwrap();
    let t = d.path().join("red.ctrace");
    let env = [("CTRACE_REDACT_SECRET", "correct horse")];
    assert!(run(
        &["record", "-o", s(&t), "--redact", "--", BIN, "_echo"],
        Some(REQS.as_bytes()),
        &env
    )
    .status
    .success());
    let exported = run(&["export", s(&t)], None, &[]);
    assert!(!String::from_utf8_lossy(&exported.stdout).contains("hunter2"));
    let ok = run(&["replay", s(&t)], Some(REQS.as_bytes()), &env);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let bad = run(
        &["replay", s(&t)],
        Some(REQS.as_bytes()),
        &[("CTRACE_REDACT_SECRET", "wrong")],
    );
    assert!(!bad.status.success());
}

#[test]
fn import_fork_diff_and_sketch_separation() {
    let d = tempfile::tempdir().unwrap();
    let (a, b) = (d.path().join("a.jsonl"), d.path().join("b.jsonl"));
    assert!(run(
        &["gen", "-o", s(&a), "--turns", "20", "--seed", "1"],
        None,
        &[]
    )
    .status
    .success());
    assert!(run(
        &["gen", "-o", s(&b), "--turns", "20", "--seed", "2"],
        None,
        &[]
    )
    .status
    .success());
    let at = d.path().join("a.ctrace");
    assert!(run(&["import", s(&a), "-o", s(&at)], None, &[])
        .status
        .success());
    // export round-trips byte-identically
    let ex = run(&["export", s(&at)], None, &[]);
    assert_eq!(ex.stdout, std::fs::read(&a).unwrap());
    // fork at 30 with an alternative suffix
    let f = d.path().join("f.ctrace");
    assert!(run(
        &["fork", s(&at), "--at", "30", "-o", s(&f), "--append", s(&b)],
        None,
        &[]
    )
    .status
    .success());
    let diff = run(&["diff", s(&at), s(&f), "--json"], None, &[]);
    assert_eq!(diff.status.code(), Some(1));
    let j: serde_json::Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(j["first_divergence"], 30);
    let same = run(&["diff", s(&at), s(&at)], None, &[]);
    assert!(same.status.success());
    // sketches are written as .ctsk and cannot be opened as a trace
    let sk = d.path().join("a.ctsk");
    assert!(run(&["stats", s(&at), "--approx", "-o", s(&sk)], None, &[])
        .status
        .success());
    let info = run(&["info", s(&sk)], None, &[]);
    assert!(!info.status.success());
    assert!(String::from_utf8_lossy(&info.stderr).contains("approximate sketch"));
}

#[test]
fn bench_verify_small_run_passes() {
    let d = tempfile::tempdir().unwrap();
    let (j, m) = (d.path().join("r.json"), d.path().join("r.md"));
    let out = run(
        &[
            "bench",
            "--verify",
            "--turns",
            "30",
            "--requests",
            "40",
            "--seeds",
            "2",
            "--out-json",
            s(&j),
            "--out-md",
            s(&m),
        ],
        None,
        &[],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: serde_json::Value = serde_json::from_slice(&std::fs::read(&j).unwrap()).unwrap();
    assert_eq!(r["all_checks_passed"], true);
    assert!(std::fs::read_to_string(&m).unwrap().contains("## Checks"));
}
