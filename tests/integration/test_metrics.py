"""Metrics (design specification section 11.1).

The edge counts the requests it completes and reports its samples to the
daemon, which adds what it knows about the workers and serves the
Prometheus text exposition on the metrics listener and through muructl
metrics. A development run serves the same text from its dashboard.
"""

from __future__ import annotations

import http.client
import json
import os
import re
import signal
import socket
import sys
import threading
import time
from collections.abc import Callable, Iterator
from pathlib import Path

import pytest
from support import server as support
from support.daemon import SHOP, Daemon, daemon, start_daemon
from test_hosts import certificate

__all__ = ["daemon"]

TEXT_FORMAT = "text/plain; version=0.0.4; charset=utf-8"


def fetch(port: int, path: str) -> tuple[int, dict[str, str], str]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)

    try:
        connection.request("GET", path)
        response = connection.getresponse()
        headers = {name.lower(): value for name, value in response.getheaders()}
        return response.status, headers, response.read().decode()
    finally:
        connection.close()


@pytest.fixture
def scraped(tmp_path: Path) -> Iterator[tuple[Daemon, int]]:
    """A daemon with a metrics listener on a free port."""

    port = support.free_port()
    instance = start_daemon(tmp_path, arguments=["--metrics", f"127.0.0.1:{port}"])

    try:
        yield instance, port
    finally:
        instance.stop()


def test_requests_are_counted_and_served_to_a_scraper(scraped: tuple[Daemon, int]) -> None:
    daemon, port = scraped

    # A request before any release is answered by the edge itself, so it
    # is counted with the reason and without an application.

    assert daemon.request("/early").status == 503
    assert daemon.deploy("shop", SHOP) == "muru: release shop@r1 is ready and serving"
    assert daemon.request("/catalog").status == 200
    assert daemon.request("/catalog").status == 200

    text = daemon.muructl("metrics").stdout
    assert text.startswith("# HELP muru_requests_total "), text
    assert "# TYPE muru_requests_total counter\n" in text
    assert (
        'muru_requests_total{app="shop",release="r1",group="default",mount="default",'
        'status="2xx",client_class="default"} 2\n' in text
    ), text
    assert re.search(
        r'muru_requests_total\{group="default",mount="default",status="5xx",reason="[a-z_]+",'
        r'client_class="default"\} 1\n',
        text,
    ), text
    assert "# TYPE muru_request_duration_seconds histogram\n" in text
    labels = 'app="shop",release="r1",group="default"'
    assert (
        f'muru_request_duration_seconds_bucket{{{labels},phase="total",le="+Inf"}} 2\n' in text
    ), text
    assert f'muru_request_duration_seconds_count{{{labels},phase="queue"}} 2\n' in text
    assert f'muru_request_duration_seconds_count{{{labels},phase="served"}} 2\n' in text

    # Where the two requests' time went, phase by phase, in buckets from
    # a microsecond, with their wait for a worker as a phase too.

    assert "# TYPE muru_request_phase_seconds histogram\n" in text
    assert f'muru_request_phase_seconds_count{{{labels},phase="handler"}} 2\n' in text, text
    assert f'muru_request_phase_seconds_bucket{{{labels},phase="transit",le="0.000001"}}' in text
    assert f'muru_request_phase_seconds_count{{{labels},phase="queue"}} 2\n' in text, text
    assert f'muru_request_phase_seconds_bucket{{{labels},phase="queue",le="0.000005"}}' in text

    # What each waited in all, zero included.

    assert "# TYPE muru_request_wait_seconds histogram\n" in text
    assert f"muru_request_wait_seconds_count{{{labels}}} 2\n" in text, text
    assert f'muru_request_wait_seconds_bucket{{{labels},le="0.000001"}}' in text
    assert 'muru_requests_in_flight{app="shop",release="r1"} 0\n' in text, text
    assert 'muru_queue_depth{app="shop",release="r1",group="default"} 0\n' in text, text
    assert f'muru_slots_busy{{{labels},side="threads"}} 0\n' in text, text

    # The shop declares two processes of three threads, and has no
    # event loop to count anything against.

    assert f'muru_slots_total{{{labels},side="threads"}} 6\n' in text, text
    assert 'side="loop"' not in text, text
    assert 'muru_workers_ready{app="shop",release="r1",group="default"} 2\n' in text, text
    assert re.search(r"muru_snapshot_version [1-9]\d*\n", text), text

    # Body bytes are counted by the listener they arrived on: none
    # received by the two GETs, and what they answered sent.

    bytes_labels = f'app="shop",release="r1",listener="127.0.0.1:{daemon.port}"'
    assert f"muru_request_bytes_total{{{bytes_labels}}} 0\n" in text, text
    assert re.search(rf"muru_response_bytes_total\{{{bytes_labels}\}} [1-9]\d*\n", text), text
    connection = http.client.HTTPConnection("127.0.0.1", daemon.port, timeout=30)

    try:
        connection.request("POST", "/catalog", body=b"twelve bytes")
        connection.getresponse().read()
    finally:
        connection.close()

    text = daemon.muructl("metrics").stdout
    assert f"muru_request_bytes_total{{{bytes_labels}}} 12\n" in text, text

    # Issue 1292: the edge's own heartbeat and its process's CPU time.

    assert "# TYPE muru_edge_loop_lag_seconds histogram\n" in text
    assert re.search(r"muru_edge_loop_lag_seconds_count [1-9]\d*\n", text), text
    assert "# TYPE muru_edge_cpu_seconds_total counter\n" in text
    assert edge_cpu(text) > 0, text

    # The listener serves the same text at /metrics and nothing else.

    status, headers, body = fetch(port, "/metrics")
    assert status == 200
    assert headers["content-type"] == TEXT_FORMAT
    assert 'muru_requests_total{app="shop",release="r1"' in body
    assert fetch(port, "/")[0] == 404
    assert f"metrics  http://127.0.0.1:{port}/metrics" in daemon.muructl("status").stdout


