"""The soft timeout (design specification section 7.6).

A request that runs past the soft timeout is interrupted where it is: a
WSGI thread gets ``muru.RequestTimeout`` raised in it, even while it waits
in the bridge for the request body, and an ASGI task is cancelled. The
edge answers 504 ``soft_timeout`` unless the application answers for
itself, the worker carries on serving, and streaming responses and
WebSockets are exempt from the soft and hard timeouts.
"""

from __future__ import annotations

import json
import re
import socket
import threading
import time
from typing import Any

import pytest
from support import server as support
from websockets.sync.client import connect


def pid_of(server: support.Server) -> int:
    return int(json.loads(server.get("/info").body)["pid"])


def read_response(sock: socket.socket) -> bytes:
    """Read one response with a Content-Length from the socket, and no more."""

    data = b""

    while b"\r\n\r\n" not in data:
        chunk = sock.recv(65536)
        assert chunk, data
        data += chunk

    head, _, body = data.partition(b"\r\n\r\n")
    length = next(
        int(line.split(b":", 1)[1])
        for line in head.split(b"\r\n")
        if line.lower().startswith(b"content-length:")
    )

    while len(body) < length:
        chunk = sock.recv(65536)
        assert chunk, data
        body += chunk

    return head + b"\r\n\r\n" + body


def test_a_wsgi_request_past_the_soft_timeout_is_interrupted() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "soft=1s"]
    )

    try:
        worker = pid_of(server)
        server.mark_log()
        started = time.monotonic()
        response = server.get("/busy?seconds=10", headers={"Accept": "application/json"})
        waited = time.monotonic() - started
        assert response.status == 504, response.body
        assert json.loads(response.body)["reason"] == "soft_timeout"
        assert waited < 3, waited

        # The log says which request was interrupted and where it was.

        assert server.wait_for_log("ran past the soft timeout of 1 s")
        assert server.wait_for_log("muru.RequestTimeout")
        log = server.log_since_mark()
        assert "GET /busy?seconds=10" in log
        assert "muru.RequestTimeout" in log and "plain_wsgi.py" in log, log
        assert log.count("ran past the soft timeout") == 1, log

        # Section 11.7: the event carries where the request was, taken
        # before it was interrupted, and the terminal says it once, in the
        # host's line for the event, which names its kind (issue 368).

        assert re.search(
            r"muru\.host\[\d+\]: request\.soft_timeout: worker 0 \(pid \d+\): request \S+ "
            r"GET /busy\?seconds=10 "
            r"ran past the soft timeout of 1 s at \S+ line \d+ in \w+",
            server.log_since_mark(),
        ), server.log_since_mark()

        # The access log has the time the application ran until it was
        # interrupted, not none (issue 367).

        assert server.wait_for_log("reason=soft_timeout")
        ran = re.search(
            r"\b504 GET /busy\?seconds=10 .* app=([\d.]+)(ms|s) ", server.log_since_mark()
        )
        assert ran, server.log_since_mark()
        assert float(ran[1]) / (1000 if ran[2] == "ms" else 1) >= 0.9, ran[0]

        # The worker is the same one, and nothing is left over from the
        # interruption for the requests that follow on its threads.

        assert pid_of(server) == worker

        for _ in range(6):
            assert server.get("/busy?seconds=0.05").body == b"busy"
    finally:
        server.stop()


def test_a_thread_waiting_for_the_body_is_woken() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "soft=1s"]
    )

    try:
        started = time.monotonic()

        with socket.create_connection(("127.0.0.1", server.port), timeout=10) as sock:
            sock.sendall(
                b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 100\r\n"
                b"Accept: application/json\r\n\r\npartial"
            )
            data = read_response(sock)

        assert time.monotonic() - started < 3
        assert data.startswith(b"HTTP/1.1 504"), data
        assert b'"reason":"soft_timeout"' in data.replace(b" ", b""), data
        assert server.get("/").status == 200
    finally:
        server.stop()


def test_an_application_can_answer_a_timeout_itself() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "soft=1s"]
    )

    try:
        response = server.get("/busy-handled?seconds=10")
        assert response.status == 503
        assert response.body == b"took too long\n"
        assert server.get("/busy-handled?seconds=0.05").body == b"busy"
    finally:
        server.stop()


@pytest.mark.parametrize("loop", support.EVENT_LOOPS)
def test_an_asgi_request_past_the_soft_timeout_is_cancelled(loop: str) -> None:
    server = support.start(
        "plain_asgi:application",
        workers=1,
        threads=None,
        args=["--timeout", "soft=1s", *support.loop_args(loop)],
    )

    try:
        server.mark_log()
        started = time.monotonic()
        response = server.get("/sleep?seconds=10", headers={"Accept": "application/json"})
        assert time.monotonic() - started < 3
        assert response.status == 504, response.body
        assert json.loads(response.body)["reason"] == "soft_timeout"
        assert server.wait_for_log("ran past the soft timeout of 1 s")

        # The worker's traceback arrives a line at a time, after the line
        # above, and the exception is its last (issue 614).

        assert server.wait_for_log("CancelledError")
        assert server.get("/sleep?seconds=0.05").body == b"slept\n"
    finally:
        server.stop()


