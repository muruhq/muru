"""What is told of a request in flight (design specification section 11.7,
issue 510): the application thread it is on, which a worker tells the edge
of once the request has been there for a while, its wait for a worker and
how far its response is, in `WatchRequests` and `muructl requests --list`,
and with `--detail` what only its worker knows.
"""

from __future__ import annotations

import contextlib
import http.client
import json
import socket
import struct
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

import pytest
from support import server as support
from test_history import exported
from test_request_stream import Following, InFlight, wait_for
from test_run_admin import muructl

APP = """
import asyncio
import ctypes
import ctypes.util
import sys
import time
from urllib.parse import parse_qs

HEADERS = [("Content-Type", "text/plain")]


def seconds(query):
    return float(parse_qs(query).get("seconds", ["0"])[0])


def application(environ, start_response):
    path = environ["PATH_INFO"]
    wait = seconds(environ["QUERY_STRING"])

    if path == "/hold":
        # A call into C that never lets go of the GIL.

        ctypes.PyDLL(ctypes.util.find_library("c")).usleep(int(wait * 1_000_000))
    elif path == "/handoff":
        time.sleep(wait / 2)
        return environ["muru.wsgi_to_asgi"].handoff(looping)
    elif path == "/read":
        environ["wsgi.input"].read()
    elif path == "/stream":
        start_response("200 OK", HEADERS)
        return streamed(wait)
    elif path == "/large":
        start_response("200 OK", HEADERS)
        return (bytes(1024 * 1024) for _ in range(64))
    else:
        time.sleep(wait)

    start_response("200 OK", HEADERS)
    return [str(getattr(sys, "_is_gil_enabled", lambda: True)()).encode()]


def streamed(wait):
    yield b"first"
    time.sleep(wait)
    yield b"last"


async def looping(scope, receive, send):
    query = scope["query_string"].decode()

    if scope["path"].endswith("/to-thread"):
        return scope["extensions"]["muru"]["asgi_to_wsgi"].handoff(application)

    if scope["path"].endswith("/sync"):
        await asyncio.to_thread(time.sleep, seconds(query))
    else:
        await asyncio.sleep(seconds(query))

    await send({"type": "http.response.start", "status": 200, "headers": []})
    await send({"type": "http.response.body", "body": b"looped"})
"""

PROJECT = """[project]
name = "detail"
version = "1.0.0"

[tool.muru]
entrypoint = "app:application"
processes = 1
threads = 2
handoff = "asgi"

[tool.muru.mounts.loop]
path = "/loop"
entrypoint = "app:looping"
interface = "asgi"
handoff = "wsgi"
"""


class Detail:
    """A development run of the project, one worker of two threads, with a
    reader of the requests in flight and one of those that finish."""

    def __init__(self, tmp_path: Path) -> None:
        project = tmp_path / "detail"
        project.mkdir()
        (project / "app.py").write_text(APP)
        (project / "pyproject.toml").write_text(PROJECT)
        self.runtime = support.short_dir("muru-rt-")
        self.server = support.start(
            None,
            workers=None,
            threads=None,
            chdir=project,
            args=["--access-log", "none"],
            env={"MURU_RUN_DIR": str(self.runtime)},
        )
        assert self.server.wait_for_log("admin socket"), self.server.log()
        admin = self.server.admin_socket()
        self.reader = InFlight(
            exported(tmp_path), admin, in_flight_limit=100, in_flight_min_age_ms=1
        )
        self.finishing = Following(admin, "--json")
        self.threads: list[threading.Thread] = []

        def started() -> bool:
            assert self.server.get("/begin").status == 200
            return bool(self.finishing.lines)

        wait_for(started)

    def send(self, target: str) -> None:
        def get() -> None:
            with contextlib.suppress(OSError, http.client.HTTPException):
                self.server.get(target)

        thread = threading.Thread(target=get)
        thread.start()
        self.threads.append(thread)

    def told(self, target: str) -> Any:
        """The request as the reader has it now, or none."""

        return next((row for row in list(self.reader.table.values()) if row.target == target), None)

    def once(self, target: str, known: Callable[[Any], bool]) -> Any:
        """The request as it is told of once `known` of it."""

        found: list[Any] = []

        def is_known() -> bool:
            row = self.told(target)

            if row is not None and known(row):
                found.append(row)

            return bool(found)

        wait_for(is_known)
        return found[0]

    def record(self, target: str) -> dict[str, Any]:
        """The access record of the request, once it has finished."""

        wait_for(lambda: target in self.finishing.targets())
        return next(row for row in self.finishing.records() if row["target"] == target)

    def words(self, *command: str) -> str:
        return muructl(self.runtime, *command, cwd=support.FIXTURES).stdout

    def listed(self, target: str) -> dict[str, Any]:
        answer = json.loads(self.words("requests", "--list", "--detail", "--json"))
        return next(row for row in answer["requests"] if row["target"] == target)

    def settle(self) -> None:
        for thread in self.threads:
            thread.join(timeout=20)

        self.threads.clear()

    def stop(self) -> None:
        self.settle()
        self.reader.close()
        self.finishing.stop()
        self.server.stop()


