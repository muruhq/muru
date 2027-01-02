"""WebSockets through the edge to an ASGI application (design specification section 5.6).

The edge completes the handshake once the application accepts, relays
whole messages in both directions, carries close codes each way, enforces
the message size limit, and turns a decline into the response the
application chose.
"""

from __future__ import annotations

import contextlib
import json
import re
import socket
import sys
import threading
import time
import urllib.request
from collections.abc import Callable, Iterator
from pathlib import Path

import pytest
from support import server as support
from support.daemon import start_daemon
from websockets.exceptions import ConnectionClosed, InvalidStatus
from websockets.sync.client import ClientConnection, connect


@pytest.fixture(scope="module", params=support.EVENT_LOOPS)
def server(request: pytest.FixtureRequest) -> Iterator[support.Server]:
    instance = support.start(
        "plain_asgi:application",
        workers=1,
        threads=None,
        args=support.loop_args(request.param),
    )

    try:
        yield instance
    finally:
        instance.stop()


def open_socket(server: support.Server, path: str, **options: object) -> ClientConnection:
    """Open a WebSocket to the fixture at `path`."""

    return connect(f"ws://127.0.0.1:{server.port}{path}", open_timeout=10, **options)  # type: ignore[arg-type]


def test_echo_text_and_binary(server: support.Server) -> None:
    with open_socket(server, "/ws/echo") as socket_:
        socket_.send("hello")
        assert socket_.recv() == "hello"
        socket_.send(b"\x00\x01\x02")
        assert socket_.recv() == b"\x00\x01\x02"

    assert "101 GET /ws/echo" in server.log()


def test_messages_after_a_receive_that_timed_out_are_kept(server: support.Server) -> None:
    # Issue 1489: the first went to the future the application had given up on.

    with open_socket(server, "/ws/patient") as socket_:
        assert socket_.recv(timeout=10) == "timed out"
        socket_.send("one")
        socket_.send("two")
        assert [socket_.recv(timeout=10), socket_.recv(timeout=10)] == ["one", "two"]


def test_scope_and_accept_headers(server: support.Server) -> None:
    with open_socket(server, "/ws/scope", subprotocols=["chat", "other"]) as socket_:
        assert socket_.subprotocol == "chat"
        assert socket_.response is not None
        assert socket_.response.headers["x-ws"] == "yes"
        report = json.loads(socket_.recv())

    assert report["type"] == "websocket"
    assert report["scheme"] == "ws"
    assert report["path"] == "/ws/scope"
    assert report["subprotocols"] == ["chat", "other"]
    assert "websocket.http.response" in report["extensions"]
    assert "muru" in report["extensions"]
    assert report["state"]["started_in"]
    assert "method" not in report


def test_client_close_code_reaches_the_application(server: support.Server) -> None:
    server.mark_log()

    with open_socket(server, "/ws/echo") as socket_:
        socket_.send("one")
        assert socket_.recv() == "one"
        socket_.close(code=4000, reason="done")

    assert server.wait_for_log("websocket disconnected with 4000")


def test_application_close_code_reaches_the_client(server: support.Server) -> None:
    with open_socket(server, "/ws/close-code") as socket_:
        with pytest.raises(ConnectionClosed) as closed:
            socket_.recv()

    assert closed.value.rcvd is not None
    assert closed.value.rcvd.code == 4001
    assert closed.value.rcvd.reason == "custom"


def test_close_before_accept_is_403(server: support.Server) -> None:
    with pytest.raises(InvalidStatus) as refused:
        open_socket(server, "/ws/decline")

    assert refused.value.response.status_code == 403


def test_returning_without_accepting_is_403(server: support.Server) -> None:
    with pytest.raises(InvalidStatus) as refused:
        open_socket(server, "/ws/return")

    assert refused.value.response.status_code == 403


def test_decline_with_a_full_response(server: support.Server) -> None:
    with pytest.raises(InvalidStatus) as refused:
        open_socket(server, "/ws/http-decline")

    assert refused.value.response.status_code == 401
    assert refused.value.response.body == b"no socket for you\n"


