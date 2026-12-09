"""Environment builds under the daemon (design specification section 8.2):
a source with a lock and no .venv gets an environment of its own in the
state directory, built before the release starts and recorded with it; the
build mode and a failed build."""

from __future__ import annotations

import json
import re
import subprocess
import sys
import zipfile
from pathlib import Path

import pytest
from support import provisioning as prov
from support.daemon import Daemon, start_daemon

TIMED = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z ")


@pytest.fixture
def offline_daemon(tmp_path: Path):
    """A daemon with the network off limits and a wheel directory holding
    the runtime library for this interpreter."""

    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra=f"\n[tools]\noffline = true\nwheel_dir = '{wheels}'\n",
        env={"MURU_OFFLINE": "1", "UV_NO_GROUP": ""},
    )

    try:
        yield daemon
    finally:
        daemon.stop()


def test_a_source_with_a_lock_and_no_venv_is_built_before_it_starts(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    daemon = offline_daemon
    source = prov.locked_project(tmp_path / "hello")
    environment = tmp_path / "daemon" / "state" / "envs" / "hello" / "r1"

    assert daemon.deploy("hello", source) == "muru: release hello@r1 is ready and serving"
    assert daemon.get("/").status == 200
    assert (environment / "bin" / "python").is_file()
    assert not (source / ".venv").exists(), "the source is left alone"

    shown = daemon.muructl("release", "show", "hello@r1").stdout
    assert f"environment  {environment} (built, build.when = auto)" in shown
    python_line = next(line for line in shown.splitlines() if line.startswith("python"))
    assert f"(3.{sys.version_info[1]}." in python_line, "the interpreter the build used, probed"

    events = [kind for kind in daemon.events() if kind.startswith("release.")]
    assert (
        events.index("release.building")
        < events.index("release.built")
        < events.index("release.ready")
    )

    log_file = tmp_path / "daemon" / "logs" / "apps" / "hello" / "r1.log"
    log = log_file.read_text()
    assert "[build] uv sync --frozen --python " in log
    assert "--no-dev --no-build --compile-bytecode" in log

    # Every line of the release's log has the full time in front, the
    # build's and a command's as well as the relay's (issue 605), and
    # muructl logs shows each with it.

    daemon.muructl("exec", "hello", "--", "python", "-c", "print('from a command')")
    log = log_file.read_text()
    assert "[command exec] from a command" in log
    assert "[command exec] exited with status 0" in log
    untimed = [line for line in log.splitlines() if not TIMED.match(line)]
    assert not untimed, untimed

    shown = daemon.muructl("logs", "hello@r1", "--lines", "1000").stdout.splitlines()
    assert any("[build] uv sync" in line for line in shown), shown
    untimed = [line for line in shown if not TIMED.match(line)]
    assert not untimed, untimed


def test_an_environment_is_hard_linked_from_the_daemons_uv_cache(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    # Issue 1268: a file the environment and the cache both hold is one
    # file, so the cache listing knows what only the cache holds. The
    # dependency is a wheel beside the project, which needs no network.

    wheel = tmp_path / "dep-1.0-py3-none-any.whl"
    record = "dep.py,,\ndep-1.0.dist-info/METADATA,,\ndep-1.0.dist-info/WHEEL,,\n"

    with zipfile.ZipFile(wheel, "w") as archive:
        archive.writestr("dep.py", "VALUE = 1\n" * 4096)
        archive.writestr(
            "dep-1.0.dist-info/METADATA", "Metadata-Version: 2.1\nName: dep\nVersion: 1.0\n"
        )
        archive.writestr(
            "dep-1.0.dist-info/WHEEL",
            "Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
        )
        archive.writestr("dep-1.0.dist-info/RECORD", record + "dep-1.0.dist-info/RECORD,,\n")

    source = prov.project(tmp_path / "hello")
    text = (source / "pyproject.toml").read_text()
    (source / "pyproject.toml").write_text(
        text.replace("requires-python", "dependencies = ['dep']\nrequires-python")
        + f"\n[tool.uv.sources]\ndep = {{ path = '{wheel}' }}\n"
    )
    subprocess.run(["uv", "lock", "--offline", "--project", str(source)], check=True)

    daemon = offline_daemon
    assert daemon.deploy("hello", source) == "muru: release hello@r1 is ready and serving"
    environment = tmp_path / "daemon" / "state" / "envs" / "hello" / "r1"
    installed = next(environment.glob("lib/python*/site-packages/dep.py"))
    assert installed.stat().st_nlink >= 2, "the environment's file is the cache's"

    listed = json.loads(daemon.muructl("cache", "list", "daemon", "--json").stdout)
    cache = next(item for item in listed["daemon"]["entries"] if item["kind"] == "uv_cache")
    assert cache["size"] - cache["only"] >= installed.stat().st_size, cache


def test_the_wheel_directory_may_come_from_the_environment(tmp_path: Path) -> None:
    """With no `wheel_dir` in its `[tools]` table the daemon takes
    MURU_WHEEL_DIR, as `muructl run` does, for the runtime library."""

    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra="\n[tools]\noffline = true\n",
        env={"MURU_OFFLINE": "1", "UV_NO_GROUP": "", "MURU_WHEEL_DIR": str(wheels)},
    )

    try:
        source = prov.locked_project(tmp_path / "hello")
        assert daemon.deploy("hello", source) == "muru: release hello@r1 is ready and serving"
        assert daemon.get("/").status == 200
    finally:
        daemon.stop()


def test_never_runs_on_what_is_there(offline_daemon: Daemon, tmp_path: Path) -> None:
    daemon = offline_daemon
    source = prov.locked_project(tmp_path / "hello")

    assert (
        daemon.deploy("hello", source, "--build", "never")
        == "muru: release hello@r1 is ready and serving"
    )
    assert not (tmp_path / "daemon" / "state" / "envs").exists()

    shown = daemon.muructl("release", "show", "hello@r1").stdout
    assert "environment" not in shown
    assert f"python       {sys.executable}" in shown or "python       " in shown


def test_a_broken_lock_fails_the_release_with_the_build_output(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    daemon = offline_daemon
    source = prov.locked_project(tmp_path / "hello")
    (source / "uv.lock").write_text("this is not a lock\n")

    completed = daemon.muructl(
        "deploy", "hello", str(source), "--python", sys.executable, check=False
    )
    assert completed.returncode != 0
    assert "failed" in (completed.stdout + completed.stderr).lower()

    releases = daemon.releases("hello")
    assert [(release["release"], release["state"]) for release in releases] == [
        ("hello@r1", "failed")
    ]
    assert "release.build_failed" in daemon.events()

    log = (tmp_path / "daemon" / "logs" / "apps" / "hello" / "r1.log").read_text()
    assert "[build]" in log