def test_the_listener_comes_from_the_configuration_file(tmp_path: Path) -> None:
    port = support.free_port()
    daemon = start_daemon(
        tmp_path,
        listeners=[(support.free_port(), False)],
        config_extra=f"[metrics]\nlisten = '127.0.0.1:{port}'\n\n[daemon]\ndisk_warning = '100%'\n",
    )

    try:
        status, headers, body = fetch(port, "/metrics")
        assert status == 200
        assert headers["content-type"] == TEXT_FORMAT
        assert "muru_snapshot_version" in body
        assert "muru_requests_total" not in body

        # Issue 1258: the status gives the file system the state
        # directory is on, once, with what else of the daemon's is on
        # it, and the metrics give the same as one series.

        answer = json.loads(daemon.muructl("status", "--json").stdout)
        systems = [system for system in answer["file_systems"] if "state" in system["dirs"]]
        assert len(systems) == 1, answer
        (system,) = systems
        assert system["path"] == str(tmp_path / "state"), system
        assert system["size_bytes"] >= system["avail_bytes"] > 0, system
        devices = [system["device"] for system in answer["file_systems"]]
        assert len(devices) == len(set(devices)), answer
        labels = f'device="{system["device"]}",dirs="{",".join(system["dirs"])}"'
        assert f"muru_filesystem_size_bytes{{{labels}}} {system['size_bytes']}" in body, body
        assert f"muru_filesystem_avail_bytes{{{labels}}} " in body, body

        # Every file system is under a threshold of all of it, so the
        # status marks it low, and the daemon said so once as it started.

        assert system["low"], system
        shown = daemon.muructl("status").stdout
        assert re.search(rf"^disk     {re.escape(system['path'])} \(state.*, low$", shown, re.M)
        wait_for(lambda: "disk.low" in daemon.events())
        low = [
            line
            for line in daemon.muructl("events").stdout.splitlines()
            if "disk.low" in line and system["path"] + " (" in line
        ]
        assert len(low) == 1 and "under the 100% of [daemon] disk_warning" in low[0], low
    finally:
        daemon.stop()


def test_nothing_is_served_unless_asked(daemon: Daemon) -> None:
    assert "metrics" not in daemon.muructl("status").stdout
    text = daemon.muructl("metrics").stdout
    assert "muru_snapshot_version" in text