@pytest.mark.parametrize("app", ["plain_wsgi:application", "plain_asgi:application"])
def test_streaming_responses_are_exempt_from_the_timeouts(app: str) -> None:
    threads = 2 if app.startswith("plain_wsgi") else None
    server = support.start(
        app,
        workers=1,
        threads=threads,
        args=["--timeout", "soft=1s", "--timeout", "hard=6s", "--timeout", "shutdown=1s"],
    )

    try:
        worker = pid_of(server)
        response = server.get("/events?count=5&delay=0.4")
        assert response.status == 200
        assert response.body.count(b"data: ") == 5
        assert "soft timeout" not in server.log()
        assert pid_of(server) == worker
    finally:
        server.stop()


def test_websockets_are_exempt_from_the_hard_timeout() -> None:
    server = support.start(
        "plain_asgi:application",
        workers=1,
        threads=None,
        args=["--timeout", "hard=1s", "--timeout", "shutdown=1s"],
    )

    try:
        worker = pid_of(server)

        with connect(f"ws://127.0.0.1:{server.port}/ws/echo", open_timeout=10) as socket_:
            time.sleep(2.5)
            socket_.send("still here")
            assert socket_.recv() == "still here"

        assert "worker.timeout_killed" not in server.log()
        assert pid_of(server) == worker
    finally:
        server.stop()


def test_the_hard_timeout_must_exceed_the_soft_timeout() -> None:
    with pytest.raises(RuntimeError, match="hard_timeout must exceed soft_timeout by at least 5s"):
        support.start(
            "plain_wsgi:application",
            workers=1,
            args=["--timeout", "soft=10s", "--timeout", "hard=12s"],
        )


def test_the_hard_timeout_fires_with_a_second_request_on_a_stuck_worker() -> None:
    """A request stuck in C code holding the GIL is replaced by the hard
    timeout even when a second request reaches the same worker. The
    worker's reports come from a thread of their own, so the second
    request's arrival, which blocks a link thread on the interpreter,
    does not stop the host seeing the first request's age."""

    server = support.start(
        "plain_wsgi:application",
        workers=1,
        threads=2,
        args=["--timeout", "hard=3s", "--timeout", "shutdown=1s"],
    )

    def hold() -> None:
        try:
            server.get("/hold?seconds=30")
        except OSError:
            pass

    try:
        worker = pid_of(server)
        first = threading.Thread(target=hold, daemon=True)
        first.start()
        time.sleep(1)
        second = threading.Thread(target=hold, daemon=True)
        second.start()
        assert server.wait_for_log("past the hard timeout", timeout=10), server.log()
        assert "GIL stall" not in server.log()
        first.join(timeout=30)
        second.join(timeout=30)
        assert pid_of(server) != worker
    finally:
        server.stop()


def test_the_hard_timeout_answers_the_stuck_request_at_once() -> None:
    """The request that condemned the worker cannot finish, so its client
    gets 504 hard_timeout when the worker is replaced, not after the drain
    grace and the shutdown timeout that the worker's other requests get.

    The run waits the shutdown timeout for the replaced worker when it is
    stopped, since the stuck request never ends, so the timeout is one
    that the wait of `Server.stop` outlasts (issue 1036)."""

    server = support.start(
        "plain_wsgi:application",
        workers=1,
        threads=2,
        args=[
            "--timeout",
            "hard=2s",
            "--timeout",
            "hard_drain_grace=12s",
            "--timeout",
            "shutdown=12s",
        ],
    )

    try:
        started = time.monotonic()
        response = server.get("/hold?seconds=30", headers={"Accept": "application/json"})
        answered = time.monotonic() - started
        assert response.status == 504, response.body
        assert json.loads(response.body)["reason"] == "hard_timeout"
        assert answered < 8, answered

        # The worker's answer to the host, which logs it, follows the edge's
        # answer to the client by a moment.

        assert server.wait_for_log("gave up 1 request for the edge to answer")
    finally:
        server.stop()


