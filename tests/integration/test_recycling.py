"""Worker replacement (design specification sections 7.6 and 7.7): a
worker past max_requests or max_lifetime is replaced by a fresh one on a
new socket with no request failed, and a worker whose request runs past
the hard timeout is taken out of routing, its stacks recorded, and
replaced. The host tells its supervisor over the control socket, under
muructl run and under the daemon alike."""

from __future__ import annotations

import http.client
import json
import os
import re
import signal
import socket
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path
from typing import Any

import pytest
from support import server as support
from support.daemon import SHOP, Daemon, start_daemon
from support.load import Load


def wait_for(predicate: Callable[[], bool], timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.1)


def serving_pid(server: support.Server) -> int | None:
    """The pid of the worker answering /info, or None while no worker can
    answer: a 503 is the documented reply in the gap as the only worker is
    replaced."""

    response = server.get("/info")
    return json.loads(response.body)["pid"] if response.status == 200 else None


def sent_events(control: Path, wanted: int) -> list[dict[str, Any]]:
    """Connect to a host's control socket as a supervisor does and return
    the events it sends, up to the load, which follows the last of them
    when none is wanted, acknowledging nothing."""

    events: list[dict[str, Any]] = []

    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(10)
        connection.connect(str(control))
        lines = connection.makefile("rb")
        state: set[str] = set()

        # The host sends its state first and the events it holds last,
        # so with none held the restart's progress is the end of it.

        while len(events) < wanted or "restart" not in state:
            message = json.loads(lines.readline())
            state.add(message["type"])

            if message["type"] == "event":
                events.append(message)

        if wanted == 0:
            connection.settimeout(0.5)

            try:
                while line := lines.readline():
                    message = json.loads(line)
                    assert message["type"] != "event", message
            except TimeoutError:
                pass

    return events


def replacements(log: str) -> list[str]:
    """The worker.recycled and worker.timeout_killed lines the host logged."""

    return [
        line
        for line in log.splitlines()
        if line.startswith("muru.host[") and ": worker." in line and "replaced by pid" in line
    ]


@pytest.fixture
def recycled() -> Iterator[support.Server]:
    instance = support.start(
        "plain_wsgi:application", workers=2, threads=2, args=["--max-requests", "20"]
    )

    try:
        yield instance
    finally:
        instance.stop()


def test_workers_are_replaced_after_max_requests_with_no_request_failed(
    recycled: support.Server,
) -> None:
    before = set(recycled.worker_pids().values())

    with Load(recycled.port) as load:
        wait_for(lambda: len(replacements(recycled.log())) >= 4)
        time.sleep(0.5)

    load.check("recycling by request count")
    lines = replacements(recycled.log())
    assert all("worker.recycled" in line and "max_requests 20" in line for line in lines)
    assert "worker 0 (pid" in "".join(lines) and "worker 1 (pid" in "".join(lines)

    # Every request is still answered, by workers none of which served
    # the first ones.

    info = json.loads(recycled.get("/info").body)
    assert info["pid"] not in before
    assert recycled.get("/").status == 200


def test_with_no_surge_a_worker_stops_before_its_replacement_starts() -> None:
    """Section 7.8: with max_surge 0 and max_unavailable 1 the workers of
    a group are swapped one at a time, each old worker gone before its
    successor is forked, and the other worker serves meanwhile."""

    server = support.start(
        "plain_wsgi:application",
        workers=2,
        threads=2,
        args=["--max-requests", "20", "--max-surge", "0", "--max-unavailable", "1"],
    )

    try:
        with Load(server.port) as load:
            wait_for(lambda: len(replacements(server.log())) >= 3)
            time.sleep(0.5)

        load.check("recycling with the old worker stopped first")
        log = server.log()
        lines = replacements(log)
        assert all(line.endswith("it stopped before its replacement started") for line in lines)

        # The host says the worker stops first, and forks its successor
        # only after that worker's exit, which the replacement's line
        # follows at once.

        first = re.search(r"worker (\d) \(pid (\d+)\) replaced by pid (\d+)", lines[0])
        assert first is not None
        index, old, new = first.groups()
        stops = log.index(f"worker {index} (pid {old}) stops before its replacement starts")
        assert stops < log.index(f"worker {index} started as pid {new}")
    finally:
        server.stop()


