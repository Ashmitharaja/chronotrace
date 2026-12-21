//! Stdio MCP proxy (`ctrace record`) and a deterministic mock MCP server (`ctrace _echo`).
use crate::args::Args;
use crate::{err, trim_eol, writer_options, Res};
use chronotrace_core::hash::hex;
use chronotrace_core::mcp::{self, META_SERVER_INFO, PROTOCOL_VERSION};
use chronotrace_core::recorder::{Backpressure, Recorder};
use chronotrace_core::{Dir, Kind, TraceWriter};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

struct Pairing {
    open: Mutex<HashMap<String, (u64, String)>>,
    next: AtomicU64,
}

impl Pairing {
    /// Correlate a message: requests get a fresh corr; responses inherit their request's corr and name.
    fn classify(&self, raw: &[u8]) -> (Kind, u64, String, String) {
        let m = mcp::parse(raw);
        let idkey = m.id.as_ref().map(|v| v.to_string());
        match (m.kind, idkey) {
            (Kind::Request, Some(k)) => {
                let c = self.next.fetch_add(1, Ordering::Relaxed);
                self.open.lock().unwrap().insert(k, (c, m.name.clone()));
                (Kind::Request, c, m.name, m.handle)
            }
            (Kind::Response | Kind::Error, Some(k)) => {
                let (c, n) = self
                    .open
                    .lock()
                    .unwrap()
                    .remove(&k)
                    .unwrap_or((u64::MAX, String::new()));
                (m.kind, c, n, m.handle)
            }
            (k, _) => (k, 0, m.name, m.handle),
        }
    }
}

/// `ctrace record -o OUT -- CMD ARGS..`: forward each line first, record it second.
pub fn record(a: &Args) -> Res<u8> {
    let out = a.req("o")?.to_string();
    if a.rest.is_empty() {
        return Err("usage: ctrace record -o OUT.ctrace -- COMMAND [ARGS..]".into());
    }
    let channel: Arc<str> = a.get("channel").unwrap_or("mcp").into();
    let policy = if a.has("drop-on-full") {
        Backpressure::DropNewest
    } else {
        Backpressure::Block
    };
    let writer = TraceWriter::create(&out, writer_options(a)?).map_err(err)?;
    let rec = Arc::new(Recorder::spawn(writer, 4096, policy));
    let mut child = Command::new(&a.rest[0])
        .args(&a.rest[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("cannot start `{}`: {e}", a.rest[0]))?;
    let mut child_in = child.stdin.take().unwrap();
    let child_out = child.stdout.take().unwrap();
    let pairing = Arc::new(Pairing {
        open: Mutex::new(HashMap::new()),
        next: AtomicU64::new(0),
    });

    // client -> server
    {
        let (rec, pairing, channel) = (rec.clone(), pairing.clone(), channel.clone());
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut line = Vec::with_capacity(4096);
            loop {
                line.clear();
                match input.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                // Register the request id *before* forwarding: otherwise a fast server can answer
                // before the pairing exists and the response loses its correlation.
                let msg = trim_eol(&line);
                let classified = (!msg.is_empty()).then(|| pairing.classify(msg));
                if child_in
                    .write_all(&line)
                    .and_then(|_| child_in.flush())
                    .is_err()
                {
                    break;
                }
                if let Some((kind, corr, name, handle)) = classified {
                    rec.record(
                        kind,
                        Dir::ClientToServer,
                        &channel,
                        &name,
                        corr,
                        &handle,
                        trim_eol(&line),
                    );
                }
            }
            // closing child stdin tells the server we're done
        });
    }
    // server -> client (runs until the server closes stdout)
    let down = {
        let (rec, pairing, channel) = (rec.clone(), pairing.clone(), channel.clone());
        std::thread::spawn(move || {
            let mut rd = BufReader::with_capacity(64 * 1024, child_out);
            let mut stdout = std::io::stdout().lock();
            let mut line = Vec::with_capacity(4096);
            loop {
                line.clear();
                match rd.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if stdout
                    .write_all(&line)
                    .and_then(|_| stdout.flush())
                    .is_err()
                {
                    break;
                }
                let msg = trim_eol(&line);
                if msg.is_empty() {
                    continue;
                }
                let (kind, corr, name, handle) = pairing.classify(msg);
                rec.record(
                    kind,
                    Dir::ServerToClient,
                    &channel,
                    &name,
                    corr,
                    &handle,
                    msg,
                );
            }
        })
    };
    let _ = down.join();
    let status = child.wait().map_err(err)?;
    // The stdin thread may still be blocked reading our stdin; finish() works while it holds a handle.
    let (s, dropped) = rec.finish().map_err(err)?;
    eprintln!(
        "ctrace record: {} events -> {out} ({} bytes, root {}){}",
        s.events,
        s.bytes,
        hex(&s.root),
        if dropped > 0 {
            format!(", {dropped} DROPPED (trace marked INCOMPLETE)")
        } else {
            String::new()
        }
    );
    Ok(status.code().unwrap_or(1).clamp(0, 255) as u8)
}

/// Deterministic stateless MCP 2026-07-28 mock server used by tests and `ctrace bench`.
pub fn echo_server() -> Res<u8> {
    let stdin = std::io::stdin();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut line = Vec::new();
    let mut input = stdin.lock();
    let info = json!({"name": "ctrace-echo", "version": chronotrace_core::VERSION});
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(err)? == 0 {
            break;
        }
        let msg = trim_eol(&line);
        if msg.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(msg) else {
            serde_json::to_writer(
                &mut out,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            )
            .map_err(err)?;
            out.write_all(b"\n").map_err(err)?;
            out.flush().map_err(err)?;
            continue;
        };
        let (Some(id), Some(method)) = (v.get("id"), v.get("method").and_then(Value::as_str))
        else {
            continue;
        };
        let result = match method {
            "server/discover" => {
                json!({"resultType":"complete","supportedVersions":[PROTOCOL_VERSION],
                "capabilities":{"tools":{}},"serverInfo": info,"ttlMs":60000,"cacheScope":"public"})
            }
            "tools/list" => {
                json!({"resultType":"complete","tools":[{"name":"echo","description":"Echo the arguments back",
                "inputSchema":{"type":"object"}}],"ttlMs":60000,"cacheScope":"public"})
            }
            "tools/call" => {
                let args = v
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({"resultType":"complete","content":[{"type":"text","text": args.to_string()}],"isError":false})
            }
            _ => {
                serde_json::to_writer(&mut out, &json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})).map_err(err)?;
                out.write_all(b"\n").map_err(err)?;
                out.flush().map_err(err)?;
                continue;
            }
        };
        let mut result = result;
        result["_meta"] = json!({ META_SERVER_INFO: info });
        serde_json::to_writer(&mut out, &json!({"jsonrpc":"2.0","id":id,"result":result}))
            .map_err(err)?;
        out.write_all(b"\n").map_err(err)?;
        out.flush().map_err(err)?;
    }
    Ok(0)
}
