"""Handlers for the Free threading page, beside those of pages_app, as WSGI.

    /both?cpu=10&wait=20   computes for cpu ms, then waits for wait ms
    /objects               makes, sorts and drops many small objects
    /json                  encodes and decodes a document as JSON
    /own                   reads a dictionary of objects the thread made itself
    /shared                does the same with one that every thread reads
    /locked                computes, taking a lock the threads share 100 times
    /hold?cpu=10&lock=1    computes for cpu ms, holding a lock the threads share
                           for lock ms of them; with wait=20 waits as well, and
                           with within=5 for 5 ms of that wait holds the lock

Each of /objects to /locked does a fixed amount of work, up to a few
milliseconds of it, so that the time it takes is what is measured. Anything
else is answered as pages_app does.
"""

from __future__ import annotations

import json
import threading
import time
from collections.abc import Callable, Iterable
from typing import Any
from urllib.parse import parse_qs

import pages_app


class Product:
    """A small object such as a cache or a settings module holds."""

    def __init__(self, number: int) -> None:
        self.number = number
        self.name = f"product {number}"
        self.price = number * 7 % 100


def catalog() -> dict[int, Product]:
    return {number: Product(number) for number in range(1000)}


DOCUMENT = {
    "orders": [
        {"id": number, "name": f"order {number}", "paid": number % 3 == 0, "lines": [1, 2, 3]}
        for number in range(400)
    ]
}
SHARED = catalog()
COUNTS: dict[int, int] = {}
LOCK = threading.Lock()
LOCAL = threading.local()


def objects() -> int:
    """Make 3,000 objects, sort them and drop them."""

    made = [Product(number) for number in range(3000)]
    made.sort(key=lambda product: product.price)
    return len(made)


def document() -> int:
    """Encode and decode a document of 400 orders, five times."""

    size = 0

    for _ in range(5):
        text = json.dumps(DOCUMENT)
        size += len(json.loads(text)["orders"])

    return size


def read(products: dict[int, Product]) -> int:
    """Look each product up and read it, thirty times over."""

    total = 0

    for _ in range(30):
        for number in range(1000):
            product = products[number]
            total += product.price

    return total


def own() -> int:
    """Read a catalog that this thread made and no other uses."""

    if not hasattr(LOCAL, "products"):
        LOCAL.products = catalog()

    return read(LOCAL.products)


def locked() -> int:
    """Compute in 100 steps, updating a shared dictionary under a lock after each."""

    step = int(2 * pages_app.PER_MS / 100)

    for number in range(100):
        pages_app._spin(step)

        with LOCK:
            COUNTS[number] = COUNTS.get(number, 0) + 1

    return len(COUNTS)


def hold(query: str, trace: pages_app.Trace) -> None:
    """Compute and wait, with a set part of each under a lock the threads share.

    The time under the lock is part of the totals asked for, so that the
    work is the same however long the lock is held.
    """

    asked = pages_app.parameters(query)
    lock, within = asked.get("lock", 0.0), asked.get("within", 0.0)
    outside, wait = asked["cpu"] - lock, asked.get("wait", 0.0) - within
    trace.waited = int(asked.get("wait", 0.0) * 1e6)
    trace.compute(outside / 2)

    if lock or within:
        with LOCK:
            trace.compute(lock)

            if within:
                time.sleep(within / 1000)

    if wait > 0:
        time.sleep(wait / 1000)

    trace.compute(outside / 2)


WORK: dict[str, Callable[[], int]] = {
    "/objects": objects,
    "/json": document,
    "/own": own,
    "/shared": lambda: read(SHARED),
    "/locked": locked,
}


def work(path: str, query: str) -> bytes:
    """Do what the request asks and return its body."""

    if path in WORK:
        WORK[path]()
        return pages_app.BODY

    if path == "/both":
        params = {key: values[0] for key, values in parse_qs(query).items()}
        pages_app._spin(int(float(params["cpu"]) * pages_app.PER_MS))
        time.sleep(float(params["wait"]) / 1000)
        return pages_app.BODY

    return pages_app.work(path, query)


def wsgi(environ: dict[str, Any], start_response: Callable[..., Any]) -> Iterable[bytes]:
    if environ.get("PATH_INFO") == "/hold":
        trace = pages_app.Trace()
        hold(environ.get("QUERY_STRING", ""), trace)
        headers = [
            ("Content-Type", "text/plain"),
            ("Content-Length", str(len(pages_app.BODY))),
            ("X-Bench", trace.header()),
        ]
        start_response("200 OK", headers)
        return [pages_app.BODY]

    body = work(environ.get("PATH_INFO", "/"), environ.get("QUERY_STRING", ""))
    start_response("200 OK", [("Content-Type", "text/plain"), ("Content-Length", str(len(body)))])
    return [body]
