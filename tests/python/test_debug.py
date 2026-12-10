"""Unit tests for debugger sessions (design specification section 11.7)."""

from __future__ import annotations

import sys
import time
from typing import Any

import pytest

from muru import _context, _debug


def output_until(session_id: int, text: str, wanted: str) -> str:
    """Send `text`, then gather what pdb writes until `wanted` shows."""

    seen = _debug.exchange(session_id, text, 2.0)["output"]
    deadline = time.monotonic() + 10

    while wanted not in seen and time.monotonic() < deadline:
        seen += _debug.exchange(session_id, "", 0.5)["output"]

    return seen


def test_a_session_with_no_breakpoint_has_a_thread_of_its_own() -> None:
    assert _debug.waiting() == {"waiting": []}
    opened = _debug.attach()
    assert opened["where"] == "a thread of its own"
    prompt = opened["output"]

    if "(Pdb)" not in prompt:
        prompt += output_until(opened["session"], "", "(Pdb)")

    assert "(Pdb)" in prompt

    assert "42" in output_until(opened["session"], "p 6 * 7", "42")
    assert _debug.detach(opened["session"])["ended"]


def test_install_leaves_a_hook_named_in_the_environment(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(sys, "breakpointhook", sys.__breakpointhook__)
    monkeypatch.setenv("PYTHONBREAKPOINT", "pdb.set_trace")
    _debug.install(0, None)
    assert sys.breakpointhook is sys.__breakpointhook__

    monkeypatch.delenv("PYTHONBREAKPOINT")
    _debug.install(0, None)
    assert sys.breakpointhook is _debug.breakpoint_hook


def test_a_breakpoint_has_the_edge_hold_its_request_until_it_lets_go(
    native: Any, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    # Issue 1276: a request on a thread of its own is held from the
    # wait until the wait ends with nobody attached, or the session that
    # took it ends; one on the event loop is not, and the line says so.

    calls: list[tuple[str, str | None]] = []
    serving = {"request": "01HELD"}

    def hold_request() -> str | None:
        calls.append(("hold", serving["request"]))
        return serving["request"]

    monkeypatch.setattr(
        native, "suspend_timeouts", lambda: serving["request"] is not None, raising=False
    )
    monkeypatch.setattr(native, "hold_request", hold_request, raising=False)
    monkeypatch.setattr(
        native, "release_request", lambda held: calls.append(("release", held)), raising=False
    )
    monkeypatch.setitem(_debug._worker, "report", -1)

    _debug.breakpoint_hook(timeout=0.05)
    assert calls == [("hold", "01HELD"), ("release", "01HELD")]
    written = capsys.readouterr().err
    assert "waits 0.05 s for muructl debug attach" in written, written
    assert "still run" not in written, written

    # A session that takes the breakpoint lets the request go at its end.

    calls.clear()
    waiting = _debug.Waiting(sys._getframe())
    waiting.held = "01HELD"
    monkeypatch.setattr(_debug, "_waiting", [waiting])
    opened = _debug.attach()
    assert waiting.session is not None and waiting.session.held == "01HELD"
    waiting.session.finish()
    waiting.session.finish()
    assert calls == [("release", "01HELD")]
    _debug._sessions.pop(opened["session"], None)

    # A request on the event loop is not held, and its line says that
    # the timeouts and the deadline still run.

    calls.clear()
    serving["request"] = None
    token = _context._request_id.set("01LOOP")

    try:
        _debug.breakpoint_hook(timeout=0.05)
    finally:
        _context._request_id.reset(token)

    assert calls == [("hold", None)]
    assert (
        "; this request is on the event loop, so its timeouts and deadline still run"
        in capsys.readouterr().err
    )
