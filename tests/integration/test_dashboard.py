"""The read-only dashboard of muructl run (design specification section 10.7)."""

from __future__ import annotations

import http.client
import json
import re
import time
from collections.abc import Iterator

import pytest
from support import server as support


def fetch(port: int, path: str) -> tuple[int, dict[str, str], bytes]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)

    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, {k.lower(): v for k, v in response.getheaders()}, response.read()
    finally:
        connection.close()


@pytest.fixture(scope="module")
def dashboard() -> Iterator[tuple[support.Server, int]]:
    port = support.free_port()
    instance = support.start(
        "wsgi_conformance:application", workers=2, args=["--dashboard", f"127.0.0.1:{port}"]
    )

    try:
        assert instance.wait_for_log(f"dashboard on http://127.0.0.1:{port}/")
        yield instance, port
    finally:
        instance.stop()


def test_page_shows_workers_requests_and_logs(dashboard: tuple[support.Server, int]) -> None:
    server, port = dashboard
    listed = server.get("/response/list")
    assert listed.status == 200
    assert server.get("/response/raise-first").status == 500

    # A development run's response names its queue and application times
    # and its request, and links to the request's page on the dashboard.

    request_id = listed.header("x-request-id")
    timing = listed.header("server-timing")
    assert timing is not None and request_id is not None

    # A wait inside the worker of a tenth of a millisecond or more, as
    # for a thread on a busy machine, is named between them.

    assert re.fullmatch(
        r"queue;dur=\d+\.\d\d, app;dur=\d+\.\d\d, "
        r"((import|import_wait|pickup|gil|loop);dur=\d+\.\d\d, )*"
        rf'muru;desc="{request_id}"',
        timing,
    ), timing
    link = f"http://127.0.0.1:{port}/request/{request_id}"
    assert listed.header("muru-request-link") == link

    # The traceback reaches muructl through the log relay, after the
    # response can. muructl adds a line to the dashboard before it prints
    # it, so once the line is in the run's output the page has it.

    assert server.wait_for_log("raise-first-boom")
    status, headers, body = fetch(port, "/")
    assert status == 200
    assert headers["content-type"].startswith("text/html")
    assert "default-src 'none'" in headers["content-security-policy"]
    assert "frame-ancestors 'self'" in headers["content-security-policy"]
    page = body.decode()
    assert "<title>Muru: wsgi_conformance:application</title>" in page
    assert '<h1><a href="./"' in page, "the banner links to the front page"
    assert '<script src="static/scroll.js">' in page
    assert "release r1" in page
    assert "Workers" in page and page.count("worker-") >= 2

    # A WSGI application's workers have threads and no event loop, so
    # the workers table has the one column.

    assert '<th class="num">Threads</th>' in page
    assert '<th class="num">Loop</th>' not in page
    assert "/response/list" in page
    assert "/response/raise-first" in page and "app_error" in page
    assert "muru.host[" in page and "preloaded" in page
    assert "raise-first-boom" in page


def test_fragments_and_assets(dashboard: tuple[support.Server, int]) -> None:
    _server, port = dashboard

    for path in ("/fragment/overview", "/fragment/requests", "/fragment/logs"):
        status, headers, body = fetch(port, path)
        assert status == 200, path
        assert headers["content-type"].startswith("text/html")
        assert body

    # Issue 1297: a recent request's row draws its phases as a bar, and
    # the page has the filters for the requests mostly queued or delayed.

    assert _server.get("/response/list").status == 200
    requests = fetch(port, "/fragment/requests")[2].decode()
    assert '<tr class="request' in requests and '<i class="ph-handler"' in requests
    page = fetch(port, "/")[2].decode()
    assert 'id="queued-only"' in page and 'id="delayed-only"' in page

    status, headers, body = fetch(port, "/static/htmx.min.js")
    assert status == 200
    assert headers["content-type"] == "text/javascript"
    assert body.startswith(b"var htmx=")
    assert fetch(port, "/static/scroll.js")[0] == 200
    assert fetch(port, "/missing")[0] == 404

    # Issue 750: the banner names the run's project and when it started,
    # on the request pages too.

    for path in ("/", "/request/01UNKNOWN"):
        page = fetch(port, path)[2].decode()
        assert f'"The project this run serves">{support.ROOT}' in page, path
        assert re.search(r"started \d{4}-\d\d-\d\dT", page), path

    # A request whose record is gone still has the banner, and its link
    # back to the run's page.

    status, _headers, body = fetch(port, "/request/01UNKNOWN")
    assert status == 404
    assert '<h1><a href="../"' in body.decode()


def test_dashboard_can_be_off() -> None:
    server = support.start("plain_wsgi:application", workers=1, args=["--dashboard", "off"])

    try:
        response = server.get("/")
        assert response.status == 200
        assert "dashboard" not in server.log()

        # With no dashboard there is no page to link to, and the timings
        # are still given.

        assert response.header("muru-request-link") is None
        assert response.header("server-timing") is not None
    finally:
        server.stop()


