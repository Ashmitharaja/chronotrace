//! `ctrace bench [--verify] [--quick]`: one command that measures and verifies.
//!
//! Performance numbers are *reported*, never asserted (they depend on hardware). Correctness
//! properties are *checked*; with `--verify` any failed check makes the command exit 1.
use crate::args::Args;
use crate::{err, Res};
use chronotrace_core::approx::TraceSketch;
use chronotrace_core::codec::{Compressor, DictChoice};
use chronotrace_core::fault::{self, Fault, Rng};
use chronotrace_core::hash::hex;
use chronotrace_core::replay::{parity_events, Mode, ReplayOutcome, Replayer};
use chronotrace_core::synth::{agent_run, SynthConfig};
use chronotrace_core::{jsonl, Event, Kind, TraceReader, TraceWriter, WriterOptions};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

const WARMUP: usize = 100;

/// Must match crates/chronotrace-core/tests/golden.rs.
const GOLDEN_ROOT: &str = "9c426e0aa11ff5a39a072cf46e10605e7f1b5af9259eab63340799b6ada48821";

struct Checks(Vec<(String, bool, String)>);

impl Checks {
    fn add(&mut self, name: &str, pass: bool, detail: impl Into<String>) {
        let d = detail.into();
        eprintln!("  [{}] {name}: {d}", if pass { "PASS" } else { "FAIL" });
        self.0.push((name.into(), pass, d));
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((p / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    pct(&v, 50.0)
}

fn time<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let t = Instant::now();
    let r = f();
    (r, t.elapsed().as_secs_f64())
}

fn write_trace(
    path: &Path,
    evs: &[Event],
    opts: WriterOptions,
) -> Res<chronotrace_core::writer::WriteSummary> {
    let mut w = TraceWriter::create(path, opts).map_err(err)?;
    for e in evs {
        w.append(e.as_in()).map_err(err)?;
    }
    w.finish().map_err(err)
}

fn read_back(path: &Path) -> Res<Vec<Event>> {
    let r = TraceReader::open(path).map_err(err)?;
    r.iter().collect::<Result<Vec<_>, _>>().map_err(err)
}

pub fn run(a: &Args) -> Res<u8> {
    let quick = a.has("quick");
    let turns: usize = a
        .get("turns")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--turns")?
        .unwrap_or(if quick { 150 } else { 400 });
    let requests: usize = a
        .get("requests")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--requests")?
        .unwrap_or(if quick { 500 } else { 2000 });
    let seeds: u64 = a
        .get("seeds")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--seeds")?
        .unwrap_or(if quick { 10 } else { 30 });
    let dir = std::env::temp_dir().join(format!("ctrace-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(err)?;
    let started = Instant::now();
    let mut checks = Checks(Vec::new());
    eprintln!(
        "ctrace bench: turns={turns} requests={requests} seeds={seeds} (temp dir {})",
        dir.display()
    );

    let env = json!({
        "ctrace_version": chronotrace_core::VERSION,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "logical_cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "debug_build": cfg!(debug_assertions),
        "unix_time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    });
    if cfg!(debug_assertions) {
        eprintln!("  WARNING: debug build; timings are not representative (use --release)");
    }

    // 0. golden determinism
    let g = agent_run(SynthConfig {
        seed: 42,
        turns: 50,
        ..Default::default()
    });
    let gs = write_trace(&dir.join("golden.ctrace"), &g, WriterOptions::default())?;
    checks.add(
        "golden_merkle_root",
        hex(&gs.root) == GOLDEN_ROOT,
        format!("root {}", hex(&gs.root)),
    );

    // 1. size: bytes per step vs JSONL baselines, two workloads
    let mut size_rows = Vec::new();
    let mut throughput = Value::Null;
    for (label, redundant) in [("agent_loop_redundant", true), ("low_redundancy", false)] {
        let evs = agent_run(SynthConfig {
            seed: 7,
            turns,
            redundant,
            ..Default::default()
        });
        let n = evs.len() as f64;
        let mut jl = Vec::new();
        for e in &evs {
            jsonl::write_event(&mut jl, e).map_err(err)?;
        }
        let z3 = Compressor::new(3, None)
            .map_err(err)?
            .compress(&jl)
            .map_err(err)?
            .len();
        let z19 = Compressor::new(19, None)
            .map_err(err)?
            .compress(&jl)
            .map_err(err)?
            .len();
        let mut row = json!({"workload": label, "events": evs.len(), "raw_payload_bytes": evs.iter().map(|e| e.payload.len()).sum::<usize>(),
            "jsonl_bytes_per_step": jl.len() as f64 / n, "jsonl_zstd3_bytes_per_step": z3 as f64 / n, "jsonl_zstd19_bytes_per_step": z19 as f64 / n});
        for (name, opts) in [
            ("ctrace_default", WriterOptions::default()),
            (
                "ctrace_no_dict",
                WriterOptions {
                    dict: DictChoice::None,
                    ..Default::default()
                },
            ),
            (
                "ctrace_no_chunking",
                WriterOptions {
                    chunking: false,
                    ..Default::default()
                },
            ),
            (
                "ctrace_level19",
                WriterOptions {
                    level: 19,
                    ..Default::default()
                },
            ),
        ] {
            let f = dir.join(format!("{label}-{name}.ctrace"));
            let s = write_trace(&f, &evs, opts)?;
            row[format!("{name}_bytes_per_step")] = json!(s.bytes as f64 / n);
            if name == "ctrace_default" {
                let back = read_back(&f)?;
                checks.add(
                    &format!("roundtrip_{label}"),
                    back == evs,
                    format!("{} events bit-identical after write/read", evs.len()),
                );
                let v = TraceReader::open(&f).map_err(err)?.verify().map_err(err)?;
                checks.add(
                    &format!("verify_{label}"),
                    v.ok,
                    format!("Merkle root recomputed over {} events", v.events),
                );
            }
        }
        row["ratio_vs_jsonl"] = json!(
            row["jsonl_bytes_per_step"].as_f64().unwrap()
                / row["ctrace_default_bytes_per_step"].as_f64().unwrap()
        );
        row["ratio_vs_jsonl_zstd3"] = json!(
            row["jsonl_zstd3_bytes_per_step"].as_f64().unwrap()
                / row["ctrace_default_bytes_per_step"].as_f64().unwrap()
        );
        eprintln!(
            "  size[{label}]: jsonl {:.0} B/step, jsonl+zstd3 {:.0}, ctrace {:.0} ({:.1}x vs jsonl, {:.2}x vs jsonl+zstd3)",
            row["jsonl_bytes_per_step"].as_f64().unwrap(),
            row["jsonl_zstd3_bytes_per_step"].as_f64().unwrap(),
            row["ctrace_default_bytes_per_step"].as_f64().unwrap(),
            row["ratio_vs_jsonl"].as_f64().unwrap(),
            row["ratio_vs_jsonl_zstd3"].as_f64().unwrap()
        );
        size_rows.push(row);

        if redundant {
            // 2. write / read / verify throughput (median of 5)
            let raw: usize = evs.iter().map(|e| e.payload.len()).sum();
            let f = dir.join("tp.ctrace");
            let w = median(
                (0..5)
                    .map(|_| time(|| write_trace(&f, &evs, WriterOptions::default())).1)
                    .collect(),
            );
            let r = median(
                (0..5)
                    .map(|_| time(|| read_back(&f).map(|v| v.len())).1)
                    .collect(),
            );
            let v = median(
                (0..5)
                    .map(|_| time(|| TraceReader::open(&f).and_then(|r| r.verify())).1)
                    .collect(),
            );
            throughput = json!({"events": evs.len(), "raw_payload_mb": raw as f64 / 1e6,
                "write_events_per_s": n / w, "write_mb_per_s": raw as f64 / 1e6 / w,
                "read_events_per_s": n / r, "read_mb_per_s": raw as f64 / 1e6 / r,
                "verify_events_per_s": n / v});
            eprintln!("  throughput: write {:.0} ev/s ({:.0} MB/s), read {:.0} ev/s ({:.0} MB/s), verify {:.0} ev/s",
                n / w, raw as f64 / 1e6 / w, n / r, raw as f64 / 1e6 / r, n / v);
        }
    }

    // 3. cold start: open + read last event in-process, and `ctrace info` as a fresh process
    let big = dir.join("agent_loop_redundant-ctrace_default.ctrace");
    let open_get = median(
        (0..20)
            .map(|_| {
                time(|| {
                    let r = TraceReader::open(&big).unwrap();
                    r.get(r.len() - 1).unwrap()
                })
                .1
            })
            .collect(),
    );
    let exe = std::env::current_exe().map_err(err)?;
    let proc_ms: Vec<f64> = (0..10)
        .map(|_| {
            time(|| {
                Command::new(&exe)
                    .arg("info")
                    .arg(&big)
                    .stdout(Stdio::null())
                    .status()
            })
            .1 * 1e3
        })
        .collect();
    let version_ms: Vec<f64> = (0..10)
        .map(|_| {
            time(|| {
                Command::new(&exe)
                    .arg("version")
                    .stdout(Stdio::null())
                    .status()
            })
            .1 * 1e3
        })
        .collect();
    let cold = json!({"open_and_get_last_event_ms": open_get * 1e3, "process_ctrace_version_ms_median": median(version_ms.clone()),
        "process_ctrace_info_ms_median": median(proc_ms.clone()), "note": "process times include OS process creation; first run warms the page cache"});
    eprintln!("  cold start: open+get(last) {:.3} ms in-process; `ctrace version` {:.1} ms; `ctrace info` {:.1} ms (process, median)",
        open_get * 1e3, median(version_ms), median(proc_ms));

    // 4. fork latency (copy-on-write) at 10%, 50%, 90%
    let r = TraceReader::open(&big).map_err(err)?;
    let len = r.len();
    drop(r);
    let mut forks = Vec::new();
    for frac in [0.1, 0.5, 0.9] {
        let at = (len as f64 * frac) as u64;
        let child = dir.join(format!("fork{at}.ctrace"));
        let ms = median(
            (0..5)
                .map(|_| {
                    time(|| {
                        TraceWriter::fork(&big, at, &child, WriterOptions::default())
                            .and_then(|mut w| w.finish())
                    })
                    .1 * 1e3
                })
                .collect(),
        );
        let bytes = std::fs::metadata(&child).map_err(err)?.len();
        let ok = TraceReader::open(&child)
            .and_then(|r| r.verify())
            .map(|v| v.ok && v.fork_prefix_ok == Some(true))
            .unwrap_or(false);
        checks.add(
            &format!("fork_at_{}pct_verifies", (frac * 100.0) as u32),
            ok,
            format!("child {bytes} bytes shares {at} parent events"),
        );
        forks.push(json!({"at_step": at, "parent_events": len, "fork_ms_median": ms, "child_bytes_empty": bytes}));
        eprintln!("  fork at {at}/{len}: {ms:.2} ms, empty child {bytes} bytes");
    }

    // 5. stdio proxy overhead: direct mock server vs the same server behind `ctrace record`
    let rec_file = dir.join("proxy.ctrace");
    let direct = rtt(&exe, &["_echo".into()], requests)?;
    let proxied = rtt(
        &exe,
        &[
            "record".into(),
            "-o".into(),
            rec_file.display().to_string(),
            "--".into(),
            exe.display().to_string(),
            "_echo".into(),
        ],
        requests,
    )?;
    let mut proxy = json!({"requests": requests, "payload": "tools/call with ~300 B arguments, sequential (one in flight)"});
    for p in [50.0, 95.0, 99.0] {
        let (d, q) = (pct(&direct, p), pct(&proxied, p));
        proxy[format!("direct_p{p}_us")] = json!(d);
        proxy[format!("proxied_p{p}_us")] = json!(q);
        proxy[format!("overhead_p{p}_us")] = json!(q - d);
    }
    eprintln!(
        "  proxy RTT (us): direct p50/p95/p99 {:.0}/{:.0}/{:.0}; via `ctrace record` {:.0}/{:.0}/{:.0}",
        pct(&direct, 50.0), pct(&direct, 95.0), pct(&direct, 99.0), pct(&proxied, 50.0), pct(&proxied, 95.0), pct(&proxied, 99.0)
    );
    let rv = TraceReader::open(&rec_file).map_err(err)?;
    let mut orphans = 0u64;
    rv.visit(0..rv.len(), &mut |e| {
        orphans += (e.corr == u64::MAX) as u64;
        Ok(())
    })
    .map_err(err)?;
    checks.add(
        "proxy_pairs_every_response",
        orphans == 0,
        format!("{orphans} responses without a matching request"),
    );
    let recorded_ok =
        rv.len() == 2 * (requests + WARMUP) as u64 && rv.verify().map(|v| v.ok).unwrap_or(false);
    checks.add(
        "proxy_records_every_message",
        recorded_ok,
        format!(
            "{} events recorded for {} round trips (incl. {WARMUP} warm-up)",
            rv.len(),
            requests + WARMUP
        ),
    );
    drop(rv);

    // 5b. end-to-end replay through a `ctrace replay` process: answers must equal the recording
    let e2e = replay_process(&exe, &rec_file, requests.min(500))?;
    checks.add(
        "stdio_replay_bit_exact",
        e2e.0 == e2e.1,
        format!(
            "{}/{} replies byte-identical to the recording",
            e2e.0, e2e.1
        ),
    );

    // 6. replay parity on reruns, vs a naive byte-exact JSONL replayer baseline
    let (mut ct_ok, mut naive_ok, mut total, mut runs_ok) = (0u64, 0u64, 0u64, 0u64);
    for seed in 0..seeds {
        let evs = agent_run(SynthConfig {
            seed: 1000 + seed,
            turns: 30,
            ..Default::default()
        });
        let mut rp = Replayer::from_events(evs.iter().filter(|e| e.channel == "mcp"), Mode::Strict);
        let naive: HashMap<&[u8], &[u8]> = evs
            .iter()
            .filter(|e| e.channel == "mcp" && e.kind == Kind::Request)
            .filter_map(|q| {
                evs.iter()
                    .find(|r| {
                        r.corr == q.corr
                            && r.channel == "mcp"
                            && matches!(r.kind, Kind::Response | Kind::Error)
                    })
                    .map(|r| (&q.payload[..], &r.payload[..]))
            })
            .collect();
        let mut rng = Rng::new(seed);
        let mut run_ok = true;
        for (i, e) in evs
            .iter()
            .enumerate()
            .filter(|(_, e)| e.channel == "mcp" && e.kind == Kind::Request)
        {
            // a rerun: new JSON-RPC id and a new trace context, same semantics
            let mut v: Value = serde_json::from_slice(&e.payload).unwrap();
            v["id"] = json!(100_000 + i);
            v["params"]["_meta"]["traceparent"] = json!(format!(
                "00-{:032x}-{:016x}-01",
                rng.next_u64(),
                rng.next_u64()
            ));
            let live = serde_json::to_vec(&v).unwrap();
            let want = &evs[i + 1..]
                .iter()
                .find(|r| r.corr == e.corr && matches!(r.kind, Kind::Response | Kind::Error))
                .unwrap()
                .payload;
            total += 1;
            let want_v: Value = serde_json::from_slice(want).unwrap();
            let ok = match rp.respond_mcp("mcp", &live) {
                ReplayOutcome::Reply(m) => {
                    let got: Value = serde_json::from_slice(m.last().unwrap()).unwrap();
                    got.get("result") == want_v.get("result")
                        && got.get("error") == want_v.get("error")
                        && got["id"] == v["id"]
                }
                _ => false,
            };
            ct_ok += ok as u64;
            run_ok &= ok;
            naive_ok += naive.contains_key(&live[..]) as u64;
        }
        runs_ok += run_ok as u64;
    }
    let parity = json!({"runs": seeds, "requests": total, "chronotrace_strict_pass_rate": ct_ok as f64 / total as f64,
        "chronotrace_runs_fully_replayed": runs_ok, "naive_bytewise_jsonl_pass_rate": naive_ok as f64 / total as f64,
        "scenario": "rerun of a recorded agent: same calls, new JSON-RPC ids and traceparent"});
    checks.add(
        "replay_parity_100pct",
        ct_ok == total,
        format!(
            "{ct_ok}/{total} requests answered with the recorded result ({runs_ok}/{seeds} runs)"
        ),
    );
    eprintln!(
        "  replay parity: chronotrace {:.1}%, naive byte-exact baseline {:.1}%",
        100.0 * ct_ok as f64 / total as f64,
        100.0 * naive_ok as f64 / total as f64
    );

    // 7. fault injection
    let base = agent_run(SynthConfig {
        seed: 77,
        turns: 40,
        ..Default::default()
    });
    let base_f = dir.join("faults.ctrace");
    write_trace(
        &base_f,
        &base,
        WriterOptions {
            block_events: 16,
            ..Default::default()
        },
    )?;
    let bytes = std::fs::read(&base_f).map_err(err)?;
    let mut fault_rows = Vec::new();
    let mut silent_total = 0u64;
    for kind in ["truncate", "bit_flip", "swap_frames"] {
        let mut counts: HashMap<&'static str, u64> = HashMap::new();
        for seed in 0..seeds * 5 {
            let mutated = match kind {
                "truncate" => fault::truncate_bytes(&bytes, seed),
                "bit_flip" => fault::flip_bit(&bytes, seed),
                _ => fault::swap_frames(&bytes, seed).unwrap(),
            };
            let o = classify(&mutated, &base, &dir.join("mut.ctrace"));
            *counts.entry(o).or_default() += 1;
        }
        let silent = *counts.get("SILENT").unwrap_or(&0);
        silent_total += silent;
        eprintln!("  fault[{kind}]: {counts:?}");
        fault_rows.push(json!({"fault": kind, "trials": seeds * 5, "outcomes": counts}));
    }
    checks.add(
        "no_silent_corruption",
        silent_total == 0,
        format!("{silent_total} silent outcomes across file-level faults"),
    );
    for f in [
        Fault::Drop { p: 0.05 },
        Fault::Reorder { window: 4 },
        Fault::SchemaMismatch { p: 0.1 },
        Fault::ClockSkew {
            max_ns: 5_000_000_000,
        },
    ] {
        let (mut trials, mut parity_flagged, mut root_changed) = (0u64, 0u64, 0u64);
        for seed in 0..seeds {
            let (bad, affected) = fault::inject(&base, f, seed);
            if affected == 0 {
                continue;
            }
            trials += 1;
            parity_flagged += (!parity_events(&base, &bad).identical) as u64;
            let ra: Vec<_> = base.iter().map(|e| e.leaf_hash()).collect();
            let rb: Vec<_> = bad.iter().map(|e| e.leaf_hash()).collect();
            root_changed += (ra != rb) as u64;
        }
        eprintln!("  fault[{}]: {trials} trials, semantic parity flagged {parity_flagged}, Merkle root changed {root_changed}", f.name());
        fault_rows.push(json!({"fault": f.name(), "trials": trials, "semantic_parity_flagged": parity_flagged, "merkle_root_changed": root_changed,
            "expected": if f.name() == "clock_skew" { "parity unchanged (timestamps are not semantics), root changed" } else { "parity flagged" }}));
        let pass = if f.name() == "clock_skew" {
            parity_flagged == 0 && root_changed == trials
        } else {
            parity_flagged == trials
        };
        checks.add(
            &format!("fault_{}_detected", f.name()),
            pass,
            format!("{parity_flagged}/{trials} parity, {root_changed}/{trials} root"),
        );
    }

    // 8. sketch accuracy (APPROXIMATE mode, compared against exact counts)
    let big_evs = agent_run(SynthConfig {
        seed: 5,
        turns: turns * 2,
        ..Default::default()
    });
    let sk = TraceSketch::from_events(&big_evs);
    let exact_handles = big_evs
        .iter()
        .filter(|e| !e.handle.is_empty())
        .map(|e| e.handle.as_str())
        .collect::<HashSet<_>>()
        .len();
    let exact_calls = big_evs
        .iter()
        .filter(|e| e.kind == Kind::Request)
        .map(|e| chronotrace_core::mcp::match_key(&e.channel, &e.name, &e.payload))
        .collect::<HashSet<_>>()
        .len();
    let (eh, ec) = (sk.distinct_handles.estimate(), sk.distinct_calls.estimate());
    let mut hll = chronotrace_core::approx::HyperLogLog::new(12);
    for i in 0..1_000_000u32 {
        hll.add(&i.to_le_bytes());
    }
    let e1m = hll.estimate();
    let sketches = json!({
        "distinct_handles": {"exact": exact_handles, "estimate": eh.estimate, "rel_error": (eh.estimate - exact_handles as f64).abs() / exact_handles.max(1) as f64},
        "distinct_calls": {"exact": exact_calls, "estimate": ec.estimate, "rel_error": (ec.estimate - exact_calls as f64).abs() / exact_calls.max(1) as f64},
        "hll_1m_items": {"exact": 1_000_000, "estimate": e1m.estimate, "rel_error": (e1m.estimate - 1e6).abs() / 1e6, "bound_95pct": e1m.error_bound / 1e6},
        "sketch_file_bytes": sk.encode().len(),
    });
    checks.add(
        "sketch_within_error_bounds",
        (e1m.estimate - 1e6).abs() <= e1m.error_bound
            && (ec.estimate - exact_calls as f64).abs() <= ec.error_bound.max(3.0),
        format!(
            "HLL 1M items rel err {:.4}; calls {} vs exact {}",
            (e1m.estimate - 1e6).abs() / 1e6,
            ec.estimate.round(),
            exact_calls
        ),
    );

    let elapsed = started.elapsed().as_secs_f64();
    let passed = checks.0.iter().all(|c| c.1);
    let report = json!({
        "schema": "chronotrace-bench/1",
        "environment": env,
        "parameters": {"turns": turns, "requests": requests, "seeds": seeds, "quick": quick},
        "size": size_rows,
        "throughput": throughput,
        "cold_start": cold,
        "fork": forks,
        "proxy_overhead": proxy,
        "replay_parity": parity,
        "faults": fault_rows,
        "sketches": sketches,
        "checks": checks.0.iter().map(|(n, p, d)| json!({"name": n, "pass": p, "detail": d})).collect::<Vec<_>>(),
        "all_checks_passed": passed,
        "elapsed_s": elapsed,
    });
    let json_path = a
        .get("out-json")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("bench-report.json"));
    let md_path = a
        .get("out-md")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("bench-report.md"));
    std::fs::write(
        &json_path,
        serde_json::to_string_pretty(&report).map_err(err)?,
    )
    .map_err(err)?;
    std::fs::write(&md_path, markdown(&report)).map_err(err)?;
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!(
        "ctrace bench: {} in {elapsed:.1}s; wrote {} and {}",
        if passed {
            "ALL CHECKS PASSED"
        } else {
            "SOME CHECKS FAILED"
        },
        json_path.display(),
        md_path.display()
    );
    Ok(if a.has("verify") && !passed { 1 } else { 0 })
}

fn classify(bytes: &[u8], original: &[Event], path: &Path) -> &'static str {
    if std::fs::write(path, bytes).is_err() {
        return "io-error";
    }
    let Ok(r) = TraceReader::open(path) else {
        return "detected";
    };
    let Ok(v) = r.verify() else { return "detected" };
    match r.iter().collect::<Result<Vec<_>, _>>() {
        Err(_) => "detected",
        Ok(_) if !v.ok => "detected",
        Ok(evs) if evs == original => "harmless",
        Ok(evs) if v.recovered && original.starts_with(&evs) => "recovered_prefix",
        Ok(_) => "SILENT",
    }
}

/// Round-trip times (microseconds) for `n` sequential tools/call requests.
fn rtt(exe: &Path, args: &[String], n: usize) -> Res<Vec<f64>> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut rng = Rng::new(9);
    let mut out = Vec::with_capacity(n);
    let mut line = String::new();
    let warmup = WARMUP;
    for i in 0..n + warmup {
        let words: Vec<String> = (0..30).map(|_| format!("w{}", rng.below(10_000))).collect();
        let req = json!({"jsonrpc":"2.0","id": i,"method":"tools/call","params":{"name":"echo","arguments":{"text": words.join(" "), "handle": format!("h_{}", i % 17)},
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}});
        let mut buf = serde_json::to_vec(&req).unwrap();
        buf.push(b'\n');
        let t = Instant::now();
        stdin.write_all(&buf).map_err(err)?;
        stdin.flush().map_err(err)?;
        line.clear();
        stdout.read_line(&mut line).map_err(err)?;
        let us = t.elapsed().as_secs_f64() * 1e6;
        if line.is_empty() {
            return Err("server closed the pipe".into());
        }
        if i >= warmup {
            out.push(us);
        }
    }
    drop(stdin);
    let _ = child.wait();
    out.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Ok(out)
}

/// Send the first `n` recorded requests to `ctrace replay` and count byte-identical replies.
fn replay_process(exe: &Path, trace: &Path, n: usize) -> Res<(usize, usize)> {
    let r = TraceReader::open(trace).map_err(err)?;
    let evs = r.events(0..r.len()).map_err(err)?;
    let reqs: Vec<&Event> = evs
        .iter()
        .filter(|e| e.kind == Kind::Request)
        .take(n)
        .collect();
    let mut child = Command::new(exe)
        .arg("replay")
        .arg(trace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut same = 0;
    let mut line = Vec::new();
    for q in &reqs {
        let Some(want) = evs
            .iter()
            .find(|e| e.corr == q.corr && matches!(e.kind, Kind::Response | Kind::Error))
            .map(|e| &e.payload)
        else {
            continue;
        };
        stdin.write_all(&q.payload).map_err(err)?;
        stdin.write_all(b"\n").map_err(err)?;
        stdin.flush().map_err(err)?;
        line.clear();
        stdout.read_until(b'\n', &mut line).map_err(err)?;
        same += (crate::trim_eol(&line) == &want[..]) as usize;
    }
    drop(stdin);
    let _ = child.wait();
    Ok((same, reqs.len()))
}

fn f(v: &Value, k: &str) -> String {
    match v.get(k).and_then(Value::as_f64) {
        Some(x) if x.abs() >= 100.0 => format!("{x:.0}"),
        Some(x) => format!("{x:.2}"),
        None => "-".into(),
    }
}

fn markdown(r: &Value) -> String {
    let mut s = String::new();
    let env = &r["environment"];
    s += &format!(
        "# ChronoTrace benchmark report\n\nGenerated by `ctrace bench` {} on {}/{} ({} logical CPUs{}). Parameters: {}. Elapsed {:.1}s.\n\n",
        env["ctrace_version"].as_str().unwrap_or(""),
        env["os"].as_str().unwrap_or(""),
        env["arch"].as_str().unwrap_or(""),
        env["logical_cpus"],
        if env["debug_build"].as_bool() == Some(true) { ", DEBUG BUILD" } else { "" },
        r["parameters"],
        r["elapsed_s"].as_f64().unwrap_or(0.0)
    );
    s += "## Checks\n\n| check | result | detail |\n|---|---|---|\n";
    for c in r["checks"].as_array().into_iter().flatten() {
        s += &format!(
            "| {} | {} | {} |\n",
            c["name"].as_str().unwrap_or(""),
            if c["pass"].as_bool() == Some(true) {
                "PASS"
            } else {
                "**FAIL**"
            },
            c["detail"].as_str().unwrap_or("")
        );
    }
    s += "\n## Bytes per step (lower is better)\n\n| workload | events | JSONL | JSONL+zstd-3 | JSONL+zstd-19 | ctrace | ctrace no-dict | ctrace no-chunking | ctrace zstd-19 | vs JSONL | vs JSONL+zstd-3 |\n|---|---|---|---|---|---|---|---|---|---|---|\n";
    for row in r["size"].as_array().into_iter().flatten() {
        s += &format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}x | {}x |\n",
            row["workload"].as_str().unwrap_or(""),
            row["events"],
            f(row, "jsonl_bytes_per_step"),
            f(row, "jsonl_zstd3_bytes_per_step"),
            f(row, "jsonl_zstd19_bytes_per_step"),
            f(row, "ctrace_default_bytes_per_step"),
            f(row, "ctrace_no_dict_bytes_per_step"),
            f(row, "ctrace_no_chunking_bytes_per_step"),
            f(row, "ctrace_level19_bytes_per_step"),
            f(row, "ratio_vs_jsonl"),
            f(row, "ratio_vs_jsonl_zstd3")
        );
    }
    let t = &r["throughput"];
    s += &format!("\n## Throughput (agent_loop_redundant, median of 5)\n\n| write ev/s | write MB/s | read ev/s | read MB/s | verify ev/s |\n|---|---|---|---|---|\n| {} | {} | {} | {} | {} |\n",
        f(t, "write_events_per_s"), f(t, "write_mb_per_s"), f(t, "read_events_per_s"), f(t, "read_mb_per_s"), f(t, "verify_events_per_s"));
    let p = &r["proxy_overhead"];
    s += &format!("\n## Stdio proxy round trip ({} sequential requests, microseconds)\n\n| | p50 | p95 | p99 |\n|---|---|---|---|\n| direct | {} | {} | {} |\n| via `ctrace record` | {} | {} | {} |\n| difference | {} | {} | {} |\n",
        p["requests"], f(p, "direct_p50_us"), f(p, "direct_p95_us"), f(p, "direct_p99_us"), f(p, "proxied_p50_us"), f(p, "proxied_p95_us"), f(p, "proxied_p99_us"),
        f(p, "overhead_p50_us"), f(p, "overhead_p95_us"), f(p, "overhead_p99_us"));
    s += "\nThe difference row is the difference of percentiles, not a percentile of per-request differences. It includes one extra process hop and pipe pair.\n";
    let c = &r["cold_start"];
    s += &format!("\n## Cold start\n\n| open + get(last event), in-process | `ctrace version` process | `ctrace info` process |\n|---|---|---|\n| {} ms | {} ms | {} ms |\n",
        f(c, "open_and_get_last_event_ms"), f(c, "process_ctrace_version_ms_median"), f(c, "process_ctrace_info_ms_median"));
    s += "\n## Copy-on-write fork\n\n| fork at step | parent events | latency (median of 5) | empty child size |\n|---|---|---|---|\n";
    for x in r["fork"].as_array().into_iter().flatten() {
        s += &format!(
            "| {} | {} | {} ms | {} B |\n",
            x["at_step"],
            x["parent_events"],
            f(x, "fork_ms_median"),
            x["child_bytes_empty"]
        );
    }
    let rp = &r["replay_parity"];
    s += &format!("\n## Replay parity\n\nScenario: {}. {} runs, {} requests.\n\n| harness | pass rate |\n|---|---|\n| ChronoTrace strict replay | {:.1}% |\n| naive byte-exact JSONL lookup (baseline) | {:.1}% |\n",
        rp["scenario"].as_str().unwrap_or(""), rp["runs"], rp["requests"],
        100.0 * rp["chronotrace_strict_pass_rate"].as_f64().unwrap_or(0.0), 100.0 * rp["naive_bytewise_jsonl_pass_rate"].as_f64().unwrap_or(0.0));
    s += "\n## Fault injection\n\n```json\n";
    s += &serde_json::to_string_pretty(&r["faults"]).unwrap_or_default();
    s += "\n```\n\n## Sketches (APPROXIMATE mode)\n\n```json\n";
    s += &serde_json::to_string_pretty(&r["sketches"]).unwrap_or_default();
    s += "\n```\n";
    s
}
