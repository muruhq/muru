"""Unit tests for gRPC mounts (design specification section 6.13): the server
registration functions are given, the dispatcher that runs calls, and the
metadata and status encodings.
"""

from __future__ import annotations

import argparse
import asyncio
import os
import sysconfig
import threading
import types
from typing import Any

import pytest

from muru import host
from muru._context import Context

# Section 6.13: where grpcio cannot be installed, a free-threaded build,
# gRPC mounts are unavailable. Anywhere else under CI it must be there.

try:
    import grpc

    from muru import _grpc
except ImportError:
    if os.environ.get("CI") and sysconfig.get_config_var("Py_GIL_DISABLED") != 1:
        raise

    pytest.skip(
        "gRPC mounts need grpcio, which this Python cannot install (section 6.13)",
        allow_module_level=True,
    )


def echo(request: bytes, context: Any) -> bytes:
    context.set_trailing_metadata((("x-seen", "yes"),))
    return request.upper()


def handlers() -> dict[str, Any]:
    return {
        "Echo": grpc.unary_unary_rpc_method_handler(echo),
        "Stream": grpc.stream_stream_rpc_method_handler(lambda requests, context: requests),
    }


def test_the_server_lists_what_was_registered() -> None:
    server = _grpc.Server()
    server.add_generic_rpc_handlers((grpc.method_handlers_generic_handler("demo.Svc", handlers()),))
    server.add_registered_method_handlers("demo.Svc", handlers())
    assert server.services == ["demo.Svc"]
    assert sorted(server.listing("api")) == [
        ("/demo.Svc/Echo", "api", False, False),
        ("/demo.Svc/Stream", "api", True, True),
    ]

    # A generic handler whose methods cannot be listed stands for its
    # whole service.

    class Opaque(grpc.GenericRpcHandler):
        def service_name(self) -> str:
            return "demo.Other"

        def service(self, details: Any) -> Any:
            return None

    server.add_generic_rpc_handlers((Opaque(),))
    assert ("/demo.Other/", "api", True, True) in server.listing("api")


def test_a_registration_that_adds_nothing_is_refused() -> None:
    with pytest.raises(RuntimeError, match="no gRPC services"):
        _grpc.register(lambda server: None)


def test_a_grpc_mount_takes_no_path() -> None:
    context = Context(app="svc", release="dev", process_model="async")
    mount = host.Mount.parse("api==svc:register=grpc", context, 4)
    assert (mount.name, mount.path, mount.release.interface) == ("api", "", "grpc")

    for text in ("api=/api=svc:register=grpc", "api==svc:app", "api==svc:app=asgi"):
        with pytest.raises(argparse.ArgumentTypeError):
            host.Mount.parse(text, context, 4)

    assert host.resolve_interface("svc:register", lambda server: None, "grpc") == "grpc"
    assert host.process_model(4, "grpc") == "async"


def test_metadata_and_messages_follow_the_wire_formats() -> None:
    headers = [
        (b"content-type", b"application/grpc"),
        (b"grpc-timeout", b"5S"),
        (b"x-name", b"value"),
        (b"x-data-bin", b"AAE"),
    ]
    assert _grpc.decode_metadata(headers) == (("x-name", "value"), ("x-data-bin", b"\x00\x01"))
    assert _grpc.encode_metadata([("X-Name", "value"), ("x-data-bin", b"\x00\x01")]) == [
        (b"x-name", b"value"),
        (b"x-data-bin", b"AAE"),
    ]
    assert _grpc.percent_encode("50% off\n") == b"50%25 off%0A"
    assert _grpc.describe_peer(("192.0.2.7", 51234)) == "ipv4:192.0.2.7:51234"
    assert _grpc.describe_peer(("::1", 8)) == "ipv6:[::1]:8"
    assert _grpc.status(5) is grpc.StatusCode.NOT_FOUND


def run_call(
    server: _grpc.Server,
    path: str,
    messages: list[bytes],
    kind: str = "grpc",
    boundary: Any = None,
    headers: list[tuple[bytes, bytes]] | None = None,
) -> list[dict[str, Any]]:
    """Run one call through a dispatcher and return what it sent."""

    events = [{"type": "grpc.message", "message": message} for message in messages]
    events.append({"type": "grpc.end"})
    sent: list[dict[str, Any]] = []

    async def receive() -> dict[str, Any]:
        if events:
            return events.pop(0)

        await asyncio.sleep(3600)
        return {"type": "grpc.disconnect"}

    async def send(message: dict[str, Any]) -> None:
        sent.append(message)

    scope = {"type": kind, "path": path, "headers": headers or [], "client": ("192.0.2.7", 5)}
    dispatcher = _grpc.Dispatcher(server, 2)
    dispatcher.boundary = boundary
    asyncio.run(dispatcher(scope, receive, send))
    return sent


def test_the_dispatchers_threads_tell_the_runtime_their_names(
    monkeypatch: pytest.MonkeyPatch, native: Any
) -> None:
    named: list[str] = []
    monkeypatch.setattr(native, "name_thread", named.append)
    dispatcher = _grpc.Dispatcher(_grpc.Server(), 1)

    try:
        dispatcher.executor.submit(lambda: None).result()
    finally:
        dispatcher.executor.shutdown()

    assert named == ["muru-grpc_0"]


