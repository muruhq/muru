"""External commands (design specification section 13.14): `muructl NAME`,
for a NAME muructl does not have, runs `muructl-NAME`, found beside
muructl and then on PATH, as the process itself."""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
from pathlib import Path

import pytest
from support import server as support

SCRIPT = """#!/bin/sh
echo "arguments: $*"
echo "MURUCTL=$MURUCTL"
echo "MURUCTL_VERSION=$MURUCTL_VERSION"
echo "MURU_PROJECT=${MURU_PROJECT-unset}"
echo "MURU_PROJECT_FILE=${MURU_PROJECT_FILE-unset}"
echo "to standard error" >&2
read line && echo "read: $line"
exit 7
"""


def muructl() -> Path:
    path = support.muructl_path()

    if path is None:
        pytest.skip("muructl must be built")

    return path


def command(directory: Path, name: str, script: str = SCRIPT) -> Path:
    """An external command's executable in `directory`."""

    directory.mkdir(parents=True, exist_ok=True)
    path = directory / f"muructl-{name}"
    path.write_text(script)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)
    return path


def run(
    executable: Path, *arguments: str, path: Path, cwd: Path, stdin: str = ""
) -> subprocess.CompletedProcess[str]:
    environment = {**os.environ, "PATH": f"{path}{os.pathsep}{os.environ['PATH']}"}
    environment["MURU_PROJECT"] = "/inherited/from/elsewhere"

    return subprocess.run(
        [str(executable), *arguments],
        capture_output=True,
        text=True,
        input=stdin,
        env=environment,
        cwd=cwd,
        timeout=30,
    )


def test_an_external_command_runs_as_the_process_and_is_told_muructl_and_the_project(
    tmp_path: Path,
) -> None:
    on_path = tmp_path / "bin"
    hosting = command(on_path, "hosting")
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()

    # Arguments pass through unparsed, --help and --json included, and
    # the command's streams and exit status are its own.

    completed = run(
        muructl(),
        "hosting",
        "deploy",
        "--help",
        "--json",
        path=on_path,
        cwd=elsewhere,
        stdin="typed\n",
    )

    assert completed.returncode == 7, completed
    assert completed.stderr == "to standard error\n"
    lines = completed.stdout.splitlines()
    assert lines[0] == "arguments: deploy --help --json"
    assert lines[1] == f"MURUCTL={muructl()}"
    assert lines[2].startswith("MURUCTL_VERSION=") and lines[2] != "MURUCTL_VERSION="
    version = subprocess.run(
        [str(muructl()), "--version"], capture_output=True, text=True, check=True
    ).stdout.split()[1]
    assert lines[2] == f"MURUCTL_VERSION={version}"

    # Not a project: a project variable from elsewhere is removed.

    assert lines[3:5] == ["MURU_PROJECT=unset", "MURU_PROJECT_FILE=unset"]
    assert lines[5] == "read: typed"

    # A project is the current directory with a muru.toml, or with a
    # pyproject.toml that has Muru's table; muru.toml is the one read.

    project = tmp_path / "project"
    project.mkdir()
    (project / "pyproject.toml").write_text("[project]\nname = 'shop'\n")
    lines = run(muructl(), "hosting", path=on_path, cwd=project).stdout.splitlines()
    assert lines[3:5] == ["MURU_PROJECT=unset", "MURU_PROJECT_FILE=unset"]

    (project / "pyproject.toml").write_text("[tool.muru]\nentrypoint = 'shop:app'\n")
    lines = run(muructl(), "hosting", path=on_path, cwd=project).stdout.splitlines()
    assert lines[3:5] == [
        f"MURU_PROJECT={project.resolve()}",
        f"MURU_PROJECT_FILE={project.resolve() / 'pyproject.toml'}",
    ]

    # A mistake in the settings does not stop the command.

    (project / "muru.toml").write_text("no_such_key = 1\n")
    lines = run(muructl(), "hosting", path=on_path, cwd=project).stdout.splitlines()
    assert lines[4] == f"MURU_PROJECT_FILE={project.resolve() / 'muru.toml'}"

    # muructl help NAME is the command's own help.

    helped = run(muructl(), "help", "hosting", path=on_path, cwd=elsewhere)
    assert helped.stdout.splitlines()[0] == "arguments: --help"

    # The help lists it, with the executable that would run.

    listed = run(muructl(), "help", path=on_path, cwd=elsewhere)
    assert listed.returncode == 0
    assert "External commands:\n" in listed.stdout
    assert f"  hosting  {hosting}" in listed.stdout.splitlines()


def test_a_built_in_wins_and_the_one_beside_muructl_comes_before_path(tmp_path: Path) -> None:
    # A copy of muructl with a command beside it, and others on PATH.

    beside = tmp_path / "venv" / "bin"
    beside.mkdir(parents=True)
    copy = beside / "muructl"
    shutil.copy(muructl(), copy)

    on_path = tmp_path / "bin"
    command(beside, "hosting", "#!/bin/sh\necho beside\n")
    command(on_path, "hosting", "#!/bin/sh\necho on PATH\n")
    command(on_path, "check", "#!/bin/sh\necho not muructl check\n")
    command(on_path, "local", "#!/bin/sh\necho a reserved name\n")

    assert run(copy, "hosting", path=on_path, cwd=tmp_path).stdout == "beside\n"

    # muructl's own command runs, whatever is on PATH.

    checked = run(copy, "check", "--help", path=on_path, cwd=tmp_path)
    assert "not muructl check" not in checked.stdout
    assert "Usage: muructl check" in checked.stdout

    listed = run(copy, "help", path=on_path, cwd=tmp_path).stdout
    section = listed.split("External commands:\n", 1)[1].splitlines()
    assert section == [f"  hosting  {beside / 'muructl-hosting'}"]

    # A name nothing answers is the usual error, and its suggestion
    # counts the external commands.

    unknown = run(copy, "hostng", path=on_path, cwd=tmp_path)
    assert unknown.returncode == 2
    assert "unrecognized subcommand 'hostng'" in unknown.stderr
    assert "'hosting'" in unknown.stderr

    reserved = run(copy, "local", path=on_path, cwd=tmp_path)
    assert reserved.returncode == 2
    assert "unrecognized subcommand 'local'" in reserved.stderr
