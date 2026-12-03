"""What a relative path means on a muructl command line (design
specification section 13): every command here is started from the
directory above the project, with the project and its paths given as
relative ones."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest
from support import server as support

APP = """\
import os


def app(environ, start_response):
    if environ["PATH_INFO"] == "/file":
        path = os.path.join(os.getcwd(), "files", "hello.txt")
        start_response("200 OK", [("X-Muru-Sendfile", path)])
        return [b""]

    start_response("200 OK", [("Content-Type", "text/plain")])
    return [os.environ["CONF_DIR"].encode()]
"""

TABLE = """\
[project]
name = "proj"
version = "0"

[tool.muru]
entrypoint = "hello:app"
sendfile_roots = ["files"]

[tool.muru.env]
CONF_DIR = { place = "source:conf" }
"""


def muructl() -> Path:
    path = support.muructl_path()
    assert path is not None and support.extension_available(), (
        "muructl and the extension must be built"
    )
    return path


def run(
    cwd: Path, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    """Run one muructl command to its end in `cwd`."""

    environment = {key: value for key, value in os.environ.items() if key != "VIRTUAL_ENV"}
    environment.update({"MURU_OFFLINE": "1", **(env or {})})

    return subprocess.run(
        [str(muructl()), *args],
        capture_output=True,
        text=True,
        timeout=120,
        env=environment,
        cwd=cwd,
    )


@pytest.fixture
def project(tmp_path: Path) -> Path:
    """A project in `proj` under the directory the commands are run in,
    which is what is returned."""

    directory = tmp_path.resolve() / "proj"
    (directory / "files").mkdir(parents=True)
    (directory / "conf").mkdir()
    (directory / "files" / "hello.txt").write_text("from the file\n")
    (directory / "hello.py").write_text(APP)
    (directory / "pyproject.toml").write_text(TABLE)
    return directory.parent


@pytest.mark.parametrize("argument", ["proj", "./proj/pyproject.toml"])
def test_a_relative_project_is_checked_and_shown_as_the_absolute_one(
    project: Path, argument: str
) -> None:
    # Issue 1156: the project's own modules are found, since the project
    # is absolute before the interpreter is started in it.

    checked = run(project, "check", argument, "--python", sys.executable)
    assert checked.returncode == 0, checked.stdout + checked.stderr
    assert "muru: check: hello:app passed" in checked.stdout

    shown = run(project, "run", argument, "--python", sys.executable, "--print-config")
    assert shown.returncode == 0, shown.stdout + shown.stderr
    assert f"read from {project / 'proj' / 'pyproject.toml'}." in shown.stdout


def test_a_run_of_a_relative_project_is_given_absolute_directories(project: Path) -> None:
    # Issue 1156: the host runs in the project, so a file hint root and a
    # place value in env built from the project as typed would name
    # directories under proj/proj.

    server = support.start("proj", chdir=None, cwd=project)

    try:
        assert server.get("/").body.decode() == str(project / "proj" / "conf")
        assert server.get("/file").body == b"from the file\n"
    finally:
        server.stop()


def test_a_relative_home_gives_the_application_absolute_directories(project: Path) -> None:
    # Issue 1164: the default locations are worked out from HOME, and a
    # command runs in the project, where a relative one names nothing.

    (project / "relhome").mkdir()
    script = "import os; print(os.environ['MURU_DATA_DIR'])"
    variables = {"HOME": "relhome", "MURU_STATE_DIR": "", "XDG_STATE_HOME": ""}
    completed = run(
        project,
        "exec",
        "--chdir",
        "proj",
        "--python",
        sys.executable,
        "--",
        "python",
        "-c",
        script,
        env=variables,
    )

    assert completed.returncode == 0, completed.stdout + completed.stderr
    data = Path(completed.stdout.strip().splitlines()[-1])
    assert data.is_absolute() and data.is_relative_to(project / "relhome"), data


def test_check_reads_a_relative_env_file_from_the_project_as_a_run_does(project: Path) -> None:
    # Issue 1165: the file beside the command is not the one read.

    (project / ".env").write_text("SETTING=outer\n")
    (project / "proj" / ".env").write_text("SETTING=inner\n")
    (project / "proj" / "hello.py").write_text(
        "import os\nassert os.environ['SETTING'] == 'inner', os.environ['SETTING']\n" + APP
    )

    checked = run(project, "check", "proj", "--env-file", ".env", "--python", sys.executable)
    assert checked.returncode == 0, checked.stdout + checked.stderr


def test_render_writes_a_relative_python_as_the_sources(project: Path) -> None:
    # Issue 1165: joined to the source as the table names it, so the file
    # applied from this directory names the source's interpreter. A name
    # with no directory in it is not a path.

    rendered = run(
        project, "render", "app", "proj", "--release", "r1", "--python", ".venv/bin/python"
    )
    assert rendered.returncode == 0, rendered.stdout + rendered.stderr
    assert 'source = "proj"' in rendered.stdout, rendered.stdout
    assert 'python = "proj/.venv/bin/python"' in rendered.stdout, rendered.stdout

    named = run(project, "render", "app", "proj", "--release", "r1", "--python", "python3.13")
    assert 'python = "python3.13"' in named.stdout, named.stdout + named.stderr
