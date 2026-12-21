//! OTLP/JSON export of request/response pairs as spans with `gen_ai.*` and `mcp.*` attributes.
//!
//! Attribute names follow the OpenTelemetry GenAI semantic conventions (now maintained in
//! `open-telemetry/semantic-conventions-genai`, status: development). They may still change;
//! see LIMITATIONS.md. Message content is only exported with `with_content = true`.
use crate::event::{Dir, Kind};
use crate::hash::hex;
use crate::reader::TraceReader;
use crate::Result;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct OtelOptions {
    pub service_name: String,
    pub with_content: bool,
}

impl Default for OtelOptions {
    fn default() -> Self {
        Self {
            service_name: "chronotrace".into(),
            with_content: false,
        }
    }
}

fn attr(k: &str, v: Value) -> Value {
    let value = match v {
        Value::String(s) => json!({ "stringValue": s }),
        Value::Bool(b) => json!({ "boolValue": b }),
        Value::Number(n) if n.is_i64() || n.is_u64() => json!({ "intValue": n.to_string() }),
        Value::Number(n) => json!({ "doubleValue": n.as_f64() }),
        Value::Array(a) => {
            json!({ "arrayValue": { "values": a.into_iter().map(|x| attr("", x)["value"].clone()).collect::<Vec<_>>() } })
        }
        other => json!({ "stringValue": other.to_string() }),
    };
    json!({ "key": k, "value": value })
}

struct Open {
    step: u64,
    ts: i64,
    channel: String,
    name: String,
    handle: String,
    request: Value,
}

fn span_id(trace_id: &[u8; 16], channel: &str, corr: u64, step: u64) -> String {
    let mut h = blake3::Hasher::new();
    h.update(trace_id);
    h.update(channel.as_bytes());
    h.update(&corr.to_le_bytes());
    h.update(&step.to_le_bytes());
    hex(&h.finalize().as_bytes()[..8])
}

fn build_span(
    trace_id: &[u8; 16],
    corr: u64,
    o: &Open,
    end: i64,
    resp: Option<(&Value, bool)>,
    opts: &OtelOptions,
) -> Value {
    let mut attrs = vec![attr("chronotrace.step", json!(o.step))];
    let mut name = o.name.clone();
    if let Some(provider) = o
        .channel
        .strip_prefix("llm:")
        .or_else(|| (o.channel == "llm").then_some("unknown"))
    {
        name = format!("chat {}", o.name);
        attrs.push(attr("gen_ai.operation.name", json!("chat")));
        attrs.push(attr("gen_ai.provider.name", json!(provider)));
        attrs.push(attr("gen_ai.request.model", json!(o.name)));
        if let Some(mt) = o.request.get("max_tokens").filter(|v| v.is_u64()) {
            attrs.push(attr("gen_ai.request.max_tokens", mt.clone()));
        }
        if let Some((r, _)) = resp {
            if let Some(m) = r.get("model").and_then(Value::as_str) {
                attrs.push(attr("gen_ai.response.model", json!(m)));
            }
            if let Some(id) = r.get("id").and_then(Value::as_str) {
                attrs.push(attr("gen_ai.response.id", json!(id)));
            }
            let u = r.get("usage");
            let input = u.and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")));
            let output = u.and_then(|u| {
                u.get("output_tokens")
                    .or_else(|| u.get("completion_tokens"))
            });
            if let Some(i) = input.filter(|v| v.is_u64()) {
                attrs.push(attr("gen_ai.usage.input_tokens", i.clone()));
            }
            if let Some(o) = output.filter(|v| v.is_u64()) {
                attrs.push(attr("gen_ai.usage.output_tokens", o.clone()));
            }
            let reason = r
                .get("stop_reason")
                .or_else(|| r.pointer("/choices/0/finish_reason"));
            if let Some(s) = reason.and_then(Value::as_str) {
                attrs.push(attr("gen_ai.response.finish_reasons", json!([s])));
            }
            if opts.with_content {
                attrs.push(attr(
                    "gen_ai.input.messages",
                    json!(o
                        .request
                        .get("messages")
                        .cloned()
                        .unwrap_or(Value::Null)
                        .to_string()),
                ));
                let out = r
                    .get("content")
                    .or_else(|| r.pointer("/choices/0/message"))
                    .cloned()
                    .unwrap_or(Value::Null);
                attrs.push(attr("gen_ai.output.messages", json!(out.to_string())));
            }
        }
    } else {
        let method = o
            .request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or(&o.name)
            .to_string();
        attrs.push(attr("mcp.method.name", json!(method)));
        if let Some(id) = o.request.get("id") {
            attrs.push(attr("jsonrpc.request.id", json!(id.to_string())));
        }
        if let Some(v) = o
            .request
            .pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
            .and_then(Value::as_str)
        {
            attrs.push(attr("mcp.protocol.version", json!(v)));
        }
        if let Some(tool) = o.name.strip_prefix("tools/call:") {
            name = format!("execute_tool {tool}");
            attrs.push(attr("gen_ai.operation.name", json!("execute_tool")));
            attrs.push(attr("gen_ai.tool.name", json!(tool)));
            if opts.with_content {
                let args = o
                    .request
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or(Value::Null);
                attrs.push(attr("gen_ai.tool.call.arguments", json!(args.to_string())));
                if let Some((r, _)) = resp {
                    attrs.push(attr(
                        "gen_ai.tool.call.result",
                        json!(r.get("result").cloned().unwrap_or(Value::Null).to_string()),
                    ));
                }
            }
        }
    }
    if !o.handle.is_empty() {
        attrs.push(attr("chronotrace.handle", json!(o.handle)));
    }
    let mut status = json!({});
    match resp {
        Some((r, true)) => {
            let code = r
                .pointer("/error/code")
                .map(|c| c.to_string())
                .unwrap_or_else(|| "error".into());
            attrs.push(attr("error.type", json!(code)));
            status = json!({ "code": 2, "message": r.pointer("/error/message").and_then(Value::as_str).unwrap_or("") });
        }
        Some((_, false)) => {}
        None => attrs.push(attr("chronotrace.unanswered", json!(true))),
    }
    json!({
        "traceId": hex(trace_id),
        "spanId": span_id(trace_id, &o.channel, corr, o.step),
        "name": name,
        "kind": 3,
        "startTimeUnixNano": o.ts.max(0).to_string(),
        "endTimeUnixNano": end.max(o.ts).max(0).to_string(),
        "attributes": attrs,
        "status": status,
    })
}