@pytest.mark.skipif(
    not support.workers_have_a_gil(),
    reason="a free-threaded build has no interpreter lock to hold",
)
def test_a_stall_on_a_condemned_worker_ends_its_grace() -> None:
    """A worker the hard timeout has condemned may still hold other
    requests, which get the drain grace to finish. When the GIL stall
    timeout then finds it stalled, none of them can, so they are given up
    and the worker is killed a moment later rather than after the grace
    and the shutdown timeout."""

    server = support.start(
        "plain_wsgi:application",
        workers=1,
        threads=2,
        args=[
            "--timeout",
            "hard=2s",
            "--timeout",
            "gil_stall=5s",
            "--timeout",
            "hard_drain_grace=20s",
            "--timeout",
            "shutdown=20s",
        ],
    )

    try:
        answers: dict[str, tuple[int, float]] = {}

        def ask(name: str, path: str, delay: float) -> None:
            time.sleep(delay)
            started = time.monotonic()

            try:
                status = server.get(path, headers={"Accept": "application/json"}).status
            except OSError:
                status = 0

            answers[name] = (status, time.monotonic() - started)

        stuck = threading.Thread(target=ask, args=("stuck", "/hold?seconds=40", 0), daemon=True)
        other = threading.Thread(target=ask, args=("other", "/", 1), daemon=True)
        stuck.start()
        other.start()
        stuck.join(timeout=30)
        other.join(timeout=30)
        assert answers["stuck"][0] == 504, answers
        assert server.wait_for_log("while being replaced; nothing it holds can finish"), (
            server.log()
        )
        status, waited = answers["other"]
        assert status == 502, answers
        assert waited < 12, answers
    finally:
        server.stop()


def test_a_timeouts_evidence_is_in_the_failed_requests_record() -> None:
    """Issue 706, in one run: a request past the soft timeout has its
    stack in its record, and two requests that hold their worker in C past
    the deadline and then the hard timeout have the deadline's stack and
    the kill's, each with the other's thread and a link to its record."""

    server = support.start(
        "plain_wsgi:application",
        workers=1,
        threads=3,
        args=[
            "--timeout",
            "soft=1s",
            "--timeout",
            "deadline=2s",
            "--timeout",
            "hard=6s",
            "--timeout",
            "hard_drain_grace=1s",
            "--timeout",
            "shutdown=1s",
        ],
    )

    try:
        # The two that hold the worker, each on a thread of its own; time
        # in C is not interrupted until it returns.

        held: list[support.Response] = []
        holders = [
            threading.Thread(target=lambda: held.append(server.get("/sleep?seconds=30")))
            for _ in range(2)
        ]

        for holder in holders:
            holder.start()

        interrupted = server.get("/busy?seconds=10")
        assert interrupted.status == 504
        soft = record(server, interrupted)

        for holder in holders:
            holder.join(timeout=20)

        assert [response.status for response in held] == [504, 504], held
        killed = [record(server, response, kinds={"worker.timeout_killed"}) for response in held]
    finally:
        server.stop()

    # The soft timeout's capture comes from the worker with the request's
    # end: the event, its message and the stack where it was interrupted.

    (capture,) = soft["captures"]
    assert capture["kind"] == "request.soft_timeout"
    assert "ran past the soft timeout of 1 s" in capture["message"]
    assert "plain_wsgi.py" in capture["stack"] and "time.sleep(0.01)" in capture["stack"]
    errors = next(panel for panel in soft["panels"] if panel["name"] == "errors")
    assert errors["tables"][0]["caption"].startswith("request.soft_timeout at ")

    # Each held request has the deadline's stack and the kill's, with the
    # other request's thread beside its own and a link to its record.

    ids = [found["request_id"] for found in killed]

    for found, other in zip(killed, reversed(ids), strict=True):
        kinds = [capture["kind"] for capture in found["captures"]]
        assert "request.past_deadline" in kinds and "worker.timeout_killed" in kinds, kinds
        deadline = next(c for c in found["captures"] if c["kind"] == "request.past_deadline")
        assert "time.sleep(float" in deadline["stack"], deadline
        kill = next(c for c in found["captures"] if c["kind"] == "worker.timeout_killed")
        assert kill["worker"] == "0" and kill["pid"] > 0 and "hard timeout" in kill["reason"]
        assert "time.sleep(float" in kill["stack"], kill
        assert [thread["request_id"] for thread in kill["threads"]] == [other], kill
        assert kill["related"] == [other]

        # The worker may have sent its part as it gave the request up, with
        # the soft timeout's capture, or died before it could, which the
        # record says.

        assert found["worker_part"] == (
            "arrived" if kinds[0] == "request.soft_timeout" else "missing"
        ), found


def record(
    server: support.Server, response: support.Response, kinds: set[str] | None = None
) -> dict[str, Any]:
    """The record of the request that gave `response`, once it is complete
    and has a capture of each of `kinds`."""

    request_id = response.header("x-request-id")
    assert request_id is not None
    deadline = time.monotonic() + 15

    while True:
        found: dict[str, Any] = json.loads(
            server.get(f"/_muru/toolbar/requests/{request_id}.json").body
        )
        captured = {capture["kind"] for capture in found["captures"]}

        if not found["in_progress"] and (kinds or set()) <= captured:
            return found

        assert time.monotonic() < deadline, found
        time.sleep(0.1)
