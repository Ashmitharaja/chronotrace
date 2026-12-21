//! Deterministic synthetic agent workloads for benchmarks and golden tests.
//!
//! These are *synthetic*. They model one common pattern (an LLM tool-use loop whose request
//! re-sends the conversation window, plus stateless MCP tool calls with server-minted handles).
//! Real traffic differs; BENCHMARKS.md reports both a redundant and a low-redundancy workload.
use crate::event::{Dir, Event, Kind};
use crate::fault::Rng;
use crate::mcp::{META_PROTOCOL_VERSION, PROTOCOL_VERSION};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy)]
pub struct SynthConfig {
    pub seed: u64,
    pub turns: usize,
    /// Messages kept in the LLM context window (older ones fall off the front).
    pub context_messages: usize,
    /// `false`: every LLM request carries only the newest message (little cross-event redundancy).
    pub redundant: bool,
}

impl Default for SynthConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            turns: 250,
            context_messages: 24,
            redundant: true,
        }
    }
}

const WORDS: &[&str] = &[
    "agent",
    "token",
    "vector",
    "latency",
    "cache",
    "replay",
    "branch",
    "commit",
    "schema",
    "result",
    "query",
    "index",
    "shard",
    "tensor",
    "gradient",
    "batch",
    "kernel",
    "buffer",
    "stream",
    "packet",
    "router",
    "policy",
    "reward",
    "episode",
    "invoice",
    "customer",
    "ticket",
    "order",
    "refund",
    "shipment",
    "warehouse",
    "region",
    "account",
    "balance",
    "ledger",
    "the",
    "a",
    "of",
    "to",
    "and",
    "in",
    "for",
    "with",
    "on",
    "is",
    "was",
    "by",
    "from",
    "this",
    "that",
    "returns",
    "contains",
    "matches",
    "updated",
    "pending",
    "failed",
    "succeeded",
    "retry",
    "timeout",
    "north",
    "south",
    "east",
    "west",
    "alpha",
    "beta",
    "gamma",
    "delta",
    "sigma",
    "omega",
    "paris",
    "tokyo",
    "lagos",
    "lima",
    "oslo",
    "delhi",
    "quito",
    "cairo",
    "seoul",
    "dublin",
    "1",
    "2",
    "3",
    "5",
    "8",
    "13",
    "21",
    "34",
    "55",
];

const TOOLS: &[&str] = &[
    "search_docs",
    "read_rows",
    "open_cursor",
    "get_weather",
    "create_ticket",
    "run_sql",
];

fn words(rng: &mut Rng, n: usize) -> String {
    let mut s = String::with_capacity(n * 7);
    for i in 0..n {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(WORDS[rng.below(WORDS.len() as u64) as usize]);
    }
    s
}

fn system_prompt() -> String {
    let mut rng = Rng::new(7);
    format!(
        "You are a careful operations agent. {}",
        words(&mut rng, 220)
    )
}

fn tool_schemas() -> Value {
    Value::Array(
        TOOLS
            .iter()
            .map(|t| {
                json!({
                    "name": t,
                    "description": format!("{t}: {}", words(&mut Rng::new(t.len() as u64), 40)),
                    "input_schema": {"type":"object","properties":{"query":{"type":"string"},"handle":{"type":"string"},"limit":{"type":"integer"}},"required":["query"]}
                })
            })
            .collect(),
    )
}

