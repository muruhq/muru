"""One server for the whole WSGI conformance suite."""

from __future__ import annotations

from collections.abc import Iterator

import pytest
from support.server import Server, start, streamed_project

WORKERS = 2
THREADS = 2


@pytest.fixture(scope="package")
def server(tmp_path_factory: pytest.TempPathFactory) -> Iterator[Server]:
    # The suite reads chunked bodies, which an application has to ask for.

    project = streamed_project(tmp_path_factory.mktemp("wsgi"), "wsgi_conformance")
    instance = start(
        "wsgi_conformance:application",
        workers=WORKERS,
        threads=THREADS,
        chdir=project,
        # The suite pins the 10 MB default of ADR 0008; development runs use 100 MB.
        args=["--max-body-size", "10MB", "--dashboard", "off"],
    )

    try:
        yield instance
    finally:
        instance.stop()
