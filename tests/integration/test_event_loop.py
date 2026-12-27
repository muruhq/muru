"""The event loop a worker runs on (issue 1446, design specification
section 6.6): asyncio's or uvloop's, for a release or for one of its worker
groups, and what happens where uvloop is asked for and is not installed.

That ASGI, WebSocket and gRPC applications behave the same on either is for
the tests of each, which run on both.
"""

from __future__ import annotations

import subprocess
import sys
from collections.abc import Iterator, Sequence
from contextlib import contextmanager
from pathlib import Path

import pytest
from support import server as support
from support.daemon import start_daemon

ASGI = """\
import asyncio
{first}


async def application(scope, receive, send):
    if scope["type"] == "lifespan":
        while (await receive())["type"] != "lifespan.shutdown":
            await send({{"type": "lifespan.startup.complete"}})

        await send({{"type": "lifespan.shutdown.complete"}})
        return

    kind = type(asyncio.get_running_loop())
    name = f"{{kind.__module__.partition('.')[0]}} {{kind.__name__}}"
    await send({{"type": "http.response.start", "status": 200, "headers": []}})
    await send({{"type": "http.response.body", "body": name.encode()}})
"""

WSGI = """\
def application(environ, start_response):
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [b"no loop"]
"""

POLICY = """\
import warnings


class Own(asyncio.SelectorEventLoop):
    pass


class Policy(asyncio.DefaultEventLoopPolicy):
    def new_event_loop(self):
        return Own()


asyncio.set_event_loop_policy(Policy())
"""

MISSING = 'loop = "uvloop" needs the uvloop package in the project\'s environment'


def project(
    directory: Path,
    app: str = ASGI,
    first: str = "",
    settings: str = "",
    installed: bool = True,
) -> Path:
    """A project whose application answers with the loop it runs on; one
    with uvloop not `installed` cannot import it."""

    directory.mkdir(exist_ok=True)
    (directory / "app.py").write_text(app.format(first=first) if app is ASGI else app)
    (directory / "pyproject.toml").write_text(
        f"[tool.muru]\nentrypoint = 'app:application'\nprocesses = 1\n{settings}\n"
    )

    if installed:
        support.loop_args("uvloop")
    else:
        (directory / "uvloop.py").write_text("raise ImportError(\"No module named 'uvloop'\")\n")

    return directory


@contextmanager
def running(source: Path, *args: str) -> Iterator[support.Server]:
    """The project under `muructl run`, stopped at the end."""

    server = support.start(str(source), workers=None, threads=None, chdir=None, args=args)

    try:
        yield server
    finally:
        server.stop()


def loop_of(server: support.Server, path: str = "/") -> str:
    """The package of the loop that answers a path."""

    return server.get(path).body.decode().split()[0]


REPORTS = "[tool.muru.groups.reports]\npaths = ['/reports']\nprocesses = 1\n"


@pytest.mark.parametrize("preload", ["true", "false"])
def test_each_group_runs_on_its_own_loop(tmp_path: Path, preload: str) -> None:
    source = project(tmp_path / "site", settings=f"{REPORTS}loop = 'uvloop'\n")

    with running(source, "--preload", preload) as server:
        assert (loop_of(server), loop_of(server, "/reports")) == ("asyncio", "uvloop")

    # A group's own is over the flag, and the flag over the project's.

    source = project(tmp_path / "site", settings=f"loop = 'uvloop'\n{REPORTS}")

    with running(source, "--preload", preload) as server:
        assert (loop_of(server), loop_of(server, "/reports")) == ("uvloop", "uvloop")

    with running(source, "--preload", preload, "--loop", "asyncio") as server:
        assert (loop_of(server), loop_of(server, "/reports")) == ("asyncio", "asyncio")


def test_a_policy_of_the_applications_own_is_for_asyncio(tmp_path: Path) -> None:
    source = project(tmp_path / "site", first=POLICY)

    with running(source) as server:
        assert server.get("/").body == b"app Own"

    with running(source, "--loop", "uvloop") as server:
        assert loop_of(server) == "uvloop"


@pytest.mark.parametrize("args", [(), ("--preload", "false")], ids=["preloaded", "per-worker"])
def test_a_policys_loop_that_a_worker_could_not_wake_fails_the_release(
    tmp_path: Path, args: Sequence[str]
) -> None:
    # Issue 1488: requests that wait for a message would wait for ever.

    blind = "    def add_reader(self, fd, callback, *args):\n        raise NotImplementedError\n"
    source = project(tmp_path / "site", first=POLICY.replace("    pass\n", blind, 1))

    with pytest.raises(RuntimeError) as failed, running(source, *args):
        pass

    assert "the event loop app.Own" in str(failed.value), failed.value
    assert "does not support add_reader()" in str(failed.value)