/// One agent run as a sequence of events (steps 0..).
pub fn agent_run(cfg: SynthConfig) -> Vec<Event> {
    let mut rng = Rng::new(cfg.seed);
    let sys = system_prompt();
    let tools = tool_schemas();
    let mut messages: Vec<Value> =
        vec![json!({"role":"user","content": format!("Task: {}", words(&mut rng, 30))})];
    let mut events = Vec::with_capacity(cfg.turns * 4);
    let mut ts: i64 = 1_767_225_600_000_000_000; // 2026-01-01T00:00:00Z
    let mut corr = 0u64;
    let mut handles: Vec<String> = Vec::new();
    let push = |events: &mut Vec<Event>,
                ts: i64,
                kind,
                dir,
                channel: &str,
                name: &str,
                corr,
                handle: &str,
                v: &Value| {
        events.push(Event {
            step: events.len() as u64,
            ts_ns: ts,
            kind,
            dir,
            channel: channel.into(),
            name: name.into(),
            corr,
            handle: handle.into(),
            payload: serde_json::to_vec(v).expect("serialize"),
        });
    };

    for t in 0..cfg.turns {
        // 1. LLM request
        let window: Vec<Value> = if cfg.redundant {
            messages[messages.len().saturating_sub(cfg.context_messages)..].to_vec()
        } else {
            vec![messages.last().cloned().unwrap()]
        };
        let req = json!({"model":"synthetic-model-1","max_tokens":1024,"system": if cfg.redundant { Value::String(sys.clone()) } else { Value::String(words(&mut rng, 30)) },
            "tools": if cfg.redundant { tools.clone() } else { Value::Array(vec![]) }, "messages": window});
        ts += 1_000_000 + rng.below(5_000_000) as i64;
        push(
            &mut events,
            ts,
            Kind::Request,
            Dir::ClientToServer,
            "llm:synthetic",
            "synthetic-model-1",
            corr,
            "",
            &req,
        );
        // 2. LLM response with a tool call
        let tool = TOOLS[rng.below(TOOLS.len() as u64) as usize];
        let handle = if !handles.is_empty() && rng.chance(0.5) {
            handles[rng.below(handles.len() as u64) as usize].clone()
        } else {
            String::new()
        };
        let mut input = json!({"query": words(&mut rng, 4), "limit": 1 + rng.below(50)});
        if !handle.is_empty() {
            input["handle"] = Value::String(handle.clone());
        }
        let n = 12 + rng.below(30) as usize;
        let text = words(&mut rng, n);
        let resp = json!({"id": format!("msg_{t:06}"), "type":"message","role":"assistant","model":"synthetic-model-1",
            "content":[{"type":"text","text": text},{"type":"tool_use","id": format!("toolu_{t:06}"),"name": tool,"input": input}],
            "stop_reason":"tool_use","usage":{"input_tokens": req.to_string().len() / 4, "output_tokens": 40 + rng.below(200)}});
        ts += 200_000_000 + rng.below(800_000_000) as i64;
        push(
            &mut events,
            ts,
            Kind::Response,
            Dir::ServerToClient,
            "llm:synthetic",
            "synthetic-model-1",
            corr,
            "",
            &resp,
        );
        corr += 1;
        // 3. MCP tools/call (stateless: protocol version in _meta, no session)
        let call = json!({"jsonrpc":"2.0","id": corr, "method":"tools/call","params":{"name": tool, "arguments": input,
            "_meta":{META_PROTOCOL_VERSION: PROTOCOL_VERSION, "io.modelcontextprotocol/clientInfo":{"name":"synthetic-agent","version":"0.1.0"},
            "traceparent": format!("00-{:032x}-{:016x}-01", rng.next_u64() as u128 * 3, rng.next_u64())}}});
        let name = format!("tools/call:{tool}");
        ts += 1_000_000;
        push(
            &mut events,
            ts,
            Kind::Request,
            Dir::ClientToServer,
            "mcp",
            &name,
            corr,
            &handle,
            &call,
        );
        if rng.chance(0.1) {
            let prog = json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken": corr, "progress": 50, "total": 100}});
            ts += 5_000_000;
            push(
                &mut events,
                ts,
                Kind::Notification,
                Dir::ServerToClient,
                "mcp",
                "notifications/progress",
                corr,
                "",
                &prog,
            );
        }
        ts += 2_000_000 + rng.below(50_000_000) as i64;
        let tool_text;
        if rng.chance(0.03) {
            tool_text = "error: upstream timeout".to_string();
            let err =
                json!({"jsonrpc":"2.0","id": corr,"error":{"code":-32603,"message": tool_text}});
            push(
                &mut events,
                ts,
                Kind::Error,
                Dir::ServerToClient,
                "mcp",
                &name,
                corr,
                &handle,
                &err,
            );
        } else {
            let n = 30 + rng.below(450) as usize;
            tool_text = words(&mut rng, n);
            let mut result = json!({"resultType":"complete","content":[{"type":"text","text": tool_text}],"isError":false,
                "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"synthetic-server","version":"1.0.0"}}});
            if tool == "open_cursor" || (handles.is_empty() && t == 0) {
                let h = format!("h_{:012x}", rng.next_u64() & 0xffff_ffff_ffff);
                result["structuredContent"] = json!({"handle": h});
                handles.push(h);
            }
            let ok = json!({"jsonrpc":"2.0","id": corr,"result": result});
            push(
                &mut events,
                ts,
                Kind::Response,
                Dir::ServerToClient,
                "mcp",
                &name,
                corr,
                &handle,
                &ok,
            );
        }
        corr += 1;
        messages.push(json!({"role":"assistant","content": resp["content"].clone()}));
        messages.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id": format!("toolu_{t:06}"),"content": tool_text}]}));
    }
    events
}
