//! `ctrace`: the ChronoTrace command-line tool. One static binary; no runtime dependencies.
mod args;
mod bench;
mod proxy;

use args::Args;
use chronotrace_core::approx::{drift, TraceSketch};
use chronotrace_core::codec::{train_dict, DictChoice};
use chronotrace_core::hash::hex;
use chronotrace_core::otel::{export, OtelOptions};
use chronotrace_core::redact::Redactor;
use chronotrace_core::replay::{parity, Mode, ReplayOutcome, Replayer};
use chronotrace_core::{jsonl, mcp, wire, Event, Kind, TraceReader, TraceWriter, WriterOptions};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufWriter, Write};
use std::process::ExitCode;

pub type Res<T> = Result<T, String>;

const HELP: &str = "ctrace — deterministic record/replay and time travel for AI agents and MCP

USAGE: ctrace <command> [options]

Recording and replay
  record -o OUT.ctrace [rec opts] -- CMD [ARGS..]   proxy a stdio MCP server and record every message
  replay TRACE [--lenient] [--channel mcp] [--fail-fast]
                                                    act as the recorded stdio MCP server (no live calls)
  import IN.jsonl -o OUT.ctrace [write opts]        envelope JSONL or bare JSON-RPC lines -> .ctrace
  export TRACE [--format jsonl|otlp] [--with-content] [-o FILE]

Inspection and time travel
  info TRACE [--json]                               header, sizes, dedup, MCP 2026-07-28 lint
  verify TRACE [--json]                             recompute every leaf and the Merkle root
  log TRACE [--from N] [--to M] [--channel C]       one line per event
  show TRACE --step N                               one event, full payload
  fork PARENT --at N -o CHILD [--append ALT.jsonl]  copy-on-write branch at step N
  diff A B [--json]                                 semantic parity (ignores ids, timestamps, volatile _meta)

Approximate telemetry (LOSSY: never ground truth)
  stats TRACE [--exact | --approx [-o OUT.ctsk]]    exact counts (default) or sketch estimates
  drift A B [--exact]                               call-set similarity between two runs

Tools
  dict train FILES.. -o DICT [--size BYTES]         train a zstd dictionary on your payloads
  gen -o OUT.jsonl [--turns N] [--seed S] [--low-redundancy]   synthetic agent workload
  bench [--verify] [--quick] [--out-json F] [--out-md F]  reproducible benchmark + verification suite

Write options:  --level N (zstd, default 3)  --no-dict  --dict FILE  --no-chunking
Recording opts: --redact (key from $CTRACE_REDACT_SECRET)  --redact-keys a,b  --mask
                --schema-lock-mcp  --channel NAME (default mcp)  --drop-on-full
";

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = argv.first().cloned() else {
        eprint!("{HELP}");
        return ExitCode::from(2);
    };
    let a = Args::parse(&argv[1..]);
    let res = match cmd.as_str() {
        "record" => proxy::record(&a),
        "replay" => cmd_replay(&a),
        "import" => cmd_import(&a),
        "export" => cmd_export(&a),
        "info" => cmd_info(&a),
        "verify" => cmd_verify(&a),
        "log" => cmd_log(&a),
        "show" => cmd_show(&a),
        "fork" => cmd_fork(&a),
        "diff" => cmd_diff(&a),
        "stats" => cmd_stats(&a),
        "drift" => cmd_drift(&a),
        "dict" => cmd_dict(&a),
        "gen" => cmd_gen(&a),
        "bench" => bench::run(&a),
        "_echo" => proxy::echo_server(),
        "version" | "--version" | "-V" => {
            println!("ctrace {}", chronotrace_core::VERSION);
            Ok(0)
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(0)
        }
        other => Err(format!("unknown command `{other}` (try `ctrace help`)")),
    };
    match res {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("ctrace: {e}");
            ExitCode::from(1)
        }
    }
}

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