@pytest.mark.parametrize("args", [(), ("--preload", "false")], ids=["preloaded", "per-worker"])
def test_a_release_without_uvloop_fails_and_says_what_to_install(
    tmp_path: Path, args: Sequence[str]
) -> None:
    source = project(tmp_path / "site", settings="loop = 'uvloop'", installed=False)

    with pytest.raises(RuntimeError) as failed, running(source, *args):
        pass

    assert MISSING in str(failed.value), failed.value
    assert "add it to the project's dependencies" in str(failed.value)


def test_a_wsgi_application_takes_the_setting_and_needs_no_uvloop(tmp_path: Path) -> None:
    source = project(tmp_path / "site", WSGI, settings="loop = 'uvloop'", installed=False)

    with running(source) as server:
        assert server.get("/").body == b"no loop"
        assert "uvloop" not in server.log()


def test_an_optional_group_without_uvloop_leaves_the_release_serving(tmp_path: Path) -> None:
    source = project(
        tmp_path / "site",
        settings=f"{REPORTS}optional = true\nloop = 'uvloop'\n",
        installed=False,
    )

    with running(source) as server:
        assert loop_of(server) == "asyncio"
        assert server.wait_for_log(MISSING)
        assert loop_of(server) == "asyncio"


def test_an_unknown_loop_is_refused(tmp_path: Path) -> None:
    with (
        pytest.raises(RuntimeError, match="asyncio"),
        running(project(tmp_path / "site", settings="loop = 'auto'")),
    ):
        pass

    with (
        pytest.raises(RuntimeError, match="asyncio"),
        running(project(tmp_path / "other"), "--loop", "auto"),
    ):
        pass


def test_the_check_command_looks_for_uvloop_where_it_is_needed(tmp_path: Path) -> None:
    def check(source: Path) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(support.muructl_path()), "check", str(source), "--python", sys.executable],
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )

    setting = "loop = 'uvloop'"
    checked = check(project(tmp_path / "with", settings=setting))
    assert checked.returncode == 0, checked.stdout + checked.stderr

    checked = check(project(tmp_path / "without", settings=setting, installed=False))
    assert checked.returncode != 0, checked.stdout
    assert MISSING in checked.stdout + checked.stderr

    checked = check(project(tmp_path / "wsgi", WSGI, settings=setting, installed=False))
    assert checked.returncode == 0, checked.stdout + checked.stderr


def test_the_daemon_deploys_records_and_compares_the_loop(tmp_path: Path) -> None:
    source = project(tmp_path / "site")
    daemon = start_daemon(tmp_path)

    try:
        assert daemon.deploy("site", source, "--loop", "uvloop") == (
            "muru: release site@r1 is ready and serving"
        )
        assert daemon.get("/").body.startswith(b"uvloop")
        planned = daemon.muructl(
            "deploy", "site", str(source), "--python", sys.executable, "--dry-run"
        ).stdout
        assert ["loop", "=", "asyncio", "(default)"] in [
            line.split() for line in planned.splitlines()
        ], planned

        # The export states it, so the file applies with no change, and
        # one that names another loop is another release.

        exported = daemon.muructl("deployment", "export").stdout
        assert 'loop = "uvloop"' in exported, exported
        config = tmp_path / "site.toml"
        config.write_text(exported)
        assert "no changes" in daemon.muructl("apply", "-f", str(config)).stdout
        config.write_text(exported.replace('loop = "uvloop"', 'loop = "asyncio"'))
        refused = daemon.muructl("apply", "-f", str(config), check=False)
        said = refused.stdout + refused.stderr
        assert "(loop asyncio, recorded uvloop)" in said, said

        # A release that needs uvloop and has none takes no traffic.

        broken = project(tmp_path / "broken", settings="loop = 'uvloop'", installed=False)

        for preload in ("true", "false"):
            failed = daemon.muructl(
                "deploy",
                "site",
                str(broken),
                "--python",
                sys.executable,
                "--preload",
                preload,
                check=False,
            )
            assert failed.returncode != 0
            assert MISSING in failed.stderr, failed.stderr
            assert daemon.get("/").body.startswith(b"uvloop")
    finally:
        daemon.stop()
