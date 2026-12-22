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

    def ended(self) -> tuple[int, str]:
        """The status and the standard error of one that ends itself."""

        status = self.process.wait(timeout=20)
        self.reader.join(timeout=10)
        assert self.process.stderr is not None
        return status, self.process.stderr.read()

    def stop(self) -> None:
        self.process.terminate()
        self.process.wait(timeout=10)


def test_a_run_streams_each_request_as_it_finishes() -> None:
    runtime = support.short_dir("muru-rt-")
    server = support.start(
        "plain_wsgi:application",
        args=["--access-log", "none"],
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


def test_the_lists_choose_what_a_run_streams_and_the_command_ends_by_itself() -> None:
    runtime = support.short_dir("muru-rt-")
    server = support.start(
        "plain_wsgi:application",
        args=["--access-log", "none"],
        env={"MURU_RUN_DIR": str(runtime)},
    )

    assert server.wait_for_log("admin socket"), server.log()
    socket = server.admin_socket()

    errors = Following(
        socket,
        "--json",
        "--any-of",
        "errors,bots",
        "--none-of",
        "path:/item/*/hidden",
        "--for",
        "4s",
    )
    counted = Following(socket, "--json", "--all-of", "http-errors,path:/item", "--count", "2")
    marked = Following(socket, "--mark", "errors,slow,path:/item/8")

    try:

        def started() -> bool:
            assert server.get("/item/0").status == 404
            return bool(errors.lines and counted.lines and marked.lines)

        wait_for(started)

        for path in ("/", "/item/7/hidden", "/item/7/hidden/more", "/item/7/shown", "/item/8"):
            server.get(path)

        wait_for(lambda: any(" /item/8 " in line for line in marked.lines))
        line = next(line for line in marked.lines if " /item/8 " in line)
        assert line.endswith(" marked=errors,path:/item/8"), line

        # A count ends the command at once, and a period when it is over,
        # each with status 0.

        status, _ = counted.ended()
        assert status == 0
        assert len(counted.lines) == 2
        assert all(str(target).startswith("/item/") for target in counted.targets())

        status, said = errors.ended()
        assert status == 0, said
        assert [target for target in errors.targets() if target != "/item/0"] == [
            "/item/7/shown",
            "/item/8",
        ]

        # The name that nothing defines is warned of once, and with
        # --strict the stream is refused for it.

        assert said.count("names the request filter bots, which plain-wsgi@r1 does not") == 1
        assert said.startswith("muru: warning: --any-of names")

        strict = Following(socket, "--any-of", "bots", "--strict")
        status, said = strict.ended()
        assert status != 0 and "names the request filter bots" in said

        empty = Following(socket, "--any-of", "")
        status, said = empty.ended()
        assert status != 0 and "--any-of has no request filter in it" in said
    finally:
        for following in (errors, counted, marked):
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

    # Another edge would be asked again for a name that nothing defines, so
    # the daemon is what refuses it.

    strict = daemon.muructl(
        "requests", "shop", "--follow", "--none-of", "probes", "--strict", check=False
    )
    assert strict.returncode != 0
    assert "none_of names the request filter probes, which shop@r1 does not" in strict.stderr

    refused = daemon.muructl("requests", "--follow", "--query", "all", check=False)
    assert refused.returncode != 0
    assert 'query = "all" is not keep, mask or drop' in refused.stderr
