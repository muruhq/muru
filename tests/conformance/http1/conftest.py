"""One server for the HTTP/1.1 parsing suite."""

from __future__ import annotations

from collections.abc import Iterator

import pytest
from support import server as support


@pytest.fixture(scope="package")
def server(tmp_path_factory: pytest.TempPathFactory) -> Iterator[support.Server]:
    # The suite sends chunked bodies, which an application has to ask for.

    project = support.streamed_project(tmp_path_factory.mktemp("http1"), "wsgi_conformance")
    instance = support.start(
        "wsgi_conformance:application",
        workers=1,
        threads=2,
        chdir=project,
        args=["--dashboard", "off", "--max-body-size", "10MB"],
    )

    try:
        yield instance
    finally:
        instance.stop()
