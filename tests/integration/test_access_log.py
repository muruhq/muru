"""The access log in development mode (design specification sections 11.2 and 13.1)."""

from __future__ import annotations

import http.client
import json
import os
import re
import socket
import subprocess
import sys
import threading
import time
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
from support import provisioning as prov
from support import server as support

LINE = re.compile(
    r"^(?:(?P<time>(?:\d{4}-\d\d-\d\dT)?\d\d:\d\d:\d\d\.\d{3}Z?) )?"
    r"(?P<status>\d{3}) (?P<method>[A-Z]+) (?P<target>\S+) "
    r"(?P<bytes>\S+) (?P<total>\S+)(?P<rest>.*) id=(?P<id>[0-9A-Z]{26})$"
)


def access_lines(server: support.Server) -> list[re.Match[str]]:
    matches = []

    for line in server.log_since_mark().splitlines():
        match = LINE.match(line)
        if match:
            matches.append(match)

    return matches


@pytest.fixture
def default() -> Iterator[support.Server]:
    instance = support.start("wsgi_conformance:application", workers=1)

    try:
        yield instance
    finally:
        instance.stop()


def test_compact_lines_describe_each_request(default: support.Server) -> None:
    default.mark_log()
    response = default.get("/response/list")
    assert default.wait_for_log(f"id={response.header('X-Request-ID')}")
    lines = access_lines(default)
    assert len(lines) == 1
    line = lines[0]
    assert line["status"] == "200"
    assert line["method"] == "GET"
    assert line["target"] == "/response/list"
    assert line["bytes"] == "20B"
    assert line["id"] == response.header("X-Request-ID")
    assert "queue=" in line["rest"] and "app=" in line["rest"]
    assert "worker=0" in line["rest"]


def test_edge_errors_carry_their_reason(default: support.Server) -> None:
    default.mark_log()
    response = default.get("/response/raise-first")
    assert response.status == 500
    assert default.wait_for_log(f"id={response.header('X-Request-ID')}")
    line = access_lines(default)[-1]
    assert line["status"] == "500"
    assert "reason=app_error" in line["rest"]


def test_query_strings_are_kept(default: support.Server) -> None:
    default.mark_log()
    response = default.get("/environ/get?key=PATH_INFO")
    assert default.wait_for_log(f"id={response.header('X-Request-ID')}")
    assert access_lines(default)[-1]["target"] == "/environ/get?key=PATH_INFO"


def test_a_reader_that_stops_holds_up_no_request() -> None:
    # Standard error is a pipe nobody reads, as a log collector that has
    # stopped leaves it: it fills after a few hundred lines, and requests
    # go on being answered while the lines wait or are dropped.

    muructl = support.muructl_path()
    if muructl is None:
        support.unavailable("muructl is not built (cargo build -p muructl)")
    if not support.extension_available():
        support.unavailable("the muru extension is not built into this interpreter (just dev)")

    port = support.free_port()
    process = subprocess.Popen(
        [
            str(muructl),
            "run",
            "plain_wsgi:application",
            "--bind",
            f"127.0.0.1:{port}",
            "--python",
            sys.executable,
            "--processes",
            "1",
            "--chdir",
            str(support.FIXTURES),
            "--no-reload",
            *support.dashboard_args(())[0],
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        env=dict(os.environ),
    )

    try:
        support.wait_for_port(port, process)
        started = time.monotonic()
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)

        for _ in range(2000):
            connection.request("GET", "/")
            response = connection.getresponse()
            response.read()
            assert response.status == 200

        connection.close()
        assert time.monotonic() - started < 30
    finally:
        process.terminate()

        try:
            process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def test_none_writes_nothing() -> None:
    server = support.start("wsgi_conformance:application", workers=1, args=["--access-log", "none"])

    try:
        server.mark_log()
        for _ in range(3):
            assert server.get("/response/list").status == 200
        assert server.get("/response/raise-first").status == 500
        assert not server.wait_for_log(" GET /response/", timeout=0.5)
    finally:
        server.stop()


def test_errors_and_slow_requests_are_shown() -> None:
    server = support.start(
        "wsgi_conformance:application",
        workers=1,
        args=["--access-log", "errors,slow:100ms"],
    )

    try:
        server.mark_log()
        ok = server.get("/response/list")
        failed = server.get("/response/raise-first")
        slow = server.get("/response/slow-chunks")
        assert server.wait_for_log(f"id={slow.header('X-Request-ID')}")
        ids = {line["id"] for line in access_lines(server)}
        assert ok.header("X-Request-ID") not in ids
        assert failed.header("X-Request-ID") in ids
        assert slow.header("X-Request-ID") in ids
    finally:
        server.stop()