def wait_for(predicate: Callable[[], bool], timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        if time.monotonic() > deadline:
            raise AssertionError("the condition was not met in time")

        time.sleep(0.2)


def test_worker_and_listener_families_are_exported(tmp_path: Path) -> None:
    """The families fed by the hosts' reports and events, and by the TLS
    acceptor: each worker's GIL waits, the workers recycled and exited by
    reason, the requests on ASGI loops, and the handshakes by result."""

    cert, key = certificate(tmp_path, "shop", "shop.test")
    plain, secure = support.free_port(), support.free_port()
    daemon = start_daemon(tmp_path, listeners=[(plain, False), (secure, True)])

    try:
        config = tmp_path / "node.toml"
        config.write_text(
            f"""[app.shop.release.r1]
source = '{SHOP}'
python = '{sys.executable}'
processes = 1
max_requests = 5
memory = {{ check_interval = "1s" }}

[app.asgi.release.r1]
source = '{support.FIXTURES}'
python = '{sys.executable}'
entrypoint = 'plain_asgi:application'
processes = 1
memory = {{ check_interval = "1s" }}

[host.shop]
names = ["shop.test"]
tls = {{ certificate = "{cert.name}", key = "{key.name}" }}
default = true

[[route]]
host = "shop"
app = "shop"

[[route]]
host = "shop"
path = "/asgi"
app = "asgi"

[[route]]
host = "shop"
path = "/spin"
app = "asgi"
"""
        )
        applied = daemon.muructl("apply", "-f", str(config), check=False)
        assert applied.returncode == 0, applied.stdout + applied.stderr
        daemon.wait_for_routing("shop")

        # Six requests to a worker allowed five: the host recycles it.

        pid = json.loads(daemon.request("/info", host="shop.test").body)["pid"]

        for _ in range(6):
            assert daemon.request("/info", host="shop.test").status == 200

        wait_for(lambda: "worker.recycled" in daemon.events())

        # A handshake the client completes, and one it refuses once it
        # sees a certificate for another name.

        assert daemon.request("/info", host="shop.test", port=secure, cafile=cert).status == 200

        with pytest.raises(OSError):
            daemon.request("/info", host="shop.test", port=secure, cafile=cert, server_hostname="x")

        # A worker killed from outside exits on its own and is restarted.

        daemon.wait_for_routing("shop")
        pid = json.loads(daemon.request("/info", host="shop.test").body)["pid"]
        os.kill(pid, signal.SIGKILL)
        wait_for(lambda: "worker.exited" in daemon.events())

        def restarted() -> bool:
            response = daemon.request("/info", host="shop.test")
            return response.status == 200 and json.loads(response.body)["pid"] != pid

        wait_for(restarted)

        def exported() -> str:
            return daemon.muructl("metrics").stdout

        labels = 'app="shop",release="r1",group="default"'
        wait_for(lambda: f'muru_worker_exits_total{{{labels},reason="crashed"}} 1\n' in exported())
        text = exported()
        assert re.search(
            rf'muru_worker_recycles_total\{{{re.escape(labels)},reason="max_requests"\}} [1-9]\n',
            text,
        ), text
        assert "# TYPE muru_worker_recycles_total counter\n" in text
        assert "# TYPE muru_worker_exits_total counter\n" in text
        asgi = 'app="asgi",release="r1",group="default"'
        assert f'muru_slots_busy{{{asgi},side="loop"}} 0\n' in text, text
        assert f'muru_slots_total{{{asgi},side="threads"}}' not in text, "an ASGI group has none"
        assert f'muru_slots_total{{{labels},side="loop"}}' not in text, "a WSGI group has none"
        listener = f'listener="127.0.0.1:{secure}"'
        assert f'muru_tls_handshakes_total{{{listener},result="completed"}} 1\n' in text, text
        assert f'muru_tls_handshakes_total{{{listener},result="failed"}} 1\n' in text, text

        # The worker's own histograms arrive with its reports, once
        # the restarted worker has served something; a free-threaded
        # worker never waits for a GIL.

        if support.workers_have_a_gil():
            wait_for(lambda: f"muru_gil_wait_seconds_count{{{labels}," in exported())
            text = exported()
            assert "# TYPE muru_gil_wait_seconds histogram\n" in text
            bucket = (
                rf'muru_gil_wait_seconds_bucket\{{{re.escape(labels)},worker="0",le="0.0001"\}}'
            )
            assert re.search(bucket + r" \d+\n", text), text
            assert re.search(
                rf'muru_gil_wait_seconds_sum\{{{re.escape(labels)},worker="0"\}} [0-9.e-]+\n', text
            ), text

        wait_for(
            lambda: (
                'muru_loop_lag_seconds_count{app="asgi",release="r1",group="default",worker="0"}'
                in exported()
            )
        )

        # Issue 1291: twenty requests at once that each run Python for
        # 20 ms on the one event loop. The edge sends them all to the
        # worker, where they wait for the loop behind one another, and
        # the worker says how many did at most with its next report.

        waiting = f'muru_worker_loop_waiting{{{asgi},worker="0"}} '
        assert waiting in exported()
        assert "# TYPE muru_worker_loop_waiting_max gauge\n" in exported()
        assert f'muru_worker_loop_waiting{{{labels},worker="0"}}' not in exported(), "no loop"
        spun: list[int] = []

        def spin() -> None:
            spun.append(daemon.request("/spin?seconds=0.02", host="shop.test").status)

        most = 0

        def most_waiting() -> bool:
            nonlocal most
            pattern = rf'muru_worker_loop_waiting_max\{{{re.escape(asgi)},worker="0"\}} (\d+)\n'
            found = re.search(pattern, exported())
            most = max(most, int(found.group(1)) if found is not None else 0)
            return most >= 10

        requests = [threading.Thread(target=spin) for _ in range(20)]

        for request in requests:
            request.start()

        wait_for(most_waiting, timeout=15)

        for request in requests:
            request.join()

        assert spun == [200] * 20, spun
    finally:
        daemon.stop()


def edge_cpu(text: str) -> float:
    found = re.search(r"\nmuru_edge_cpu_seconds_total (\S+)\n", text)
    assert found is not None, text
    return float(found.group(1))


def test_the_edge_says_how_late_its_runtime_wakes_and_the_cpu_it_used() -> None:
    """Issue 1292: in a development run the edge is in the muructl
    process, whose heartbeat wakes ten times a second and whose CPU time
    grows over a burst of requests."""

    server = support.start("plain_wsgi:application", workers=1, threads=2)

    try:
        assert server.get("/").status == 200

        # The histogram is there from the heartbeat's first wake.

        wait_for(lambda: "# TYPE muru_edge_loop_lag_seconds histogram\n" in run_metrics(server))
        before = run_metrics(server)
        assert "# TYPE muru_edge_cpu_seconds_total counter\n" in before

        for _ in range(300):
            assert server.get("/").status == 200

        wait_for(lambda: edge_cpu(run_metrics(server)) > edge_cpu(before), timeout=10)
        after = run_metrics(server)

        # The buckets are the workers' event loop lag's, from 100
        # microseconds, without labels: there is one edge.

        woken = re.search(r"\nmuru_edge_loop_lag_seconds_count (\d+)\n", after)
        assert woken is not None and int(woken.group(1)) >= 1, after
        within = re.search(r'\nmuru_edge_loop_lag_seconds_bucket\{le="5"\} (\d+)\n', after)
        assert within is not None and within.group(1) == woken.group(1), after
        assert '\nmuru_edge_loop_lag_seconds_bucket{le="0.0001"} ' in after, after
        assert "\nmuru_edge_loop_lag_seconds_sum " in after, after
    finally:
        server.stop()


def connects(text: str, app: str, outcome: str) -> int:
    """How many connections to the default group's workers went as
    `outcome`."""

    labels = f'app="{app}",release="r1",group="default",outcome="{outcome}"'
    found = re.search(rf"\nmuru_link_connects_total\{{{labels}\}} (\d+)\n", text)
    return int(found.group(1)) if found is not None else 0


def test_a_request_that_opens_a_connection_to_its_worker_has_a_connect_phase(
    tmp_path: Path,
) -> None:
    """Issue 1294: the edge opens one connection to a worker as the
    release starts and more as requests need them. Each is counted and
    timed, and the request that opened one has a connect phase and a
    connect_ms on its line."""

    log = tmp_path / "access.jsonl"
    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--access-log-file", str(log)]
    )
    labels = 'app="plain-wsgi",release="r1",group="default"'

    def lines() -> list[dict[str, object]]:
        return [json.loads(line) for line in log.read_text().splitlines()]

    try:
        # The first request of a fresh release finds the connection the
        # edge opened to the worker as it started.

        assert server.get("/").status == 200
        text = run_metrics(server)
        assert connects(text, "plain-wsgi", "ok") == 1, text
        assert f"muru_link_connect_seconds_count{{{labels}}} 1\n" in text, text
        assert f'muru_link_connect_seconds_bucket{{{labels},le="0.00001"}}' in text, text
        assert 'phase="connect"' not in text, text

        # Two at once: the second finds none idle and opens another.

        threads = [
            threading.Thread(target=lambda: server.get("/sleep?seconds=0.3")) for _ in range(2)
        ]

        for thread in threads:
            thread.start()

        for thread in threads:
            thread.join()

        text = run_metrics(server)
        assert connects(text, "plain-wsgi", "ok") == 2, text
        _buckets, total, count = phase(text, "plain-wsgi", "connect")
        assert count == 1, text
        assert 0 < total < 1, text

        # The connect time is part of the queue time, on the line of the
        # request that opened the connection alone.

        wait_for(lambda: len(lines()) == 3, timeout=10)
        opened = [line for line in lines() if "connect_ms" in line]
        assert len(opened) == 1, lines()
        connect_ms = opened[0]["connect_ms"]
        queue_ms = opened[0]["queue_ms"]
        assert isinstance(connect_ms, float) and isinstance(queue_ms, float)
        assert 0 < connect_ms <= queue_ms, opened

        # Both are kept, so two more at once open none.

        for _ in range(2):
            assert server.get("/").status == 200

        assert connects(run_metrics(server), "plain-wsgi", "ok") == 2
    finally:
        server.stop()


