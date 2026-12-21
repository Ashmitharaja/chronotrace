//! JSON-RPC 2.0 / MCP `2026-07-28` (stateless) message handling.
//!
//! The 2026-07-28 revision removed `initialize` and protocol sessions; each request carries its
//! protocol version and client capabilities in `params._meta`. Cross-call state, when a server
//! needs it, is an explicit server-minted *handle* passed as an ordinary tool argument.
use crate::event::Kind;
use crate::hash::Hash;
use serde_json::{json, Map, Value};
use std::borrow::Cow;

pub const PROTOCOL_VERSION: &str = "2026-07-28";
pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
pub const META_LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";

/// Spec-defined: header and `_meta` agree on a version the server does not implement.
pub const ERR_UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
/// ChronoTrace: replay could not match the request. In the implementation-defined range
/// (-32000..=-32019); -32020..=-32099 is reserved by the MCP specification.
pub const ERR_REPLAY_DIVERGENCE: i64 = -32010;

/// A classified message.
#[derive(Debug, Clone)]
pub struct Msg {
    pub kind: Kind,
    pub id: Option<Value>,
    pub method: Option<String>,
    /// Method, `tools/call:<tool>`, `prompts/get:<prompt>`; empty for responses.
    pub name: String,
    pub handle: String,
    pub protocol_version: Option<String>,
    pub value: Option<Value>,
}

/// Classify one raw message. Never fails: non-JSON input becomes a `Mark` named `<invalid-json>`
/// and is still recorded byte-for-byte.
pub fn parse(raw: &[u8]) -> Msg {
    let Ok(v) = serde_json::from_slice::<Value>(raw) else {
        return Msg {
            kind: Kind::Mark,
            id: None,
            method: None,
            name: "<invalid-json>".into(),
            handle: String::new(),
            protocol_version: None,
            value: None,
        };
    };
    let Some(obj) = v.as_object() else {
        let name = if v.is_array() {
            "<batch>"
        } else {
            "<non-object>"
        };
        return Msg {
            kind: Kind::Mark,
            id: None,
            method: None,
            name: name.into(),
            handle: String::new(),
            protocol_version: None,
            value: Some(v),
        };
    };
    let id = obj.get("id").cloned();
    let method = obj
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_string);
    let kind = match (&method, &id) {
        (Some(_), Some(_)) => Kind::Request,
        (Some(_), None) => Kind::Notification,
        (None, Some(_)) if obj.contains_key("error") => Kind::Error,
        (None, Some(_)) => Kind::Response,
        (None, None) => Kind::Mark,
    };
    let params = obj.get("params");
    let mut name = method.clone().unwrap_or_default();
    if let (Some(m), Some(n)) = (
        method.as_deref(),
        params.and_then(|p| p.get("name")).and_then(Value::as_str),
    ) {
        if m == "tools/call" || m == "prompts/get" {
            name = format!("{m}:{n}");
        }
    }
    let handle = params
        .and_then(|p| p.get("arguments"))
        .and_then(find_handle)
        .unwrap_or_default();
    let protocol_version = params
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(META_PROTOCOL_VERSION))
        .and_then(Value::as_str)
        .map(str::to_string);
    Msg {
        kind,
        id,
        method,
        name,
        handle,
        protocol_version,
        value: Some(v),
    }
}

/// Heuristic: a string argument named `handle`, `*_handle` or `*Handle`.
pub fn find_handle(args: &Value) -> Option<String> {
    args.as_object()?.iter().find_map(|(k, v)| {
        let hit = k == "handle" || k.ends_with("_handle") || k.ends_with("Handle");
        if hit {
            v.as_str().map(str::to_string)
        } else {
            None
        }
    })
}

/// Canonical JSON: sorted object keys, no whitespace.
pub fn canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_unstable();
            out.push(b'{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k).expect("write to Vec");
                out.push(b':');
                canonical(&m[*k], out);
            }
            out.push(b'}');
        }
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                canonical(x, out);
            }
            out.push(b']');
        }
        _ => serde_json::to_writer(&mut *out, v).expect("write to Vec"),
    }
}

fn strip_meta(m: &mut Map<String, Value>) {
    if let Some(Value::Object(meta)) = m.get_mut("_meta") {
        meta.retain(|k, _| k == META_PROTOCOL_VERSION);
        if meta.is_empty() {
            m.remove("_meta");
        }
    }
}

