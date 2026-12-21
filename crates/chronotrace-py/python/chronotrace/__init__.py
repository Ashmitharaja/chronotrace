"""ChronoTrace: deterministic record/replay and time travel for AI agents and MCP.

Thin bindings over the Rust core. See https://github.com/Ashmitharaja/chronotrace.
"""
from __future__ import annotations

from typing import Callable, Optional, Union

from . import _native
from ._native import (  # noqa: F401
    ChronoTraceError,
    DivergenceError,
    Replayer,
    TraceReader,
    TraceWriter,
    parity,
)

__version__: str = _native.__version__
MCP_PROTOCOL_VERSION: str = _native.MCP_PROTOCOL_VERSION

Bytes = Union[bytes, bytearray, memoryview, str]


def _b(x: Bytes) -> bytes:
    return x.encode("utf-8") if isinstance(x, str) else bytes(x)


class Cassette:
    """Record-or-replay any external call (LLM request, tool call, HTTP request...).

    In record mode ``call`` runs ``fn`` and stores request and response. In replay mode it returns
    the recorded response and never runs ``fn``; a request that does not match the recording raises
    :class:`DivergenceError`.
    """

    def __init__(self, native: _native.Cassette):
        self._c = native

    @classmethod
    def record(cls, path: str, *, logical_clock: bool = False, level: int = 3, redact: bool = False,
               mask: bool = False, secret: Optional[Bytes] = None, redact_keys: Optional[list] = None) -> "Cassette":
        return cls(_native.Cassette.record(path, logical_clock, level, redact, mask,
                                           None if secret is None else _b(secret), redact_keys or []))

    @classmethod
    def replay(cls, path: str, *, strict: bool = True, secret: Optional[Bytes] = None) -> "Cassette":
        return cls(_native.Cassette.replay(path, strict, None if secret is None else _b(secret)))

    @property
    def is_replay(self) -> bool:
        return self._c.is_replay

    def call(self, channel: str, name: str, request: Bytes, fn: Callable[[], Bytes]) -> bytes:
        req = _b(request)
        hit = self._c.lookup(channel, name, req)
        if hit is not None:
            return bytes(hit[0])
        resp = _b(fn())
        self._c.record_call(channel, name, req, resp, False)
        return resp

    def mark(self, name: str, payload: Bytes = b"") -> None:
        self._c.mark(name, _b(payload))

    def finish(self) -> Optional[str]:
        return self._c.finish()

    def __enter__(self) -> "Cassette":
        return self

    def __exit__(self, *exc) -> bool:
        self.finish()
        return False


__all__ = ["Cassette", "ChronoTraceError", "DivergenceError", "Replayer", "TraceReader", "TraceWriter",
           "parity", "MCP_PROTOCOL_VERSION", "__version__"]
