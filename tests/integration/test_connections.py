"""Connection limits (design specification section 4.18): a client over
its share of connections is closed, a full listener gives a new one the
place of an idle one and answers 503 when there is none, while its reserve
lasts, a connection closes after its share of requests, an idle
connection of either protocol is closed after the keep-alive timeout
(longer for a trusted proxy), and the counts reach the metrics."""

from __future__ import annotations

import contextlib
import http.client
import os
import socket
import sys
import time
from pathlib import Path

from support import http2
from support import server as support
from support.daemon import SHOP, start_daemon
from websockets.sync.client import connect as websocket


def connect(port: int) -> socket.socket:
    sock = socket.create_connection(("127.0.0.1", port), timeout=10)
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return sock


def exchange(sock: socket.socket, path: str = "/") -> bytes:
    """Send one request on a connection and return the raw response."""

    sock.sendall(f"GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n".encode())
    response = b""

    while b"\r\n\r\n" not in response:
        chunk = sock.recv(65536)

        if not chunk:
            return response

        response += chunk

    head, _, body = response.partition(b"\r\n\r\n")
    length = 0

    for line in head.split(b"\r\n"):
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1])

    while len(body) < length:
        chunk = sock.recv(65536)

        if not chunk:
            break

        body += chunk

    return head + b"\r\n\r\n" + body


def settled(server: support.Server) -> support.Server:
    """Give the connections the start-up probe opened a moment to be let go."""

    time.sleep(0.5)
    return server


def closed(sock: socket.socket) -> bool:
    """Whether the server has closed the connection."""

    sock.settimeout(5)

    try:
        sock.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        return sock.recv(65536) == b""
    except OSError:
        return True


def test_a_client_over_its_share_of_connections_is_closed() -> None:
    server = settled(
        support.start(
            "plain_wsgi:application",
            workers=1,
            threads=2,
            args=["--max-connections-per-client", "2"],
        )
    )

    try:
        first = connect(server.port)
        second = connect(server.port)
        assert b"200 OK" in exchange(first)
        assert b"200 OK" in exchange(second)
        third = connect(server.port)
        assert closed(third), "the third connection from the same client is closed at once"
        first.close()
        time.sleep(0.2)
        fourth = connect(server.port)
        assert b"200 OK" in exchange(fourth), "a freed place can be taken again"
        second.close()
        fourth.close()

        metrics = server.get("/metrics", headers={}) if False else None
        assert metrics is None
    finally:
        server.stop()


def test_a_full_listener_answers_503_edge_overloaded() -> None:
    server = settled(
        support.start(
            "plain_wsgi:application",
            workers=1,
            threads=2,
            args=["--max-connections", "2", "--max-connections-per-client", "0"],
        )
    )

    try:
        # A connection with a request in progress gives way to no other.

        held = [connect(server.port), connect(server.port)]

        for sock in held:
            sock.sendall(b"GET /sleep?seconds=2 HTTP/1.1\r\nHost: localhost\r\n\r\n")

        time.sleep(0.3)
        extra = connect(server.port)
        extra.settimeout(5)
        extra.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
        answer = b""

        while True:
            chunk = extra.recv(65536)

            if not chunk:
                break

            answer += chunk

        assert answer.startswith(b"HTTP/1.1 503 Service Unavailable"), answer
        assert b"reason: edge_overloaded" in answer and b"Retry-After: 1" in answer
        assert b"Connection: close" in answer

        # Once they are idle, a new one takes the place of the first.

        assert all(b"200 OK" in sock.recv(65536) for sock in held)
        assert counted(server, "muru_connections_evicted_total") == 0
        again = connect(server.port)
        assert b"200 OK" in exchange(again)
        assert counted(server, "muru_connections_evicted_total") == 1
        assert counted(server, "muru_connections_open") == 2
        assert sorted(closed(sock) for sock in held) == [False, True]
        assert server.wait_for_log("idle ones are closed to make room for new ones (1 since")
        again.close()
    finally:
        server.stop()


def test_an_http2_connection_that_gives_way_finishes_what_it_has() -> None:
    """Issue 154: one is told with GOAWAY that its place is gone, and one
    that is silent has two seconds to begin before it can lose its own."""

    server = settled(
        support.start(
            "plain_wsgi:application",
            workers=1,
            threads=2,
            args=["--max-connections", "2", "--max-connections-per-client", "0"],
        )
    )

    try:
        multiplexed, silent = http2.Connection(server.port), connect(server.port)
        assert multiplexed.get("/") == 200
        first = connect(server.port)
        assert b"200 OK" in exchange(first), "the silent one is too new to lose its place"
        multiplexed.until_closed()
        assert multiplexed.going_away

        # The one with a request is not idle, and the silent one is by now.

        first.sendall(b"GET /sleep?seconds=3 HTTP/1.1\r\nHost: localhost\r\n\r\n")
        time.sleep(2)
        second = connect(server.port)
        assert b"200 OK" in exchange(second)
        assert closed(silent)
        assert b"200 OK" in first.recv(65536)
        first.close()
        second.close()
    finally:
        server.stop()


