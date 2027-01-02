"""Clients that stop taking their response (design specification section
4.6, issue 1555): one that takes nothing of it for the response idle
timeout is given up on, which frees its place in the worker, over HTTP/2
without the other responses on its connection, and one that takes its
response slowly but steadily gets all of it."""

from __future__ import annotations

import contextlib
import http.client
import re
import socket
import time
from collections.abc import Iterator

import pytest
from support import http2
from support import server as support

# The response idle timeout. A connection is looked at once in the
# keep-alive timeout, so a response is given up on at twice this at most.

PATIENCE = 2.0

MB = 1024 * 1024
SIZE = 16 * MB
LARGE = f"/large?mb=16&pieces=256&size={SIZE}"

APPS = {"wsgi": "plain_wsgi:application", "asgi": "plain_asgi:application"}


@pytest.fixture(scope="module", params=["wsgi", "asgi"])
def server(request: pytest.FixtureRequest) -> Iterator[support.Server]:
    """A worker that takes one request at a time."""

    wsgi = request.param == "wsgi"
    timeouts = [
        f"response_idle={PATIENCE:g}s",
        f"keep_alive={PATIENCE:g}s",
        "queue=500ms",
        "deadline=500ms",
    ]
    places = ["--interface", "wsgi"] if wsgi else ["--concurrency", "1"]
    instance = support.start(
        APPS[request.param],
        workers=1,
        threads=1 if wsgi else None,
        args=[*places, *(part for timeout in timeouts for part in ("--timeout", timeout))],
    )

    try:
        yield instance
    finally:
        instance.stop()


def ask(server: support.Server) -> socket.socket:
    """Ask for more than the sockets between the edge and a client hold."""

    client = socket.socket()
    client.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 256 * 1024)
    client.settimeout(20)
    client.connect(("127.0.0.1", server.port))
    client.sendall(f"GET {LARGE} HTTP/1.1\r\nHost: localhost\r\n\r\n".encode())
    return client


def stalled(server: support.Server) -> int:
    """How many responses were given up on, as the metrics say."""

    assert server.dashboard_port is not None
    connection = http.client.HTTPConnection("127.0.0.1", server.dashboard_port, timeout=10)

    with contextlib.closing(connection):
        text = support.exchange(connection, "GET", "/metrics").body.decode()

    found = re.findall(r"^muru_responses_stalled_total\{.*\} (\d+)", text, re.MULTILINE)
    return sum(int(value) for value in found)


def wait_for_the_place(server: support.Server, since: float) -> float:
    """Ask until the worker's one place is free, and return when it was."""

    while server.get("/").status != 200:
        assert time.monotonic() - since < 15, "the place did not come free"

    return time.monotonic() - since


def test_a_client_that_takes_nothing_gives_up_its_place(server: support.Server) -> None:
    before = stalled(server)
    began = time.monotonic()

    with ask(server) as client:
        assert client.recv(12) == b"HTTP/1.1 200"
        assert server.get("/").status == 503
        assert wait_for_the_place(server, began) >= PATIENCE
        assert stalled(server) == before + 1

        # What was on its way still comes, and then the connection ends
        # before the response does.

        taken = 0

        while piece := client.recv(MB):
            taken += len(piece)

        assert taken < SIZE


def test_the_deadlines_event_says_that_the_response_had_begun(server: support.Server) -> None:
    """Issue 1556: no 504 was sent, as the event once said. The response
    that is slow with its head is answered 504, and its event says so."""

    server.mark_log()
    began = time.monotonic()

    with ask(server) as client:
        assert client.recv(12) == b"HTTP/1.1 200"
        wait_for_the_place(server, began)

    assert server.wait_for_log("; its response had begun by then and goes on"), server.log()
    line = next(line for line in server.log_since_mark().splitlines() if "had begun" in line)
    assert "request.past_deadline" in line and "GET /large" in line

    server.mark_log()
    assert server.get("/sleep?seconds=4").status == 504
    assert server.wait_for_log("the client was answered 504"), server.log()
    wait_for_the_place(server, time.monotonic())


def test_a_client_that_reads_slowly_gets_all_of_its_response(server: support.Server) -> None:
    before = stalled(server)
    began = time.monotonic()
    taken = 0

    with ask(server) as client:
        while taken < SIZE:
            piece = client.recv(MB // 8)
            assert piece, f"cut off after {taken} bytes"
            taken += len(piece)
            time.sleep(len(piece) / (2 * MB))

    assert time.monotonic() - began > 3 * PATIENCE
    assert stalled(server) == before


def test_one_response_over_http2_is_given_up_on_alone(server: support.Server) -> None:
    before = stalled(server)
    began = time.monotonic()
    client = http2.Connection(server.port)
    held = client.start(LARGE)

    # There is room on the connection, and none on the stream once its
    # first 64 KB are there.

    client.room(8 * MB)

    while client.taken.get(held, 0) < 65535:
        assert client.read()

    assert server.get("/").status == 503
    assert wait_for_the_place(server, began) >= PATIENCE
    assert stalled(server) == before + 1

    # The connection goes on, and the client is told once it asks for more
    # of the response.

    assert client.get("/") == 200
    client.room(8 * MB, held)

    while held not in client.reset:
        assert client.read(), "the edge closed the connection"

    assert client.taken[held] < SIZE
    assert client.get("/") == 200
    client.sock.close()


def test_a_slow_client_over_http2_gets_all_of_its_response(server: support.Server) -> None:
    before = stalled(server)
    began = time.monotonic()
    client = http2.Connection(server.port)
    client.room(2 * SIZE)
    slow = client.start(LARGE)
    room = 65535

    while slow not in client.ended:
        while client.taken.get(slow, 0) < min(room, SIZE):
            assert client.read(), "the edge closed the connection"
            assert slow not in client.reset, f"reset after {client.taken[slow]} bytes"

        if room >= SIZE:
            assert client.finish(slow) == 200
            break

        # A piece at a time, and the rest at once when it has taken long
        # enough.

        late = time.monotonic() - began > 3 * PATIENCE
        more = SIZE - room if late else 32 * 1024
        client.room(more, slow)
        room += more
        time.sleep(0 if late else PATIENCE / 4)

    assert client.taken[slow] == SIZE
    assert stalled(server) == before
    client.sock.close()