def test_excluded_requests_are_hidden() -> None:
    server = support.start(
        "wsgi_conformance:application",
        workers=1,
        args=[
            "--access-log-exclude",
            "path:/environ,http-errors",
            "--access-log-exclude",
            "path:/method",
        ],
    )

    try:
        server.mark_log()
        hidden = server.get("/environ/get?key=PATH_INFO")
        hidden_too = server.get("/method/echo")
        failed = server.get("/response/raise-first")
        shown = server.get("/response/list")
        assert server.wait_for_log(f"id={shown.header('X-Request-ID')}")
        ids = {line["id"] for line in access_lines(server)}
        assert hidden.header("X-Request-ID") not in ids
        assert hidden_too.header("X-Request-ID") not in ids
        assert failed.header("X-Request-ID") not in ids
        assert shown.header("X-Request-ID") in ids
    finally:
        server.stop()


def test_file_destination_writes_json_lines(tmp_path: Path) -> None:
    log = tmp_path / "access.log"
    server = support.start(
        "wsgi_conformance:application", workers=1, args=["--access-log-file", str(log)]
    )

    try:
        server.mark_log()
        response = server.post("/input/read-all", b"hello")
        assert not server.wait_for_log("POST /input/read-all", timeout=0.3)
        records = [json.loads(line) for line in log.read_text().splitlines()]
        assert len(records) == 1
        record = records[0]
        assert record["request_id"] == response.header("X-Request-ID")
        assert record["method"] == "POST"
        assert record["target"] == "/input/read-all"
        assert record["status"] == 200
        assert record["bytes"] == len(response.body)
        assert record["worker"] == 0
        assert record["client"] == "127.0.0.1"
        assert record["version"] == "HTTP/1.1"
        assert record["total_ms"] >= record["app_ms"] >= 0
        assert re.match(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$", record["time"])
    finally:
        server.stop()


PHASES = ["edge", "transit", "pickup", "gil", "prepare", "loop", "handler", "return", "body"]


def test_a_json_line_says_where_the_requests_time_went(tmp_path: Path) -> None:
    """Issue 1290: each phase of the request and what its worker measured
    it waiting for, on its JSON line, null where there is none."""

    log = tmp_path / "access.log"
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--access-log-file", str(log)]
    )

    try:
        for _ in range(5):
            assert server.get("/sleep?seconds=0.02").status == 200

        assert server.get("/no-such-file.css").status == 404
        deadline = time.monotonic() + 10

        while len(log.read_text().splitlines()) < 6:
            assert time.monotonic() < deadline, log.read_text()
            time.sleep(0.05)

        *sleeps, _missing = (json.loads(line) for line in log.read_text().splitlines())
        slept = sleeps[0]

        # 20 ms of sleep is the handler's. A sleep may overrun on a busy
        # machine, and any phase may take long there, so only the floor
        # is held to.

        assert slept["handler_ms"] >= 20, slept
        assert slept["loop_ms"] is None, slept
        assert slept["loop_held_ms"] is None, slept

        for name in PHASES:
            if name not in ("loop", "handler"):
                assert slept[f"{name}_ms"] >= 0, (name, slept)

        # The worker's phases are the application time of the line. Two
        # processes read the clock for them, and one that is held off its
        # core between two readings adds that time to one of the two, so
        # the closest of the five requests is held to it.

        def apart(line: dict[str, Any]) -> float:
            worker = sum(
                line[f"{name}_ms"] or 0
                for name in ("transit", "pickup", "gil", "prepare", "handler", "return")
            )
            return float(abs(worker - line["app_ms"]))

        assert min(map(apart, sleeps)) < 1, sleeps
        assert slept["gc_pause_ms"] is not None, slept

        # The start's wait for the GIL is the first of the request's
        # waits for it, on an interpreter that has one.

        if support.workers_have_a_gil():
            assert slept["gil_waits"] >= 1, slept
            assert slept["gil_wait_ms"] >= slept["gil_ms"], slept
        else:
            assert slept["gil_wait_ms"] is None and slept["gil_waits"] is None, slept

        # Issue 1408: the worker's application thread that ran the
        # request, by its index. Two requests at once are on the
        # worker's two threads.

        assert slept["thread"] in (0, 1), slept
        together = [
            threading.Thread(target=lambda: server.get("/sleep?seconds=0.3")) for _ in range(2)
        ]

        for thread in together:
            thread.start()

        for thread in together:
            thread.join()

        while len(log.read_text().splitlines()) < 8:
            assert time.monotonic() < deadline, log.read_text()
            time.sleep(0.05)

        last = [json.loads(line) for line in log.read_text().splitlines()[6:]]
        assert sorted(record["thread"] for record in last) == [0, 1], last
    finally:
        server.stop()