pub fn writer_options(a: &Args) -> Res<WriterOptions> {
    let mut o = WriterOptions::default();
    if let Some(l) = a.get("level") {
        o.level = l.parse().map_err(|_| "--level must be an integer")?;
    }
    if a.has("no-dict") {
        o.dict = DictChoice::None;
    }
    if let Some(d) = a.get("dict") {
        o.dict = DictChoice::Custom(std::sync::Arc::new(std::fs::read(d).map_err(err)?));
    }
    if a.has("no-chunking") {
        o.chunking = false;
    }
    let keys: Vec<String> = a
        .get("redact-keys")
        .map(|k| k.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    if a.has("redact") || a.has("mask") || a.has("schema-lock-mcp") || !keys.is_empty() {
        let mut r = if a.has("mask") {
            Redactor::mask()
        } else {
            let secret = std::env::var("CTRACE_REDACT_SECRET").map_err(|_| {
                "pseudonymizing redaction needs $CTRACE_REDACT_SECRET (or pass --mask)"
            })?;
            Redactor::pseudonymize(secret.as_bytes())
        };
        r = r.add_keys(keys);
        if a.has("schema-lock-mcp") {
            r = r.schema_locked_mcp();
        }
        o.redactor = Some(r);
    }
    Ok(o)
}

fn open(path: &str) -> Res<TraceReader> {
    TraceReader::open(path).map_err(|e| format!("{path}: {e}"))
}

fn cmd_replay(a: &Args) -> Res<u8> {
    let path = a.pos(0, "TRACE")?;
    let channel = a.get("channel").unwrap_or("mcp");
    let mode = if a.has("lenient") {
        Mode::Lenient
    } else {
        Mode::Strict
    };
    let r = open(path)?;
    let secret = std::env::var("CTRACE_REDACT_SECRET").ok();
    let redactor =
        Redactor::from_meta(r.meta(), secret.as_deref().map(str::as_bytes)).map_err(err)?;
    if redactor.is_some() {
        eprintln!("ctrace replay: trace is redacted; applying the recorded redaction to live requests before matching");
    }
    let mut rp = Replayer::from_reader(&r, Some(channel), mode).map_err(err)?;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    let mut line = Vec::new();
    let mut input = stdin.lock();
    let mut code = 0u8;
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(err)? == 0 {
            break;
        }
        let msg = trim_eol(&line);
        if msg.is_empty() {
            continue;
        }
        let redacted = redactor.as_ref().map(|red| red.apply(msg));
        let msg = redacted.as_deref().unwrap_or(msg);
        match rp.respond_mcp(channel, msg) {
            ReplayOutcome::Reply(msgs) => {
                for m in msgs {
                    out.write_all(&m).map_err(err)?;
                    out.write_all(b"\n").map_err(err)?;
                }
                out.flush().map_err(err)?;
            }
            ReplayOutcome::NoReply => {}
            ReplayOutcome::Divergence { reply, detail } => {
                eprintln!("ctrace replay: divergence: {detail}");
                out.write_all(&reply).map_err(err)?;
                out.write_all(b"\n").map_err(err)?;
                out.flush().map_err(err)?;
                code = 3;
                if a.has("fail-fast") {
                    break;
                }
            }
        }
    }
    eprintln!(
        "ctrace replay: {} served, {} divergences, {} ignored, {} recorded exchanges unused",
        rp.stats.hits,
        rp.stats.divergences,
        rp.stats.ignored,
        rp.remaining()
    );
    Ok(code)
}

pub fn trim_eol(b: &[u8]) -> &[u8] {
    let mut e = b.len();
    while e > 0 && (b[e - 1] == b'\n' || b[e - 1] == b'\r') {
        e -= 1;
    }
    &b[..e]
}

fn read_events_file(path: &str) -> Res<Vec<Event>> {
    if path.ends_with(".jsonl") || path.ends_with(".json") || path == "-" {
        let rd: Box<dyn BufRead> = if path == "-" {
            Box::new(std::io::stdin().lock())
        } else {
            Box::new(std::io::BufReader::new(
                std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?,
            ))
        };
        jsonl::read_all(rd).map_err(|e| format!("{path}: {e}"))
    } else {
        let r = open(path)?;
        let evs: Result<Vec<_>, _> = r.iter().collect();
        evs.map_err(err)
    }
}

fn cmd_import(a: &Args) -> Res<u8> {
    let input = a.pos(0, "IN.jsonl")?;
    let out = a.req("o")?;
    let evs = read_events_file(input)?;
    let mut w = TraceWriter::create(out, writer_options(a)?).map_err(err)?;
    for e in &evs {
        w.append(e.as_in()).map_err(err)?;
    }
    let s = w.finish().map_err(err)?;
    eprintln!(
        "imported {} events -> {out} ({} bytes, root {})",
        s.events,
        s.bytes,
        hex(&s.root)
    );
    Ok(0)
}

