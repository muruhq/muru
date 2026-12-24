"""Request filters (design specification section 11.2, issue 1422), which
an operator, an application's table and a project define: the access log's
lists and the lists of a stream name them, a name that nothing defines
stops nothing and takes effect once something defines it, and `muructl
filters` shows what there is.
"""

from __future__ import annotations

import json
import sys
import time
from collections.abc import Callable
from pathlib import Path

import test_serve
from support import server as support
from support.daemon import SHOP, start_daemon
from test_request_stream import Following

PROBES = "\n[[request_filter]]\nname = 'probes'\npaths = ['/healthz']\n"

ANY = """
def application(environ, start_response):
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [b"ok"]
"""


def write_project(directory: Path, extra: str) -> Path:
    """A project whose application answers every path."""

    directory.mkdir(exist_ok=True)
    (directory / "anyapp.py").write_text(ANY)
    (directory / "pyproject.toml").write_text(
        "[project]\nname = 'shop'\nversion = '1.0.0'\n\n"
        f"[tool.muru]\nentrypoint = 'anyapp:application'\n{extra}"
    )
    return directory


def eventually(check: Callable[[], bool], timeout: float = 15.0) -> bool:
    deadline = time.monotonic() + timeout

    while time.monotonic() < deadline:
        if check():
            return True

        time.sleep(0.1)

    return check()


def written(log: Path) -> list[str]:
    """The target of each record of a file of JSON lines."""

    if not log.is_file():
        return []

    return [json.loads(line)["target"] for line in log.read_text().splitlines()]


def test_a_daemons_filters_follow_its_file_and_what_is_applied(tmp_path: Path) -> None:
    logs = "\n[logs]\naccess_log_exclude = ['probes', 'noise']\n"
    daemon = start_daemon(tmp_path, config_extra=logs)
    config = tmp_path / "muru.toml"
    before = config.read_text()
    log = tmp_path / "logs" / "access.log"

    def recorded() -> list[str]:
        answer = json.loads(daemon.muructl("events", "--json", "-n", "500").stdout)
        prefix = "request_filter."
        return [
            event["type"].removeprefix(prefix)
            for event in answer["events"]
            if event["type"].startswith(prefix)
        ]

    def writes(target: str) -> bool:
        """Whether the log has the request: another that it always writes
        follows it, and is waited for."""

        mark = f"/mark/{time.monotonic_ns()}"
        assert daemon.request(target).status == 200
        assert daemon.request(mark).status == 200
        assert eventually(lambda: mark in written(log)), written(log)
        return target in written(log)

    try:
        assert daemon.deploy("shop", SHOP) == "muru: release shop@r1 is ready and serving"
        assert eventually(lambda: recorded() == ["undefined"] * 2), recorded()
        assert writes("/healthz/before")

        # The check of the file warns of both names, and with the filter
        # in the file of the one that is left.

        missing = "[logs] access_log_exclude names the request filter noise, which is not defined"
        checked = daemon.muructl("daemon", "config", "check", "--strict", check=False)
        assert checked.returncode == 1, checked
        assert checked.stderr.count("access_log_exclude names the request filter") == 2, checked

        config.write_text(before + PROBES)
        checked = daemon.muructl("daemon", "config", "check", "--strict", check=False)
        assert checked.returncode == 1 and missing in checked.stderr, checked
        assert "request filter probes" not in checked.stderr, checked

        # A stream that names it began before it was defined.

        following = Following(
            daemon.run_dir / "admin.sock", "--json", "--any-of", "probes", "--for", "12s"
        )
        reloaded = daemon.muructl("daemon", "reload")
        assert "[[request_filter]]" in reloaded.stdout + reloaded.stderr, reloaded
        assert missing in reloaded.stderr, reloaded
        assert not writes("/healthz/after")

        def streamed() -> bool:
            assert daemon.request("/healthz/streamed").status == 200
            return "/healthz/streamed" in following.targets()

        assert eventually(streamed), following.lines
        assert all(str(target).startswith("/healthz") for target in following.targets())
        following.stop()

        # An applied filter defines the other, and names the file's.

        node = tmp_path / "node.toml"
        node.write_text(
            "deployment = 'node'\n\n[[request_filter]]\nname = 'noise'\n"
            "paths = ['/static']\nnone_of = ['errors']\n"
        )
        applied = daemon.muructl("apply", "-f", str(node))
        assert "request_filter noise" in applied.stdout, applied
        assert not writes("/static/app.js")
        assert eventually(lambda: recorded().count("resolved") == 2), recorded()

        listed = json.loads(daemon.muructl("filters", "--json").stdout)
        noise = next(filter for filter in listed["filters"] if filter["name"] == "noise")
        assert noise["level"] == "node" and noise["path"] == "client", noise
        assert noise["used_by"] == ["[logs] access_log_exclude"], noise
        table = daemon.muructl("filters", "shop").stdout
        assert "paths = ['/static'], none_of = 'errors'" in table, table
        used = daemon.muructl("filters", "--used").stdout
        assert "probes, noise" in used, used

        # The file cannot be taken over by an applied filter of the name.

        taken = tmp_path / "taken.toml"
        taken.write_text("deployment = 'taken'\n" + PROBES)
        refused = daemon.muructl("apply", "-f", str(taken), check=False)
        assert refused.returncode != 0
        assert "the daemon configuration file defines it" in refused.stdout + refused.stderr

        # Pruned, the name is one that nothing defines again, which is
        # warned of and refuses nothing.

        node.write_text("deployment = 'node'\n")
        pruned = daemon.muructl("apply", "-f", str(node), "--prune")
        assert missing in pruned.stdout + pruned.stderr, pruned
        assert writes("/static/again.js")
        listed = daemon.muructl("filters")
        assert missing in listed.stderr and "noise" not in listed.stdout, listed
    finally:
        daemon.stop()