def test_a_request_that_waited_for_the_event_loop_says_so(tmp_path: Path) -> None:
    """Issue 1290: a request behind another that runs Python without a
    pause on an ASGI worker's event loop. Its compact line has delay=, its
    Server-Timing has loop, and its JSON line has loop_ms."""

    def behind_a_busy_loop(server: support.Server) -> support.Response:
        assert server.get("/").status == 200
        spinning = threading.Thread(target=lambda: server.get("/spin?seconds=0.6"))
        spinning.start()
        time.sleep(0.2)
        waited = server.get("/")
        spinning.join()
        assert waited.status == 200
        return waited

    server = support.start("plain_asgi:application", workers=1)

    try:
        server.mark_log()
        waited = behind_a_busy_loop(server)
        timing = waited.header("server-timing")
        assert timing is not None
        found = re.search(r"\bloop;dur=([0-9.]+)", timing)
        assert found is not None and float(found.group(1)) >= 50, timing
        request_id = waited.header("x-request-id")
        assert server.wait_for_log(f"id={request_id}")
        line = next(line for line in server.log_since_mark().splitlines() if request_id in line)
        found = re.search(r" delay=(\d+)ms ", line)
        assert found is not None and int(found.group(1)) >= 50, line

        # A request that hardly waited has a delay= on its line and a
        # loop entry of a few milliseconds at the most, or none: a
        # thread or a task can take a tenth of a millisecond to start
        # on a busy machine.

        quick = server.get("/")
        found = re.search(r"\bloop;dur=([0-9.]+)", quick.header("server-timing") or "")
        assert found is None or float(found.group(1)) < 20, quick.header("server-timing")
        assert server.wait_for_log(f"id={quick.header('x-request-id')}")
        line = next(
            line
            for line in server.log_since_mark().splitlines()
            if str(quick.header("x-request-id")) in line
        )
        found = re.search(r" delay=([0-9.]+)ms ", line)
        assert found is None or float(found.group(1)) < 20, line
    finally:
        server.stop()

    log = tmp_path / "access.log"
    server = support.start(
        "plain_asgi:application", workers=1, args=["--access-log-file", str(log)]
    )

    try:
        waited = behind_a_busy_loop(server)
        deadline = time.monotonic() + 10

        while len(log.read_text().splitlines()) < 3:
            assert time.monotonic() < deadline, log.read_text()
            time.sleep(0.05)

        records = {
            record["request_id"]: record for record in map(json.loads, log.read_text().splitlines())
        }
        record = records[waited.header("x-request-id")]
        assert record["loop_ms"] >= 50, record
        assert record["loop_held_ms"] >= record["loop_ms"], record

        # Issue 1408: it ran on the event loop, and on no application
        # thread.

        assert record["thread"] is None, record
    finally:
        server.stop()


