"""One server for the whole ASGI conformance suite."""

from __future__ import annotations

from collections.abc import Iterator

import pytest
from support.server import EVENT_LOOPS, Server, loop_args, start


@pytest.fixture(scope="package", params=EVENT_LOOPS)
def server(request: pytest.FixtureRequest) -> Iterator[Server]:
    instance = start(
        "asgi_conformance:application",
        workers=1,
        threads=None,
        # No dashboard: the conformance suite has no use for one.
        args=["--dashboard", "off", *loop_args(request.param)],
    )

    try:
        yield instance
    finally:
        instance.stop()
