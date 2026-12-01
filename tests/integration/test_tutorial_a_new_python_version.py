"""The steps of the tutorial on moving to a new Python version, with its own project.

docs/tutorials/a-new-python-version.md includes the project under
docs/tutorials/code/versions, and this test takes the page's steps with
it: the first release on the interpreter `.python-version` names, a held
release of the same source on another with `--python`, a switch to it, a
rollback, and the other interpreter pinned in `.python-version`, so a
change that breaks a step fails here rather than for a reader.

The page moves from 3.13 to 3.14t. The test moves from the interpreter it
runs on to another, 3.13 or later, that this machine has and that the
checkout has a current extension build for, the other build of the same
version first, with the runtime library for each packaged into a wheel
directory. It is skipped where there is none, as in CI, whose jobs build
the extension for one interpreter each.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

import pytest
from support import provisioning as prov
from support import server as support
from support.daemon import Daemon, start_daemon

CODE = support.ROOT / "docs" / "tutorials" / "code" / "versions"
NO_DOWNLOADS = {"UV_PYTHON_DOWNLOADS": "never", "UV_NO_GROUP": "", "UV_NO_PROGRESS": "1"}


def request(abi: str) -> str:
    """The request for an ABI tag as the tutorial writes one: 3.15t for
    cp315t, and 3.15 for cp315, which Muru takes as the build with the
    GIL."""

    version = f"{abi[2]}.{abi[3:].rstrip('t')}"
    return f"{version}t" if abi.endswith("t") else version


def current(abi: str) -> bool:
    """Whether uv finds an interpreter for the ABI tag on this machine, and
    the checkout's extension built for it is of this interpreter's
    version, not a build left from an earlier one."""

    from muru import _native

    # uv itself may find a free-threaded build for a bare version, so the
    # build with the GIL is named to it.

    asked = request(abi)
    asked = asked if asked.endswith("t") else f"{asked}+gil"

    found = subprocess.run(
        ["uv", "python", "find", asked, "--no-project"],
        capture_output=True,
        text=True,
        env={**os.environ, **NO_DOWNLOADS},
    )

    if found.returncode != 0:
        return False

    probed = subprocess.run(
        [found.stdout.strip(), "-c", "from muru import _native; print(_native.version())"],
        capture_output=True,
        text=True,
        env={**os.environ, "PYTHONPATH": str(prov.PYTHON_SOURCES.parent)},
    )
    return probed.returncode == 0 and probed.stdout.strip() == _native.version()


def other_interpreter() -> tuple[str, Path]:
    """Another interpreter's ABI tag and the checkout's extension built for
    it, the other build of this version before any other version."""

    builds: dict[str, Path] = {}

    for path in prov.PYTHON_SOURCES.glob("_native.cpython-*.so"):
        match = re.match(r"_native\.cpython-3(\d+)(t?)-", path.name)

        if match and int(match.group(1)) >= 13:
            builds[f"cp3{match.group(1)}{match.group(2)}"] = path

    this = prov.abi_tag()
    twin = this[:-1] if this.endswith("t") else this + "t"
    others = sorted((abi for abi in builds if abi != this), key=lambda abi: abi != twin)

    for abi in others:
        if current(abi):
            return abi, builds[abi]

    pytest.skip(
        "needs a second interpreter, 3.13 or later, with a current build of the extension "
        "in the checkout, as maturin develop in an environment on it makes"
    )


def page(daemon: Daemon, headers: dict[str, str] | None = None) -> str:
    """What the application answers, from its serving release unless
    `headers` preview another."""

    return daemon.request("/", headers=headers).body.decode()


def runs_on(daemon: Daemon, release: str, abi: str, requested: str) -> bool:
    """Whether `release show` names an interpreter of the ABI tag, with
    the request from where it is said to come from."""

    shown = daemon.muructl("release", "show", release).stdout
    line = next(line for line in shown.splitlines() if line.startswith("python"))
    return bool(re.search(rf", {abi}[,)].* from {re.escape(requested)}$", line))


def gil(abi: str) -> str:
    return "The GIL is disabled" if abi.endswith("t") else "The GIL is enabled"


def version(abi: str) -> str:
    return f"Python {abi[2]}.{abi[3:].rstrip('t')}."


def test_the_new_python_version_tutorial(tmp_path: Path) -> None:
    if shutil.which("uv") is None:
        pytest.skip("uv is needed to find interpreters and build environments")

    if sys.version_info < (3, 13):
        pytest.skip("the tutorial's application needs Python 3.13 or later")

    first = prov.abi_tag()
    second, extension = other_interpreter()

    # The runtime library for both interpreters, from a wheel directory,
    # with nothing downloaded.

    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    prov.build_wheel(tmp_path, prov.muructl_version(), extension, second)

    # The project, which names the first interpreter in .python-version,
    # and its lock.

    project = tmp_path / "versions"
    project.mkdir()

    for name in ["app.py", "pyproject.toml"]:
        shutil.copy(CODE / name, project)

    (project / ".python-version").write_text(request(first) + "\n")
    subprocess.run(
        ["uv", "lock", "--offline", "--project", str(project)], check=True, capture_output=True
    )

    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra=f"\n[tools]\noffline = true\nwheel_dir = '{wheels}'\n",
        env={"MURU_OFFLINE": "1", **NO_DOWNLOADS},
    )

    try:
        # Deploy on the first interpreter, as .python-version asks.

        out = daemon.muructl("deploy", "versions", str(project)).stdout.strip()
        assert out == "muru: release versions@r1 is ready and serving"
        answer = page(daemon)
        assert answer.startswith("Hello from versions@r1\n"), answer
        assert version(first) in answer and gil(first) in answer, answer
        assert runs_on(daemon, "versions@r1", first, ".python-version")

        # The same source on the second interpreter, held: it starts on
        # its own environment and the first keeps the traffic.

        out = daemon.muructl(
            "deploy", "versions", str(project), "--python", request(second), "--hold"
        ).stdout
        assert "muru: release versions@r2 is ready and held: not serving" in out, out
        assert page(daemon).startswith("Hello from versions@r1\n")
        assert runs_on(daemon, "versions@r2", second, "--python")
        states = {row["release"]: row["state"] for row in daemon.releases("versions")}
        assert states == {"versions@r1": "ready", "versions@r2": "ready"}

        previewed = page(daemon, daemon.preview_header("versions@r2"))
        assert previewed.startswith("Hello from versions@r2\n"), previewed
        assert version(second) in previewed and gil(second) in previewed, previewed

        inspected = daemon.muructl("debug", "inspect", "versions@r2").stdout
        worker = next(line for line in inspected.splitlines() if line.startswith("worker "))
        build = "free-threaded" if second.endswith("t") else "threaded"
        assert worker.endswith(f"(group default, {build})"), worker

        # The switch moves the traffic, and the rollback brings back the first.

        out = daemon.muructl("rollout", "bluegreen", "versions@r2").stdout.strip()
        assert out == "muru: release versions@r2 is ready and serving"
        assert page(daemon).startswith("Hello from versions@r2\n")
        daemon.wait_for_state("versions@r1", "retained")

        out = daemon.muructl("rollback", "versions").stdout.strip()
        assert out == "muru: rolled back to versions@r1 (ready)"
        answer = page(daemon)
        assert answer.startswith("Hello from versions@r1\n"), answer
        assert version(first) in answer and gil(first) in answer, answer

        # The second interpreter made the project's own.

        (project / ".python-version").write_text(request(second) + "\n")
        out = daemon.muructl("deploy", "versions", str(project)).stdout.strip()
        assert out == "muru: release versions@r3 is ready and serving"
        assert gil(second) in page(daemon)
        assert runs_on(daemon, "versions@r3", second, ".python-version")
    finally:
        daemon.stop()
