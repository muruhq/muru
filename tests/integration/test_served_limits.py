"""Limits a release ships for the requests it serves (design
specification sections 3.3 and 4.6).

A release, its requests rules and a worker group ask for the largest
body and the request timeouts of what they serve. A route's, an
application's and a virtual host's `limits` and the daemon's are caps on
what they ask (issue 1153). A development run gives the project what
it asks, under the caps of its options.
"""

from __future__ import annotations

import http.client
import json
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Iterator
from pathlib import Path

import pytest
from support import server as support
from support.daemon import Daemon, start_daemon

APPS = support.ROOT / "tests" / "fixtures" / "apps"


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Daemon]:
    started = start_daemon(tmp_path)

    try:
        yield started
    finally:
        started.stop()


def apply(daemon: Daemon, path: Path) -> subprocess.CompletedProcess[str]:
    return daemon.muructl("apply", "-f", str(path), check=False)


def post(port: int, path: str, size: int, host: str | None = None) -> tuple[int, str]:
    """The status and the body of the answer to a POST of `size` bytes."""

    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

    try:
        headers = {"Host": host} if host else {}
        connection.request("POST", path, body=b"x" * size, headers=headers)
        response = connection.getresponse()
        return response.status, response.read().decode(errors="replace")
    finally:
        connection.close()


