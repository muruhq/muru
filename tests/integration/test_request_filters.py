"""Request filters an operator defines (design specification section 11.2,
issue 1422): the access log's lists and the lists of a stream name them,
a name that nothing defines stops nothing and takes effect once something
defines it, and `muructl filters` shows what there is.
"""

from __future__ import annotations

import json
import sys
import time
from collections.abc import Callable
from pathlib import Path

import test_serve
from support.daemon import SHOP, start_daemon
from test_request_stream import Following

PROBES = "\n[[request_filter]]\nname = 'probes'\npaths = ['/healthz']\n"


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
