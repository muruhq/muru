"""The autoscaler (design specification sections 7.2 to 7.4).

A worker group with a scaling policy grows when the edge reports its slots
busy and requests waiting, and shrinks slowly once they are idle, within
its bounds; a pin overrides the autoscaler and outlives a daemon restart;
advisory mode reports without acting; and the policy is validated when a
release is declared.
"""

from __future__ import annotations

import os
import re
import socket
import sys
import threading
import time
from pathlib import Path

from support.daemon import SHOP, Daemon, start_daemon
from support.daemon import daemon as daemon_fixture

daemon = daemon_fixture


def scaled_release(tmp_path: Path, scaling: str, processes: int = 1) -> Path:
    """A declared release of the shop with one thread per worker and this policy."""

    config = tmp_path / "shop.toml"
    config.write_text(
        f"""[app.shop.release.r1]
source = '{SHOP}'
python = '{sys.executable}'
processes = {processes}
threads = 1

[app.shop.release.r1.scaling]
{scaling}
"""
    )
    return config


def status_row(daemon: Daemon, group: str = "default") -> list[str]:
    lines = daemon.muructl("scale", "status", "shop").stdout.splitlines()
    rows = [line.split() for line in lines[2:] if line.startswith(group)]
    assert rows, lines
    return rows[0]


def event_lines(daemon: Daemon) -> list[str]:
    """The event log as muructl prints it, one line per event with its message."""

    return daemon.muructl("events").stdout.splitlines()


def ready_workers(daemon: Daemon) -> int:
    row = status_row(daemon)
    return int(row[1].rstrip("+"))


def wait_for_workers(daemon: Daemon, predicate, timeout: float = 30) -> int:
    deadline = time.monotonic() + timeout
    count = ready_workers(daemon)

    while not predicate(count) and time.monotonic() < deadline:
        time.sleep(0.5)
        count = ready_workers(daemon)

    return count


class Load:
    """Threads that keep slow requests in flight until stopped."""

    def __init__(self, daemon: Daemon, concurrency: int, held_ms: int = 400) -> None:
        self.daemon = daemon
        self.held_ms = held_ms
        self.stopping = threading.Event()
        self.threads = [threading.Thread(target=self.run, daemon=True) for _ in range(concurrency)]

    def __enter__(self) -> Load:
        for thread in self.threads:
            thread.start()

        return self

    def __exit__(self, *_: object) -> None:
        self.stopping.set()

        for thread in self.threads:
            thread.join(timeout=10)

    def run(self) -> None:
        while not self.stopping.is_set():
            try:
                self.daemon.get(f"/slow?ms={self.held_ms}")
            except OSError:
                time.sleep(0.1)


def test_spare_mode_scales_out_under_load_and_back_in_when_idle(
    daemon: Daemon, tmp_path: Path
) -> None:
    config = scaled_release(
        tmp_path,
        """mode = 'spare'
min_workers = 1
max_workers = 4
min_spare = 1
max_spare = 3
scale_out_window = '1s'
scale_in_window = '3s'
hold_after_growth = '2s'
reap_interval = '1s'
idle_reap_after = '3s'
min_lifetime = '1s'
""",
    )
    assert daemon.muructl("apply", "-f", str(config)).returncode == 0
    assert ready_workers(daemon) == 1
    row = status_row(daemon)
    assert row[-1:] == ["idle"] and "spare" in " ".join(row), row

    # The signals need two reports of the same worker, a few seconds
    # apart. Until then busy slots alone say nothing of I/O against CPU,
    # so the load waits for them (issue #466).

    deadline = time.monotonic() + 20
    shown = daemon.muructl("scale", "status", "shop").stdout

    while not re.search(r"workers: cpu \d+%", shown) and time.monotonic() < deadline:
        time.sleep(0.5)
        shown = daemon.muructl("scale", "status", "shop").stdout

    assert re.search(r"workers: cpu \d+%", shown), shown

    # Three requests in flight against one single-threaded worker: the
    # group is short and grows, never past its ceiling.

    with Load(daemon, concurrency=3):
        grown = wait_for_workers(daemon, lambda count: count >= 3)
        assert grown >= 3, daemon.muructl("scale", "status", "shop").stdout + daemon.log()[-3000:]
        time.sleep(3)
        assert ready_workers(daemon) <= 4

    # Idle again: one worker drained per interval, down to the floor.

    shrunk = wait_for_workers(daemon, lambda count: count == 1, timeout=60)
    assert shrunk == 1, daemon.muructl("scale", "status", "shop").stdout
    events = [line for line in event_lines(daemon) if "scaling.decision" in line]
    assert any("scale out from 1" in line for line in events), events
    assert any("scale in from" in line for line in events), events
    assert all("advisory" not in line for line in events), events

    # Section 7.3: a decision says what holds the group back, here
    # threads busy sleeping rather than computing, and the status shows
    # the workers' own signals.

    scaled_out = [line for line in events if "scale out from 1" in line]
    assert "diagnosis: I/O bound with exhausted slots" in scaled_out[0], scaled_out
    shown = daemon.muructl("scale", "status", "shop").stdout
    assert "diagnosis: " in shown, shown

    # The metrics carry the autoscaler's gauges and counters.

    metrics = daemon.muructl("metrics").stdout
    assert 'muru_workers_desired{app="shop",release="r1",group="default"} 1' in metrics, metrics
    assert (
        'muru_scaling_decisions_total{app="shop",release="r1",group="default",direction="in"}'
        in metrics
    )
    assert "muru_churn_reaps_total" in metrics
    assert "muru_worker_cpu_seconds_total" in metrics