def test_a_dashboard_that_cannot_be_served_stops_the_run(
    dashboard: tuple[support.Server, int],
) -> None:
    with pytest.raises(RuntimeError) as failure:
        support.start("plain_wsgi:application", workers=1, args=["--dashboard", "0.0.0.0:0"])
    assert "the dashboard is only served on loopback" in str(failure.value)

    # Issue 750: another run holds the address, and the message names it.

    _server, port = dashboard

    with pytest.raises(RuntimeError) as failure:
        support.start(
            "plain_wsgi:application", workers=1, args=["--dashboard", f"127.0.0.1:{port}"]
        )

    message = str(failure.value)
    assert (
        f"the dashboard's address 127.0.0.1:{port} is in use by the development run of " in message
    ), message
    assert "--dashboard off" in message


def test_metrics_are_served_beside_the_pages(dashboard: tuple[support.Server, int]) -> None:
    server, port = dashboard
    assert server.get("/response/list").status == 200
    status, headers, body = fetch(port, "/metrics")
    assert status == 200
    assert headers["content-type"] == "text/plain; version=0.0.4; charset=utf-8"
    text = body.decode()
    assert "# TYPE muru_requests_total counter\n" in text
    assert (
        'muru_requests_total{app="wsgi-conformance",release="r1",group="default",'
        'mount="default",status="2xx",client_class="default"} ' in text
    ), text
    assert (
        'muru_slots_total{app="wsgi-conformance",release="r1",group="default",side="threads"} '
        in text
    ), text
    assert "muru_snapshot_version 0\n" in text, text

    # Issue 1261: the file systems the run writes to, and no cgroup
    # figures, which a development run does not read.

    assert re.search(r'^muru_filesystem_size_bytes\{device="[^"]+",dirs="[^"]*\brun\b', text, re.M)
    assert "muru_cgroup_" not in text, text


def test_the_development_dashboard_serves_the_history(
    dashboard: tuple[support.Server, int],
) -> None:
    server, port = dashboard

    # Points are differences between readings a second apart, so requests
    # keep flowing while the first ones are waited for.

    def recorded() -> bool:
        for _ in range(10):
            assert server.get("/response/list").status == 200

        body = json.loads(fetch(port, "/v1/history?range=1h")[2])
        return sum(point[1] for point in body["points"]) > 0

    deadline = time.monotonic() + 15

    while not recorded():
        assert time.monotonic() < deadline, "no history point with requests"
        time.sleep(0.2)

    # Issue 1296: after the eight values a point has always had come the
    # mean total time, the mean time in each phase, the waits' p95, the
    # utilization and the edge's own figures.

    points = json.loads(fetch(port, "/v1/history?range=1h")[2])["points"]
    assert all(len(point) == 25 for point in points), points[-1]
    served = next(point for point in points if point[1] > 0)
    assert served[8] > 0, served
    phases = dict(
        zip(
            "edge queue transit pickup gil prepare loop handler return body".split(),
            served[9:19],
            strict=True,
        )
    )
    assert phases["handler"] > 0 and phases["edge"] > 0, phases
    assert phases["loop"] == 0, "a WSGI release has no event loop"
    assert sum(phases.values()) <= served[8] * 1.5 + 0.1, (phases, served[8])

    status, _headers, body = fetch(port, "/")
    assert status == 200
    page = body.decode()
    assert 'id="charts"' in page and '"static/charts.js"' in page
    assert 'id="chart-phases"' in page and 'id="chart-waits"' in page
    assert 'id="chart-edge"' not in page, "the edge's chart is the node's"

    # The tiles say what Muru added and what was spent waiting, in
    # microseconds or, on a slow machine, milliseconds.

    overview = fetch(port, "/fragment/overview")[2].decode()
    tile = r'<div class="label">Muru</div><div class="value">(\d+ µs|\d+(\.\d)? ms)</div>'
    assert re.search(tile, overview), overview
    assert '<div class="label">Queued</div>' in overview, overview
    assert '<div class="label">Delayed</div>' in overview, overview
    assert "Throttled" not in overview, overview

    # A run exports what its workers say of themselves, as the daemon
    # does, with their reports. A worker's first report may come before
    # it has served a request, and a histogram nothing was observed in
    # has no series, so the GIL waits are there with the report after
    # the requests above.

    wanted = ['muru_worker_cpu_seconds_total{app="wsgi-conformance",release="r1",group="default"']

    if support.workers_have_a_gil():
        wanted.append("# TYPE muru_gil_wait_seconds histogram\n")

    deadline = time.monotonic() + 20

    while not all(family in fetch(port, "/metrics")[2].decode() for family in wanted):
        assert time.monotonic() < deadline, "no worker signals in the run's metrics"
        time.sleep(0.5)

    # Addresses are relative, so the page works under a proxy's path prefix.

    assert not re.findall(r'(?:href|src|hx-get|action|sse-connect)="/', body.decode())
    assert fetch(port, "/static/uplot.min.js")[0] == 200