def unanswered(server: support.Server, least: float, most: float) -> None:
    """Stop the run's one worker, hold its idle connection with one
    request, and check that a second, which has to open a connection the
    worker never answers on, is refused between `least` and `most`
    seconds later as having no worker, with the connection counted as a
    timeout."""

    pid = None
    slots = 'muru_slots_busy{app="plain-wsgi",release="r1",group="default",side="threads"}'

    try:
        assert server.get("/").status == 200

        # The worker is stopped once that request has ended on the link
        # and not only for the client (issue 1375): its slot is let go
        # after its connection is back in the pool, so no slot busy means
        # the connection is there for the first request below.

        wait_for(lambda: f"{slots} 0\n" in run_metrics(server), timeout=10)
        pid = server.worker_pids()[0]
        os.kill(pid, signal.SIGSTOP)

        # The first request takes the connection kept idle and waits on
        # the stopped worker; the second has to open one. A request
        # takes the idle connection in the same step as its slot, so the
        # first has it once the edge counts a slot busy.

        answers: list[int] = []
        first = threading.Thread(target=lambda: answers.append(server.get("/").status))
        first.start()
        wait_for(lambda: f"{slots} 1\n" in run_metrics(server), timeout=10)
        started = time.monotonic()
        second = server.get("/", headers={"Accept": "application/json"})
        waited = time.monotonic() - started
        assert second.status == 503, second
        assert json.loads(second.body)["reason"] == "no_workers", second
        assert least < waited < most, waited

        text = run_metrics(server)
        assert connects(text, "plain-wsgi", "timeout") == 1, text
        assert connects(text, "plain-wsgi", "ok") == 1, text
        assert (
            'muru_link_connect_seconds_count{app="plain-wsgi",release="r1",group="default"} 1\n'
            in text
        ), text

        os.kill(pid, signal.SIGCONT)
        pid = None
        first.join(timeout=30)
        assert answers == [200], answers
    finally:
        if pid is not None:
            os.kill(pid, signal.SIGCONT)

        server.stop()