fn output(a: &Args) -> Res<Box<dyn Write>> {
    Ok(match a.get("o") {
        Some(p) => Box::new(BufWriter::new(std::fs::File::create(p).map_err(err)?)),
        None => Box::new(BufWriter::new(std::io::stdout().lock())),
    })
}

fn cmd_export(a: &Args) -> Res<u8> {
    let r = open(a.pos(0, "TRACE")?)?;
    let mut out = output(a)?;
    match a.get("format").unwrap_or("jsonl") {
        "jsonl" => {
            r.visit(0..r.len(), &mut |v| {
                jsonl::write_event(&mut out, &v.to_event())?;
                Ok(())
            })
            .map_err(err)?;
        }
        "otlp" => {
            let opts = OtelOptions {
                with_content: a.has("with-content"),
                service_name: a.get("service").unwrap_or("chronotrace").into(),
            };
            let v = export(&r, &opts).map_err(err)?;
            serde_json::to_writer(&mut out, &v).map_err(err)?;
            out.write_all(b"\n").map_err(err)?;
        }
        f => return Err(format!("unknown format `{f}` (jsonl|otlp)")),
    }
    out.flush().map_err(err)?;
    Ok(0)
}

fn flag_names(f: u16) -> String {
    let mut v = Vec::new();
    if f & wire::flags::REDACTED != 0 {
        v.push("REDACTED");
    }
    if f & wire::flags::FORK != 0 {
        v.push("FORK");
    }
    if f & wire::flags::INCOMPLETE != 0 {
        v.push("INCOMPLETE");
    }
    if v.is_empty() {
        "-".into()
    } else {
        v.join("|")
    }
}

pub fn info_json(r: &TraceReader) -> Res<Value> {
    let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
    let mut channels: BTreeMap<String, u64> = BTreeMap::new();
    let mut names: BTreeMap<String, u64> = BTreeMap::new();
    let mut lints: BTreeMap<&str, u64> = BTreeMap::new();
    let mut raw = 0u64;
    let (mut t0, mut t1) = (i64::MAX, i64::MIN);
    r.visit(0..r.len(), &mut |e| {
        *kinds.entry(e.kind.as_str()).or_default() += 1;
        *channels.entry(e.channel.to_string()).or_default() += 1;
        if e.kind == Kind::Request {
            *names.entry(e.name.to_string()).or_default() += 1;
        }
        if e.channel == "mcp" && e.dir == chronotrace_core::Dir::ClientToServer {
            if let Some(l) = mcp::lint(&mcp::parse(&e.payload)) {
                *lints.entry(l).or_default() += 1;
            }
        }
        raw += e.payload.len() as u64;
        t0 = t0.min(e.ts_ns);
        t1 = t1.max(e.ts_ns);
        Ok(())
    })
    .map_err(err)?;
    let own = r.own_events().max(1);
    let mut top: Vec<_> = names.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    top.truncate(10);
    Ok(json!({
        "path": r.path().display().to_string(),
        "trace_id": hex(&r.header.trace_id),
        "flags": flag_names(r.header.flags),
        "events": r.len(),
        "own_events": r.own_events(),
        "fork": r.parent_ref().map(|p| json!({"parent": p.parent_path, "prefix_len": p.prefix_len, "parent_root": hex(&p.parent_root)})),
        "file_bytes": r.file_size(),
        "payload_bytes": raw,
        "bytes_per_own_event": r.file_size() as f64 / own as f64,
        "unique_chunks": r.own_chunks(),
        "blocks": r.block_count(),
        "dict": match r.dict_kind() { 0 => "none", 1 => "builtin-v1", _ => "custom" },
        "merkle_root": r.stored_root().map(|h| hex(&h)),
        "recovered": r.is_recovered(),
        "duration_ms": if t1 >= t0 { (t1 - t0) as f64 / 1e6 } else { 0.0 },
        "kinds": kinds,
        "channels": channels,
        "top_requests": top.into_iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
        "mcp_2026_07_28_lint": lints,
        "meta": r.meta().iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect::<serde_json::Map<_, _>>(),
    }))
}

