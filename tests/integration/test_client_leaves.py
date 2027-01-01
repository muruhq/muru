"""Clients that leave before their response is over (design specification
section 5.5).

A request whose client leaves keeps its place in the worker until the
worker is done with it (issue 1510), one the worker has not started is
never started, one that streams is stopped (issue 1512), and each that
had no response yet is logged and counted as 499 client_gone (issue
1511).
"""

from __future__ import annotations

import re
import socket
import threading
import time
from collections.abc import Iterator

import pytest
from support import server as support

ONE_PLACE = {"wsgi": ["--interface", "wsgi"], "asgi": ["--concurrency", "1"]}


@pytest.fixture(scope="module", params=["wsgi", "asgi"])
def server(request: pytest.FixtureRequest) -> Iterator[support.Server]:
    """A worker that takes one request at a time."""

    instance = support.start(
        f"leaving:{request.param}",
        workers=1,
        threads=1 if request.param == "wsgi" else None,
        args=[*ONE_PLACE[request.param], "--timeout", "queue=2s"],
    )

    try:
        yield instance
    finally:
        instance.stop()


def send(server: support.Server, target: str, method: str = "GET") -> socket.socket:
    """Send a request and leave its response unread."""

    client = socket.create_connection(("127.0.0.1", server.port), timeout=10)
    client.sendall(f"{method} {target} HTTP/1.1\r\nHost: x\r\n\r\n".encode())
    return client


def access_line(server: support.Server, name: str) -> str:
    """The access log's line of the request named `name`, once it is there."""

    assert server.wait_for_log(f"?{name} ")
    return next(line for line in server.log_since_mark().splitlines() if f"?{name} " in line)


def test_a_place_is_kept_until_the_worker_is_done(server: support.Server) -> None:
    """While the first request runs on, its client gone, the others wait
    in the edge, where the queue timeout holds for the one that stays and
    the one that leaves is dropped."""

    server.mark_log()
    first = send(server, "/3?first")
    assert server.wait_for_log("began first")
    first.close()

    leaves = send(server, "/0?leaves")
    time.sleep(0.3)
    leaves.close()

    started = time.monotonic()
    refused = server.get("/0?refused", headers={"Accept": "application/json"})
    assert refused.status == 503 and b"queue_timeout" in refused.body, refused.body
    assert time.monotonic() - started >= 1.9

    # The place is free again once the first is done, on the same worker.

    answered = server.get("/0?answered")
    assert (answered.status, answered.body) == (200, b"answered")
    assert server.wait_for_log("ended answered")

    log = server.log_since_mark()
    assert log.index("ended first") < log.index("began answered"), log
    assert "began leaves" not in log and "began refused" not in log, log


def test_a_client_that_leaves_first_is_logged_as_gone(server: support.Server) -> None:
    server.mark_log()
    running = send(server, "/1?running")
    assert server.wait_for_log("began running")
    waiting = send(server, "/0?waiting")
    time.sleep(0.4)
    running.close()
    waiting.close()

    # The one says which worker had it and for how long, and the other how
    # long it waited for one.

    ran = access_line(server, "running")
    assert re.search(r"\b499 GET /1\?running 0B .*app=\d{3}ms.* reason=client_gone worker=0", ran)
    waited = access_line(server, "waiting")
    assert re.search(r"\b499 GET /0\?waiting 0B .*queue=\d{3}ms.* reason=client_gone", waited)
    assert "worker=" not in waited, waited
    assert server.get("/0?after").status == 200


def test_a_streamed_response_stops_when_its_client_leaves(server: support.Server) -> None:
    server.mark_log()
    client = send(server, "/stream?left")
    assert client.recv(20).startswith(b"HTTP/1.1 200")
    client.close()

    assert server.wait_for_log("closed left")
    line = next(line for line in server.log_since_mark().splitlines() if "/stream?left " in line)
    assert line.startswith("200 GET "), line
    assert server.get("/0?next").body == b"next"


def test_a_response_with_no_body_to_send_is_not_a_client_that_left(
    server: support.Server,
) -> None:
    server.mark_log()

    for index in range(3):
        response = server.request("HEAD", f"/0?head{index}")
        assert response.status == 200
        assert access_line(server, f"head{index}").startswith("200 HEAD ")

    assert "client_gone" not in server.log_since_mark()


def test_a_request_past_its_deadline_keeps_its_place() -> None:
    """The client has its 504, and the thread is as busy as before."""

    server = support.start(
        "leaving:wsgi",
        workers=1,
        threads=1,
        args=["--timeout", "deadline=2s", "--timeout", "queue=5s"],
    )

    try:
        assert server.get("/0?warm").status == 200
        server.mark_log()
        assert server.get("/3?late").status == 504

        # This one waits for a second, half of what its own deadline allows.

        assert server.get("/0?next").status == 200
        assert server.wait_for_log("ended next")
        log = server.log_since_mark()
        assert log.index("ended late") < log.index("began next"), log

        # It waited in the edge and not in the worker.

        assert re.search(r"queue=(\d{3,4}ms|1\.)", access_line(server, "next"))
    finally:
        server.stop()


def test_a_request_given_up_before_the_loop_gets_to_it_is_not_started() -> None:
    """An event loop has every request at once: those whose clients leave
    while something blocks it are never started."""

    server = support.start("leaving:asgi", workers=1, threads=None)

    try:
        assert server.get("/0?warm").status == 200
        server.mark_log()
        blocking = threading.Thread(target=server.get, args=("/block/1.5?blocking",))
        blocking.start()
        assert server.wait_for_log("began blocking")
        clients = [send(server, f"/0?left{index}") for index in range(5)]
        time.sleep(0.4)

        for client in clients:
            client.close()

        blocking.join()
        assert server.get("/0?stays").body == b"stays"
        assert server.wait_for_log("ended stays")
        log = server.log_since_mark()
        assert "began left" not in log, log
        assert log.count("reason=client_gone") == 5, log
    finally:
        server.stop()