def test_exception_after_accept_closes_with_1011(server: support.Server) -> None:
    server.mark_log()

    with open_socket(server, "/ws/error") as socket_:
        with pytest.raises(ConnectionClosed) as closed:
            socket_.recv()

    assert closed.value.rcvd is not None
    assert closed.value.rcvd.code == 1011
    assert server.wait_for_log("deliberate failure on the socket")


def test_send_after_close_is_an_error_in_the_log(server: support.Server) -> None:
    server.mark_log()

    with open_socket(server, "/ws/send-after-close") as socket_:
        with pytest.raises(ConnectionClosed):
            socket_.recv()

    assert server.wait_for_log("websocket.send sent after the WebSocket was closed")


def test_message_over_the_limit_closes_with_1009(server: support.Server) -> None:
    with open_socket(server, "/ws/echo", max_size=None) as socket_:
        # The edge may close while the message is still being sent.

        with pytest.raises(ConnectionClosed) as closed:
            socket_.send("x" * (1024 * 1024 + 1))
            socket_.recv()

    assert closed.value.rcvd is not None
    assert closed.value.rcvd.code == 1009


def test_the_edge_hangs_up_once_its_close_is_answered(server: support.Server) -> None:
    # Issue 1187: a client that answers the edge's close frame and then
    # waits for the edge to end the connection does not wait long.

    started = time.monotonic()

    with open_socket(server, "/ws/echo", max_size=None) as socket_:
        with pytest.raises(ConnectionClosed) as closed:
            socket_.send("x" * (1024 * 1024 + 1))
            socket_.recv()

    assert closed.value.rcvd is not None
    assert closed.value.rcvd.code == 1009
    assert time.monotonic() - started < 5


def test_the_client_sends_while_large_messages_arrive(server: support.Server) -> None:
    # Issue 1558: a frame from the worker that was part read when the
    # client's message came was lost, and the socket with it.

    with open_socket(server, "/ws/flood", max_size=None, compression=None) as socket_:
        flooding = threading.Event()
        flooding.set()

        def talk() -> None:
            while flooding.is_set():
                socket_.send("x")
                time.sleep(0.0005)

        talking = threading.Thread(target=talk)
        talking.start()

        try:
            for number in range(40):
                assert socket_.recv(timeout=10) == bytes([number]) * 900_000

            assert int(socket_.recv(timeout=10)) > 0
        finally:
            flooding.clear()
            talking.join()


def test_messages_interrupted_after_a_large_one_arrive_whole(server: support.Server) -> None:
    # Issue 1557: a second after a large message the edge replaces the
    # buffers it grew, which must wait for a message that is part sent.

    large = bytes(range(256)) * 2000

    def parts() -> Iterator[str]:
        yield "first "
        time.sleep(1.5)
        yield "second"

    with open_socket(server, "/ws/echo", compression=None) as socket_:
        socket_.send(large)
        assert socket_.recv(timeout=10) == large
        socket_.send(parts())
        assert socket_.recv(timeout=10) == "first second"

        # A frame cut inside its payload, its mask all zeros.

        socket_.send(large)
        assert socket_.recv(timeout=10) == large
        frame = b"\x82\x86\x00\x00\x00\x00abcdef"
        socket_.socket.sendall(frame[:9])
        time.sleep(1.5)
        socket_.socket.sendall(frame[9:])
        assert socket_.recv(timeout=10) == b"abcdef"

        # The replacement itself, and then both ways again.

        time.sleep(1.5)
        socket_.send("after")
        assert socket_.recv(timeout=10) == "after"
        socket_.send(large)
        assert socket_.recv(timeout=10) == large


def edge_memory(server: support.Server) -> int:
    """The bytes of memory of the process that the edge runs in, which is muructl's own."""

    rollup = Path(f"/proc/{server.process.pid}/smaps_rollup").read_text()
    size = re.search(r"^Anonymous:\s+(\d+) kB", rollup, re.MULTILINE)
    assert size is not None
    return int(size[1]) * 1024