def test_a_worker_that_takes_a_connection_and_does_not_answer_is_a_timeout() -> None:
    """Issue 1294: a stopped worker's socket still takes connections,
    and nothing answers the edge's HELLO on them. A request that has to
    open one waits the 5 seconds a worker has to answer, and the
    connection is counted as a timeout. The queue timeout is 5 seconds
    as well and runs out with it (issue 1328): whichever is first, the
    request had its slot and no worker answered, so it is refused as
    having no worker and not as one that found every worker busy."""

    unanswered(support.start("plain_wsgi:application", workers=1, threads=2), 4, 15)


def test_a_connection_given_up_at_the_queue_timeout_is_a_timeout() -> None:
    """Issue 1328: a request whose queue timeout runs out while it waits
    for a worker to answer on a new connection has waited for no slot.
    The connection is counted as a timeout, and the request is refused
    as having no worker."""

    server = support.start(
        "plain_wsgi:application", workers=1, threads=2, args=["--timeout", "queue=1s"]
    )
    unanswered(server, 0.8, 4)


def histogram(text: str, family: str, labels: str) -> tuple[dict[str, int], float, int]:
    """The buckets, by their `le`, the sum and the count of one series."""

    start = re.escape(f"{family}_bucket{{{labels},le=")
    buckets = {
        le: int(float(count)) for le, count in re.findall(rf'{start}"([^"]+)"\}} (\S+)\n', text)
    }
    total = re.search(rf"{re.escape(f'{family}_sum{{{labels}}}')} (\S+)\n", text)
    count = re.search(rf"{re.escape(f'{family}_count{{{labels}}}')} (\S+)\n", text)

    if total is None or count is None:
        return buckets, 0.0, 0

    return buckets, float(total.group(1)), int(float(count.group(1)))