def test_workers_are_replaced_after_max_lifetime() -> None:
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--max-lifetime", "1s"]
    )

    try:
        first = json.loads(server.get("/info").body)["pid"]
        wait_for(lambda: len(replacements(server.log())) >= 2, timeout=30)
        assert "max_lifetime 1 s" in replacements(server.log())[0]
        assert json.loads(server.get("/info").body)["pid"] != first
    finally:
        server.stop()


def test_a_request_past_the_hard_timeout_replaces_its_worker() -> None:
    server = support.start(
        "plain_wsgi:application",
        workers=1,
        threads=2,
        args=[
            "--timeout",
            "hard=1s",
            "--timeout",
            "hard_drain_grace=1s",
            "--timeout",
            "shutdown=1s",
        ],
    )

    try:
        stuck_pid = json.loads(server.get("/info").body)["pid"]
        outcome: list[str] = []

        def stuck() -> None:
            connection = http.client.HTTPConnection("127.0.0.1", server.port, timeout=60)

            try:
                connection.request("GET", "/sleep?seconds=30")
                outcome.append(f"status {connection.getresponse().status}")
            except (OSError, http.client.HTTPException) as error:
                outcome.append(type(error).__name__)
            finally:
                connection.close()

        thread = threading.Thread(target=stuck)
        thread.start()

        # The other thread keeps answering while the stuck one is found,
        # and the worker is replaced with its stacks in the log.

        assert server.get("/").status == 200
        wait_for(lambda: "worker.timeout_killed" in server.log(), timeout=30)
        log = server.log()
        assert re.search(r"past the hard timeout of 1 s", log)
        assert "plain_wsgi.py" in log and "in application" in log, "no stack dump"

        # Section 11.7: the event says where the stuck request was, from
        # the stacks taken before the worker went.

        wait_for(lambda: ": worker.timeout_killed: worker 0" in server.log(), timeout=30)
        assert re.search(
            r"muru\.host\[\d+\]: worker\.timeout_killed: .*; "
            r"at plain_wsgi\.py line \d+ in application",
            server.log(),
        ), server.log()

        # Section 9.3: raised at the decision, not when the old worker
        # exits after its drain grace, which is a plain line after it.

        wait_for(lambda: "exited after its drain grace" in server.log(), timeout=30)
        log = server.log()
        assert log.index(": worker.timeout_killed: worker 0") < log.index(
            "exited after its drain grace"
        )
        assert log.count(": worker.timeout_killed: worker 0") == 1
        thread.join(timeout=30)
        assert outcome and outcome[0] != "status 200", outcome

        wait_for(lambda: serving_pid(server) not in (None, stuck_pid))
        assert server.get("/sleep?seconds=0.1").status == 200
    finally:
        server.stop()


@pytest.mark.parametrize("loop", support.EVENT_LOOPS)
def test_an_event_loop_that_stalls_replaces_its_worker(loop: str) -> None:
    server = support.start(
        "plain_asgi:application",
        workers=1,
        args=[
            "--timeout",
            "loop_stall=1s",
            "--timeout",
            "hard_drain_grace=1s",
            "--timeout",
            "shutdown=1s",
            *support.loop_args(loop),
        ],
    )

    try:
        stalled_pid = json.loads(server.get("/info").body)["pid"]
        thread = threading.Thread(target=lambda: server.get("/block?seconds=30"), daemon=True)
        thread.start()

        # The loop beats no more, so the native watchdog tells the host,
        # which replaces the worker as for the hard timeout, stacks and
        # all.

        wait_for(lambda: "worker.loop_stalled" in server.log(), timeout=30)
        wait_for(lambda: "worker.timeout_killed" in server.log(), timeout=30)
        log = server.log()
        assert "past the loop stall timeout of 1 s" in log
        assert "plain_asgi.py" in log, "no stack dump"

        wait_for(lambda: serving_pid(server) not in (None, stalled_pid), timeout=30)
        assert server.get("/").status == 200
    finally:
        server.stop()