LOOPS = """
import asyncio
import time


async def application(scope, receive, send):
    if scope["type"] != "http":
        return

    kind = b"text/event-stream" if scope["path"] == "/events" else b"text/plain"
    headers = [(b"content-type", kind)]
    await send({"type": "http.response.start", "status": 200, "headers": headers})

    if scope["path"] == "/events":
        await send({"type": "http.response.body", "body": b": open\\n\\n", "more_body": True})

        while (await receive())["type"] != "http.disconnect":
            pass

        return

    if scope["path"] == "/spin":
        until = time.monotonic() + 0.2

        while time.monotonic() < until:
            pass
    else:
        await asyncio.sleep(0.3)

    await send({"type": "http.response.body", "body": b"done\\n"})
"""


def test_an_event_loop_group_grows_for_requests_that_compute_and_not_for_idle_streams(
    daemon: Daemon, tmp_path: Path
) -> None:
    # Issue 1364: an event loop offers 1000 slots, so neither the few
    # that requests computing take nor the many that idle event streams
    # take say how much of the loop is in use. The scaling policy is the
    # one in MURU_TEST_LOOP_SCALING when that is set, for a run by hand.

    scaling = os.environ.get(
        "MURU_TEST_LOOP_SCALING", "mode = 'spare'\nmin_spare = 1\nmax_spare = 3"
    )
    source = tmp_path / "loops"
    source.mkdir()
    (source / "app.py").write_text(LOOPS)
    (source / "pyproject.toml").write_text(
        "[project]\nname = 'loops'\nversion = '1.0.0'\n\n"
        "[tool.muru]\nentrypoint = 'app:application'\ninterface = 'asgi'\n"
    )
    config = tmp_path / "loops.toml"
    config.write_text(
        f"""[app.shop.release.r1]
source = '{source}'
python = '{sys.executable}'
processes = 1

[app.shop.release.r1.scaling]
{scaling}
min_workers = 1
max_workers = 3
scale_out_window = '1s'
"""
    )
    assert daemon.muructl("apply", "-f", str(config)).returncode == 0
    assert ready_workers(daemon) == 1

    def shown() -> str:
        return daemon.muructl("scale", "status", "shop").stdout

    deadline = time.monotonic() + 20

    while not re.search(r"workers: cpu \d+%", shown()) and time.monotonic() < deadline:
        time.sleep(0.5)

    assert re.search(r"workers: cpu \d+%", shown()), shown()

    # Forty idle event streams, and a request in flight at every moment
    # that awaits: the worker's loop does next to nothing, so the group
    # keeps its one worker.

    streams = []
    stopping = threading.Event()

    def one_at_a_time(path: str) -> None:
        while not stopping.is_set():
            try:
                daemon.get(path)
            except OSError:
                time.sleep(0.1)

    try:
        for _ in range(40):
            stream = socket.create_connection(("127.0.0.1", daemon.port), timeout=30)
            stream.sendall(b"GET /events HTTP/1.1\r\nHost: shop\r\n\r\n")
            assert b"text/event-stream" in stream.recv(4096)
            streams.append(stream)

        awaiting = threading.Thread(target=one_at_a_time, args=("/sleep",), daemon=True)
        awaiting.start()
        time.sleep(8)
        metrics = daemon.muructl("metrics").stdout
        held = 'muru_slots_held_open{app="shop",release="r1",group="default",side="loop"} 40'
        assert held in metrics, metrics
        assert ready_workers(daemon) == 1, shown()
        assert not [line for line in event_lines(daemon) if "scale out" in line]

        # Four clients whose requests each compute for 200 ms take four
        # slots of the thousand and all of the loop: the group grows.

        computing = [
            threading.Thread(target=one_at_a_time, args=("/spin",), daemon=True) for _ in range(4)
        ]

        for thread in computing:
            thread.start()

        grown = wait_for_workers(daemon, lambda count: count >= 2)
        assert grown >= 2, shown() + daemon.log()[-3000:]

        # Issue 1381: an autoscaler outside Muru reads the same from the
        # group's utilization, which counts the core as well as the slots:
        # the 45 of them held are under a twentieth. Both are averaged over
        # 30 seconds, and the group may grow on the first reading of the
        # computing, so the average is given that long to catch up (issue
        # 1387).

        def utilization() -> str:
            metrics = daemon.muructl("metrics").stdout
            gauge = re.search(r"^muru_capacity_utilization\{.*\} (\S+)$", metrics, re.MULTILINE)
            assert gauge is not None, metrics
            return gauge[0]

        deadline = time.monotonic() + 40
        gauge = utilization()

        while float(gauge.split()[-1]) <= 0.1 and time.monotonic() < deadline:
            time.sleep(1)
            gauge = utilization()

        assert float(gauge.split()[-1]) > 0.1, gauge
    finally:
        stopping.set()

        for stream in streams:
            stream.close()


