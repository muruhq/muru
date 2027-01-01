"""The requests as they finish, through the admin API (design
specification section 11.12, issue 1407): `muructl requests --follow`
prints each request's record from the stream `WatchRequests` sends, from
a development run and from the daemon, whose edge is another process."""

from __future__ import annotations

import contextlib
import http.client
import json
import os
import signal
import subprocess
import threading
import time
from collections.abc import Callable
from functools import partial
from pathlib import Path
from typing import Any

import pytest
from support import grpc_client
from support import server as support
from support.daemon import SHOP, Daemon, daemon, start_daemon
from test_history import exported

__all__ = ["daemon"]

SLEEPER = """
import time
from urllib.parse import parse_qs


def application(environ, start_response):
    time.sleep(float(parse_qs(environ["QUERY_STRING"]).get("seconds", ["0"])[0]))
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [b"slept"]
"""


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
        served = f" plain-wsgi@r1 worker={record['worker']} pid={record['worker_pid']}"
        assert " 404 GET /item/5 " in line and line.endswith(served), line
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
        "http-errors:404,bots",
        "--none-of",
        "path:/item/*/hidden",
        "--for",
        "4s",
    )
    counted = Following(socket, "--json", "--all-of", "http-errors,path:/item", "--count", "2")
    marked = Following(socket, "--mark", "http-errors,errors,path:/item/8")

    try:

        def started() -> bool:
            assert server.get("/item/0").status == 404
            return bool(errors.lines and counted.lines and marked.lines)

        wait_for(started)

        for path in ("/", "/item/7/hidden", "/item/7/hidden/more", "/item/7/shown", "/item/8"):
            server.get(path)

        wait_for(lambda: any(" /item/8 " in line for line in marked.lines))
        line = next(line for line in marked.lines if " /item/8 " in line)
        assert line.endswith(" marked=http-errors,path:/item/8"), line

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


def test_what_is_kept_is_streamed_beside_a_sample_of_the_rest() -> None:
    runtime = support.short_dir("muru-rt-")
    server = support.start(
        "plain_wsgi:application",
        args=["--access-log", "none"],
        env={"MURU_RUN_DIR": str(runtime)},
    )
    assert server.wait_for_log("admin socket"), server.log()
    socket = server.admin_socket()
    sampling = ("--max-per-second", "4", "--keep", "path:/item/*/hidden")
    sampled = Following(socket, "--json", *sampling)
    lines = Following(socket, *sampling)
    limited = Following(socket, "--json", *sampling, "--keep-per-second", "4")

    try:

        def started() -> bool:
            server.get("/begin")
            return bool(sampled.lines and lines.lines and limited.lines)

        wait_for(started)

        for number in range(200):
            server.get(f"/item/{number}{'/hidden' if number % 10 == 0 else ''}")

        def kept(following: Following) -> list[object]:
            return [record["target"] for record in following.records() if record["kept"]]

        wait_for(lambda: "/item/190/hidden" in kept(sampled))
        assert kept(sampled) == [f"/item/{number}/hidden" for number in range(0, 200, 10)]
        assert len(sampled.lines) < 150, sampled.lines

        # Each stream sends its batches at moments of its own. How many of
        # the twenty this one has is for its limit to say, so the first is
        # all that can be waited for.

        wait_for(lambda: bool(kept(limited)))
        assert len(kept(limited)) <= 20

        wait_for(lambda: any(" /item/190/hidden " in line for line in lines.lines))
        shown = [line for line in lines.lines if " /item/" in line]
        assert all(line.endswith(" kept") == ("/hidden " in line) for line in shown), shown

        # Both options need the ones they are about.

        alone = Following(socket, "--keep-per-second", "4")
        status, said = alone.ended()
        assert status != 0 and "--keep" in said, said

        lines.process.terminate()
        _, said = lines.ended()
        assert " that match --keep" in said, said
        assert "does not know --keep" not in said, said
    finally:
        for following in (sampled, lines, limited):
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

    # What is kept from sampling, and its count, come through the daemon.

    kept = Following(socket, "shop", "--one-in", "1000", "--keep", "path:/cart")

    try:

        def told() -> bool:
            assert daemon.request("/cart").status == 200
            return sum(line.endswith(" kept") for line in kept.lines) > 2

        wait_for(told)
    finally:
        kept.process.terminate()
        _, said = kept.ended()
        assert "does not know --keep" not in said, said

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