def test_recycling_under_the_daemon_moves_traffic_with_no_request_failed(
    tmp_path: Path,
) -> None:
    first = start_daemon(tmp_path)
    second: Daemon | None = None

    try:
        assert (
            first.deploy("shop", SHOP, "--processes", "1", "--max-requests", "50")
            == "muru: release shop@r1 is ready and serving"
        )
        pid = json.loads(first.get("/info").body)["pid"]

        with Load(first.port) as load:
            wait_for(lambda: first.events().count("worker.recycled") >= 3)
            time.sleep(0.3)

        load.check("recycling under the daemon")
        assert json.loads(first.get("/info").body)["pid"] != pid

        # A replaced worker's socket file goes with it (issue 987): the
        # directory holds the worker that serves and at most the one
        # being replaced, not one for each of the workers there have been.

        sockets = first.host_sockets("shop@r1")
        wait_for(lambda: len(list(sockets.glob("worker-*.sock"))) <= 2)
        assert first.releases("shop") == [
            {"release": "shop@r1", "state": "ready", "serving": "yes"}
        ]
        recycled = [
            line
            for line in first.muructl("events").stdout.splitlines()
            if "worker.recycled" in line
        ]
        assert "max_requests 50" in recycled[0]

        # A daemon that restarts reconnects to the host, so recycling
        # keeps moving traffic after a re-adoption too.

        assert "detached" in first.muructl("daemon", "stop").stdout
        first.process.wait(timeout=30)
        second = start_daemon(tmp_path, run_dir=first.run_dir, port=first.port)
        before = second.events().count("worker.recycled")

        with Load(second.port) as load:
            wait_for(lambda: second.events().count("worker.recycled") >= before + 2)
            time.sleep(0.3)

        load.check("recycling after a daemon restart")
    finally:
        if second is None:
            second = start_daemon(tmp_path, run_dir=first.run_dir, port=first.port)
        second.stop(shutdown=True)


def test_recycling_with_the_daemon_stopped_fails_no_request(tmp_path: Path) -> None:
    """Issue 986: workers replaced under load with no daemon to tell the
    edge, which goes on sending to the worker that is leaving. Issue 993:
    a request whose body the edge passes on as it arrives, as one with a
    Content-Length is, is sent again as well."""

    first = start_daemon(tmp_path)

    try:
        assert (
            first.deploy("shop", SHOP, "--processes", "2", "--max-requests", "300")
            == "muru: release shop@r1 is ready and serving"
        )
        assert "detached" in first.muructl("daemon", "stop").stdout
        first.process.wait(timeout=30)
        log = first.base / "logs" / "apps" / "shop" / "r1.log"

        posting = Load(first.port, path="/info", clients=2, method="POST", body=b"x" * 4096)

        with Load(first.port, path="/info", clients=2) as load, posting:
            wait_for(
                lambda: log.read_text(errors="replace").count("worker.recycled: ") >= 6,
                timeout=60,
            )
            time.sleep(0.3)

        load.check("recycling with the daemon stopped")
        posting.check("recycling with the daemon stopped, with request bodies")
    finally:
        start_daemon(tmp_path, run_dir=first.run_dir, port=first.port).stop(shutdown=True)


