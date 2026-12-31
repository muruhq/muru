"""The GIL switch interval (issue 533, design specification section 6.4):
the application's or a worker group's `switch_interval` is in force in its
workers, whichever way they load the application, and one the application's
own code sets holds over it."""

from __future__ import annotations

import json
from collections.abc import Iterator, Sequence
from contextlib import contextmanager
from pathlib import Path

import pytest
from support import server as support

APP = """\
import json
import sys
from collections.abc import Callable, Iterable

{first}


def application(environ: dict, start_response: Callable) -> Iterable[bytes]:
    start_response("200 OK", [("Content-Type", "application/json")])
    return [json.dumps(round(sys.getswitchinterval() * 1e6)).encode()]
"""

HOOKS = """\
import sys


def post_fork(context: object) -> None:
    sys.setswitchinterval(0.003)
"""


def project(directory: Path, first: str = "", settings: str = "") -> Path:
    """A project with a worker group of its own interval, whose
    application answers with the microseconds in force."""

    (directory / "app.py").write_text(APP.format(first=first))
    (directory / "pyproject.toml").write_text(
        f"[tool.muru]\nentrypoint = 'app:application'\nswitch_interval = '2ms'\n{settings}\n"
        "[tool.muru.groups.reports]\npaths = ['/reports']\nprocesses = 1\n"
        "switch_interval = '0.5ms'\n"
    )
    return directory


@contextmanager
def running(source: Path, args: Sequence[str] = ()) -> Iterator[support.Server]:
    """The project under `muructl run`, stopped at the end."""

    server = support.start(str(source), chdir=None, args=args)

    try:
        yield server
    finally:
        server.stop()


def intervals(server: support.Server) -> tuple[int, int]:
    """The interval of the default group and of the reports group."""

    return json.loads(server.get("/").body), json.loads(server.get("/reports").body)


@pytest.mark.parametrize("preload", ["true", "false"])
def test_each_group_runs_with_its_own_interval(tmp_path: Path, preload: str) -> None:
    source = project(tmp_path)

    with running(source, ["--preload", preload]) as server:
        assert intervals(server) == (2000, 500)
        assert "GIL switch interval" not in server.log()

    # The flag is over the project's own, and a group's is over both.

    flag = ["--preload", preload, "--switch-interval", "1.5ms"]

    with running(source, flag) as server:
        assert intervals(server) == (1500, 500)


@pytest.mark.parametrize("preload", ["true", "false"])
def test_one_the_application_sets_holds(tmp_path: Path, preload: str) -> None:
    source = project(tmp_path, first="sys.setswitchinterval(0.001)")

    with running(source, ["--preload", preload]) as server:
        assert intervals(server) == (1000, 1000)

        # Each group says it once, not each of the default group's workers.
        # The lines come through another process than the answers do.

        lines = [
            "the application set the GIL switch interval to 1ms, which holds over "
            f"switch_interval = {configured} of worker group {group}"
            for group, configured in (("default", "2ms"), ("reports", "0.5ms"))
        ]

        for said in lines:
            assert server.wait_for_log(said)

    log = server.log()

    for said in lines:
        assert log.count(said) == 1, log


def test_one_a_post_fork_hook_sets_holds(tmp_path: Path) -> None:
    source = project(tmp_path, settings="hooks = 'app_hooks'")
    (source / "app_hooks.py").write_text(HOOKS)

    with running(source) as server:
        assert intervals(server) == (3000, 3000)


def test_an_interval_under_a_microsecond_is_refused(tmp_path: Path) -> None:
    with pytest.raises(RuntimeError, match="less than a microsecond"):
        support.start(str(project(tmp_path)), chdir=None, args=["--switch-interval", "0"])
