"""WSGI and ASGI applications that say when a request starts and stops, for
the tests of clients that leave."""

from __future__ import annotations

import asyncio
import time
from collections.abc import Awaitable, Callable, Iterable, Iterator, MutableMapping
from typing import Any

Scope = MutableMapping[str, Any]
Receive = Callable[[], Awaitable[dict[str, Any]]]
Send = Callable[[dict[str, Any]], Awaitable[None]]

CHUNK = b"x" * 1000


def say(text: str) -> None:
    print(text, flush=True)


def wsgi(environ: dict[str, Any], start_response: Callable[..., Any]) -> Iterable[bytes]:
    """Stream without end for /stream, else sleep for the seconds in the
    path, and answer with the query, which names the request."""

    path, name = environ["PATH_INFO"], environ["QUERY_STRING"]
    say(f"began {name}")

    if path == "/stream":
        start_response("200 OK", [("Content-Type", "text/plain")])
        return endless(name)

    time.sleep(float(path.strip("/") or 0))
    say(f"ended {name}")
    start_response("200 OK", [("Content-Length", str(len(name)))])
    return [name.encode()]


def endless(name: str) -> Iterator[bytes]:
    try:
        while True:
            yield CHUNK
            time.sleep(0.05)
    finally:
        say(f"closed {name}")


async def asgi(scope: Scope, receive: Receive, send: Send) -> None:
    """The same, with a sleep that blocks the event loop for /block/."""

    if scope["type"] != "http":
        raise RuntimeError("only http is served")

    path, name = scope["path"], scope["query_string"].decode()
    say(f"began {name}")

    if path == "/stream":
        await stream(name, receive, send)
        return

    *_, kind, seconds = f"/{path}".split("/")

    if kind == "block":
        time.sleep(float(seconds))
    else:
        await asyncio.sleep(float(seconds or 0))

    say(f"ended {name}")
    length = str(len(name)).encode()
    await send(
        {"type": "http.response.start", "status": 200, "headers": [(b"content-length", length)]}
    )
    await send({"type": "http.response.body", "body": name.encode()})


async def stream(name: str, receive: Receive, send: Send) -> None:
    async def watch() -> None:
        while (await receive())["type"] != "http.disconnect":
            pass

    gone = asyncio.create_task(watch())
    await send({"type": "http.response.start", "status": 200, "headers": []})

    while not gone.done():
        await send({"type": "http.response.body", "body": CHUNK, "more_body": True})
        await asyncio.sleep(0.05)

    say(f"closed {name}")
