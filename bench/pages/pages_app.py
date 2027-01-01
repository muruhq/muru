"""The application the documentation's benchmarks serve, as WSGI and as ASGI.

    /hello                          a 14 byte response
    /cpu?ms=1                       1 ms of Python, then 1 KiB
    /cpu?ms=1&slow=0.02&slowms=50   2 requests in 100 burn 50 ms more
    /thread?ms=1                    the same as /cpu, which the ASGI application runs
                                    through asyncio.to_thread and not on its loop
    /slow/cpu?ms=51                 the same as /cpu, and /slow/thread as /thread: a
                                    worker group can take the paths under /slow
    /block?ms=20                    blocks for 20 ms, as a view waiting on a database does
    /block?mix=uneven               98 in 100 block for 10 ms, 2 in 100 for 500 ms
    /wait?ms=30&cpu=3               30 ms, of which 3 ms of Python: half of it before
                                    the wait and half after, as a view that queries
                                    a database and renders what it got does

The ASGI application runs /block through asyncio.to_thread and awaits the
wait of /wait on its event loop.

Every response but /hello's says how the request was served, in an x-bench
header of six numbers separated by spaces: the process, then in nanoseconds
of Unix time when the application was called, when its work began and when it
ended, then the nanoseconds of CPU its thread used for the work, and of the
wait it asked for. In an ASGI application the work begins later than the call
when it waits for a thread. /hello has none, so that the cost of a request to
the server is measured without it.

With PAGES_RAN set, the application adds two lines to that file for each
request but /hello: `b` and the request's number, the `n` of its query, when
its work begins, and `e` and the number when it ends, each with the time in
nanoseconds of Unix time. A client that left before its answer has nothing
else to say whether its request ran.

With PAGES_POOL set it gives the event loop a default executor of that many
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
RAN = os.environ.get("PAGES_RAN", "")

# What run.py measured once for the whole run. A process that measured its
# own would come out with more or less work for the same request, by as much
# as a half between one start of a server and the next.

PER_MS_FILE = Path("/tmp/muru-bench-iterations-per-ms")


def _spin(iterations: int) -> int:
    """Compute for that many iterations, each costing the same however many there are.

    What an integer costs Python depends on its size. A running total that
    passed 30 bits would slow the loop down as it went, so that a short
    request did less than its share of work, and the total starts again
    every thousand. Small integers are kept ready made, which saves the
    build with the GIL much more than it does the free-threaded one, so the
    values start above them.
    """

    total = 0

    for _ in range(iterations // 1000):
        total = 0

        for value in range(2000, 3000):
            total += value * value

    for value in range(2000, 2000 + iterations % 1000):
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
_ran: tuple[int, int] | None = None
_rng: tuple[int, random.Random] | None = None


def _chance(share: float) -> bool:
    """Whether this request is one of the slow share, drawn in each process."""

    global _rng

    if _rng is None or _rng[0] != os.getpid():
        _rng = (os.getpid(), random.Random(os.getpid() ^ time.time_ns()))

    return _rng[1].random() < share


class Trace:
    """How one request was served, for its x-bench header."""

    def __init__(self) -> None:
        self.called = time.time_ns()
        self.began = self.called
        self.cpu = 0
        self.waited = 0

    def compute(self, ms: float) -> None:
        """Compute for that many milliseconds, counting the CPU it takes."""

        before = time.thread_time_ns()
        _spin(int(ms * PER_MS))
        self.cpu += time.thread_time_ns() - before

    def header(self) -> str:
        """The header's value, for work that has just ended."""

        ended = time.time_ns()
        return f"{os.getpid()} {self.called} {self.began} {ended} {self.cpu} {self.waited}"


def ran(event: str, query: str) -> None:
    """Note in the file PAGES_RAN names that this request began or ended."""

    global _ran

    if not RAN:
        return

    if _ran is None or _ran[0] != os.getpid():
        _ran = (os.getpid(), os.open(RAN, os.O_WRONLY | os.O_CREAT | os.O_APPEND))

    number = query.rpartition("n=")[2]
    os.write(_ran[1], f"{event} {number} {time.time_ns()}\n".encode())


def parameters(query: str) -> dict[str, float]:
    """The numbers of a query string by name."""

    return {key: float(values[0]) for key, values in parse_qs(query).items()}


def work(path: str, query: str) -> bytes:
    """Do what the request asks and return its body."""

    if path == "/hello":
        return HELLO

    params = {key: values[0] for key, values in parse_qs(query).items()}

    if path in ("/cpu", "/thread"):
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


def traced(path: str, query: str, trace: Trace) -> bytes:
    """Do what the request asks, in the thread it is asked in, noting how."""

    trace.began = time.time_ns()

    if path == "/wait":
        asked = parameters(query)
        trace.compute(asked["cpu"] / 2)
        trace.waited = int((asked["ms"] - asked["cpu"]) * 1e6)
        time.sleep(trace.waited / 1e9)
        trace.compute(asked["cpu"] / 2)
        return BODY

    before = time.thread_time_ns()
    body = work(path, query)
    trace.cpu = time.thread_time_ns() - before
    return body


def wsgi(environ: dict[str, Any], start_response: Callable[..., Any]) -> Iterable[bytes]:
    path, query = environ.get("PATH_INFO", "/"), environ.get("QUERY_STRING", "")

    if path == "/hello":
        start_response("200 OK", [("Content-Type", "text/plain"), ("Content-Length", "14")])
        return [HELLO]

    trace = Trace()
    path = path.removeprefix("/slow")
    ran("b", query)
    body = traced(path, query, trace)
    ran("e", query)
    headers = [
        ("Content-Type", "text/plain"),
        ("Content-Length", str(len(body))),
        ("X-Bench", trace.header()),
    ]
    start_response("200 OK", headers)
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
    headers = [(b"content-type", b"text/plain")]

    if path == "/hello":
        body = HELLO
    else:
        trace = Trace()
        path = path.removeprefix("/slow")
        ran("b", query)

        if path == "/wait":
            asked = parameters(query)
            trace.compute(asked["cpu"] / 2)
            trace.waited = int((asked["ms"] - asked["cpu"]) * 1e6)
            await asyncio.sleep(trace.waited / 1e9)
            trace.compute(asked["cpu"] / 2)
            body = BODY
        elif path in ("/block", "/thread"):
            body = await asyncio.to_thread(traced, path, query, trace)
        else:
            body = traced(path, query, trace)

        ran("e", query)
        headers.append((b"x-bench", trace.header().encode()))

    headers.append((b"content-length", str(len(body)).encode()))
    await send({"type": "http.response.start", "status": 200, "headers": headers})
    await send({"type": "http.response.body", "body": body})
