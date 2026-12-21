# chronotrace (Python)

Thin Python bindings over the ChronoTrace Rust core. Traces written from Python are byte-identical
to traces written by the `ctrace` CLI or the Node package.

```python
import chronotrace as ct

# record any external call, then replay it deterministically
with ct.Cassette.record("run.ctrace") as tape:
    answer = tape.call("llm:anthropic", "claude", request_bytes, lambda: call_model(request_bytes))

with ct.Cassette.replay("run.ctrace") as tape:          # no network, same bytes
    answer = tape.call("llm:anthropic", "claude", request_bytes, lambda: call_model(request_bytes))
```

See the repository README for the format, the CLI and benchmarks.
