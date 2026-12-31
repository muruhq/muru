"""The event loop a worker runs on (design specification section 6.6)."""

from __future__ import annotations

import argparse
import asyncio
import os
import subprocess
import sys
from typing import Any

import pytest

from muru import _asgi, host


def missing(monkeypatch: pytest.MonkeyPatch) -> None:
    """Make uvloop impossible to import, whether it is installed or not."""

    monkeypatch.setitem(sys.modules, "uvloop", None)


def release(resolved: str | None) -> host.Release:
    """A release whose application was found to be of an interface."""

    made = host.Release("app:application", None, host.Context(app="app"))
    made.resolved = resolved
    return made


def settings(*arguments: str) -> argparse.Namespace:
    return host.parse_args(["--app", "app:application", "--socket-dir", "/tmp", *arguments])


@pytest.mark.parametrize("kind", _asgi.EVENT_LOOPS)
def test_a_loop_is_of_the_kind_asked_for_and_says_so(kind: str) -> None:
    if kind == "uvloop":
        pytest.importorskip("uvloop")

    loop = _asgi.new_event_loop(kind)

    try:
        assert _asgi.loop_name(loop) == kind
        assert loop.run_until_complete(asyncio.sleep(0, "ran")) == "ran"
    finally:
        loop.close()


def test_a_loop_of_another_kind_is_named_by_its_class() -> None:
    class Own(asyncio.SelectorEventLoop):
        """A loop an application's own policy could make."""

    loop = Own()

    try:
        assert _asgi.loop_name(loop) == f"{__name__}.{Own.__qualname__}"
    finally:
        loop.close()


def test_a_loop_that_cannot_watch_a_descriptor_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    class Blind(asyncio.SelectorEventLoop):
        """A loop without the part of asyncio that a worker wakes it by."""

        def add_reader(self, fd: Any, callback: Any, *args: Any) -> None:
            raise NotImplementedError

    made: list[Blind] = []

    def make() -> Blind:
        made.append(Blind())
        return made[-1]

    monkeypatch.setattr(asyncio, "new_event_loop", make)

    with pytest.raises(RuntimeError, match=r"Blind, .* does not support add_reader\(\)"):
        _asgi.new_event_loop()

    assert made[0].is_closed()


def test_without_uvloop_the_error_says_what_to_install(monkeypatch: pytest.MonkeyPatch) -> None:
    missing(monkeypatch)

    with pytest.raises(RuntimeError, match="add it to the project's dependencies"):
        _asgi.new_event_loop("uvloop")

    # asyncio's needs nothing.

    _asgi.new_event_loop("asyncio").close()


def test_uvloop_is_not_imported_unless_it_is_asked_for() -> None:
    program = (
        "import sys; from muru import _asgi, host; _asgi.new_event_loop().close(); "
        "sys.exit('uvloop' in sys.modules)"
    )

    # The runtime need not be installed where the unit tests run, so the
    # process finds it where this one does.

    path = os.pathsep.join(entry for entry in sys.path if entry)
    completed = subprocess.run(
        [sys.executable, "-c", program], env={**os.environ, "PYTHONPATH": path}, check=False
    )
    assert completed.returncode == 0


def test_the_loop_is_read_from_the_arguments() -> None:
    assert settings().loop == "asyncio"
    parsed = settings("--loop", "uvloop", "--group-loop", "api=asyncio")
    assert parsed.loop == "uvloop"
    assert dict(parsed.group_loop) == {"api": {"loop": "asyncio"}}

    for text in ("api=auto", "api=", "api", "=uvloop"):
        with pytest.raises(argparse.ArgumentTypeError, match="NAME=LOOP"):
            host.parse_group_loop(text)


def test_an_event_loop_is_needed_for_asgi_grpc_and_what_is_handed_to_asgi() -> None:
    assert host.needs_event_loop([("wsgi", None), ("asgi", None)])
    assert host.needs_event_loop([("grpc", None)])
    assert host.needs_event_loop([("wsgi", "asgi")])
    assert not host.needs_event_loop([("wsgi", None), ("wsgi", "wsgi")])

    # An application no one has loaded yet is not known to need one.

    assert not host.needs_event_loop([(None, None)])


def test_uvloop_is_looked_for_only_where_a_worker_would_run_on_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    missing(monkeypatch)
    group = ("--group", "api=1,1,1,1")

    # Nothing asks for it, or nothing that does needs an event loop.

    host.check_event_loops(settings(), release("asgi"), [])
    host.check_event_loops(settings("--loop", "uvloop"), release("wsgi"), [])
    host.check_event_loops(settings("--loop", "uvloop"), release(None), [])
    host.check_event_loops(
        settings(*group, "--group-loop", "api=uvloop", "--optional-group", "api"),
        release("asgi"),
        [],
    )

    # The release's workers, or a group's own.

    for arguments in (("--loop", "uvloop"), (*group, "--group-loop", "api=uvloop")):
        with pytest.raises(RuntimeError, match="needs the uvloop package"):
            host.check_event_loops(settings(*arguments), release("asgi"), [])