def phase(text: str, app: str, name: str) -> tuple[dict[str, int], float, int]:
    """One phase of an application's requests in a development run."""

    labels = f'app="{app}",release="r1",group="default",phase="{name}"'
    return histogram(text, "muru_request_phase_seconds", labels)


def run_metrics(server: support.Server) -> str:
    assert server.dashboard_port is not None
    status, _headers, text = fetch(server.dashboard_port, "/metrics")
    assert status == 200
    return text


def test_a_workers_signals_do_not_wait_for_its_memory_to_be_measured() -> None:
    """Issue 1303: with a minute between a worker's memory measurements,
    what it says of its CPU and of the requests waiting for its event
    loop is in the metrics seconds after it starts serving, and goes on
    being told as it changes. Issue 1305: so are the requests it has
    served and has in flight, the threads of its pools and the workers
    ready, which a development run reports as the daemon does."""

    server = support.start(
        "plain_asgi:application", workers=1, args=["--memory", "check_interval=60s"]
    )

    try:
        assert server.get("/").status == 200
        labels = 'app="plain-asgi",release="r1",group="default",worker="0"'
        wanted = [
            f"muru_worker_loop_waiting{{{labels}}} ",
            f"muru_worker_loop_waiting_max{{{labels}}} ",
            f"muru_worker_cpu_seconds_total{{{labels}}} ",
            f"muru_worker_requests_total{{{labels}}} ",
            f"muru_worker_requests_in_flight{{{labels}}} ",
            f'muru_worker_sync_threads_busy{{{labels},pool="loop"}} ',
            f'muru_worker_sync_threads{{{labels},pool="loop"}} ',
            'muru_workers_ready{app="plain-asgi",release="r1",group="default"} 1\n',
        ]
        wait_for(lambda: all(family in run_metrics(server) for family in wanted), timeout=20)

        # The CPU time goes on being told as the worker uses it.

        def cpu() -> float:
            found = re.search(
                rf"muru_worker_cpu_seconds_total\{{{re.escape(labels)}\}} (\S+)\n",
                run_metrics(server),
            )
            assert found is not None
            return float(found.group(1))

        before = cpu()
        assert server.get("/spin?seconds=0.2").status == 200
        wait_for(lambda: cpu() >= before + 0.1, timeout=20)
    finally:
        server.stop()


WORKER_PHASES = ["transit", "pickup", "gil", "prepare", "loop", "handler", "return"]