def test_a_rollback_warns_of_a_name_its_application_lacks(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path)

    try:
        daemon.deploy("shop", SHOP)
        daemon.deploy("shop", SHOP)

        table = tmp_path / "app.toml"
        table.write_text("deployment = 'shop'\n\n[app.shop]\naccess_log = ['shop-payments']\n")
        warned = "[app.shop] access_log names the request filter shop-payments, which shop@"
        applied = daemon.muructl("apply", "-f", str(table), check=False)

        if applied.returncode != 0:
            daemon.muructl("apply", "-f", str(table), "--adopt")

        rolled = daemon.muructl("rollback", "shop")
        assert "rolled back to shop@r1" in rolled.stdout, rolled
        assert f"muru: warning: {warned}r1 does not define" in rolled.stderr, rolled
        assert "the log writes none of the requests of shop@r1" in rolled.stderr, rolled

        deployed = daemon.muructl("deploy", "shop", str(SHOP), "--python", sys.executable)
        assert f"{warned}r3 does not define" in deployed.stderr, deployed
    finally:
        daemon.stop()


def test_a_serves_files_define_filters_for_its_lists(tmp_path: Path) -> None:
    operator = tmp_path / "serve.toml"
    operator.write_text(
        "[serve]\naccess_log_exclude = ['quiet', 'missing']\n\n"
        "[[request_filter]]\nname = 'quiet'\npaths = ['/item/*/hidden']\nstatus = 404\n"
    )
    serve = test_serve.start(tmp_path, "--config", str(operator))

    try:
        said = serve.output()
        assert (
            "warning: access_log_exclude names the request filter missing, which is not defined, "
            "so it matches no request; the filters are errors, http-errors, websocket-errors, "
            "slow, quiet" in said
        ), said

        for path in ("/item/1/hidden", "/item/1/shown"):
            assert serve.get(path)[0] == 404

        assert eventually(lambda: "/item/1/shown" in serve.output()), serve.output()
        assert "/item/1/hidden" not in serve.output()
    finally:
        serve.stop()