def test_a_slow_client_is_timed_reading_its_request_and_taking_its_response(
    tmp_path: Path,
) -> None:
    """Issue 1293: two stretches of a request are its client's. A head
    sent in two writes 200 ms apart took about that long to arrive,
    read_ms, counted from when the edge read the first of them, and a
    client that takes a large response slowly kept the edge from
    sending it for most of that time, send_blocked_ms. Both are
    histograms by group as well."""

    log = tmp_path / "access.log"
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--access-log-file", str(log)]
    )

    def lines() -> list[dict[str, object]]:
        return [json.loads(line) for line in log.read_text().splitlines()]

    def line_of(target: str) -> dict[str, object]:
        deadline = time.monotonic() + 10

        while not any(line["target"] == target for line in lines()):
            assert time.monotonic() < deadline, log.read_text()
            time.sleep(0.05)

        return next(line for line in lines() if line["target"] == target)

    try:
        # The head in two writes, 200 ms apart.

        with socket.create_connection(("127.0.0.1", server.port), timeout=30) as client:
            client.sendall(b"GET /info HTTP/1.1\r\nHost: localhost\r\n")
            time.sleep(0.2)
            client.sendall(b"Connection: close\r\n\r\n")
            answer = b""

            while chunk := client.recv(65536):
                answer += chunk

        assert answer.startswith(b"HTTP/1.1 200 "), answer[:100]
        halved = line_of("/info")

        # The edge counts from its own read of the first part, which
        # follows the client's write by however long the edge took to
        # wake, so it counts that much less than the client's pause, and
        # nothing says how much less: 29 microseconds failed a bound of
        # 200 (issue 1346). The edge gets the 100 ms that a request sent
        # in one piece is given below to have arrived at once, which
        # leaves a bound that only a head that came in parts can meet.

        assert isinstance(halved["read_ms"], float) and 100 <= halved["read_ms"] < 2000, halved

        # A response of one piece is never held: there is nothing to say.

        assert halved["send_blocked_ms"] is None, halved

        # A response of several megabytes, taken a little at a time by a
        # client with a small receive buffer.

        client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        client.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 32 * 1024)
        client.settimeout(30)
        client.connect(("127.0.0.1", server.port))

        try:
            client.sendall(
                b"GET /large?mb=6 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            )
            taken = 0
            started = time.monotonic()

            while chunk := client.recv(64 * 1024):
                taken += len(chunk)
                time.sleep(0.02)

            took = time.monotonic() - started
        finally:
            client.close()

        slow = line_of("/large?mb=6")
        assert taken > slow["bytes"] >= 6 * 1024 * 1024, (taken, slow)
        assert isinstance(slow["send_blocked_ms"], float), slow

        # The edge is held only once the kernel's buffers for the
        # connection are full, and Linux grows a loopback connection's
        # to a few megabytes, so what is counted is the part of the
        # response past them: a tenth of the client's time at least.

        assert took * 1000 / 10 <= slow["send_blocked_ms"] <= took * 1000, (took, slow)
        assert slow["send_blocked_ms"] <= slow["body_ms"], slow

        # The request itself arrived at once.

        assert isinstance(slow["read_ms"], float) and slow["read_ms"] < 100, slow

        assert server.dashboard_port is not None
        scrape = http.client.HTTPConnection("127.0.0.1", server.dashboard_port, timeout=30)

        try:
            scrape.request("GET", "/metrics")
            text = scrape.getresponse().read().decode()
        finally:
            scrape.close()

        labels = 'app="plain-wsgi",release="r1",group="default"'
        read = re.search(rf"muru_request_read_seconds_count\{{{labels}\}} (\d+)\n", text)
        assert read is not None and int(read.group(1)) >= 2, text
        held = re.search(rf"muru_response_send_blocked_seconds_count\{{{labels}\}} (\d+)\n", text)
        assert held is not None and held.group(1) == "1", text
    finally:
        server.stop()


def test_errors_alone_can_go_to_a_file(tmp_path: Path) -> None:
    log = tmp_path / "errors.jsonl"
    server = support.start(
        "wsgi_conformance:application",
        workers=1,
        args=["--access-log", "errors", "--access-log-file", str(log)],
    )

    try:
        assert server.get("/response/list").status == 200
        failed = server.get("/response/raise-first")
        assert failed.status == 500
        deadline = time.monotonic() + 5

        while time.monotonic() < deadline and not (log.exists() and log.read_text()):
            time.sleep(0.05)

        records = [json.loads(line) for line in log.read_text().splitlines()]
        assert [record["request_id"] for record in records] == [failed.header("X-Request-ID")]
    finally:
        server.stop()


@pytest.mark.parametrize(
    ("flags", "refusal"),
    [
        (["--access-log", "/api"], '--access-log: "/api" is not a request filter\'s name'),
        (["--reload", "--reload-include", "[a"], 'invalid pattern "[a"'),
    ],
    ids=["access-log", "reload-include"],
)
def test_a_bad_flag_is_refused_before_anything_is_provisioned(
    tmp_path: Path, flags: list[str], refusal: str
) -> None:
    """The run is offline, with an interpreter that has no muru and no
    wheel to give it one, so a check made after provisioning would fail on
    the library instead."""

    completed = subprocess.run(
        [
            str(prov.muructl()),
            "run",
            "wsgi_conformance:application",
            "--python",
            str(prov.bare_venv(tmp_path / "venv")),
            *flags,
        ],
        cwd=support.FIXTURES,
        env={**os.environ, **prov.offline_env(tmp_path)},
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert completed.returncode != 0
    assert refusal in completed.stderr
