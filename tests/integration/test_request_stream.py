"""The requests as they finish, through the admin API (design
specification section 11.12, issue 1407): `muructl requests --follow`
prints each request's record from the stream `WatchRequests` sends, from
a development run and from the daemon, whose edge is another process."""

from __future__ import annotations

import json
import subprocess
import threading
import time
from collections.abc import Callable
from pathlib import Path

from support import server as support
from support.daemon import SHOP, Daemon, daemon

__all__ = ["daemon"]


def wait_for(predicate: Callable[[], bool], timeout: float = 10.0) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.05)


class Following:
    """A `muructl requests --follow` at one admin socket, and the lines
    it has printed so far."""

    def __init__(self, socket: Path, *arguments: str) -> None:
        muructl = support.muructl_path()
        assert muructl is not None
        self.lines: list[str] = []
        self.process = subprocess.Popen(
            [str(muructl), "requests", "--follow", *arguments, "--socket", str(socket)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self) -> None:
        assert self.process.stdout is not None

        for line in self.process.stdout:
            self.lines.append(line.rstrip("\n"))

    def records(self) -> list[dict[str, object]]:
        return [json.loads(line) for line in list(self.lines)]

    def targets(self) -> list[object]:
        return [record["target"] for record in self.records()]

    def stop(self) -> None:
        self.process.terminate()
        self.process.wait(timeout=10)


def test_a_run_streams_each_request_as_it_finishes() -> None:
    runtime = support.short_dir("muru-rt-")
    server = support.start(
        "plain_wsgi:application",
        args=["--access-log", "off"],
        env={"MURU_RUN_DIR": str(runtime)},
    )

    assert server.wait_for_log("admin socket"), server.log()
    socket = server.admin_socket()
    everything = Following(socket, "--json")
    dropped = Following(socket, "plain-wsgi", "--query", "drop")
    another = Following(socket, "no-such-app", "--json")
    sampled = Following(socket, "--one-in", "2", "--json")

    try:
        # A stream starts with the requests that finish after it was
        # asked for. One request is sent until each stream has shown one.

        def started() -> bool:
            assert server.get("/begin").status == 404
            return bool(everything.lines and dropped.lines and sampled.lines)

        wait_for(started)
        before = len(everything.lines)

        for number in range(6):
            assert server.get(f"/item/{number}?token=secret").status == 404

        wait_for(lambda: len(everything.lines) >= before + 6)

        # The record has the fields of the access log's JSON line, each
        # under its name, though this run writes no access log.

        record = everything.records()[-1]
        assert record["target"] == "/item/5?token=secret"
        assert (record["app"], record["release"]) == ("plain-wsgi", "r1")
        assert (record["status"], record["method"]) == (404, "GET")
        assert record["worker"] in (0, 1) and record["thread"] is not None
        assert record["started_unix_ms"] > (time.time() - 60) * 1000
        assert record["total_ms"] >= record["app_ms"] > 0
        assert record["handler_ms"] is not None and record["websocket"] is None
        assert record["request_id"] and record["connection"]

        # One of an application's as text, with less of the query string
        # than the access log's setting keeps; none of another's.

        wait_for(lambda: any(" /item/5 " in line for line in dropped.lines))
        line = next(line for line in dropped.lines if " /item/5 " in line)
        assert " 404 GET /item/5 " in line and line.endswith(" plain-wsgi@r1 worker=" + line[-1])
        assert not any("token" in line for line in dropped.lines)
        assert another.lines == []

        # One in two: every other request of those the stream saw.

        every = [target for target in everything.targets() if target != "/begin"]
        wait_for(lambda: len(sampled.lines) >= 2)
        time.sleep(0.5)
        chosen = [target for target in sampled.targets() if target != "/begin"]
        assert len(chosen) == 3, chosen
        assert chosen in (every[0::2], every[1::2]), (chosen, every)
    finally:
        for following in (everything, dropped, another, sampled):
            following.stop()

        server.stop()


def test_the_daemon_streams_the_requests_its_edge_finishes(daemon: Daemon) -> None:
    assert daemon.deploy("shop", SHOP) == "muru: release shop@r1 is ready and serving"
    socket = daemon.run_dir / "admin.sock"
    following = Following(socket, "shop", "--json")

    try:

        def started() -> bool:
            assert daemon.request("/begin").status == 200
            return bool(following.lines)

        wait_for(started)
        assert daemon.request("/cart").status == 200
        wait_for(lambda: "/cart" in following.targets())
        record = next(record for record in following.records() if record["target"] == "/cart")
        assert (record["app"], record["release"], record["status"]) == ("shop", "r1", 200)
        assert record["worker"] is not None and record["handler_ms"] is not None
    finally:
        following.stop()

    refused = daemon.muructl("requests", "--follow", "--query", "all", check=False)
    assert refused.returncode != 0
    assert 'query = "all" is not keep, mask or drop' in refused.stderr