class InFlight:
    """The requests in flight as a reader of `WatchRequests` keeps them,
    from what each batch says changed."""

    def __init__(self, descriptor_set: Path, socket: Path, **fields: object) -> None:
        from google.protobuf import descriptor_pb2, descriptor_pool, message_factory

        files = descriptor_pb2.FileDescriptorSet.FromString(descriptor_set.read_bytes())
        pool = descriptor_pool.DescriptorPool()

        for file in files.file:
            pool.Add(file)

        def message(name: str) -> Any:
            return message_factory.GetMessageClass(
                pool.FindMessageTypeByName(f"muru.admin.v1.{name}")
            )

        request = message("WatchRequestsRequest")
        self.channel = grpc_client.start().insecure_channel(
            f"unix:{socket}", options=[("grpc.default_authority", "localhost")]
        )
        self.batches = self.channel.unary_stream(
            "/muru.admin.v1.Admin/WatchRequests",
            request_serializer=request.SerializeToString,
            response_deserializer=message("RequestBatch").FromString,
        )(request(**fields))
        self.table: dict[str, Any] = {}
        self.finished: list[str] = []
        self.resets = 0
        self.min_age_ms = 0
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self) -> None:
        import grpc

        try:
            for batch in self.batches:
                self.take(batch)
        except grpc.RpcError:
            return

    def take(self, batch: Any) -> None:
        self.min_age_ms = batch.in_flight_min_age_ms
        table = {} if batch.in_flight_reset else dict(self.table)

        for left in batch.in_flight_left:
            del table[left.request_id]

            if left.finished:
                self.finished.append(left.request_id)

        for request in batch.in_flight:
            table[request.request_id] = request

        self.table = table
        self.resets += batch.in_flight_reset

    def targets(self) -> list[str]:
        return sorted(request.target for request in list(self.table.values()))

    def close(self) -> None:
        self.batches.cancel()
        self.channel.close()
        self.reader.join(timeout=10)


def test_a_reader_keeps_the_requests_in_flight_from_what_changes(tmp_path: Path) -> None:
    pytest.importorskip("grpc")
    daemon = start_daemon(tmp_path, config_extra="\n[logs]\naccess_log_query = 'mask'\n")
    socket = daemon.run_dir / "admin.sock"
    readers: list[InFlight] = []
    threads: list[threading.Thread] = []

    def hold(target: str) -> None:
        def held() -> None:
            # The request ends with the edge that is killed.

            with contextlib.suppress(OSError, http.client.HTTPException):
                daemon.request(target)

        thread = threading.Thread(target=held)
        thread.start()
        threads.append(thread)

    def brief(of: Callable[[str], object]) -> tuple[object, ...]:
        return tuple(of(name) for name in ("target", "phase", "worker", "route_path", "mount"))

    def listed() -> dict[str, tuple[object, ...]]:
        """What `muructl requests` has, past the age the reader is told
        of a request at."""

        answer = json.loads(daemon.muructl("requests", "--list", "--json").stdout)
        return {
            request["request_id"]: brief(request.__getitem__)
            for request in answer["requests"]
            if request["age_ms"] >= 300
        }

    def kept() -> dict[str, tuple[object, ...]]:
        return {
            request_id: brief(partial(getattr, request))
            for request_id, request in every.table.items()
        }

    try:
        shop = tmp_path / "shop"
        shop.mkdir()
        (shop / "sleeper.py").write_text(SLEEPER)
        (shop / "pyproject.toml").write_text(
            "[project]\nname = 'shop'\nversion = '1.0.0'\n\n[tool.muru]\n"
            "entrypoint = 'sleeper:application'\nprocesses = 1\nthreads = 2\n"
        )
        daemon.deploy("shop", shop)
        fields = {"in_flight_limit": 2, "in_flight_min_age_ms": 1}
        descriptor_set = exported(tmp_path)
        every = InFlight(descriptor_set, socket, **fields)
        readers.append(every)
        some = InFlight(
            descriptor_set, socket, none_of=["errors", "path:/quiet"], mark=["slow"], **fields
        )
        readers.append(some)

        # Five requests for two threads, told of two in a batch: each is
        # there in the end, running or queued as it is listed.

        for target in ("/a?token=abc", "/b", "/c", "/d", "/quiet"):
            hold(f"{target}{'&' if '?' in target else '?'}seconds=2")

        wait_for(lambda: len(every.table) == 5 and kept() == listed())
        assert every.min_age_ms == 250
        assert "/a?token=***&seconds=2" in every.targets()
        states = [request.state for request in every.table.values()]
        assert sorted(states) == ["queued"] * 3 + ["running"] * 2
        request = next(iter(every.table.values()))
        assert (request.app, request.client_class) == ("shop", "default") and request.host
        assert (request.route_path, request.mount) == ("", "default")

        wait_for(lambda: len(some.table) == 4)
        assert "/quiet?seconds=2" not in some.targets()
        wait_for(lambda: any(list(row.marked) == ["slow"] for row in some.table.values()))

        # The queued ones run once the first are answered, and those leave
        # as finished.

        wait_for(lambda: len(every.finished) >= 2 and kept() == listed())

        # Another edge knows nothing of what this one told: the reader
        # begins again, with what is in flight there.

        assert every.resets == 1
        status = daemon.muructl("status").stdout
        edge = next(line.split()[2] for line in status.splitlines() if line.startswith("edge"))
        os.kill(int(edge), signal.SIGKILL)
        wait_for(lambda: every.resets == 2, timeout=20)
        hold("/after?seconds=2")
        wait_for(lambda: "/after?seconds=2" in every.targets())
        wait_for(lambda: kept() == listed())
        wait_for(lambda: every.table == {}, timeout=20)
    finally:
        for reader in readers:
            reader.close()

        for thread in threads:
            thread.join(timeout=20)

        daemon.stop()