/// Export a trace as one OTLP/JSON `ExportTraceServiceRequest`.
pub fn export(r: &TraceReader, opts: &OtelOptions) -> Result<Value> {
    let tid = r.header.trace_id;
    let mut open: HashMap<(String, u64), Open> = HashMap::new();
    let mut spans = Vec::new();
    r.visit(0..r.len(), &mut |e| {
        match (e.kind, e.dir) {
            (Kind::Request, Dir::ClientToServer) => {
                let request = serde_json::from_slice(&e.payload).unwrap_or(Value::Null);
                open.insert(
                    (e.channel.to_string(), e.corr),
                    Open {
                        step: e.step,
                        ts: e.ts_ns,
                        channel: e.channel.into(),
                        name: e.name.into(),
                        handle: e.handle.into(),
                        request,
                    },
                );
            }
            (Kind::Response | Kind::Error, Dir::ServerToClient) => {
                if let Some(o) = open.remove(&(e.channel.to_string(), e.corr)) {
                    let v: Value = serde_json::from_slice(&e.payload).unwrap_or(Value::Null);
                    spans.push((
                        o.step,
                        build_span(
                            &tid,
                            e.corr,
                            &o,
                            e.ts_ns,
                            Some((&v, e.kind == Kind::Error)),
                            opts,
                        ),
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    for ((_, corr), o) in open.drain() {
        spans.push((o.step, build_span(&tid, corr, &o, o.ts, None, opts)));
    }
    spans.sort_by_key(|(s, _)| *s);
    Ok(json!({
        "resourceSpans": [{
            "resource": { "attributes": [attr("service.name", json!(opts.service_name)), attr("chronotrace.trace_id", json!(hex(&tid)))] },
            "scopeSpans": [{
                "scope": { "name": "chronotrace", "version": crate::VERSION },
                "spans": spans.into_iter().map(|(_, s)| s).collect::<Vec<_>>()
            }]
        }]
    }))
}