fn cmd_info(a: &Args) -> Res<u8> {
    let r = open(a.pos(0, "TRACE")?)?;
    let v = info_json(&r)?;
    if a.has("json") {
        println!("{}", serde_json::to_string_pretty(&v).map_err(err)?);
        return Ok(0);
    }
    println!("trace        {}", v["path"].as_str().unwrap_or(""));
    println!("trace_id     {}", v["trace_id"].as_str().unwrap_or(""));
    println!("flags        {}", v["flags"].as_str().unwrap_or(""));
    println!("events       {} ({} own)", v["events"], v["own_events"]);
    if let Some(f) = v["fork"].as_object() {
        println!(
            "fork of      {} at step {}",
            f["parent"].as_str().unwrap_or(""),
            f["prefix_len"]
        );
    }
    println!(
        "size         {} bytes on disk, {} payload bytes ({:.1} bytes/event)",
        v["file_bytes"],
        v["payload_bytes"],
        v["bytes_per_own_event"].as_f64().unwrap_or(0.0)
    );
    println!(
        "storage      {} unique chunks in {} blocks, dict {}",
        v["unique_chunks"],
        v["blocks"],
        v["dict"].as_str().unwrap_or("")
    );
    println!(
        "merkle root  {}{}",
        v["merkle_root"]
            .as_str()
            .unwrap_or("(none: recovered file)"),
        if r.is_recovered() {
            "  [RECOVERED]"
        } else {
            ""
        }
    );
    println!("kinds        {}", v["kinds"]);
    println!("channels     {}", v["channels"]);
    println!("top requests");
    for t in v["top_requests"].as_array().into_iter().flatten() {
        println!("  {:>6}  {}", t[1], t[0].as_str().unwrap_or(""));
    }
    let lints = v["mcp_2026_07_28_lint"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if lints.is_empty() {
        println!("mcp lint     ok (no pre-2026-07-28 signals)");
    } else {
        println!("mcp lint");
        for (k, n) in lints {
            println!("  {:>6}  {k}", n);
        }
    }
    Ok(0)
}

fn cmd_verify(a: &Args) -> Res<u8> {
    let path = a.pos(0, "TRACE")?;
    let r = open(path)?;
    let v = r.verify().map_err(err)?;
    if a.has("json") {
        println!(
            "{}",
            json!({"ok": v.ok, "events": v.events, "recomputed_root": hex(&v.recomputed_root), "stored_root": v.stored_root.map(|h| hex(&h)),
                   "recovered": v.recovered, "fork_prefix_ok": v.fork_prefix_ok, "errors": v.errors})
        );
    } else if v.ok {
        println!(
            "OK  {} events, root {}{}{}",
            v.events,
            hex(&v.recomputed_root),
            if v.recovered {
                " (recovered file: no stored root to compare)"
            } else {
                ""
            },
            if v.fork_prefix_ok == Some(true) {
                ", fork prefix verified"
            } else {
                ""
            }
        );
    } else {
        println!("FAIL {path}");
        for e in &v.errors {
            println!("  - {e}");
        }
    }
    Ok(if v.ok { 0 } else { 1 })
}

fn preview(p: &[u8], n: usize) -> String {
    let s = String::from_utf8_lossy(p);
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s
    }
}

fn cmd_log(a: &Args) -> Res<u8> {
    let r = open(a.pos(0, "TRACE")?)?;
    let from: u64 = a
        .get("from")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--from")?
        .unwrap_or(0);
    let to: u64 = a
        .get("to")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--to")?
        .unwrap_or(r.len());
    let ch = a.get("channel");
    let mut out = BufWriter::new(std::io::stdout().lock());
    r.visit(from..to, &mut |e| {
        if ch.is_some_and(|c| c != e.channel) {
            return Ok(());
        }
        let _ = writeln!(
            out,
            "{:>6} {:>12} {:<12} {:<8} {:<14} {:<28} corr={:<4} {}{:>6}B  {}",
            e.step,
            e.ts_ns,
            e.kind.as_str(),
            e.dir.as_str(),
            e.channel,
            e.name,
            e.corr,
            if e.handle.is_empty() {
                String::new()
            } else {
                format!("handle={} ", e.handle)
            },
            e.payload.len(),
            preview(&e.payload, 60)
        );
        Ok(())
    })
    .map_err(err)?;
    Ok(0)
}