def test_a_group_grows_before_idle_streams_take_every_slot(daemon: Daemon, tmp_path: Path) -> None:
    # Issue 1384: open connections are not load, but a loop has only so
    # many slots for them. The worker takes 20 requests, and 10 streams
    # leave the group as it is.

    source = tmp_path / "loops"
    source.mkdir()
    (source / "app.py").write_text(LOOPS)
    (source / "pyproject.toml").write_text(
        "[project]\nname = 'loops'\nversion = '1.0.0'\n\n"
        "[tool.muru]\nentrypoint = 'app:application'\ninterface = 'asgi'\nconcurrency = 20\n"
    )
    config = tmp_path / "loops.toml"
    config.write_text(
        f"""[app.shop.release.r1]
source = '{source}'
python = '{sys.executable}'
processes = 1

[app.shop.release.r1.scaling]
mode = 'spare'
min_spare = 1
max_spare = 3
min_workers = 1
max_workers = 3
scale_out_window = '1s'
"""
    )
    assert daemon.muructl("apply", "-f", str(config)).returncode == 0
    assert ready_workers(daemon) == 1
    streams = []

    def hold(count: int) -> None:
        while len(streams) < count:
            stream = socket.create_connection(("127.0.0.1", daemon.port), timeout=30)
            stream.sendall(b"GET /events HTTP/1.1\r\nHost: shop\r\n\r\n")
            assert b"text/event-stream" in stream.recv(4096)
            streams.append(stream)

    try:
        hold(10)
        time.sleep(5)
        assert ready_workers(daemon) == 1, "\n".join(event_lines(daemon))
        hold(19)
        assert wait_for_workers(daemon, lambda count: count >= 2) == 2
        grown = [line for line in event_lines(daemon) if "scale out" in line]
        assert "95% of the event loops' slots taken" in grown[0], grown
    finally:
        for stream in streams:
            stream.close()