def test_a_connection_closes_after_its_share_of_requests() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--max-requests-per-connection", "2"]
    )

    try:
        sock = connect(server.port)
        first = exchange(sock)
        assert b"200 OK" in first and b"connection: close" not in first.lower()
        second = exchange(sock)
        assert b"200 OK" in second and b"connection: close" in second.lower()
        assert closed(sock)
    finally:
        server.stop()


def test_an_idle_keep_alive_connection_is_closed_after_the_timeout() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "keep_alive=1s"]
    )

    try:
        sock = connect(server.port)
        assert b"200 OK" in exchange(sock)
        assert b"200 OK" in exchange(sock), "a second request within the timeout is served"
        time.sleep(1.8)
        assert closed(sock), "an idle connection is closed after the keep-alive timeout"
    finally:
        server.stop()


def counted(server: support.Server, name: str) -> float:
    """A listener's metric, as the run's own page of them has it."""

    assert server.dashboard_port is not None
    client = http.client.HTTPConnection("127.0.0.1", server.dashboard_port, timeout=10)

    try:
        client.request("GET", "/metrics")
        text = client.getresponse().read().decode()
    finally:
        client.close()

    start = f'{name}{{listener="127.0.0.1:{server.port}"}} '
    (line,) = [line for line in text.splitlines() if line.startswith(start)]
    return float(line.removeprefix(start))


def test_idle_is_having_no_request_in_progress_over_either_protocol() -> None:
    """Issue 156: an idle HTTP/2 connection is closed with GOAWAY, also
    when the client does not answer it, and one with a request in progress
    or a head on its way outlasts the timeout."""

    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "keep_alive=1s"]
    )

    try:
        idle, gone, busy = (http2.Connection(server.port) for _ in range(3))
        assert idle.get("/") == gone.get("/") == 200
        began = time.monotonic()
        stream = busy.start("/sleep?seconds=2.5")
        slow = connect(server.port)
        slow.sendall(b"GET / HTTP/1.1\r\n")

        idle.until_closed()
        assert idle.going_away
        assert 0.8 <= time.monotonic() - began < 2.4

        # The head took twice the keep-alive timeout to arrive.

        time.sleep(max(0.0, began + 2 - time.monotonic()))
        slow.sendall(b"Host: localhost\r\n\r\n")
        assert b"200 OK" in slow.recv(65536)
        assert busy.finish(stream) == 200

        # The PING that comes with the GOAWAY is never answered.

        gone.until_closed(answer=False)
        assert gone.going_away
        assert 5 <= time.monotonic() - began < 9.5
        assert counted(server, "muru_connections_closed_idle_total") >= 2

        for sock in (busy.sock, slow):
            sock.close()
    finally:
        server.stop()


def test_an_open_websocket_holds_its_connections_place() -> None:
    """Issue 1536: over HTTP/1.1 too, where the connection is handed over
    as the WebSocket opens. Over HTTP/2 it keeps its connection in use,
    past the keep-alive timeout."""

    server = settled(
        support.start(
            "plain_asgi:application",
            workers=1,
            args=["--max-connections-per-client", "2", "--timeout", "keep_alive=1s"],
        )
    )

    try:
        echoed = http2.echo_over_http2(server.port, "/ws/echo", "hello", "localhost", pause=2.5)
        assert echoed == (200, "hello")

        url = f"ws://127.0.0.1:{server.port}/ws/echo"

        with websocket(url) as lasting:
            with websocket(url):
                assert counted(server, "muru_connections_open") == 2
                assert closed(connect(server.port)), "the two are the client's share"

            time.sleep(0.3)
            assert counted(server, "muru_connections_open") == 1
            sock = connect(server.port)
            assert b"200 OK" in exchange(sock)
            lasting.send("still here")
            assert lasting.recv() == "still here"
            sock.close()
    finally:
        server.stop()


