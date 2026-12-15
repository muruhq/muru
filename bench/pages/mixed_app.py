"""CPU views beside long-lived event streams, and a view that awaits I/O.

    /cpu?...              pages_app's CPU view
    /events?s=60&every=1  an event stream: one event every `every` seconds
                          for s seconds, each carrying the time it was due
    /io?ms=50&cpu=1       awaits ms, as a view awaiting a database does,
                          then burns cpu ms of Python; slow and slowms as
                          /cpu takes them make some requests burn more

Each application serves /cpu one way and /events another:

    wsgi          WSGI: /events handed to the worker's event loop
                  (the release has handoff = "asgi")
    asgi_thread   ASGI: /cpu through asyncio.to_thread, /events native
    asgi_handoff  ASGI: /cpu handed to a WSGI thread (handoff = "wsgi"),
                  /events native

asgi_thread also serves /io on the event loop.
"""

from __future__ import annotations

import asyncio
import time
from collections.abc import Iterable
from typing import Any
from urllib.parse import parse_qs

import pages_app

START = {
    "type": "http.response.start",
    "status": 200,
    "headers": [(b"content-type", b"text/event-stream"), (b"cache-control", b"no-cache")],
}


async def events(scope: dict[str, Any], receive: Any, send: Any) -> None:
    params = {key: values[0] for key, values in parse_qs(scope["query_string"].decode()).items()}
    seconds = float(params.get("s", "60"))
    every = float(params.get("every", "1"))
    await send(START)
    await send({"type": "http.response.body", "body": b": open\n\n", "more_body": True})
    started = time.time()
    due = started + every

    while due <= started + seconds:
        await asyncio.sleep(max(0.0, due - time.time()))
        body = f"data: {due:.6f}\n\n".encode()

        try:
            await send({"type": "http.response.body", "body": body, "more_body": True})
        except OSError:
            return

        due += every

    await send({"type": "http.response.body", "body": b""})


async def io(scope: dict[str, Any], send: Any) -> None:
    query = scope["query_string"].decode()
    params = {key: values[0] for key, values in parse_qs(query).items()}
    await asyncio.sleep(float(params.get("ms", "50")) / 1000)
    cpu = f"ms={params.get('cpu', '0')}"

    if "slow" in params:
        cpu += f"&slow={params['slow']}&slowms={params.get('slowms', '0')}"

    await respond(send, pages_app.work("/cpu", cpu))


async def respond(send: Any, body: bytes) -> None:
    await send(
        {
            "type": "http.response.start",
            "status": 200,
            "headers": [
                (b"content-type", b"text/plain"),
                (b"content-length", str(len(body)).encode()),
            ],
        }
    )
    await send({"type": "http.response.body", "body": body})


def wsgi(environ: dict[str, Any], start_response: Any) -> Iterable[bytes]:
    if environ.get("PATH_INFO") == "/events":
        result: Iterable[bytes] = environ["muru.wsgi_to_asgi"].handoff(events)
        return result

    return pages_app.wsgi(environ, start_response)


async def asgi_thread(scope: dict[str, Any], receive: Any, send: Any) -> None:
    if scope["type"] == "lifespan":
        await pages_app.asgi(scope, receive, send)
        return

    if scope["path"] == "/events":
        await events(scope, receive, send)
        return

    if scope["path"] == "/io":
        await io(scope, send)
        return

    query = scope["query_string"].decode()
    body = await asyncio.to_thread(pages_app.work, scope["path"], query)
    await respond(send, body)


async def asgi_handoff(scope: dict[str, Any], receive: Any, send: Any) -> None:
    if scope["type"] == "lifespan":
        await pages_app.asgi(scope, receive, send)
        return

    if scope["path"] == "/events":
        await events(scope, receive, send)
        return

    scope["extensions"]["muru"]["asgi_to_wsgi"].handoff(pages_app.wsgi)