@pytest.fixture(scope="module")
def detail(tmp_path_factory: pytest.TempPathFactory) -> Iterator[Detail]:
    pytest.importorskip("grpc")
    run = Detail(tmp_path_factory.mktemp("detail"))

    try:
        yield run
    finally:
        run.stop()


def test_a_request_that_blocks_is_told_of_with_its_thread_and_its_wait(detail: Detail) -> None:
    # Two for the two threads, and one that waits for either.

    detail.send("/first?seconds=2")
    detail.send("/second?seconds=2")
    first = detail.once("/first?seconds=2", lambda row: row.HasField("thread"))
    second = detail.once("/second?seconds=2", lambda row: row.HasField("thread"))
    assert {first.thread, second.thread} == {0, 1}
    assert first.phase == "waiting for head" and not first.HasField("status")
    assert first.HasField("queue_ms") and first.queue_ms < 500
    assert first.dispatched_unix_ms >= first.started_unix_ms
    assert (first.route_path, first.mount) == ("", "default")

    detail.send("/third?seconds=1")
    queued = detail.once("/third?seconds=1", lambda row: True)
    assert (queued.state, queued.phase) == ("queued", "queued")

    for field in ("thread", "queue_ms", "dispatched_unix_ms", "status", "app_ms"):
        assert not queued.HasField(field), field

    third = detail.once("/third?seconds=1", lambda row: row.HasField("thread"))
    assert third.queue_ms > 500
    assert third.dispatched_unix_ms - third.started_unix_ms >= third.queue_ms - 5

    # The record that follows has the same thread and wait.

    for row in (first, second, third):
        record = detail.record(row.target)
        assert record["thread"] == row.thread
        assert record["queue_ms"] == pytest.approx(row.queue_ms, abs=0.01)

    detail.settle()


def test_a_request_that_holds_the_gil_has_its_thread_told(detail: Detail) -> None:
    # The second is on its thread too, where it waits for the GIL, unless
    # the worker's interpreter has none.

    gil = detail.server.get("/gil").body == b"True"
    detail.send("/hold?seconds=2")
    held = detail.once("/hold?seconds=2", lambda row: row.HasField("thread"))
    detail.send("/behind?seconds=1")
    behind = detail.once("/behind?seconds=1", lambda row: row.HasField("thread"))
    assert held.target not in detail.finishing.targets()
    assert {held.thread, behind.thread} == {0, 1}

    # Nor does the worker need the GIL to answer for them.

    listed = detail.listed("/hold?seconds=2")
    assert listed["in_worker"]["thread"] == listed["thread"] == held.thread
    assert listed["in_worker"]["app_phase"] == "call"
    waiting = detail.listed("/behind?seconds=1")["in_worker"]
    assert waiting["app_phase"] == ("" if gil else "call")

    assert detail.record(held.target)["thread"] == held.thread
    assert detail.record(behind.target)["thread"] == behind.thread
    detail.settle()


def test_a_request_on_the_event_loop_is_on_no_thread(detail: Detail) -> None:
    detail.send("/loop/wait?seconds=2")
    detail.send("/loop/sync?seconds=2")
    waiting = detail.once("/loop/wait?seconds=2", lambda row: row.state == "running")
    assert waiting.HasField("queue_ms") and waiting.mount == "loop"

    # A thread that runs synchronous code for one is its worker's to tell.

    wait_for(lambda: bool(detail.listed("/loop/sync?seconds=2")["in_worker"]["sync_threads"]))
    time.sleep(0.6)

    targets = ("/loop/wait?seconds=2", "/loop/sync?seconds=2")
    assert not any(detail.told(target).HasField("thread") for target in targets)

    for target in targets:
        assert detail.record(target)["thread"] is None

    detail.settle()


def test_a_handoff_takes_a_request_off_its_thread_or_puts_it_on_one(detail: Detail) -> None:
    detail.send("/handoff?seconds=1.6")
    begun = detail.once("/handoff?seconds=1.6", lambda row: row.HasField("thread"))
    assert begun.kind == "wsgi"
    detail.once(begun.target, lambda row: row.kind == "handoff" and not row.HasField("thread"))
    time.sleep(0.4)
    assert not detail.told(begun.target).HasField("thread")
    assert detail.record(begun.target)["thread"] == begun.thread

    detail.send("/loop/to-thread?seconds=1")
    taken = detail.once("/loop/to-thread?seconds=1", lambda row: row.HasField("thread"))
    assert taken.kind == "handoff" and taken.phase == "waiting for head"
    assert detail.record(taken.target)["thread"] == taken.thread
    detail.settle()