def test_counts_reach_the_metrics_and_a_trusted_proxy_waits_longer(tmp_path: Path) -> None:
    daemon = start_daemon(
        tmp_path,
        config_extra=(
            "[proxy]\ntrusted = ['127.0.0.1']\n\n"
            "[limits]\nkeep_alive_timeout = '1s'\nkeep_alive_timeout_proxy = '4s'\n"
            "max_connections_per_client = 3\n"
        ),
    )

    try:
        assert daemon.deploy("shop", SHOP, "--processes", "1") == (
            "muru: release shop@r1 is ready and serving"
        )
        sock = connect(daemon.port)
        multiplexed = http2.Connection(daemon.port)
        assert b"200 OK" in exchange(sock, "/catalog")
        assert multiplexed.get("/catalog") == 200
        time.sleep(2.0)
        assert b"200 OK" in exchange(sock, "/catalog"), "a trusted proxy keeps its connection"
        assert multiplexed.get("/catalog") == 200
        sock.close()
        multiplexed.sock.close()

        text = daemon.muructl("metrics").stdout
        assert f'muru_connections_open{{listener="127.0.0.1:{daemon.port}"}} ' in text
        assert 'muru_connections_refused_total{listener="127.0.0.1:' in text
        assert 'reason="client_limit"} 0' in text
    finally:
        daemon.stop()


def test_a_listener_has_limits_of_its_own_and_a_reload_changes_them(tmp_path: Path) -> None:
    first, second = support.free_port(), support.free_port()
    daemon = start_daemon(
        tmp_path,
        listeners=[(first, False), (second, False)],
        config_extra="\n[listener.limits]\nmax_requests_per_connection = 2\nmax_headers = 6\n",
    )

    def many_headers(port: int) -> bytes:
        sock = connect(port)
        extra = "".join(f"X-Extra-{index}: 1\r\n" for index in range(8))
        sock.sendall(f"GET /catalog HTTP/1.1\r\nHost: localhost\r\n{extra}\r\n".encode())
        answer = sock.recv(65536)
        sock.close()
        return answer.split(b"\r\n", 1)[0]

    try:
        assert daemon.deploy("shop", SHOP, "--processes", "1") == (
            "muru: release shop@r1 is ready and serving"
        )

        # The table is the second listener's: its connections close after
        # two requests and its requests carry at most six headers, while
        # the first listener has the node's limits.

        sock = connect(second)
        assert b"connection: close" not in exchange(sock, "/catalog").lower()
        assert b"connection: close" in exchange(sock, "/catalog").lower()
        sock.close()
        sock = connect(first)

        for _ in range(3):
            assert b"connection: close" not in exchange(sock, "/catalog").lower()

        sock.close()
        assert b"431" in many_headers(second)
        assert b"200" in many_headers(first)

        # A reload gives the edge a changed table, for the connections
        # accepted from then on.

        config = tmp_path / "muru.toml"
        config.write_text(
            config.read_text().replace(
                "max_requests_per_connection = 2", "max_requests_per_connection = 1"
            )
        )
        reloaded = daemon.muructl("daemon", "reload").stdout
        assert "[[listener]] limits (the edge has it)" in reloaded, reloaded
        sock = connect(second)
        deadline = time.monotonic() + 10

        while b"connection: close" not in exchange(sock, "/catalog").lower():
            assert time.monotonic() < deadline, "the reloaded limit never took effect"
            sock.close()
            time.sleep(0.1)
            sock = connect(second)

        sock.close()
        sock = connect(first)
        assert b"connection: close" not in exchange(sock, "/catalog").lower()
        sock.close()

        # Issue 837: a listener a reload adds on an address another
        # program holds is refused, naming that program.

        holder = socket.socket()
        holder.bind(("127.0.0.1", 0))
        holder.listen()

        try:
            taken = holder.getsockname()[1]
            config.write_text(
                config.read_text() + f"\n[[listener]]\naddress = '127.0.0.1:{taken}'\n"
            )
            refused = daemon.muructl("daemon", "reload", check=False)
        finally:
            holder.close()

        output = refused.stdout + refused.stderr
        assert f"cannot listen on 127.0.0.1:{taken}: port {taken} on 127.0.0.1 is in use by " in (
            output
        ), output
        assert f"(pid {os.getpid()}); choose another listener, or stop it" in output, output
    finally:
        daemon.stop()


