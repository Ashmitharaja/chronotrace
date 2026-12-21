import json
import os
import tempfile

import pytest

import chronotrace as ct


def _req(i, args):
    return json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                       "params": {"name": "search", "arguments": args,
                                  "_meta": {"io.modelcontextprotocol/protocolVersion": ct.MCP_PROTOCOL_VERSION}}}).encode()


def test_write_read_verify_and_time_travel(tmp_path):
    p = str(tmp_path / "t.ctrace")
    with ct.TraceWriter(p) as w:
        for i in range(50):
            w.append("request", "mcp", "tools/call:search", _req(i, {"q": f"x{i}", "handle": "h_1"}), corr=i, handle="h_1", ts_ns=i)
            w.append("response", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","id":%d,"result":{"resultType":"complete"}}' % i, dir="s2c", corr=i, ts_ns=i)
    r = ct.TraceReader(p)
    assert len(r) == 100
    assert r.verify()["ok"]
    e = r.get(42)
    assert e["kind"] == "request" and e["corr"] == 21 and e["handle"] == "h_1"
    assert json.loads(e["payload"])["params"]["arguments"]["q"] == "x21"
    assert [x["step"] for x in r.events(10, 13)] == [10, 11, 12]
    with pytest.raises(IndexError):
        r.get(100)


def test_cassette_replay_never_calls_live(tmp_path):
    p = str(tmp_path / "c.ctrace")
    calls = []

    def live(x):
        calls.append(x)
        return json.dumps({"answer": x * 2})

    with ct.Cassette.record(p, logical_clock=True) as tape:
        a = [tape.call("llm:test", "m", json.dumps({"x": i}), lambda i=i: live(i)) for i in range(5)]
    assert len(calls) == 5
    with ct.Cassette.replay(p) as tape:
        b = [tape.call("llm:test", "m", json.dumps({"x": i}), lambda: pytest.fail("live call during replay")) for i in range(5)]
    assert a == b
    with ct.Cassette.replay(p) as tape:
        with pytest.raises(ct.DivergenceError):
            tape.call("llm:test", "m", json.dumps({"x": 99}), lambda: b"")


def test_fork_parity_and_otlp(tmp_path):
    a, c = str(tmp_path / "a.ctrace"), str(tmp_path / "c.ctrace")
    with ct.TraceWriter(a) as w:
        for i in range(20):
            w.append("request", "mcp", "tools/call:search", _req(i, {"q": i}), corr=i, ts_ns=i)
            w.append("response", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","id":%d,"result":{}}' % i, dir="s2c", corr=i, ts_ns=i + 1)
    f = ct.TraceWriter.fork(a, 10, c)
    f.append("mark", "mark", "ablation", b"{}", dir="internal")
    f.finish()
    rc = ct.TraceReader(c)
    assert len(rc) == 11 and rc.prefix_len == 10 and rc.verify()["ok"]
    assert ct.parity(a, c)["first_divergence"] == 10
    otlp = json.loads(ct.TraceReader(a).export_otlp())
    spans = otlp["resourceSpans"][0]["scopeSpans"][0]["spans"]
    assert len(spans) == 20 and spans[0]["name"] == "execute_tool search"


def test_redaction_and_replayer(tmp_path):
    p = str(tmp_path / "r.ctrace")
    with ct.TraceWriter(p, redact=True, secret=b"k") as w:
        w.append("request", "mcp", "tools/call:search", _req(1, {"q": "a", "api_key": "sk-123"}), corr=1, ts_ns=1)
        w.append("response", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","id":1,"result":{"ok":true}}', dir="s2c", corr=1, ts_ns=2)
    assert b"sk-123" not in ct.TraceReader(p).get(0)["payload"]
    rp = ct.Replayer(p)
    with pytest.raises(ct.DivergenceError):  # live request is not redacted: the raw replayer cannot match it
        rp.respond(_req(1, {"q": "a", "api_key": "sk-123"}))


CROSS_LANGUAGE_ROOT = "3f2659f3ef76360da600cd65799c63fa323cd55a2a5f26a400eb3f5bd5acc218"  # must equal crates/chronotrace-core/tests/golden.rs


def test_cross_language_root(tmp_path):
    p = str(tmp_path / "x.ctrace")
    w = ct.TraceWriter(p)
    common = dict(corr=7, handle="h_1")
    w.append("request", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"search","arguments":{"handle":"h_1"}}}', dir="c2s", ts_ns=1000, **common)
    w.append("notification", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}', dir="s2c", ts_ns=1001, **common)
    w.append("response", "mcp", "tools/call:search", b'{"jsonrpc":"2.0","id":7,"result":{"resultType":"complete"}}', dir="s2c", ts_ns=1002, **common)
    assert w.finish()["root"] == CROSS_LANGUAGE_ROOT