def test_the_listing_says_how_far_a_response_is_and_what_a_thread_waits_for(
    detail: Detail,
) -> None:
    detail.send("/stream?seconds=1.5")
    sending = detail.once("/stream?seconds=1.5", lambda row: row.phase == "sending body")
    assert sending.status == 200 and sending.HasField("app_ms") and sending.HasField("thread")
    listed = detail.listed(sending.target)
    assert listed["bytes"] == len(b"first") and listed["sent_by_edge"] is False
    assert listed["in_worker"]["app_phase"] == "iteration"
    assert listed["in_worker"]["blocked_on"] == ""

    header, *rows = detail.words("requests", "--list", "--detail").splitlines()
    assert header.split() == [
        "AGE", "PHASE", "KIND", "WORKER", "THREAD", "QUEUED", "STATUS", "HEAD", "BYTES",
        "NATIVE", "APPLICATION", "BLOCKED", "SYNC-THREADS", "TIMEOUT", "ROUTE", "REQUEST",
        "CLIENT", "REQUEST-ID",
    ]  # fmt: skip
    assert " sending " in rows[0] and " iteration " in rows[0]
    detail.settle()

    # A client that has sent half its body, and one that takes none of a
    # large response.

    with socket.create_connection(("127.0.0.1", detail.server.port)) as slow:
        slow.sendall(b"POST /read HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nhalf")
        wait_for(lambda: detail.listed("/read")["in_worker"]["blocked_on"] == "input")
        assert detail.listed("/read")["in_worker"]["app_phase"] == "call"

    with socket.create_connection(("127.0.0.1", detail.server.port)) as slow:
        slow.sendall(b"GET /large HTTP/1.1\r\nHost: localhost\r\n\r\n")
        wait_for(lambda: detail.listed("/large")["in_worker"]["blocked_on"] == "output")
        assert detail.listed("/large")["bytes"] > 0


# The frames of the worker link, and the messages of the few this speaks,
# written by hand: a peer from before a frame is one that never says it.

HELLO, REQUEST, RESPONSE, THREAD = 1, 2, 4, 17
END = 1


def text(number: int, value: str) -> bytes:
    return bytes([number << 3 | 2, len(value)]) + value.encode()


def flag(number: int) -> bytes:
    return bytes([number << 3, 1])


def frames_of(worker: Path, hello: bytes) -> list[int]:
    """The kinds of the frames a worker answers a request with that holds
    its thread for a second, to an edge that greets it with `hello`."""

    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as link:
        link.settimeout(10)
        link.connect(str(worker))
        stream = link.makefile("rb")

        def send(kind: int, flags: int, payload: bytes) -> None:
            link.sendall(struct.pack("<IBB", len(payload), kind, flags) + payload)

        def receive() -> int:
            length, kind, _ = struct.unpack("<IBB", stream.read(6))
            stream.read(length)
            return int(kind)

        send(HELLO, 0, hello)
        assert receive() == HELLO
        path = text(1, "1.0") + text(2, "by-hand") + text(3, "GET") + text(4, "http")
        send(REQUEST, END, path + text(5, "/old") + text(6, "seconds=1"))
        kinds = [receive()]

        while kinds[-1] != RESPONSE:
            kinds.append(receive())

        return kinds


def test_a_worker_and_an_edge_that_do_not_both_know_the_frame_work_together(
    detail: Detail,
) -> None:
    (worker,) = detail.runtime.rglob("worker-0.sock")
    new = text(1, "1.0") + flag(15)
    old = text(1, "1.0") + flag(13) + flag(14)
    assert frames_of(worker, new)[0] == THREAD

    # An edge that does not ask for the frame is sent none, and from here
    # the worker says no thread to anyone, as one from before the frame
    # does: the edge has the thread from the response head alone.

    assert THREAD not in frames_of(worker, old)

    # The reader hears of the request with a batch, half a second in, and
    # the thread would come with a later one, so the request runs for
    # well past the sleep.

    detail.send("/quiet?seconds=3")
    running = detail.once("/quiet?seconds=3", lambda row: row.state == "running")
    time.sleep(0.6)
    assert not detail.told(running.target).HasField("thread")
    assert detail.record(running.target)["status"] == 200
    assert detail.record(running.target)["thread"] is not None
    detail.settle()