fn cmd_show(a: &Args) -> Res<u8> {
    let r = open(a.pos(0, "TRACE")?)?;
    let step: u64 = a
        .req("step")?
        .parse()
        .map_err(|_| "--step must be an integer")?;
    let e = r.get(step).map_err(err)?;
    let payload = serde_json::from_slice::<Value>(&e.payload)
        .map(|v| serde_json::to_string_pretty(&v).unwrap_or_default())
        .unwrap_or_else(|_| String::from_utf8_lossy(&e.payload).into_owned());
    println!("step     {}\nts_ns    {}\nkind     {}\ndir      {}\nchannel  {}\nname     {}\ncorr     {}\nhandle   {}\nleaf     {}\npayload  ({} bytes)\n{payload}",
        e.step, e.ts_ns, e.kind.as_str(), e.dir.as_str(), e.channel, e.name, e.corr, e.handle, hex(&e.leaf_hash()), e.payload.len());
    Ok(0)
}

fn cmd_fork(a: &Args) -> Res<u8> {
    let parent = a.pos(0, "PARENT")?;
    let at: u64 = a
        .req("at")?
        .parse()
        .map_err(|_| "--at must be an integer")?;
    let out = a.req("o")?;
    let t = std::time::Instant::now();
    let mut w = TraceWriter::fork(parent, at, out, writer_options(a)?).map_err(err)?;
    let fork_ms = t.elapsed().as_secs_f64() * 1e3;
    let mut appended = 0;
    if let Some(alt) = a.get("append") {
        for e in read_events_file(alt)? {
            w.append(e.as_in()).map_err(err)?;
            appended += 1;
        }
    }
    let s = w.finish().map_err(err)?;
    eprintln!(
        "forked {parent} at step {at} -> {out} in {fork_ms:.2} ms; appended {appended}; child file {} bytes; {} events total; root {}",
        s.bytes,
        s.events,
        hex(&s.root)
    );
    Ok(0)
}

fn cmd_diff(a: &Args) -> Res<u8> {
    let ra = open(a.pos(0, "A")?)?;
    let rb = open(a.pos(1, "B")?)?;
    let p = parity(&ra, &rb).map_err(err)?;
    if a.has("json") {
        println!(
            "{}",
            json!({"identical": p.identical, "a_events": p.a_events, "b_events": p.b_events, "compared": p.compared, "matching": p.matching, "first_divergence": p.first_divergence})
        );
    } else {
        println!(
            "{}  {} / {} events match semantically (A={}, B={})",
            if p.identical { "IDENTICAL" } else { "DIVERGED" },
            p.matching,
            p.compared,
            p.a_events,
            p.b_events
        );
        if let Some(s) = p.first_divergence {
            println!("first divergence at step {s}");
            let show = |r: &TraceReader, tag: &str| {
                if let Ok(e) = r.get(s) {
                    println!(
                        "  {tag}: {} {} {} {}",
                        e.kind.as_str(),
                        e.channel,
                        e.name,
                        preview(&e.payload, 100)
                    );
                } else {
                    println!("  {tag}: <no event>");
                }
            };
            show(&ra, "A");
            show(&rb, "B");
        }
    }
    Ok(if p.identical { 0 } else { 1 })
}