@pytest.mark.usefixtures("native")
def test_the_dispatcher_runs_calls_and_ends_them_with_a_status() -> None:
    server = _grpc.Server()
    server.add_registered_method_handlers("demo.Svc", handlers())

    assert run_call(server, "/demo.Svc/Echo", [b"hi"]) == [
        {"type": "grpc.message", "message": b"HI"},
        {
            "type": "grpc.finish",
            "trailers": [(b"grpc-status", b"0"), (b"x-seen", b"yes")],
        },
    ]

    streamed = run_call(server, "/demo.Svc/Stream", [b"a", b"b"])
    assert [event.get("message") for event in streamed[:-1]] == [b"a", b"b"]

    (missing,) = run_call(server, "/demo.Svc/Nope", [])
    assert missing["trailers"][0] == (b"grpc-status", b"12")

    start, _ = run_call(server, "/", [], kind="http")
    assert start["status"] == 404


class Boundaries:
    """Stand-in boundaries that record what each call said of itself."""

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []

    def __call__(self, path: str, metadata: Any, client: str | None) -> Any:
        call: dict[str, Any] = {"path": path, "client": client, "metadata": tuple(metadata)}
        self.calls.append(call)

        class Block:
            def __enter__(self) -> None:
                call["thread"] = threading.current_thread().name

            def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
                call["escaped"] = exc_type.__name__ if exc_type else None

        def ended(code: str) -> None:
            call["code"] = code

        return types.SimpleNamespace(block=Block(), ended=ended)


@pytest.mark.usefixtures("native")
def test_each_call_is_recorded_with_the_status_it_ends_with() -> None:
    # Issue 856: an abort is control flow and a client's cancellation is
    # no failure; an exception the handler lets escape is.

    def aborts(request: bytes, context: Any) -> bytes:
        context.abort(grpc.StatusCode.NOT_FOUND, "no such thing")

    def raises(request: bytes, context: Any) -> bytes:
        raise ValueError("boom")

    async def counts(request: bytes, context: Any) -> Any:
        for number in range(2):
            yield str(number).encode()

    server = _grpc.Server()
    server.add_registered_method_handlers(
        "demo.Svc",
        {
            **handlers(),
            "Aborts": grpc.unary_unary_rpc_method_handler(aborts),
            "Raises": grpc.unary_unary_rpc_method_handler(raises),
            "Counts": grpc.unary_stream_rpc_method_handler(counts),
        },
    )
    boundaries = Boundaries()
    headers = [(b"traceparent", b"00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")]

    for method in ("Echo", "Stream", "Aborts", "Raises", "Counts", "Nope"):
        run_call(server, f"/demo.Svc/{method}", [b"hi"], boundary=boundaries, headers=headers)

    seen = [(call["path"], call["code"], call["escaped"]) for call in boundaries.calls]
    assert seen == [
        ("/demo.Svc/Echo", "OK", None),
        ("/demo.Svc/Stream", "OK", None),
        ("/demo.Svc/Aborts", "NOT_FOUND", None),
        ("/demo.Svc/Raises", "UNKNOWN", "ValueError"),
        ("/demo.Svc/Counts", "OK", None),
        ("/demo.Svc/Nope", "UNIMPLEMENTED", None),
    ]
    assert boundaries.calls[0]["client"] == "192.0.2.7"
    assert boundaries.calls[0]["metadata"] == ((headers[0][0].decode(), headers[0][1].decode()),)

    # A synchronous handler's boundary is opened on its own thread, an
    # asynchronous one's on the loop.

    assert boundaries.calls[0]["thread"].startswith("muru-grpc")
    assert not boundaries.calls[4]["thread"].startswith("muru-grpc")


@pytest.mark.usefixtures("native")
def test_a_call_the_client_cancels_is_recorded_as_cancelled() -> None:
    async def waits(request: bytes, context: Any) -> bytes:
        await asyncio.sleep(3600)
        return b""

    server = _grpc.Server()
    server.add_registered_method_handlers(
        "demo.Svc", {"Waits": grpc.unary_unary_rpc_method_handler(waits)}
    )
    boundaries = Boundaries()
    events: list[dict[str, Any]] = [
        {"type": "grpc.message", "message": b"hi"},
        {"type": "grpc.end"},
    ]

    async def receive() -> dict[str, Any]:
        if events:
            return events.pop(0)

        await asyncio.sleep(0.05)
        return {"type": "grpc.disconnect"}

    async def send(message: dict[str, Any]) -> None:
        pass

    scope = {"type": "grpc", "path": "/demo.Svc/Waits", "headers": [], "client": None}
    dispatcher = _grpc.Dispatcher(server, 1)
    dispatcher.boundary = boundaries
    asyncio.run(dispatcher(scope, receive, send))
    assert [(call["code"], call["escaped"], call["client"]) for call in boundaries.calls] == [
        ("CANCELLED", None, None)
    ]