def test_a_project_defines_filters_that_a_run_and_a_serve_may_replace(tmp_path: Path) -> None:
    project = write_project(
        tmp_path / "shop",
        "\n[tool.muru.run]\naccess_log_exclude = ['polls', 'house']\n"
        "\n[tool.muru.serve]\naccess_log_exclude = ['polls']\n"
        "\n[[tool.muru.request_filter]]\nname = 'polls'\npaths = ['/poll']\n",
    )
    (project / "muru.local.toml").write_text(
        "[[request_filter]]\nname = 'polls'\npaths = ['/local']\n\n"
        "[[request_filter]]\nname = 'house'\npaths = ['/house']\n"
    )
    replaced = "request filter polls: the project's definition is replaced by "
    server = support.start(None, chdir=project, workers=1)

    try:
        # The project's list cannot lean on a filter from outside it, and
        # names this machine's where that takes the place of its own.

        said = server.log()
        assert f"{replaced}muru.local.toml" in said, said
        assert "access_log_exclude names the request filter house, which is not defined" in said
        assert "it is defined outside the project" in said, said

        for path in ("/local", "/house", "/poll"):
            assert server.get(path).status == 200

        assert eventually(lambda: "/poll" in server.log()), server.log()
        written = server.log()
        assert "/house" in written and "/local " not in written, written
    finally:
        server.stop()

    operator = tmp_path / "serve.toml"
    operator.write_text("[[request_filter]]\nname = 'polls'\npaths = ['/operator']\n")
    serve = test_serve.start(tmp_path, "--chdir", str(project), "--config", str(operator), app=None)

    try:
        serve.wait_for(f"{replaced}the serve file {operator}")

        for path in ("/operator", "/poll"):
            assert serve.get(path)[0] == 200

        assert eventually(lambda: "/poll" in serve.output()), serve.output()
        assert "/operator " not in serve.output()
    finally:
        serve.stop()


def test_each_release_brings_its_projects_filters(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path, config_extra="\n")
    config = tmp_path / "muru.toml"
    before = config.read_text()
    log = tmp_path / "logs" / "access.log"
    python = ["--python", sys.executable]
    polls = "\n[[tool.muru.request_filter]]\nname = 'polls'\npaths = ['{}']\n"

    def release(path: str | None) -> str:
        """Deploy a release whose project's `polls` is `path`."""

        shop = write_project(tmp_path / "shop", polls.format(path) if path else "")
        (shop / "muru.deploy.toml").write_text(
            "[app.shop]\naccess_log_exclude = ['polls', 'own']\n\n"
            "[[app.shop.request_filter]]\nname = 'own'\npaths = ['/own']\n"
        )
        plan = daemon.muructl("deploy", *python, "--dry-run", cwd=shop)
        assert "request filter own of shop: defined by [[app.shop.request_filter]]" in plan.stdout
        return daemon.muructl("deploy", *python, cwd=shop).stderr

    def written() -> set[str]:
        """The paths of these that the log has, of a request for each."""

        mark = str(time.monotonic_ns())
        paths = ["/one", "/two", "/own", "/node", "/last"]

        for path in paths:
            assert daemon.request(f"{path}/{mark}").status == 200

        def seen() -> set[str]:
            text = log.read_text() if log.is_file() else ""
            return {path for path in paths if f"{path}/{mark}" in text}

        assert eventually(lambda: "/last" in seen()), log.read_text()
        return seen() - {"/last"}

    missing = "[app.shop] access_log_exclude names the request filter polls, which shop@r3 does"

    try:
        assert "request filter" not in release("/one")
        assert written() == {"/two", "/node"}

        # A stream says what the name means for the release that serves.

        following = Following(
            daemon.run_dir / "admin.sock", "shop", "--json", "--any-of", "polls", "--for", "60s"
        )
        release("/two")
        assert eventually(lambda: written() == {"/one", "/node"})
        assert eventually(
            lambda: any(str(target).startswith("/two") for target in following.targets())
        ), following.lines
        following.stop()

        # One that lacks the filter goes ahead with a warning, and the
        # rollback to one that has it with none.

        assert missing in release(None)
        assert written() == {"/one", "/two", "/node"}
        assert "request filter" not in daemon.muructl("rollback", "shop").stderr
        assert written() == {"/one", "/node"}

        # The node's filter of the name takes its place, and gives it back.

        config.write_text(before + "\n[[request_filter]]\nname = 'polls'\npaths = ['/node']\n")
        note = "request filter polls of shop: the project's definition is"
        by = "the node's request filter of that name"
        checked = daemon.muructl("daemon", "config", "check").stderr
        assert f"{note} replaced by {by}" in checked, checked
        reloaded = daemon.muructl("daemon", "reload").stderr
        assert f"{note} replaced by {by}" in reloaded, reloaded
        assert written() == {"/one", "/two"}
        config.write_text(before)
        reloaded = daemon.muructl("daemon", "reload").stderr
        assert f"{note} in force again, as {by} is gone" in reloaded, reloaded
        assert written() == {"/one", "/node"}

        # The application's own are among its settings, and are listed.

        listed = json.loads(daemon.muructl("filters", "shop", "--json").stdout)
        levels = {filter["name"]: filter["level"] for filter in listed["filters"]}
        assert levels["own"] == "application" and levels["polls"] == "project", listed
        assert "request_filter.own" in daemon.muructl("app", "show", "shop").stdout
        unset = daemon.muructl("app", "unset", "shop", "request_filter.own")
        assert "names the request filter own, which shop@r2 does not define" in unset.stderr, unset
        assert written() == {"/one", "/node", "/own"}
    finally:
        daemon.stop()