def test_a_requests_phases_are_timed_from_the_edge_to_the_application() -> None:
    """A handler that sleeps is in the handler phase, the link's crossings
    are not, and the worker's phases add up to the application phase of
    the older family."""

    server = support.start("plain_wsgi:application", workers=1, threads=2)
    requests = 5

    try:
        for _ in range(requests):
            assert server.get("/sleep?seconds=0.03").status == 200

        text = run_metrics(server)
        assert "# TYPE muru_request_phase_seconds histogram\n" in text

        # 30 ms of sleep is over the 25 ms bound. How far over is the
        # machine's doing: a thread that slept is given the CPU again
        # when the machine has it to give.

        buckets, total, count = phase(text, "plain-wsgi", "handler")
        assert count == requests, text
        assert buckets["0.025"] == 0, buckets
        assert buckets["10"] == requests, buckets
        assert total >= requests * 0.03

        # Issue 1348: a crossing takes microseconds, and how long the
        # machine keeps the thread that takes it up from running is not
        # Muru's, so no bound is put on every one of them. The fastest
        # of them shows what a crossing costs: one that waited on a
        # timer, or was timed with the handler's sleep in it, would be
        # tens of milliseconds every time.

        for crossing in ("transit", "return"):
            buckets, _total, count = phase(text, "plain-wsgi", crossing)
            assert count == requests, (crossing, text)
            assert buckets["0.005"] >= 1, (crossing, buckets)

        # The buckets start at a microsecond.

        assert "0.000001" in buckets, buckets

        # The wait for a worker is the same figure in both families.

        _buckets, queued, count = phase(text, "plain-wsgi", "queue")
        labels = 'app="plain-wsgi",release="r1",group="default",phase="queue"'
        _buckets, older, served = histogram(text, "muru_request_duration_seconds", labels)
        assert count == served == requests, text
        assert abs(queued - older) < 1e-9, (queued, older)

        # What the requests waited in all holds their wait for a worker
        # and no more than their whole time.

        labels = 'app="plain-wsgi",release="r1",group="default"'
        _buckets, waited, count = histogram(text, "muru_request_wait_seconds", labels)
        assert count == requests, text
        assert queued <= waited + 1e-9, (queued, waited)

        # A WSGI request waits for no event loop.

        assert phase(text, "plain-wsgi", "loop")[2] == 0
        assert phase(text, "plain-wsgi", "edge")[2] == requests
        assert phase(text, "plain-wsgi", "body")[2] == requests

        # The worker's phases are what the application phase is made of:
        # within a millisecond a request.

        in_worker = sum(phase(text, "plain-wsgi", name)[1] for name in WORKER_PHASES)
        labels = 'app="plain-wsgi",release="r1",group="default",phase="application"'
        _buckets, application, served = histogram(text, "muru_request_duration_seconds", labels)
        assert served == requests
        assert abs(in_worker - application) < requests * 0.001, (in_worker, application)
    finally:
        server.stop()


def test_a_request_behind_a_busy_event_loop_is_in_the_loop_phase() -> None:
    """Two ASGI requests at once on one worker, the first running Python
    without a pause: the second's wait for the event loop is its loop
    phase, which no phase of the older family shows."""

    server = support.start("plain_asgi:application", workers=1)

    try:
        assert server.get("/").status == 200
        spinning = threading.Thread(target=lambda: server.get("/spin?seconds=0.6"))
        spinning.start()
        time.sleep(0.1)
        assert server.get("/").status == 200
        spinning.join()

        text = run_metrics(server)
        buckets, total, count = phase(text, "plain-asgi", "loop")
        assert count == 3, text

        # The second request reached the worker with about 500 ms of the
        # first still to run, less however late a busy machine sent it.

        assert total >= 0.09, total
        assert count - buckets["0.05"] == 1, buckets

        # It did not wait at the edge: its queue time is as small as the
        # others'.

        labels = 'app="plain-asgi",release="r1",group="default",phase="queue"'
        queue, _total, _count = histogram(text, "muru_request_duration_seconds", labels)
        assert queue["0.025"] == 3, queue
    finally:
        server.stop()


def test_a_thread_that_waits_for_the_gil_is_in_the_gil_phase() -> None:
    """A WSGI worker with one thread running Python without a pause:
    a request another thread takes waits for the GIL before it starts."""

    if not support.workers_have_a_gil():
        pytest.skip("the workers have no GIL to wait for")

    server = support.start("plain_wsgi:application", workers=1, threads=2)

    try:
        spinning = threading.Thread(target=lambda: server.get("/spin?seconds=0.5"))
        spinning.start()
        time.sleep(0.1)

        for _ in range(5):
            assert server.get("/").status == 200

        spinning.join()

        text = run_metrics(server)
        _buckets, total, count = phase(text, "plain-wsgi", "gil")
        assert count == 6, text
        assert total > 0.0, text
    finally:
        server.stop()


def waits(text: str, app: str, name: str) -> tuple[dict[str, int], float, int]:
    """One of the histograms of what an application's requests waited for."""

    labels = f'app="{app}",release="r1",group="default"'
    return histogram(text, f"muru_request_{name}_seconds", labels)