fn cmd_stats(a: &Args) -> Res<u8> {
    let r = open(a.pos(0, "TRACE")?)?;
    if a.has("approx") {
        let s = TraceSketch::from_trace(&r).map_err(err)?;
        println!(
            "APPROXIMATE SKETCH SUMMARY (lossy; not ground truth; use --exact for real counts)"
        );
        println!("events                   {}", s.events);
        println!("distinct handles         {}", s.distinct_handles.estimate());
        println!("distinct call signatures {}", s.distinct_calls.estimate());
        if let Some(out) = a.get("o") {
            let out = if out.ends_with(".ctsk") {
                out.to_string()
            } else {
                format!("{out}.ctsk")
            };
            std::fs::write(&out, s.encode()).map_err(err)?;
            println!(
                "wrote sketch file {out} ({} bytes; cannot be replayed)",
                s.encode().len()
            );
        }
        return Ok(0);
    }
    let mut handles = HashSet::new();
    let mut calls = HashSet::new();
    let mut by_name: BTreeMap<String, u64> = BTreeMap::new();
    r.visit(0..r.len(), &mut |e| {
        if !e.handle.is_empty() {
            handles.insert(e.handle.to_string());
        }
        if e.kind == Kind::Request {
            calls.insert(mcp::match_key(e.channel, e.name, &e.payload));
            *by_name.entry(e.name.to_string()).or_default() += 1;
        }
        Ok(())
    })
    .map_err(err)?;
    println!("EXACT");
    println!("events                   {}", r.len());
    println!("distinct handles         {}", handles.len());
    println!("distinct call signatures {}", calls.len());
    for (n, c) in by_name {
        println!("  {c:>7}  {n}");
    }
    Ok(0)
}

fn sketch_of(path: &str) -> Res<TraceSketch> {
    if path.ends_with(".ctsk") {
        TraceSketch::decode(&std::fs::read(path).map_err(err)?).map_err(err)
    } else {
        TraceSketch::from_trace(&open(path)?).map_err(err)
    }
}

fn cmd_drift(a: &Args) -> Res<u8> {
    let (pa, pb) = (a.pos(0, "A")?, a.pos(1, "B")?);
    if a.has("exact") {
        let set = |p: &str| -> Res<HashSet<[u8; 32]>> {
            let r = open(p)?;
            let mut s = HashSet::new();
            r.visit(0..r.len(), &mut |e| {
                if e.kind == Kind::Request {
                    s.insert(mcp::match_key(e.channel, e.name, &e.payload));
                }
                Ok(())
            })
            .map_err(err)?;
            Ok(s)
        };
        let (x, y) = (set(pa)?, set(pb)?);
        let inter = x.intersection(&y).count() as f64;
        let uni = x.union(&y).count() as f64;
        println!(
            "EXACT call-set Jaccard similarity {:.4} ({} shared of {} distinct)",
            if uni > 0.0 { inter / uni } else { 1.0 },
            inter,
            uni
        );
        return Ok(0);
    }
    let d = drift(&sketch_of(pa)?, &sketch_of(pb)?);
    println!("APPROXIMATE drift report (HyperLogLog; lossy; use --exact for ground truth)");
    println!("call-set Jaccard similarity  {}", d.call_jaccard);
    println!(
        "distinct calls     A {}\n                   B {}",
        d.calls_a, d.calls_b
    );
    println!(
        "distinct handles   A {}\n                   B {}",
        d.handles_a, d.handles_b
    );
    Ok(0)
}

fn cmd_dict(a: &Args) -> Res<u8> {
    if a.pos(0, "train")? != "train" {
        return Err("usage: ctrace dict train FILES.. -o DICT".into());
    }
    let out = a.req("o")?;
    let size: usize = a
        .get("size")
        .map(|s| s.parse())
        .transpose()
        .map_err(|_| "--size")?
        .unwrap_or(16 * 1024);
    let mut samples = Vec::new();
    for f in a.positionals().iter().skip(1) {
        samples.extend(read_events_file(f)?.into_iter().map(|e| e.payload));
    }
    let d = train_dict(&samples, size).map_err(err)?;
    std::fs::write(out, &d).map_err(err)?;
    eprintln!(
        "trained {} byte dictionary from {} payloads -> {out}",
        d.len(),
        samples.len()
    );
    Ok(0)
}

fn cmd_gen(a: &Args) -> Res<u8> {
    use chronotrace_core::synth::{agent_run, SynthConfig};
    let cfg = SynthConfig {
        seed: a
            .get("seed")
            .map(|s| s.parse())
            .transpose()
            .map_err(|_| "--seed")?
            .unwrap_or(42),
        turns: a
            .get("turns")
            .map(|s| s.parse())
            .transpose()
            .map_err(|_| "--turns")?
            .unwrap_or(250),
        redundant: !a.has("low-redundancy"),
        ..Default::default()
    };
    let mut out = output(a)?;
    for e in agent_run(cfg) {
        jsonl::write_event(&mut out, &e).map_err(err)?;
    }
    out.flush().map_err(err)?;
    Ok(0)
}