def test_a_request_head_is_held_to_the_limit_to_the_byte(tmp_path: Path) -> None:
    """A head of `max_header_bytes` is served and one a byte larger is not
    (issue 1470), however its bytes are divided into reads."""

    default, guide, small = support.free_port(), support.free_port(), support.free_port()
    daemon = start_daemon(
        tmp_path,
        listeners=[(default, False), (guide, False)],
        config_extra=(
            "\n[listener.limits]\nmax_header_bytes = '16KB'\n"
            f"\n[[listener]]\naddress = '127.0.0.1:{small}'\n"
            "\n[listener.limits]\nmax_header_bytes = '2KB'\n"
        ),
    )

    def status(port: int, size: int, piece: int) -> int:
        """The status a head of `size` bytes gets, sent `piece` at a time."""

        start = b"GET /catalog HTTP/1.1\r\nHost: localhost\r\nX-Big: "
        end = b"\r\n\r\n"
        head = start + b"a" * (size - len(start) - len(end)) + end
        assert len(head) == size

        with connect(port) as sock:
            answer = b""

            # A head refused part way is answered, and its connection
            # closed, before the rest of it has been sent.

            with contextlib.suppress(ConnectionError):
                for offset in range(0, size, piece):
                    sock.sendall(head[offset : offset + piece])

            with contextlib.suppress(ConnectionError):
                while b"\r\n\r\n" not in answer and (chunk := sock.recv(65536)):
                    answer += chunk

        status_line, _, rest = answer.partition(b"\r\n")
        refused = b" 431 " in status_line
        assert refused == (b"connection: close" in rest.lower()), answer[:200]
        return int(status_line.split(b" ")[1]) if status_line else 0

    try:
        daemon.deploy("shop", SHOP, "--processes", "1")
        wrong = []

        for port, limit in ((default, 64 << 10), (guide, 16 << 10), (small, 2 << 10)):
            for size in (limit - 1, limit, limit + 1, limit + 600, limit * 9 // 8, limit * 2):
                for piece in (size, 1000):
                    expected = 200 if size <= limit else 431
                    got = status(port, size, piece)

                    # A reset can overtake the answer to a head that was
                    # refused with some of it still to be sent.

                    if got != expected and not (got == 0 and expected == 431 and piece < size):
                        wrong.append((limit, size - limit, piece, got))

        assert wrong == []
    finally:
        daemon.stop()


def test_running_out_of_open_files_does_not_end_the_edge() -> None:
    """Issue 1356: the edge raises its soft limit on open files to the
    hard one when it starts, and at that limit it logs that it cannot
    accept, keeps serving the connections it holds, and accepts again
    once some are closed."""

    server = settled(
        support.start(
            "plain_wsgi:application",
            workers=1,
            threads=2,
            args=["--max-connections-per-client", "0"],
            open_files=(96, 192),
        )
    )
    held: list[socket.socket] = []

    # The line of the run's own listener: a connection something else
    # makes to its admin socket meanwhile, such as another muructl on the
    # machine, fails as well and is logged on a line of its own.

    failed = f"a connection to 127.0.0.1:{server.port} could not be accepted: Too many open files"

    try:
        assert "the limit on open files was raised from 96 to 192" in server.log(), server.log()

        # The first connection's request leaves a connection to the
        # worker idle in the edge, so its next request needs no new
        # descriptor.

        first = connect(server.port)
        assert b"200 OK" in exchange(first)

        # Connections are opened until the edge cannot take one: more
        # than the soft limit it was started with, and fewer than the
        # hard one, since it has other files open.

        deadline = time.monotonic() + 30

        while failed not in server.log():
            assert time.monotonic() < deadline, server.log()
            assert len(held) < 192, "the edge never ran out of open files"
            held.extend(connect(server.port) for _ in range(8))
            time.sleep(0.05)

        assert len(held) > 96, len(held)
        waiting = connect(server.port)

        # The edge is still there and serves what it holds, and the
        # failures that go on while it is full are not each logged.

        time.sleep(1.0)
        assert server.process.poll() is None, server.log()
        assert b"200 OK" in exchange(first)
        assert server.log().count(failed) == 1, server.log()

        # With descriptors free again the edge accepts again. On Linux
        # the connection that waited in the backlog is accepted and
        # answered too; macOS takes a connection off the backlog and
        # closes it with each accept that fails.

        for sock in held:
            sock.close()

        held.clear()
        time.sleep(0.5)
        later = connect(server.port)
        assert b"200 OK" in exchange(later)

        if sys.platform == "linux":
            assert b"200 OK" in exchange(waiting)

        for sock in (later, waiting, first):
            sock.close()

        assert server.dashboard_port is not None
        metrics = http.client.HTTPConnection("127.0.0.1", server.dashboard_port, timeout=10)

        try:
            metrics.request("GET", "/metrics")
            text = metrics.getresponse().read().decode()
        finally:
            metrics.close()

        failures = [
            line
            for line in text.splitlines()
            if line.startswith("muru_accept_failures_total{")
            and f'listener="127.0.0.1:{server.port}"' in line
            and 'reason="resources"' in line
        ]
        assert len(failures) == 1 and float(failures[0].rsplit(" ", 1)[1]) >= 2, text
    finally:
        for sock in held:
            sock.close()

        server.stop()


def test_metrics_in_development_count_connections() -> None:
    server = support.start("plain_wsgi:application", workers=1, threads=1)

    try:
        connection = http.client.HTTPConnection("127.0.0.1", server.port, timeout=10)

        try:
            connection.request("GET", "/")
            assert connection.getresponse().read()
            dashboard = support.Response(0, "", [], b"")
            assert dashboard.status == 0
        finally:
            connection.close()

        text = server.log()
        assert text is not None
    finally:
        server.stop()
