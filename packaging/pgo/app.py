"""The application the training load asks for responses, over WSGI and ASGI.

Its responses are of the kinds a site gives: a few bytes, some JSON, a page
of text, an answer to a posted form, a stream in pieces and an error. The
ASGI one echoes the messages of a WebSocket as well.
"""

from __future__ import annotations

import json
from collections.abc import Awaitable, Callable, Iterable
from typing import Any

PAGE = (
    b"<!doctype html><html><head><title>A page</title></head><body>"
    + b"".join(b"<p>Paragraph %d of a page of text.</p>" % n for n in range(500))
    + b"</body></html>"
)

ITEMS = json.dumps([{"id": n, "name": f"item {n}", "price": n * 1.5} for n in range(20)]).encode()

STREAMED = [b"piece %d of the body\n" % n for n in range(20)]

COMMON = [
    ("Cache-Control", "no-cache"),
    ("Set-Cookie", "session=0123456789abcdef; Path=/; HttpOnly; SameSite=Lax"),
    ("Vary", "Cookie"),
    ("X-Frame-Options", "DENY"),
]

# Path: status, content type, body, and whether it has the headers a
# framework adds.

RESPONSES = {
    "/hello": ("200 OK", "text/plain", b"Hello, world!\n", False),
    "/items": ("200 OK", "application/json", ITEMS, True),
    "/page": ("200 OK", "text/html; charset=utf-8", PAGE, True),
    "/form": ("200 OK", "application/json", b'{"ok": true}', True),
}

MISSING = ("404 Not Found", "text/plain", b"not found\n", True)


def answer(path: str) -> tuple[str, list[tuple[str, str]], bytes]:
    """Return the status, headers and body for a path."""

    status, kind, body, common = RESPONSES.get(path, MISSING)
    headers = [("Content-Type", kind), ("Content-Length", str(len(body)))]
    return status, headers + (COMMON if common else []), body


def wsgi(environ: dict[str, Any], start_response: Callable[..., Any]) -> Iterable[bytes]:
    """Answer a request over WSGI."""

    path = environ["PATH_INFO"]

    if path == "/stream":
        start_response("200 OK", [("Content-Type", "text/plain")])
        return iter(STREAMED)

    if environ["REQUEST_METHOD"] == "POST":
        environ["wsgi.input"].read()

    status, headers, body = answer(path)
    start_response(status, headers)
    return [body]


async def asgi(
    scope: dict[str, Any],
    receive: Callable[[], Awaitable[dict[str, Any]]],
    send: Callable[[dict[str, Any]], Awaitable[None]],
) -> None:
    """Answer a request, a WebSocket or the lifespan over ASGI."""

    if scope["type"] == "lifespan":
        await lifespan(receive, send)
        return

    if scope["type"] == "websocket":
        await echo(receive, send)
        return

    if scope["path"] == "/stream":
        headers = [(b"content-type", b"text/plain")]
        await send({"type": "http.response.start", "status": 200, "headers": headers})

        for piece in STREAMED:
            await send({"type": "http.response.body", "body": piece, "more_body": True})

        await send({"type": "http.response.body", "body": b""})
        return

    if scope["method"] == "POST":
        while (await receive()).get("more_body"):
            pass

    status, named, body = answer(scope["path"])
    headers = [(name.lower().encode(), value.encode()) for name, value in named]

    await send(
        {"type": "http.response.start", "status": int(status.split()[0]), "headers": headers}
    )
    await send({"type": "http.response.body", "body": body})


async def lifespan(
    receive: Callable[[], Awaitable[dict[str, Any]]],
    send: Callable[[dict[str, Any]], Awaitable[None]],
) -> None:
    """Answer the start and the end of the worker."""

    while True:
        message = await receive()
        await send({"type": f"{message['type']}.complete"})

        if message["type"] == "lifespan.shutdown":
            return


async def echo(
    receive: Callable[[], Awaitable[dict[str, Any]]],
    send: Callable[[dict[str, Any]], Awaitable[None]],
) -> None:
    """Send each message of a WebSocket back."""

    while True:
        message = await receive()

        if message["type"] == "websocket.connect":
            await send({"type": "websocket.accept"})
        elif message["type"] == "websocket.receive":
            await send({"type": "websocket.send", "text": message.get("text")})
        else:
            return