@pytest.mark.requires_linux
def test_a_quiet_websocket_gives_back_what_a_large_message_took(server: support.Server) -> None:
    # Issue 1557: each of these held about 1 MB until it closed.

    large = b"x" * 500_000

    with contextlib.ExitStack() as opened:
        sockets = [
            opened.enter_context(open_socket(server, "/ws/echo", compression=None))
            for _ in range(40)
        ]
        before = edge_memory(server)

        for socket_ in sockets:
            socket_.send(large)
            assert socket_.recv(timeout=10) == large

        deadline = time.monotonic() + 15

        while (held := edge_memory(server) - before) > 10_000_000:
            assert time.monotonic() < deadline, f"{held} bytes more than before the messages"
            time.sleep(0.2)


def test_a_rule_asks_for_larger_messages_under_the_operators_cap(tmp_path: Path) -> None:
    # Issue 1171: the project asks for a WebSocket message size, for the
    # whole release and for some paths, and the run's option caps it.

    project = tmp_path / "project"
    project.mkdir()
    (project / "app.py").write_text((support.FIXTURES / "plain_asgi.py").read_text())
    (project / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'app:application'\n"
        "websocket_max_message_size = '64KB'\n\n"
        "[[tool.muru.requests]]\npaths = ['/ws/echo']\n"
        "websocket_max_message_size = '6MB'\n"
    )

    def refused(socket_: ClientConnection, size: int) -> int:
        # The edge may close while the message is still being sent.

        with pytest.raises(ConnectionClosed) as closed:
            socket_.send(b"x" * size)
            socket_.recv()

        assert closed.value.rcvd is not None
        return closed.value.rcvd.code

    instance = support.start(str(project), workers=1, threads=None, chdir=None)

    try:
        # The rule's paths take 6MB, more than one frame of the worker
        # link carries, in both directions, and 1009 over it.

        with open_socket(instance, "/ws/echo", max_size=None) as socket_:
            message = bytes(range(256)) * (5 * 4096)
            socket_.send(message)
            assert socket_.recv() == message
            text = "y" * (5 * 1024 * 1024)
            socket_.send(text)
            assert socket_.recv() == text
            assert refused(socket_, 6 * 1024 * 1024 + 1) == 1009

        # Another path has what the release asks.

        with open_socket(instance, "/ws/small", max_size=None) as socket_:
            socket_.send(b"s" * (64 * 1024))
            assert len(socket_.recv()) == 64 * 1024
            assert refused(socket_, 64 * 1024 + 1) == 1009
    finally:
        instance.stop()

    # The option is a cap: it lowers what the rule asks, which the
    # start says, and leaves the release's smaller size alone.

    capped = support.start(
        str(project),
        workers=1,
        threads=None,
        chdir=None,
        args=["--websocket-max-message-size", "1MB"],
    )

    try:
        assert (
            "warning: /ws/echo asks for websocket_max_message_size 6MB; lowered to the cap of 1MB "
            "(raise it with --websocket-max-message-size" in capped.log()
        )

        with open_socket(capped, "/ws/echo", max_size=None) as socket_:
            socket_.send(b"z" * (1024 * 1024))
            assert len(socket_.recv()) == 1024 * 1024
            assert refused(socket_, 1024 * 1024 + 1) == 1009
    finally:
        capped.stop()