def test_a_pin_overrides_the_autoscaler_and_survives_a_restart(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path)

    try:
        config = scaled_release(
            tmp_path,
            """mode = 'spare'
max_workers = 4
scale_in_window = '2s'
idle_reap_after = '2s'
hold_after_growth = '1s'
reap_interval = '1s'
min_lifetime = '1s'
""",
        )
        assert daemon.muructl("apply", "-f", str(config)).returncode == 0
        assert daemon.muructl("scale", "shop", "--processes", "3").stdout.strip() == (
            "muru: shop@r1 default pinned to 3 workers"
        )
        assert wait_for_workers(daemon, lambda count: count == 3) == 3
        assert status_row(daemon)[1:3] == ["3", "pinned"]

        # Idle for longer than every scale-in window, and still pinned.

        time.sleep(5)
        assert ready_workers(daemon) == 3

        over = daemon.muructl("scale", "shop", "--processes", "9", check=False)
        assert over.returncode != 0 and "max_workers" in over.stderr, over.stderr

        # A new daemon over the same runtime directory keeps the pin.

        daemon.stop(shutdown=False)
        daemon = start_daemon(tmp_path, run_dir=daemon.run_dir, port=daemon.port)
        assert status_row(daemon)[1:3] == ["3", "pinned"]
        assert ready_workers(daemon) == 3

        assert daemon.muructl("scale", "shop", "--unpin").stdout.strip() == (
            "muru: shop@r1 default unpinned; the autoscaler decides again"
        )
        assert wait_for_workers(daemon, lambda count: count == 1, timeout=60) == 1
        again = daemon.muructl("scale", "shop", "--unpin", check=False)
        assert again.returncode != 0 and "not pinned" in again.stderr, again.stderr
    finally:
        daemon.stop()


def test_advisory_mode_reports_without_acting(daemon: Daemon, tmp_path: Path) -> None:
    config = scaled_release(
        tmp_path,
        """mode = 'spare'
max_workers = 4
scale_out_window = '1s'
advisory = true
""",
    )
    assert daemon.muructl("apply", "-f", str(config)).returncode == 0

    with Load(daemon, concurrency=3):
        deadline = time.monotonic() + 20

        while time.monotonic() < deadline:
            advice = [line for line in event_lines(daemon) if "advisory: would scale out" in line]

            if advice:
                break

            time.sleep(0.5)

    assert advice, event_lines(daemon)
    assert ready_workers(daemon) == 1
    assert "advisory" in daemon.muructl("scale", "status", "shop").stdout


def test_a_policy_is_validated_when_declared(daemon: Daemon, tmp_path: Path) -> None:
    def refused(scaling: str, processes: int = 1) -> str:
        config = scaled_release(tmp_path, scaling, processes)
        completed = daemon.muructl("apply", "-f", str(config), check=False)
        assert completed.returncode != 0, completed.stdout
        return completed.stdout + completed.stderr

    assert "needs max_workers" in refused("mode = 'spare'")
    assert "host_idle_timeout needs min_workers = 0" in refused(
        "mode = 'spare'\nmax_workers = 4\nhost_idle_timeout = '1h'"
    )
    assert "max_spare must be at least min_spare + 2" in refused(
        "mode = 'spare'\nmax_workers = 8\nmin_spare = 2\nmax_spare = 3"
    )
    assert "takes no other key but advisory" in refused("max_workers = 4")
    assert "slot_utilization" in refused("mode = 'target'\nmax_workers = 4\nslot_utilization = 1.5")
    assert "over max_workers" in refused("mode = 'target'\nmax_workers = 2", processes=3)

    # The resolved policy round-trips through export.

    config = scaled_release(
        tmp_path,
        "mode = 'target'\nmax_workers = 6\nslot_utilization = 0.8\nwait_p95 = '50ms'",
    )
    assert daemon.muructl("apply", "-f", str(config)).returncode == 0
    exported = daemon.muructl("deployment", "export").stdout
    assert "[app.shop.release.r1.scaling]" in exported, exported
    assert 'mode = "target"' in exported and "slot_utilization = 0.8" in exported, exported
    assert 'wait_p95 = "50ms"' in exported, exported
    plan = daemon.muructl("apply", "-f", str(config), "--dry-run").stdout
    assert "no changes" in plan, plan