STATUS = """
def application(environ, start_response):
    status = environ["PATH_INFO"].split("/")[1]
    start_response(f"{status} Said", [("Content-Type", "text/plain")])
    return [b"said"]
"""


def test_the_two_kinds_of_error_are_told_apart_with_no_filter_defined(tmp_path: Path) -> None:
    (tmp_path / "statusapp.py").write_text(STATUS)
    server = support.start(
        "statusapp:application",
        chdir=tmp_path,
        workers=1,
        args=["--access-log", "http-errors:5xx,slow:30s"],
        env={"MURU_RUN_DIR": str(support.short_dir("muru-rt-"))},
    )
    assert server.wait_for_log("admin socket"), server.log()
    socket = server.admin_socket()
    broken = Following(socket, "--json", "--any-of", "http-errors:5xx", "--mark", "http-errors:4xx")
    marked = Following(
        socket, "--json", "--mark", "errors,http-errors:404,http-errors:4xx,http-errors:5xx"
    )

    try:

        def started() -> bool:
            assert server.get("/500/first").status == 500
            return bool(broken.lines and marked.lines)

        assert eventually(started), server.log()

        for path in ("/200/a", "/403/d", "/404/b", "/503/c"):
            server.get(path)

        assert eventually(lambda: "/503/c" in broken.targets()), broken.lines
        assert eventually(lambda: "/503/c" in marked.targets()), marked.lines
        assert not {"/200/a", "/403/d", "/404/b"} & set(broken.targets())
        marks = {record["target"]: record["marked"] for record in marked.records()}
        assert marks["/200/a"] == []
        assert marks["/403/d"] == ["errors", "http-errors:4xx"]
        assert marks["/404/b"] == ["http-errors:404", "http-errors:4xx"]
        assert marks["/503/c"] == ["errors", "http-errors:5xx"]

        assert eventually(lambda: "/503/c" in server.log()), server.log()
        assert "/404/b" not in server.log() and "/200/a" not in server.log()

        refused = Following(socket, "--any-of", "http-errors:500-503")
        status, said = refused.ended()
        assert status != 0
        assert "one status from 400 to 599" in said and "status key" in said, said
    finally:
        broken.stop()
        marked.stop()
        server.stop()