def test_client_vanishing_is_a_1006_disconnect(server: support.Server) -> None:
    server.mark_log()

    with socket.create_connection(("127.0.0.1", server.port), timeout=5) as raw:
        raw.sendall(
            b"GET /ws/echo HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
            b"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        )
        assert raw.recv(65536).startswith(b"HTTP/1.1 101")

        # Gone without a close frame.

    assert server.wait_for_log("websocket disconnected with 1006")


def test_http_requests_still_work_on_the_same_worker(server: support.Server) -> None:
    with open_socket(server, "/ws/echo") as socket_:
        response = server.get("/")
        assert response.status == 200
        socket_.send("after http")
        assert socket_.recv() == "after http"


def test_upgrade_to_a_wsgi_application_is_an_ordinary_request() -> None:
    instance = support.start("plain_wsgi:application", workers=1)

    try:
        with socket.create_connection(("127.0.0.1", instance.port), timeout=5) as raw:
            raw.sendall(
                b"GET / HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
                b"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
            )
            answer = raw.recv(65536)
    finally:
        instance.stop()

    assert answer.startswith(b"HTTP/1.1 200")
    assert b"Hello, world!" in answer


def metric(text: str, name: str, *labels: str) -> float:
    """Sum the samples of `name` whose labels include each of `labels`."""

    total = 0.0

    for line in text.splitlines():
        if (
            line.startswith(name)
            and line[len(name)] in "{ "
            and all(label in line for label in labels)
        ):
            total += float(line.rsplit(" ", 1)[1])

    return total


def wait_for(predicate: Callable[[], bool], timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.05)


def test_open_websockets_are_counted_apart_from_requests() -> None:
    port = support.free_port()
    instance = support.start(
        "plain_asgi:application", workers=1, threads=None, args=["--dashboard", f"127.0.0.1:{port}"]
    )
    dashboard = f"http://127.0.0.1:{port}"

    def read(path: str) -> str:
        with urllib.request.urlopen(dashboard + path, timeout=10) as response:
            body: bytes = response.read()
            return body.decode()

    try:
        assert instance.wait_for_log(f"dashboard on {dashboard}/")

        with (
            open_socket(instance, "/ws/echo") as first,
            open_socket(instance, "/ws/echo") as second,
        ):
            first.send("hello")
            assert first.recv() == "hello"
            second.send("there")
            assert second.recv() == "there"

            # The handshake is a request that ended when it was accepted:
            # its line is written then, and it no longer counts in flight.

            assert instance.wait_for_log("101 GET /ws/echo")
            metrics = read("/metrics")
            assert metric(metrics, "muru_websocket_connections", 'mount="default"') == 2
            assert metric(metrics, "muru_requests_in_flight") == 0
            assert metric(metrics, "muru_request_oldest_seconds", 'state="running"') == 0
            assert metric(metrics, "muru_requests_total", 'status="1xx"') == 2

            view = json.loads(read("/v1/websockets"))
            assert view["open"] == 2
            assert [(row["pattern"], row["open"]) for row in view["endpoints"]] == [("/ws/echo", 2)]
            assert {socket_["path"] for socket_ in view["sockets"]} == {"/ws/echo"}
            assert view["sockets"][0]["received"] == 1 and view["sockets"][0]["sent"] == 1

            # The overview's In flight tile counts what the metric does,
            # the sockets stand in their own tile, and the worker's busy
            # slots on its event loop include the two the sockets hold.

            overview = read("/fragment/overview")
            assert '<div class="label">In flight</div><div class="value">0</div>' in overview
            assert '<div class="label">WebSockets open</div><div class="value">2</div>' in overview
            assert re.search(
                r'<th class="num">Loop</th>.*?<td class="num">2/\d+</td>', overview, re.S
            )

        # Each close is a line of its own, with who closed, the code and
        # the messages each way; the lifetime goes to its own histogram.

        assert instance.wait_for_log("websocket=closed by=client code=1000 received=1 sent=1")
        wait_for(lambda: metric(read("/metrics"), "muru_websocket_connections") == 0)
        metrics = read("/metrics")
        assert metric(metrics, "muru_websockets_closed_total", 'by="client"', 'close="normal"') == 2
        assert metric(metrics, "muru_websocket_duration_seconds_count") == 2
        assert json.loads(read("/v1/websockets"))["open"] == 0
    finally:
        instance.stop()


def test_the_daemon_counts_and_lists_open_websockets(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path)
    config = tmp_path / "chat.toml"
    config.write_text(
        f"""[app.chat.release.r1]
source = '{support.FIXTURES}'
entrypoint = 'plain_asgi:application'
interface = 'asgi'
python = '{sys.executable}'

[host.chat]
names = ['chat.test']
default = true

[[route]]
host = 'chat'
app = 'chat'
path = '/ws'
"""
    )

    def words(*command: str) -> str:
        return " ".join(daemon.muructl(*command).stdout.split())

    try:
        assert "ready and serving" in daemon.muructl("apply", "-f", str(config)).stdout
        assert words("websockets") == "no WebSockets open"

        with connect(f"ws://127.0.0.1:{daemon.port}/ws/echo/42", open_timeout=10) as socket_:
            socket_.send("hello")
            assert socket_.recv() == "hello"

            assert "APP ENDPOINT OPEN chat /ws/echo/{id} 1" in words("websockets")
            listed = words("websockets", "chat", "--list")
            assert "chat@r1 /ws /ws/echo/42" in listed
            answer = json.loads(daemon.muructl("websockets", "--list", "--detail", "--json").stdout)
            (row,) = answer["sockets"]
            assert (row["received"], row["sent"], row["worker"]) == (1, 1, 0)
            assert row["route_path"] == "/ws" and row["in_worker"]["exempt"] is True
            assert 0 <= row["received_ago_ms"] <= 10_000 and 0 <= row["sent_ago_ms"] <= 10_000

            # The counts in status and release show are sampled each second.

            wait_for(lambda: "websockets 1 open" in words("status"))
            assert "websockets 1 open" in words("release", "show", "chat@r1")

            # An open socket holds no loop slot debug status counts, so a
            # chat worker with idle sockets does not read as busy.

            status = json.loads(daemon.muructl("debug", "status", "chat", "--json").stdout)
            sides = status["workers"][0]["result"]
            assert sides["loop"] == {"busy": 0, "of": 1000, "oldest_ms": 0}, sides
            assert "threads" not in sides
            assert "LOOP LOOP-OLDEST" in words("debug", "status", "chat")

        wait_for(lambda: words("websockets") == "no WebSockets open")
        access = daemon.muructl("logs", "--access").stdout
        assert "101 GET /ws/echo/42" in access
        assert "websocket=closed by=client code=1000 received=1 sent=1" in access
    finally:
        daemon.stop()


@pytest.mark.parametrize("loop", support.EVENT_LOOPS)
@pytest.mark.parametrize("grace", [0.0, 2.0])
def test_a_drained_release_closes_its_websockets_with_1001(
    tmp_path: Path, grace: float, loop: str
) -> None:
    support.loop_args(loop)
    daemon = start_daemon(tmp_path)
    config = tmp_path / "chat.toml"
    config.write_text(
        f"""[app.chat.release.r1]
source = '{support.FIXTURES}'
entrypoint = 'plain_asgi:application'
interface = 'asgi'
loop = '{loop}'
python = '{sys.executable}'

[app.chat.release.r1.timeouts]
websocket_drain_grace = '{grace}s'
"""
    )

    try:
        assert "ready and serving" in daemon.muructl("apply", "-f", str(config)).stdout

        # One socket has exchanged a message, the other has sent nothing
        # since it connected; the drain closes both the same way.

        with (
            connect(f"ws://127.0.0.1:{daemon.port}/ws/echo", open_timeout=10) as socket_,
            connect(f"ws://127.0.0.1:{daemon.port}/ws/echo", open_timeout=10) as idle,
        ):
            socket_.send("hello")
            assert socket_.recv() == "hello"
            time.sleep(0.5)
            started = time.monotonic()

            # The worker keeps the sockets for their grace, then closes
            # them with 1001 itself, and the drain is over once it has.

            assert "is stopped" in daemon.muructl("drain", "chat@r1").stdout
            drained = time.monotonic() - started
            assert grace <= drained < grace + 3, drained

            with pytest.raises(ConnectionClosed) as closed:
                socket_.recv()

            with pytest.raises(ConnectionClosed) as idle_closed:
                idle.recv()

        for ended in (closed, idle_closed):
            assert ended.value.rcvd is not None
            assert ended.value.rcvd.code == 1001

        assert "websocket disconnected with 1001" in daemon.muructl("logs", "chat@r1").stdout
        assert "websocket=closed by=edge code=1001" in daemon.muructl("logs", "--access").stdout
        assert 'by="edge",close="drained"} 2' in daemon.muructl("metrics").stdout
    finally:
        daemon.stop()