def test_a_worker_and_its_replacement_are_told_apart_by_their_pids(tmp_path: Path) -> None:
    # Issue 1452: the replacement has the index of the worker it takes the
    # place of, which finishes its requests beside it.

    pytest.importorskip("grpc")
    daemon = start_daemon(tmp_path)
    socket = daemon.run_dir / "admin.sock"
    reader: InFlight | None = None
    finished: Following | None = None
    printed: Following | None = None
    threads: list[threading.Thread] = []

    def beside(call: Callable[[], object]) -> None:
        thread = threading.Thread(target=call)
        thread.start()
        threads.append(thread)

    def taken(target: str) -> Any:
        """The request as the reader has it, once a worker has it."""

        def rows() -> list[Any]:
            assert reader is not None
            return [row for row in list(reader.table.values()) if row.target == target]

        wait_for(lambda: any(row.state == "running" for row in rows()))
        return rows()[0]

    def shown() -> dict[int, tuple[int, str]]:
        """Each worker's index and state, by its pid."""

        release = json.loads(daemon.muructl("release", "show", "shop@r1", "--json").stdout)
        return {row["pid"]: (row["index"], row["state"]) for row in release["workers"]}

    try:
        shop = tmp_path / "shop"
        shop.mkdir()
        (shop / "sleeper.py").write_text(SLEEPER)
        (shop / "pyproject.toml").write_text(
            "[project]\nname = 'shop'\nversion = '1.0.0'\n\n[tool.muru]\n"
            "entrypoint = 'sleeper:application'\nprocesses = 1\nthreads = 2\n"
        )
        daemon.deploy("shop", shop)
        ((old, _),) = shown().items()
        reader = InFlight(exported(tmp_path), socket, in_flight_limit=9, in_flight_min_age_ms=1)
        finished = Following(socket, "--json")
        printed = Following(socket)

        def started() -> bool:
            assert finished is not None and printed is not None
            assert daemon.request("/begin").status == 200
            return bool(finished.lines and printed.lines)

        wait_for(started)
        beside(lambda: daemon.request("/old?seconds=5"))
        first = taken("/old?seconds=5")

        # The command waits for the worker it replaces to stop.

        beside(lambda: daemon.muructl("restart", "shop", "--worker", "0"))
        wait_for(lambda: any(state == "ready" for pid, (_, state) in shown().items() if pid != old))
        beside(lambda: daemon.request("/new?seconds=2"))
        second = taken("/new?seconds=2")
        assert (first.worker, second.worker) == (0, 0)
        assert first.worker_pid == old != second.worker_pid
        rows = shown()
        assert {first.worker_pid, second.worker_pid} == set(rows)
        assert [index for index, _ in rows.values()] == [0, 0]
        listed = json.loads(daemon.muructl("requests", "--list", "--json").stdout)["requests"]
        assert {row["target"]: row["worker_pid"] for row in listed} == {
            row.target: row.worker_pid for row in (first, second)
        }

        # And once they have finished, each still says which it was.

        targets = {row.target: row.worker_pid for row in (first, second)}
        wait_for(lambda: set(targets) <= set(finished.targets()))
        ended = {row["target"]: row["worker_pid"] for row in finished.records()}
        assert {target: ended[target] for target in targets} == targets
        wait_for(lambda: any("/old?" in line for line in printed.lines))
        line = next(line for line in printed.lines if "/old?" in line)
        assert line.endswith(f" worker=0 pid={old}"), line
    finally:
        if reader is not None:
            reader.close()

        for following in (finished, printed):
            if following is not None:
                following.stop()

        for thread in threads:
            thread.join(timeout=30)

        daemon.stop()