def test_events_of_a_recycle_begun_while_the_daemon_is_stopped_are_recorded_with_their_times(
    tmp_path: Path,
) -> None:
    first = start_daemon(tmp_path)
    second: Daemon | None = None

    try:
        assert (
            first.deploy("shop", SHOP, "--processes", "1", "--max-requests", "50")
            == "muru: release shop@r1 is ready and serving"
        )
        sockets = first.host_sockets("shop@r1")
        before = serving_pid(first)
        assert "detached" in first.muructl("daemon", "stop").stdout
        first.process.wait(timeout=30)
        stopped = int(time.time() * 1000)

        # The edge and the host serve on with no daemon, and the fiftieth
        # request has the host replace its worker, which it can tell
        # nobody: the swap runs to its end, and the edge, which still has
        # the old worker's socket, reaches the new worker by that path
        # (issue 981). Its log has the line of each event.

        for _ in range(55):
            assert first.get("/info").status == 200

        log = first.base / "logs" / "apps" / "shop" / "r1.log"
        wait_for(lambda: "worker.recycled: " in log.read_text(errors="replace"))
        replacement = serving_pid(first)
        assert replacement not in (None, before)
        assert {"worker-0.sock", "worker-0-g1.sock"} <= {path.name for path in sockets.iterdir()}

        # A worker that crashes is started again on the socket it had,
        # and the edge reaches that one too.

        assert replacement is not None
        os.kill(replacement, signal.SIGKILL)
        wait_for(lambda: log.read_text(errors="replace").count(") is ready\n") == 3)
        wait_for(lambda: serving_pid(first) not in (None, before, replacement))
        started = int(time.time() * 1000)

        # Issue 982: something that connects, is sent the events and goes
        # without saying it recorded them, as a daemon that stops reading
        # does, leaves them held for the next.

        assert [event["kind"] for event in sent_events(sockets / "control.sock", 6)] == [
            "worker.started",
            "worker.ready",
            "worker.recycled",
            "worker.exited",
            "worker.started",
            "worker.ready",
        ]
        second = start_daemon(tmp_path, run_dir=first.run_dir, port=first.port)

        # The daemon that starts takes the host over, learning its
        # sockets from the host itself, and is sent what it held: every
        # event of the swap and of the crash, each recorded after the
        # daemon's own start with the time it happened, before it.

        def recorded() -> list[dict[str, Any]]:
            events = json.loads(second.muructl("events", "--json").stdout)["events"]
            return [event for event in events if int(event["sequence"]) > restarted]

        restarted = 0
        restarted = max(
            int(event["sequence"]) for event in recorded() if event["type"] == "daemon.started"
        )
        wait_for(lambda: sum(event["type"] == "worker.ready" for event in recorded()) == 2)
        assert [event["type"] for event in recorded() if event["type"].startswith("release.")] == [
            "release.adopted"
        ], recorded()
        workers = [event for event in recorded() if event["type"].startswith("worker.")]
        assert [(event["type"], event["subject"]) for event in workers] == [
            ("worker.started", "shop@r1"),
            ("worker.ready", "shop@r1"),
            ("worker.recycled", "shop@r1"),
            ("worker.exited", "shop@r1"),
            ("worker.started", "shop@r1"),
            ("worker.ready", "shop@r1"),
        ], recorded()
        times = [int(event["time_unix_ms"]) for event in workers]
        assert times == sorted(times) and stopped <= times[0] and times[-1] <= started, (
            stopped,
            times,
            started,
        )
        assert "max_requests 50" in workers[2]["message"], workers[2]

        # They are counted as ones that arrived as they happened are.

        labels = 'app="shop",release="r1",group="default"'
        metrics = second.muructl("metrics").stdout
        assert re.search(
            rf'muru_worker_recycles_total\{{{re.escape(labels)},reason="max_requests"\}} 1\n',
            metrics,
        )
        assert re.search(
            rf'muru_worker_exits_total\{{{re.escape(labels)},reason="crashed"\}} 1\n', metrics
        )

        # Told of the worker's own socket, the edge routes to it, and the
        # host takes away the path it had kept for the edge.

        wait_for(lambda: not (sockets / "worker-0.sock").exists())
        assert second.get("/info").status == 200

        # The daemon told the host the events are recorded, which the
        # host has read once it has answered a question asked after, so
        # whatever connects next is sent none of them, and the daemon,
        # which connects again in its turn, records none twice.

        second.muructl("debug", "status", "shop")
        assert sent_events(sockets / "control.sock", 0) == []
        second.wait_for_log("release shop@r1: the host control connection ended and was made again")
        second.muructl("debug", "status", "shop")
        assert len([event for event in recorded() if event["type"].startswith("worker.")]) == 6
    finally:
        if second is None:
            second = start_daemon(tmp_path, run_dir=first.run_dir, port=first.port)

        second.stop(shutdown=True)