/// Remove what must not affect matching: the JSON-RPC `id` and every `_meta` key except the
/// protocol version (trace context, client/server info, log level).
pub fn normalize(v: &mut Value) {
    if let Value::Object(m) = v {
        m.remove("id");
        for key in ["params", "result"] {
            if let Some(Value::Object(inner)) = m.get_mut(key) {
                strip_meta(inner);
            }
        }
    }
}

/// Key used to match a live request against recorded ones.
pub fn match_key(channel: &str, name: &str, raw: &[u8]) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(channel.as_bytes());
    h.update(&[0]);
    h.update(name.as_bytes());
    h.update(&[0]);
    match serde_json::from_slice::<Value>(raw) {
        Ok(mut v) => {
            normalize(&mut v);
            let mut buf = Vec::with_capacity(raw.len());
            canonical(&v, &mut buf);
            h.update(&buf);
        }
        Err(_) => {
            h.update(raw);
        }
    }
    *h.finalize().as_bytes()
}

/// Replace the `id` of a recorded response. Returns the bytes unchanged when the id already matches.
pub fn rewrite_id<'a>(raw: &'a [u8], new_id: &Value) -> Cow<'a, [u8]> {
    let Ok(mut v) = serde_json::from_slice::<Value>(raw) else {
        return Cow::Borrowed(raw);
    };
    match v.as_object_mut() {
        Some(m) if m.get("id") != Some(new_id) => {
            m.insert("id".into(), new_id.clone());
            Cow::Owned(serde_json::to_vec(&v).expect("serialize"))
        }
        _ => Cow::Borrowed(raw),
    }
}

pub fn error_response(id: &Value, code: i64, message: &str, data: Option<Value>) -> Vec<u8> {
    let mut err = json!({ "code": code, "message": message });
    if let Some(d) = data {
        err["data"] = d;
    }
    serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": id, "error": err })).expect("serialize")
}

/// Signals that a peer is not speaking stateless 2026-07-28 MCP.
pub fn lint(m: &Msg) -> Option<&'static str> {
    match m.method.as_deref() {
        Some("initialize") | Some("notifications/initialized") => {
            Some("legacy initialize handshake (removed in MCP 2026-07-28)")
        }
        Some("ping") => Some("ping (removed in MCP 2026-07-28)"),
        Some("logging/setLevel") => Some("logging/setLevel (removed; use _meta logLevel per request)"),
        Some(_) if m.kind == Kind::Request && m.protocol_version.is_none() => {
            Some("request without io.modelcontextprotocol/protocolVersion in _meta (pre-2026-07-28 client)")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_tool_call_with_handle() {
        let raw = br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_rows","arguments":{"cursor_handle":"h_9","n":5},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
        let m = parse(raw);
        assert_eq!(m.kind, Kind::Request);
        assert_eq!(m.name, "tools/call:read_rows");
        assert_eq!(m.handle, "h_9");
        assert_eq!(m.protocol_version.as_deref(), Some(PROTOCOL_VERSION));
        assert!(lint(&m).is_none());
    }

    #[test]
    fn match_key_ignores_id_and_volatile_meta() {
        let a = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","traceparent":"00-aa-bb-01"}}}"#;
        let b = br#"{"params":{"_meta":{"traceparent":"00-cc-dd-01","io.modelcontextprotocol/protocolVersion":"2026-07-28"}},"method":"tools/list","id":"x","jsonrpc":"2.0"}"#;
        let c = br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-11-25"}}}"#;
        assert_eq!(
            match_key("mcp", "tools/list", a),
            match_key("mcp", "tools/list", b)
        );
        assert_ne!(
            match_key("mcp", "tools/list", a),
            match_key("mcp", "tools/list", c)
        );
    }

    #[test]
    fn rewrite_id_is_noop_when_equal() {
        let raw = br#"{"jsonrpc":"2.0","id":5,"result":{"z":1,"a":2}}"#;
        assert!(matches!(rewrite_id(raw, &json!(5)), Cow::Borrowed(_)));
        let out = rewrite_id(raw, &json!("abc"));
        assert_eq!(
            &*out,
            br#"{"jsonrpc":"2.0","id":"abc","result":{"z":1,"a":2}}"#
        );
    }

    #[test]
    fn lint_flags_legacy() {
        assert!(lint(&parse(
            br#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}"#
        ))
        .is_some());
        assert!(lint(&parse(br#"{"jsonrpc":"2.0","id":0,"method":"tools/list"}"#)).is_some());
    }
}