def wait_until(check: Callable[[], bool], what: str, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout

    while not check():
        assert time.monotonic() < deadline, f"timed out waiting for {what}"
        time.sleep(0.1)


def body_limit(daemon: Daemon, host: str) -> int:
    environ = json.loads(daemon.request("/info", host=host).body)["environ"]
    return int(environ["muru.max_body_size"])


def test_a_release_asks_and_the_operators_limits_cap_it(daemon: Daemon, tmp_path: Path) -> None:
    config = tmp_path / "site.toml"

    # The file is default's by its key, so muructl app set may change the
    # application's settings below.

    config.write_text(
        f"""deployment = 'default'

[app.echo.release.r1]
source = '{APPS}'
python = '{sys.executable}'
entrypoint = 'plain_wsgi:application'
processes = 1
max_body_size = "2KB"
websocket_max_message_size = "2MB"
timeouts = {{ request_deadline = "1s" }}

[app.echo.release.r1.groups.slow]
paths = ["/sleep"]
processes = 1
timeouts = {{ queue_timeout = "4s" }}

[app.echo.release.r1.mounts.up]
path = "/up"
entrypoint = 'plain_wsgi:application'

[[app.echo.release.r1.requests]]
paths = ["/sleep"]
timeouts = {{ request_deadline = "20s" }}

[[app.echo.release.r1.requests]]
paths = ["/up", "/echo"]
max_body_size = "1MB"

[host.site]
names = ["site.test"]

[host.site.limits]
max_body_size = "8KB"
request_deadline = "30s"
queue_timeout = "3s"
websocket_max_message_size = "1MB"

[[route]]
host = "site"
app = "echo"

[[route]]
host = "site"
path = "/up"
app = "echo"
limits = {{ max_body_size = "1MB" }}
"""
    )
    applied = apply(daemon, config)
    assert applied.returncode == 0, applied.stdout + applied.stderr
    daemon.wait_for_routing("echo")
    site = "site.test"

    # The release has the body limit it asks for, under the host's cap.
    # Its rule asks for 1MB: by the route with a cap of its own it has
    # it, and by the other it is lowered to the host's, which the 413
    # names.

    assert body_limit(daemon, site) == 2048
    assert post(daemon.port, "/", 4096, site)[0] == 413
    assert post(daemon.port, "/up/echo", 16384, site)[0] == 200
    assert post(daemon.port, "/echo", 4096, site)[0] == 200
    status, page = post(daemon.port, "/echo", 16384, site)
    assert status == 413
    assert "The limit is the cap of the virtual host's limits." in page, page

    # So with its deadline: the one second it asks for, where the host
    # allows thirty, and twenty for the requests its rule covers.

    assert daemon.request("/busy?seconds=2", host=site).status == 504
    assert daemon.request("/sleep?seconds=2", host=site).status == 200

    # The effective configuration says where each limit comes from, and
    # it and the release say what a cap lowered.

    effective = daemon.muructl("deployment", "show", "--effective").stdout
    lowered = [
        "/up /echo asks for max_body_size 1MB; lowered to the cap of 8KB (host site's limits)",
        "group slow asks for queue_timeout 4s; lowered to the cap of 3s (host site's limits)",
        "the release asks for websocket_max_message_size 2MB; lowered to the cap of 1MB (host "
        "site's limits)",
    ]

    for line in [
        "echo@r1: max_body_size = 2KB (the release)",
        "echo@r1: timeouts.request_deadline = 1s (the release)",
        "echo@r1 group slow: timeouts.queue_timeout = 4s (the worker group)",
        "echo@r1 requests /sleep: timeouts.request_deadline = 20s (the requests rule)",
        "echo@r1 requests /up /echo: max_body_size = 1MB (the requests rule)",
        "route site /: max_body_size = 2KB (release echo@r1)",
        "route site /: timeouts.request_deadline = 1s (release echo@r1)",
        "route site /: timeouts.queue_timeout = 3s (default 5s; lowered to the cap of host "
        "site's limits)",
        "route site /up: max_body_size = 2KB (release echo@r1)",
        "echo@r1: websocket_max_message_size = 2MB (the release)",
        "route site /: websocket_max_message_size = 1MB (release echo@r1 asks 2MB; lowered to the "
        "cap of host site's limits)",
        *(f"echo@r1: {line}" for line in lowered),
    ]:
        assert line in effective, f"{line!r} missing from:\n{effective}"

    shown = daemon.muructl("release", "show", "echo@r1").stdout

    for line in lowered:
        assert line in shown, shown

    # The application's own cap is the operator's, set without a
    # release, and holds for the release that is serving.

    said = daemon.muructl("app", "set", "echo", "--limit", "max_body_size=1KB").stdout
    assert "echo's limits cap what its releases ask, those serving now included" in said, said
    wait_until(lambda: body_limit(daemon, site) == 1024, "the application's cap")
    shown = daemon.muructl("release", "show", "echo@r1").stdout
    assert (
        "the release asks for max_body_size 2KB; lowered to the cap of 1KB (application echo's "
        "limits)" in shown
    ), shown
    assert "limits.max_body_size" in daemon.muructl("app", "show", "echo").stdout
    daemon.muructl("app", "unset", "echo", "limits")
    wait_until(lambda: body_limit(daemon, site) == 2048, "the cap to go")

    # The export writes the keys back, and the same file changes nothing.

    exported = daemon.muructl("deployment", "export").stdout
    assert 'max_body_size = "2KB"' in exported and 'request_deadline = "1s"' in exported
    assert "[host.site.limits]" in exported, exported
    again = apply(daemon, config)
    assert again.returncode == 0, again.stdout + again.stderr
    assert "deploy" not in again.stdout, again.stdout

    # The keys are checked, and a recorded release is not changed by them.

    config.write_text(config.read_text().replace('max_body_size = "2KB"', 'max_body_size = "4KB"'))
    refused = apply(daemon, config)
    assert refused.returncode != 0
    assert "already exists with different settings (request limits" in (
        refused.stdout + refused.stderr
    )
    config.write_text(
        config.read_text()
        .replace("[app.echo.release.r1", "[app.echo.release.r2")
        .replace('request_deadline = "20s"', 'request_deadline = "0s"')
    )
    refused = apply(daemon, config)
    assert refused.returncode != 0
    assert "requests rule for /sleep: timeouts.request_deadline must be more than 0" in (
        refused.stdout + refused.stderr
    )

    # A deploy and its dry run say what the release asks that a cap
    # lowers, here the daemon's own.

    project = tmp_path / "project"
    project.mkdir()
    shutil.copy(support.FIXTURES / "plain_wsgi.py", project / "app.py")
    (project / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'app:application'\nmax_body_size = '200MB'\n"
    )
    asks = (
        "the release asks for max_body_size 200MB; lowered to the cap of 100MB (the daemon's "
        "[limits])"
    )
    deploy = ["deploy", "big", str(project), "--python", sys.executable]
    assert f"  {asks}" in daemon.muructl(*deploy, "--dry-run").stdout
    assert f"muru: warning: {asks}" in daemon.muructl(*deploy).stderr

    # A route's old keys are no keys now.

    config.write_text(
        config.read_text().replace('limits = { max_body_size = "1MB" }', "")
        + 'max_body_size = "1MB"\n'
    )
    refused = apply(daemon, config)
    assert refused.returncode != 0
    assert "max_body_size" in refused.stdout + refused.stderr


def test_a_run_gives_the_project_what_it_asks_under_the_caps_of_its_options(
    tmp_path: Path,
) -> None:
    project = tmp_path / "project"
    project.mkdir()
    shutil.copy(support.FIXTURES / "plain_wsgi.py", project / "app.py")
    (project / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'app:application'\nmax_body_size = '200MB'\n"
        "timeouts = { request_deadline = '1s' }\n\n"
        "[[tool.muru.requests]]\npaths = ['/echo']\nmax_body_size = '2KB'\n"
    )
    asks = "the project asks for max_body_size 200MB; lowered to the cap of"
    server = support.start(str(project), workers=1, threads=2, chdir=None)

    try:
        # What the project asks is what a request has, lowered to the
        # built-in cap, which the start says with what raises it.

        environ = json.loads(server.get("/info").body)["environ"]
        assert environ["muru.max_body_size"] == 100 * 1024 * 1024
        assert f"warning: {asks} 100MB (raise it with --max-body-size" in server.log()
        assert post(server.port, "/echo", 4096)[0] == 413
        assert server.get("/busy?seconds=2").status == 504
    finally:
        server.stop()

    # The options are caps: one raises what the project may have and
    # never gives a request more than was asked for, and one lowers it.

    flagged = support.start(
        str(project),
        workers=1,
        threads=2,
        chdir=None,
        args=["--max-body-size", "1GB", "--timeout", "deadline=500ms"],
    )

    try:
        environ = json.loads(flagged.get("/info").body)["environ"]
        assert environ["muru.max_body_size"] == 200 * 1024 * 1024
        assert asks not in flagged.log()
        assert (
            "warning: the project asks for request_deadline 1s; lowered to the cap of 500ms "
            "(raise it with --timeout deadline=" in flagged.log()
        )
        assert post(flagged.port, "/echo", 4096)[0] == 413
        status = flagged.get("/busy?seconds=0.8")
        assert status.status == 504
        assert "The deadline is the cap of --timeout deadline=" in status.body.decode()
    finally:
        flagged.stop()

    # [run.limits] in muru.local.toml is the same cap, beneath the
    # options, and the report shows the caps and what they lower.

    (project / "muru.local.toml").write_text("[run.limits]\nmax_body_size = '50MB'\n")
    report = subprocess.run(
        [str(support.muructl_path()), "run", "--print-config", "--timeout", "queue=2s"],
        cwd=project,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    assert (
        "# The caps on what the application asks for a request: max_body_size 50MB "
        "([run.limits]), queue_timeout 2s (--timeout), request_deadline 600s (default)"
    ) in report, report
    assert f"# {asks} 50MB (raise it with --max-body-size" in report, report

    # The project's own run table takes no caps.

    (project / "muru.local.toml").unlink()
    (project / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'app:application'\n\n"
        "[tool.muru.run.limits]\nmax_body_size = '50MB'\n"
    )
    refused = subprocess.run(
        [str(support.muructl_path()), "run", "--print-config"],
        cwd=project,
        capture_output=True,
        text=True,
        check=False,
    )
    assert refused.returncode != 0
    assert "limits" in refused.stderr, refused.stderr


def test_the_admin_api_gives_the_caps_in_force(tmp_path: Path) -> None:
    """Issue 1255: the status, an application and a deploy's plan carry the
    caps, each with the layer it comes from."""

    daemon = start_daemon(
        tmp_path, config_extra='[limits]\nmax_body_size = "100MB"\nrequest_deadline = "5m"\n'
    )
    node = "the daemon's [limits]"

    def caps(document: dict[str, object], field: str) -> dict[tuple[str, str, str], dict[str, str]]:
        listed = document[field]
        assert isinstance(listed, list)
        return {(cap["key"], cap["host"], cap["path"]): cap for cap in listed}

    def by_default(found: dict[tuple[str, str, str], dict[str, str]]) -> dict[str, tuple[str, str]]:
        return {
            key: (cap["text"], cap["from"]) for (key, host, _), cap in found.items() if not host
        }

    built_in = {
        "queue_timeout": ("30s", "built-in"),
        "body_idle_timeout": ("5m", "built-in"),
        "response_idle_timeout": ("5m", "built-in"),
        "websocket_max_message_size": ("64MB", "built-in"),
    }
    of_node = {
        "max_body_size": ("100MB", node),
        "request_deadline": ("5m", node),
        **built_in,
    }

    try:
        # The node's: every key, the daemon's where its table states it.

        status = json.loads(daemon.muructl("status", "--json").stdout)
        assert by_default(caps(status, "caps")) == of_node, status
        assert caps(status, "caps")["request_deadline", "", ""]["value"] == 300_000
        shown = daemon.muructl("status").stdout
        assert "caps     max_body_size 100MB (daemon), queue_timeout 30s (built-in)" in shown, shown

        # A plan for an application not yet created carries the node's,
        # though the release asks for nothing a cap lowers.

        project = tmp_path / "project"
        project.mkdir()
        shutil.copy(support.FIXTURES / "plain_wsgi.py", project / "app.py")
        (project / "pyproject.toml").write_text("[tool.muru]\nentrypoint = 'app:application'\n")
        deploy = ["deploy", "demo", str(project), "--python", sys.executable]
        plan = json.loads(daemon.muructl(*deploy, "--dry-run", "--json").stdout)
        assert plan["lowered"] == [], plan
        assert by_default(caps(plan, "caps_in_force")) == of_node, plan
        assert f"    request_deadline 5m ({node})" in daemon.muructl(*deploy, "--dry-run").stdout

        # An application's own cap, a host's and a route's are each
        # given where they are in force: the host's body cap is not,
        # since the application states one.

        daemon.muructl(*deploy)
        daemon.muructl("app", "set", "demo", "--limit", "max_body_size=50MB")
        config = tmp_path / "site.toml"
        config.write_text(
            """deployment = 'default'

[host.site]
names = ["site.test"]
limits = { max_body_size = "20MB", queue_timeout = "2s" }

[[route]]
host = "site"
app = "demo"

[[route]]
host = "site"
path = "/up"
app = "demo"
limits = { max_body_size = "1GB", request_deadline = "10s" }
"""
        )
        applied = apply(daemon, config)
        assert applied.returncode == 0, applied.stdout + applied.stderr

        app = json.loads(daemon.muructl("app", "show", "demo", "--json").stdout)
        assert app["limits"] == {"max_body_size": 50 * 1024 * 1024}, app
        found = caps(app, "caps_in_force")
        assert by_default(found) == {**of_node, "max_body_size": ("50MB", "the application")}, app
        specific = {key: (cap["text"], cap["from"]) for key, cap in found.items() if key[1]}
        assert specific == {
            ("queue_timeout", "site", ""): ("2s", "host site"),
            ("max_body_size", "site", "/up"): ("100MB", node),
            ("request_deadline", "site", "/up"): ("10s", "route site/up"),
        }, app

        shown = daemon.muructl("app", "show", "demo").stdout
        assert "  max_body_size 50MB (the application)" in shown, shown
        assert "  request_deadline 10s by route site/up (route site/up)" in shown, shown
        plan = json.loads(daemon.muructl(*deploy, "--dry-run", "--json").stdout)
        assert caps(plan, "caps_in_force") == found, plan
    finally:
        daemon.stop()
