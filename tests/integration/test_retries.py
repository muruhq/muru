"""Requests sent again (design specification section 4.8).

A worker that cannot be connected to, or that closes its connection before
the request head is written to it, has read nothing of the request, so the
edge sends it to another worker. A worker that has read the head is never
asked again.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import time
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path

from support import server as support
from support.daemon import SHOP, Daemon
from support.daemon import daemon as daemon_fixture

daemon = daemon_fixture


def pids_serving(get: Callable[[str], support.Response], count: int = 20) -> set[int]:
    """The worker pids that answer `count` requests, which also leaves an
    idle pooled connection to each worker."""

    return {int(json.loads(get("/info").body)["pid"]) for _ in range(count)}


@contextmanager
def host_held(pid: int) -> Iterator[None]:
    """Hold a host stopped, so it does not see a worker exit until the block ends."""

    os.kill(pid, signal.SIGSTOP)

    try:
        yield
    finally:
        os.kill(pid, signal.SIGCONT)


def host_of(pid: int) -> int:
    """The pid of a worker's host, its parent."""

    return int(
        subprocess.run(
            ["ps", "-o", "ppid=", "-p", str(pid)], capture_output=True, text=True, check=True
        ).stdout
    )


def test_a_request_a_worker_never_read_goes_to_another(tmp_path: Path) -> None:
    log = tmp_path / "access.log"
    server = support.start(
        "plain_wsgi:application",
        workers=2,
        threads=2,
        args=["--access-log-file", str(log)],
    )

    try:
        pids = pids_serving(server.get)
        assert len(pids) == 2, pids
        victim = min(pids)

        # Once the kernel has closed what the killed worker held (a moment
        # after the kill), its pooled connections fail to write and its
        # socket refuses connections. The host, which takes the worker out
        # of routing as soon as it sees the crash, is held stopped
        # meanwhile, so the edge still sends requests its way. Every
        # request still gets its answer from the other worker.

        server.mark_log()

        with host_held(server.host_pid()):
            os.kill(victim, signal.SIGKILL)
            time.sleep(0.1)

            for _ in range(60):
                response = server.get("/info")
                assert response.status == 200, response.body
                assert int(json.loads(response.body)["pid"]) != victim
                time.sleep(0.01)

        assert server.wait_for_log("is ready", timeout=10)
        served = pids_serving(server.get)
        assert len(served) == 2 and victim not in served, served
    finally:
        server.stop()

    records = [json.loads(line) for line in log.read_text().splitlines()]
    assert all(record["status"] == 200 for record in records), [
        record for record in records if record["status"] != 200
    ]
    assert any(record["retried"] for record in records), "no request was sent again"


def test_requests_sent_while_a_crashed_worker_starts_again_reach_the_other(
    tmp_path: Path,
) -> None:
    """Issue 1128: a worker started again after a crash is out of routing
    until it reports, so the edge sends nothing its way meanwhile."""

    log = tmp_path / "access.log"
    slow = tmp_path / "slow-start"
    server = support.start(
        "plain_wsgi:application",
        workers=2,
        threads=2,
        args=["--hooks", "hooks_slow_start", "--access-log-file", str(log)],
        env={"MURU_TEST_SLOW_START": str(slow)},
    )

    try:
        pids = pids_serving(server.get)
        assert len(pids) == 2, pids
        victim = min(pids)

        # The worker started in the killed one's place takes three
        # seconds in post_fork. As in the test above, the kernel closes
        # what the killed worker held a moment after the kill; requests in
        # the moment the host takes to see the crash may be sent again,
        # and once it has, none goes the crashed worker's way.

        slow.touch()
        server.mark_log()
        os.kill(victim, signal.SIGKILL)
        time.sleep(0.1)
        settled = time.monotonic() + 0.5
        deadline = time.monotonic() + 15
        answered = 0

        while "is ready" not in server.log_since_mark() and time.monotonic() < deadline:
            phase = "settling" if time.monotonic() < settled else "restarting"
            response = server.get(f"/info?phase={phase}")
            assert response.status == 200, response.body
            assert int(json.loads(response.body)["pid"]) != victim
            answered += phase == "restarting"
            time.sleep(0.02)

        assert "is ready" in server.log_since_mark(), server.log_since_mark()
        assert answered > 20, answered
    finally:
        server.stop()

    records = [json.loads(line) for line in log.read_text().splitlines()]
    restarting = [record for record in records if "phase=restarting" in record["target"]]
    assert len(restarting) == answered
    assert not [record for record in restarting if record["retried"]], restarting


def test_retries_are_counted(daemon: Daemon) -> None:
    assert daemon.deploy("shop", SHOP, "--processes", "2") == (
        "muru: release shop@r1 is ready and serving"
    )
    pids = pids_serving(daemon.get)
    assert len(pids) == 2, pids
    victim = min(pids)

    with host_held(host_of(victim)):
        os.kill(victim, signal.SIGKILL)
        time.sleep(0.1)

        for _ in range(60):
            response = daemon.get("/info")
            assert response.status == 200, response.body
            time.sleep(0.01)

    metrics = daemon.muructl("metrics").stdout
    assert 'muru_request_retries_total{app="shop",release="r1",group="default"} ' in metrics, (
        metrics
    )
