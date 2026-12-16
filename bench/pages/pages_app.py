"""The application the documentation's benchmarks serve, as WSGI and as ASGI.

    /hello                          a 14 byte response
    /cpu?ms=1                       1 ms of Python, then 1 KiB
    /cpu?ms=1&slow=0.02&slowms=50   2 requests in 100 burn 50 ms more
    /block?ms=20                    blocks for 20 ms, as a view waiting on a database does
    /block?mix=uneven               98 in 100 block for 10 ms, 2 in 100 for 500 ms

The ASGI application runs /block through asyncio.to_thread. With
PAGES_POOL set it gives the event loop a default executor of that many
threads at lifespan startup, for servers that size no pool themselves.
"""

from __future__ import annotations

import asyncio
import os
import random
import time
from collections.abc import Awaitable, Callable, Iterable
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs

HELLO = b"Hello, World!\n"
BODY = b"x" * 1024
POOL = int(os.environ.get("PAGES_POOL", "0"))

# What run.py measured once for the whole run. A process that measured its
# own would come out with more or less work for the same request, by as much
# as a half between one start of a server and the next.

PER_MS_FILE = Path("/tmp/muru-bench-iterations-per-ms")


def _spin(iterations: int) -> int:
    total = 0

    for value in range(iterations):
        total += value * value

    return total


def _calibrate() -> float:
    """Measure how many iterations of the loop take one millisecond in this process."""

    _spin(200_000)
    best = 0.0

    for _ in range(5):
        started = time.perf_counter()
        _spin(200_000)
        best = max(best, 200_000 / ((time.perf_counter() - started) * 1000))

    return best


def _per_ms() -> float:
    """The iterations a millisecond takes, the same for every process where run.py says."""

    try:
        return float(PER_MS_FILE.read_text())
    except OSError:
        return _calibrate()


PER_MS = _per_ms()
_rng: tuple[int, random.Random] | None = None


def _chance(share: float) -> bool:
    """Whether this request is one of the slow share, drawn in each process."""

    global _rng

    if _rng is None or _rng[0] != os.getpid():
        _rng = (os.getpid(), random.Random(os.getpid() ^ time.time_ns()))

    return _rng[1].random() < share


def work(path: str, query: str) -> bytes:
    """Do what the request asks and return its body."""

    if path == "/hello":
        return HELLO

    params = {key: values[0] for key, values in parse_qs(query).items()}

    if path == "/cpu":
        ms = float(params.get("ms", "0"))

        if "slow" in params and _chance(float(params["slow"])):
            ms += float(params.get("slowms", "0"))

        if ms > 0:
            _spin(int(ms * PER_MS))

        return BODY

    if params.get("mix") == "uneven":
        time.sleep(0.5 if _chance(0.02) else 0.01)
    else:
        time.sleep(float(params.get("ms", "20")) / 1000)

    return BODY


def wsgi(environ: dict[str, Any], start_response: Callable[..., Any]) -> Iterable[bytes]:
    body = work(environ.get("PATH_INFO", "/"), environ.get("QUERY_STRING", ""))
    start_response("200 OK", [("Content-Type", "text/plain"), ("Content-Length", str(len(body)))])
    return [body]


Receive = Callable[[], Awaitable[dict[str, Any]]]
Send = Callable[[dict[str, Any]], Awaitable[None]]


async def asgi(scope: dict[str, Any], receive: Receive, send: Send) -> None:
    if scope["type"] == "lifespan":
        while True:
            message = await receive()

            if message["type"] == "lifespan.startup":
                if POOL:
                    asyncio.get_running_loop().set_default_executor(ThreadPoolExecutor(POOL))

                await send({"type": "lifespan.startup.complete"})
            else:
                await send({"type": "lifespan.shutdown.complete"})
                return

    path, query = scope["path"], scope["query_string"].decode()

    if path == "/block":
        body = await asyncio.to_thread(work, path, query)
    else:
        body = work(path, query)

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
