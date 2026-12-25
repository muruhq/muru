"""The history through the admin API (issue 560): the points the charts
draw, for a range and as a stream, from a development run that serves no
dashboard and from `muructl serve`, which never serves one."""

from __future__ import annotations

import http.client
import subprocess
import time
from pathlib import Path
from typing import Any

import pytest
from support import grpc_client
from support import server as support
from test_serve import start as start_serve

PHASES = (
    "edge",
    "queue",
    "transit",
    "pickup",
    "gil",
    "prepare",
    "loop",
    "handler",
    "return",
    "body",
)


class Admin:
    """The history operations of one admin socket, called through
    messages made from the descriptor set `muructl proto export` writes."""

    def __init__(self, descriptor_set: Path, socket: Path) -> None:
        from google.protobuf import descriptor_pb2, descriptor_pool, message_factory

        files = descriptor_pb2.FileDescriptorSet.FromString(descriptor_set.read_bytes())
        pool = descriptor_pool.DescriptorPool()

        for file in files.file:
            pool.Add(file)

        def message(name: str) -> Any:
            return message_factory.GetMessageClass(
                pool.FindMessageTypeByName(f"muru.admin.v1.{name}")
            )

        self.channel = grpc_client.start().insecure_channel(
            f"unix:{socket}", options=[("grpc.default_authority", "localhost")]
        )
        self.get_request = message("GetHistoryRequest")
        self.watch_request = message("WatchHistoryRequest")
        self.get = self.channel.unary_unary(
            "/muru.admin.v1.Admin/GetHistory",
            request_serializer=self.get_request.SerializeToString,
            response_deserializer=message("History").FromString,
        )
        self.watch = self.channel.unary_stream(
            "/muru.admin.v1.Admin/WatchHistory",
            request_serializer=self.watch_request.SerializeToString,
            response_deserializer=message("HistoryPoint").FromString,
        )

    def history(self, **fields: Any) -> Any:
        return self.get(self.get_request(**fields), timeout=10)

    def served(self, timeout: float = 20.0) -> Any:
        """The history once it has a point in which requests completed."""

        deadline = time.monotonic() + timeout

        while True:
            history = self.history()

            if any(point.requests_per_second > 0 for point in history.points):
                return history

            assert time.monotonic() < deadline, f"no point with requests in {history}"
            time.sleep(0.2)

    def close(self) -> None:
        self.channel.close()


def fetch(port: int, path: str) -> int:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)

    try:
        connection.request("GET", path)
        response = connection.getresponse()
        response.read()
        return response.status
    finally:
        connection.close()


def exported(tmp_path: Path) -> Path:
    muructl = support.muructl_path()

    if muructl is None:
        pytest.skip("muructl must be built")

    descriptor_set = tmp_path / "admin.protoset"
    subprocess.run(
        [
            str(muructl),
            "proto",
            "export",
            str(tmp_path / "protos"),
            "--descriptor-set",
            str(descriptor_set),
        ],
        check=True,
        capture_output=True,
        timeout=60,
    )
    return descriptor_set


def test_a_run_without_a_dashboard_and_a_serve_answer_for_the_history(tmp_path: Path) -> None:
    grpc = pytest.importorskip("grpc")
    descriptor_set = exported(tmp_path)
    runtime = support.short_dir("muru-rt-")
    server = support.start(
        "plain_wsgi:application",
        args=["--dashboard", "off"],
        env={"MURU_RUN_DIR": str(runtime)},
    )

    try:
        assert server.dashboard_port is None
        admin = Admin(descriptor_set, server.admin_socket())

        try:
            for _ in range(5):
                assert server.get("/").status == 200

            # The last hour at one second: each point has its time and
            # each value its name, the phases among them.

            history = admin.served()
            assert (history.range, history.step_s) == ("1h", 1)
            seconds = [point.unix_s for point in history.points]
            assert seconds == sorted(set(seconds)) and abs(seconds[-1] - time.time()) < 60
            busy = next(point for point in history.points if point.requests_per_second > 0)
            assert busy.workers == 2 and busy.mean_ms > 0 and busy.p95_ms > 0, busy
            assert busy.phases.handler_ms >= 0
            named = {field.name for field in busy.phases.DESCRIPTOR.fields}
            assert named == {f"{phase}_ms" for phase in PHASES}

            # Only the points after a second, and the day at one minute,
            # which has no whole minute yet.

            later = admin.history(after_unix_s=seconds[-1])
            assert all(point.unix_s > seconds[-1] for point in later.points)
            day = admin.history(range="24h")
            assert (day.range, day.step_s) == ("24h", 60)

            with pytest.raises(grpc.RpcError) as refused:
                admin.history(range="7d")

            assert refused.value.code() == grpc.StatusCode.INVALID_ARGUMENT
            assert "neither 1h nor 24h" in refused.value.details()

            # The stream sends what is kept after a second, then each
            # new point, none of them twice.

            watched = admin.watch(admin.watch_request(after_unix_s=seconds[0]), timeout=30)
            streamed = []

            for point in watched:
                streamed.append(point.unix_s)

                if point.unix_s > seconds[-1] + 1:
                    break

            watched.cancel()
            assert streamed[: len(seconds) - 1] == seconds[1:], (streamed, seconds)
            assert streamed == sorted(set(streamed))
        finally:
            admin.close()
    finally:
        server.stop()

    # muructl serve, which serves no dashboard, records it too.

    serve = start_serve(tmp_path)

    try:
        admin = Admin(descriptor_set, serve.run_dir / "admin.sock")

        try:
            for _ in range(5):
                assert fetch(serve.port, "/") == 200

            assert admin.served().step_s == 1
        finally:
            admin.close()
    finally:
        serve.stop()