def test_a_request_woken_behind_a_busy_event_loop_counts_the_wait() -> None:
    """An ASGI request that waits for the rest of its body while another
    request runs Python on the loop: the body arrives, and the request
    waits for the loop to give it to the application. That wait is in
    its loop held total, and not in its loop phase, which ended when its
    task started."""

    server = support.start("plain_asgi:application", workers=1)

    try:
        assert server.get("/").status == 200

        # Issue 1367: nothing here is timed by a sleep. The spin starts
        # once the application has the first part of the other request's
        # body and waits for the rest, and says so with the start of its
        # response, which is when the rest is sent.

        spin = 1.5

        with (
            socket.create_connection(("127.0.0.1", server.port), timeout=10) as client,
            socket.create_connection(("127.0.0.1", server.port), timeout=10) as spinning,
        ):
            client.sendall(
                b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n"
                b"Connection: close\r\n\r\nfirst"
            )
            asked = time.monotonic()
            spinning.sendall(
                f"GET /spin?seconds={spin}&behind=1 HTTP/1.1\r\nHost: localhost\r\n"
                "Connection: close\r\n\r\n".encode()
            )
            spun = b""

            while b"spinning\n" not in spun:
                piece = spinning.recv(65536)
                assert piece, spun
                spun += piece

            before_rest = time.monotonic()
            client.sendall(b" rest")
            sent = time.monotonic()
            answer = b""

            while piece := client.recv(65536):
                answer += piece

            answered = time.monotonic()

            while piece := spinning.recv(65536):
                spun += piece

        assert answer.startswith(b"HTTP/1.1 200"), answer
        assert answer.endswith(b"first rest"), answer
        assert spun.startswith(b"HTTP/1.1 200") and b"spun\n" in spun, spun

        text = run_metrics(server)
        _buckets, at_start, started = phase(text, "plain-asgi", "loop")
        buckets, held, count = waits(text, "plain-asgi", "loop_held")
        assert count == started == 3, text

        # The request waited behind the loop from when the rest of its
        # body reached the worker until the spin ended. The spin ended
        # no sooner than its time after it was asked for, and the rest
        # reached the worker some time after it was sent, here allowed
        # half a second. So the wait is at least the first less the
        # second, about a second, and less by however long the machine
        # kept the client from sending; and it is no more than the time
        # from sending the rest to having the answer.

        least = asked + spin - sent - 0.5
        assert least > 0.1, (asked, sent, "the client was kept from sending for a second")
        assert held - at_start >= least, (held, at_start, least)
        most = answered - before_rest + 0.05
        assert held - at_start <= most, (held, at_start, most)

        # What the requests waited in all takes the waits at each wake
        # in, not the loop phase alone.

        labels = 'app="plain-asgi",release="r1",group="default"'
        _buckets, waited, count = histogram(text, "muru_request_wait_seconds", labels)
        assert count == 3, text
        assert waited >= held - 1e-9, (waited, held)
        assert count - buckets["0.1"] == 1, buckets

        # The buckets are the phases', from 10 microseconds, and every
        # request says what the collector cost it, which is mostly nothing.

        assert "0.00001" in buckets, buckets
        assert waits(text, "plain-asgi", "gc_pause")[2] == 3

        if not support.workers_have_a_gil():
            assert "muru_request_gil_wait_seconds" not in text
    finally:
        server.stop()


def test_a_request_that_waits_for_the_gil_counts_the_wait() -> None:
    """A WSGI worker with four threads, three of them running Python
    without a pause: a fourth request waits for the GIL to start, and its
    wait is counted for it."""

    if not support.workers_have_a_gil():
        pytest.skip("the workers have no GIL to wait for")

    server = support.start("plain_wsgi:application", workers=1, threads=4)

    try:
        spinning = [
            threading.Thread(target=lambda: server.get("/spin?seconds=0.5")) for _ in range(3)
        ]

        for thread in spinning:
            thread.start()

        time.sleep(0.15)
        assert server.get("/").status == 200

        for thread in spinning:
            thread.join()

        text = run_metrics(server)
        _buckets, total, count = waits(text, "plain-wsgi", "gil_wait")
        assert count == 4, text
        assert total > 0.0, text

        # A WSGI request waits for no event loop.

        assert "muru_request_loop_held_seconds" not in text
    finally:
        server.stop()
