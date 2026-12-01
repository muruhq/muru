"""A clean environment for muructl run and muructl serve (issue 1052,
design specification section 8.7.4, ADR 0101).

With `clean_env` the application's host and workers, the project's
commands and its services start from the base a daemon gives a release,
what `pass_env` names, the project's `env` and what Muru sets, and with
nothing else of the environment muructl was started with. Without it
everything is passed on, and a `pass_env` given alone is not applied.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
import time
from pathlib import Path

import pytest
from support import server as support
from test_serve import start as start_serve

APP = textwrap.dedent(
    """
    import json
    import os


    def application(environ, start_response):
        start_response("200 OK", [("Content-Type", "application/json")])
        return [json.dumps(dict(os.environ)).encode()]
    """
)

PROJECT = textwrap.dedent(
    """
    [project]
    name = "shop"
    version = "0"

    [tool.muru]
    entrypoint = "app:application"
    processes = 1

    [tool.muru.env]
    SITE = "shop"
    DATABASE = { template = "${env:DATABASE_URL}/shop" }

    [tool.muru.run]
    clean_env = true
    pass_env = ["DATABASE_URL", "AWS_*"]

    [tool.muru.commands.show]
    run = ["python", "-c", "import json, os; print(json.dumps(dict(os.environ)))"]

    [tool.muru.services.note]
    command = ["python", "note.py"]
    readiness = { after = "200ms" }
    """
)

NOTE = textwrap.dedent(
    """
    import json
    import os
    import time

    with open("note.part", "w") as handle:
        json.dump(dict(os.environ), handle)

    os.rename("note.part", "note")
    time.sleep(600)
    """
)

# What the shell that starts muructl holds: two variables the project's
# list passes, one the developer's own file does, one a flag does, and
# two that nothing names.

SHELL = {
    "DATABASE_URL": "postgres://db",
    "AWS_REGION": "ap-southeast-2",
    "SSH_AUTH_SOCK": "/tmp/agent.sock",
    "FLAGGED": "flag",
    "NOT_PASSED": "leak",
    "PYTHONPATH": "/nowhere/of/the/shell",
}

PASSED = {name: SHELL[name] for name in ("DATABASE_URL", "AWS_REGION", "SSH_AUTH_SOCK", "FLAGGED")}


def write_project(project: Path, text: str = PROJECT) -> None:
    project.mkdir(parents=True, exist_ok=True)
    (project / "app.py").write_text(APP)
    (project / "note.py").write_text(NOTE)
    (project / "pyproject.toml").write_text(text)
    (project / "muru.local.toml").write_text('[run]\npass_env = ["SSH_AUTH_SOCK"]\n')


def noted(project: Path) -> dict[str, str]:
    """The environment the project's service started with, once it has
    written it."""

    note = project / "note"
    deadline = time.monotonic() + 20

    while not note.exists() and time.monotonic() < deadline:
        time.sleep(0.05)

    given: dict[str, str] = json.loads(note.read_text())
    return given


def muructl(project: Path, *arguments: str, **variables: str) -> subprocess.CompletedProcess[str]:
    """Run muructl in the project with the shell's variables."""

    return subprocess.run(
        [str(support.muructl_path()), *arguments],
        cwd=project,
        env={**os.environ, **SHELL, **variables},
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def shown(project: Path, *arguments: str, **variables: str) -> dict[str, str]:
    """The environment the project's command has, run through a run that
    is up when `arguments` name its socket, else by muructl on its own."""

    own = () if arguments else ("--python", sys.executable)
    done = muructl(project, "command", "run", "show", *arguments, *own, **variables)
    assert done.returncode == 0, done.stderr

    given: dict[str, str] = json.loads(done.stdout)
    return given


def named_by_muru(given: dict[str, str], app: str, release: str, project: Path) -> None:
    """Check a process has what Muru sets for the application in every
    mode (issue 1055): its name, its release and source, and the
    interpreter's directory first on PATH."""

    assert given["MURU_APP"] == app, given
    assert given["MURU_RELEASE"] == release, given
    assert Path(given["MURU_RELEASE_DIR"]).resolve() == project.resolve(), given
    assert given["PATH"].split(":")[0] == os.path.dirname(sys.executable), given

    if (Path(sys.executable).parent.parent / "pyvenv.cfg").is_file():
        assert given["VIRTUAL_ENV"] == os.path.dirname(os.path.dirname(sys.executable)), given


def only_what_is_let_through(given: dict[str, str], passed: dict[str, str]) -> None:
    """Check a process has the base, what was passed and what the project
    declares, and nothing else of the shell."""

    assert {name: given.get(name) for name in passed} == passed, given
    assert "NOT_PASSED" not in given, given
    assert given["PATH"] and given["HOME"] == os.environ["HOME"], given
    assert given["SITE"] == "shop", given
    assert "/nowhere/of/the/shell" not in given.get("PYTHONPATH", ""), given


def test_a_run_starts_the_application_from_a_clean_environment(tmp_path: Path) -> None:
    project = tmp_path / "shop"
    write_project(project)

    # A template sees the clean environment, so one that refers to a
    # variable of the shell the list does not name is refused, and so is
    # an entry that is Muru's own to set.

    write_project(project, PROJECT.replace("${env:DATABASE_URL}", "${env:NOT_PASSED}"))

    with pytest.raises(RuntimeError) as refused:
        support.start(None, workers=1, threads=1, chdir=project, env=SHELL)

    assert "DATABASE" in str(refused.value), str(refused.value)
    assert "refers to ${env:NOT_PASSED}, which is not set" in str(refused.value)

    write_project(project)

    with pytest.raises(RuntimeError) as refused:
        support.start(
            None, workers=1, threads=1, chdir=project, env=SHELL, args=["--pass-env", "MURU_APP"]
        )

    assert 'pass_env: "MURU_APP" is not a variable name' in str(refused.value)

    # The project's list, the local file's and the flag's are joined, and
    # the host, a command and a service have what they name and no more.

    server = support.start(
        None, workers=1, threads=1, chdir=project, env=SHELL, args=["--pass-env", "FLAGGED"]
    )

    try:
        assert "clean environment: 4 variables passed by pass_env" in server.log(), server.log()

        given = json.loads(server.get("/").body)
        only_what_is_let_through(given, PASSED)
        assert given["DATABASE"] == "postgres://db/shop"
        named_by_muru(given, "shop", "r1", project)

        socket = str(server.admin_socket())
        command = shown(project, "--socket", socket)
        only_what_is_let_through(command, PASSED)
        named_by_muru(command, "shop", "r1", project)
        only_what_is_let_through(noted(project), PASSED)

        # What was passed is shown with its value, as a daemon's is.

        inspected = muructl(project, "debug", "inspect", "--json", "--socket", socket)
        assert inspected.returncode == 0, inspected.stderr
        environment = json.loads(inspected.stdout)["workers"][0]["result"]["environment"]
        assert environment["AWS_REGION"] == "ap-southeast-2", environment
        assert environment["HOME"] == os.environ["HOME"], environment
    finally:
        server.stop()

    # --no-clean-env passes everything for one run, and says nothing of a
    # clean environment; --print-config says the list is not applied.

    (project / "note").unlink()
    server = support.start(
        None, workers=1, threads=1, chdir=project, env=SHELL, args=["--no-clean-env"]
    )

    try:
        assert "clean environment" not in server.log()
        given = json.loads(server.get("/").body)
        assert given["NOT_PASSED"] == "leak"
        named_by_muru(given, "shop", "r1", project)
        assert noted(project)["NOT_PASSED"] == "leak"
    finally:
        server.stop()

    printed = muructl(project, "run", "--print-config", "--python", sys.executable).stdout
    assert "clean_env = true" in printed, printed
    assert 'pass_env = ["DATABASE_URL", "AWS_*", "SSH_AUTH_SOCK"]' in printed, printed
    assert "then [run] in" in printed, printed

    printed = muructl(
        project, "run", "--print-config", "--no-clean-env", "--python", sys.executable
    ).stdout
    assert "clean_env = false" in printed and "# command line" in printed, printed
    assert "# pass_env is not applied: clean_env is off" in printed, printed

    # A command run on its own has the run's settings, whatever serve's
    # variables say, and serve's alone when it takes serve's way (issue
    # 1105).

    files = {name: PASSED[name] for name in ("DATABASE_URL", "AWS_REGION", "SSH_AUTH_SOCK")}
    only_what_is_let_through(shown(project), files)
    only_what_is_let_through(shown(project, MURU_SERVE_CLEAN_ENV="false"), files)

    as_serve = shown(project, MURU_COMMAND_AS="serve")
    assert as_serve["NOT_PASSED"] == "leak", as_serve

    narrowed = shown(
        project,
        MURU_COMMAND_AS="serve",
        MURU_SERVE_CLEAN_ENV="true",
        MURU_SERVE_PASS_ENV="DATABASE_URL,NOT_PASSED",
    )
    assert narrowed["NOT_PASSED"] == "leak" and "AWS_REGION" not in narrowed, narrowed


def test_a_serve_starts_the_application_from_a_clean_environment(tmp_path: Path) -> None:
    project = tmp_path / "shop"
    serve_table = '[tool.muru.serve]\nclean_env = true\npass_env = ["DATABASE_URL", "FLAGGED"]\n'
    write_project(project, PROJECT + serve_table)

    # A variable's list replaces the table's, as serve's lists do, and
    # serve's own settings are read from the whole environment.

    serve = start_serve(
        tmp_path,
        "--chdir",
        str(project),
        env={**SHELL, "MURU_SERVE_PASS_ENV": "DATABASE_URL,AWS_*", "MURU_SERVE_NAME": "orders"},
        app=None,
    )

    try:
        serve.wait_for("clean environment: 2 variables passed by pass_env")
        given = json.loads(serve.get("/")[1])
        only_what_is_let_through(
            given, {name: SHELL[name] for name in ("DATABASE_URL", "AWS_REGION")}
        )
        assert "FLAGGED" not in given, given
        assert not [name for name in given if name.startswith("MURU_SERVE_")], given
        named_by_muru(given, "orders", "r1", project)

        # What serve sets for everything it runs is still set.

        assert given["UV_OFFLINE"] == "1", given
        assert 'app="orders"' in serve.admin("/metrics")[1]
    finally:
        assert serve.stop() == 0

    # Off by a variable, everything the container has is passed, and
    # --print-config names the layer and says the list is not applied.

    printed = start_serve(
        tmp_path,
        "--chdir",
        str(project),
        "--print-config",
        env={**SHELL, "MURU_SERVE_CLEAN_ENV": "false"},
        app=None,
        wait=False,
    )
    assert printed.process.wait(timeout=30) == 0
    time.sleep(0.2)
    output = printed.output()
    assert "clean_env = false" in output and "# MURU_SERVE_CLEAN_ENV" in output, output
    assert 'pass_env = ["DATABASE_URL", "FLAGGED"]' in output, output
    assert "# pass_env is not applied: clean_env is off" in output, output
