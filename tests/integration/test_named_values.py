"""Named values (issue 1042, design specification sections 8.7.3 and
13.8, ADR 0099).

A project declares values by name in `[tool.muru.vars]` and its
templates refer to them as `${var:NAME}`, in `env` tables and in command
lines. Under `muructl run` the project's run table, `muru.local.toml`
and `--var` set them, each over the one before; under the daemon an
application's `[app.NAME.vars]` table in an applied file does, over the
machine-wide `[vars]` of the daemon's own file. A var is given to no
process as a variable.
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
from support.daemon import start_daemon

APP = textwrap.dedent(
    """
    import json
    import os

    VARS = ("queue", "error_queue", "work_dir", "broker")


    def application(environ, start_response):
        given = {name: os.environ.get(name) for name in ("QUEUE", "WORK_DIR", "LITERAL")}

        # A var is no variable, under its own name or any other.

        given["leaked"] = sorted(
            name
            for name in os.environ
            if name in VARS or name.startswith("MURU_VAR")
        )
        start_response("200 OK", [("Content-Type", "application/json")])
        return [json.dumps(given).encode()]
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

    [tool.muru.vars]
    queue = "shop-default"
    error_queue = "${var:queue}-errors"
    work_dir = "${place:data}/work"
    broker = {}

    [tool.muru.env]
    QUEUE = { template = "${var:queue}" }
    WORK_DIR = { template = "${var:work_dir}/${var:queue}" }
    LITERAL = "${var:queue}"

    [tool.muru.commands.show]
    run = [
        "python", "-c", "import os, sys; print(os.environ['SHOWN'], *sys.argv[1:], sep='|')",
        "${var:error_queue}", "--broker=${var:broker}",
    ]

    [tool.muru.commands.show.env]
    SHOWN = { template = "${var:queue} from ${env:QUEUE}" }

    [tool.muru.services.note]
    command = ["python", "note.py", "${var:error_queue}/${service:index}"]
    readiness = { after = "200ms" }
    """
)

NOTE = textwrap.dedent(
    """
    import os
    import sys
    import time

    with open("note.part", "w") as handle:
        handle.write(sys.argv[1])

    os.rename("note.part", "note")
    time.sleep(600)
    """
)


def write_project(project: Path, extra: str = "", *, vars: str = "", env: str = "") -> None:
    """Write the project, with `vars` and `env` added to its tables of
    those names and `extra` after them all."""

    text = PROJECT.replace("broker = {}\n", "broker = {}\n" + vars)
    text = text.replace('LITERAL = "${var:queue}"\n', 'LITERAL = "${var:queue}"\n' + env)

    project.mkdir(parents=True, exist_ok=True)
    (project / "app.py").write_text(APP)
    (project / "note.py").write_text(NOTE)
    (project / "pyproject.toml").write_text(text + extra)


def noted(project: Path) -> str:
    """What the project's service was given as its argument, once it has
    written it."""

    note = project / "note"
    deadline = time.monotonic() + 20

    while not note.exists() and time.monotonic() < deadline:
        time.sleep(0.05)

    return note.read_text()


def refused_run(project: Path, *args: str) -> str:
    """What `muructl run` says when it refuses to start."""

    with pytest.raises(RuntimeError) as refused:
        support.start(None, workers=1, threads=1, chdir=project, args=args)

    return str(refused.value)


def shown(project: Path, **variables: str) -> str:
    """What the project's command prints when muructl runs it on its
    own."""

    done = subprocess.run(
        [str(support.muructl_path()), "command", "run", "show", "--python", sys.executable],
        cwd=project,
        env={**os.environ, **variables},
        capture_output=True,
        text=True,
        check=False,
    )
    assert done.returncode == 0, done.stderr

    return done.stdout.strip()


def test_a_run_sets_the_projects_vars_and_its_templates_take_them(tmp_path: Path) -> None:
    project = tmp_path / "shop"
    write_project(project)

    # A var with no value must be set, one that nothing declares or uses
    # is a misspelling, and so is a reference to one that is not there.

    said = refused_run(project)
    assert (
        "var broker has no value: set it with [vars] in muru.local.toml or --var broker=VALUE"
    ) in said, said
    said = refused_run(project, "--var", "broker=redis://flag", "--var", "brokr=x")
    unused = 'var "brokr" is set but nothing declares or uses it; did you mean "broker"?'
    assert unused in said, said
    said = refused_run(project, "--var", "broker=${env:BROKER}")
    assert "which is neither ${place:NAME} nor ${var:NAME}" in said, said

    write_project(project, env='LEVEL = { template = "${var:queu}" }\n')
    said = refused_run(project, "--var", "broker=redis://flag")
    undeclared = '[tool.muru.env] LEVEL: var "queu" is not declared; did you mean "queue"?'
    assert undeclared in said, said

    write_project(project, vars='first = "${var:second}"\nsecond = "${var:first}"\n')
    said = refused_run(project, "--var", "broker=redis://flag")
    assert "var first refers to itself: first -> second -> first" in said, said

    # The run table sets a var for every checkout, muru.local.toml over
    # it and --var over both, and a var set from another is resolved by
    # reference. Templates take the values; a string is left as written.

    write_project(
        project,
        '\n[tool.muru.run.vars]\nbroker = "redis://run"\nqueue = "shop-run"\n',
    )
    (project / "muru.local.toml").write_text('[vars]\nbroker = "redis://local"\n')
    server = support.start(
        None, workers=1, threads=1, chdir=project, args=["--var", "queue=shop-flag"]
    )

    try:
        given = json.loads(server.get("/").body)
        work = given.pop("WORK_DIR")
        assert given == {"QUEUE": "shop-flag", "LITERAL": "${var:queue}", "leaked": []}
        assert work.endswith("/data/work/shop-flag"), work
        assert noted(project) == "shop-flag-errors/0"
    finally:
        server.stop()

    # A command run on its own has the run's values without its
    # options, and a MURU_SERVE_VAR_NAME variable over them.

    assert shown(project) == "shop-run from shop-run|shop-run-errors|--broker=redis://local"
    assert (
        shown(project, MURU_SERVE_VAR_BROKER="redis://serve", MURU_SERVE_VAR_QUEUE="q")
        == "q from q|q-errors|--broker=redis://serve"
    )


def test_the_daemon_sets_an_applications_vars_from_applied_files(tmp_path: Path) -> None:
    site = tmp_path / "site"
    project = site / "app"
    write_project(project)
    (tmp_path / "daemon").mkdir()

    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra='[vars]\nbroker = "redis://node"\nqueue = "node-queue"\n',
    )
    data = tmp_path / "daemon" / "state" / "data" / "shop"
    release = textwrap.dedent(
        f"""
        [app.shop.release.r1]
        source = "app"
        python = "{sys.executable}"
        """
    )
    file = site / "shop.toml"

    def apply(table: str) -> tuple[int, str]:
        file.write_text(table + release)
        done = daemon.muructl("apply", "-f", str(file), check=False)
        return done.returncode, done.stdout + done.stderr

    try:
        # A var that no release declares or uses is refused with the name
        # it is closest to, and nothing is applied.

        code, said = apply('[app.shop.vars]\nqueu = "x"\n')
        assert code != 0
        assert (
            '[app.shop.vars]: var "queu" is set but nothing declares or uses it; did you mean '
            '"queue"?'
        ) in said, said
        assert daemon.releases("shop") == []

        # The application's table is over the machine-wide one, which
        # gives the var the project declares with no value, and over the
        # project's own value.

        code, said = apply('[app.shop.vars]\nqueue = "shop-production"\n')
        assert code == 0, said
        daemon.wait_for_routing("shop")
        given = json.loads(daemon.get("/").body)
        assert given == {
            "QUEUE": "shop-production",
            "WORK_DIR": f"{data / 'work'}/shop-production",
            "LITERAL": "${var:queue}",
            "leaked": [],
        }
        assert noted(project) == "shop-production-errors/0"

        ran = daemon.muructl("command", "run", "shop", "show").stdout.strip()
        assert ran == (
            "shop-production from shop-production|shop-production-errors|--broker=redis://node"
        )

        # The export writes the application's table, and applies again.

        exported = daemon.muructl("deployment", "export").stdout
        assert '[app.shop.vars]\nqueue = "shop-production"' in exported, exported

        # A table that no longer sets a var leaves the machine-wide one
        # in force for what starts next.

        code, said = apply("")
        assert code == 0, said
        assert "set-vars" in said, said
        ran = daemon.muructl("command", "run", "shop", "show").stdout.strip()
        assert ran == "node-queue from node-queue|node-queue-errors|--broker=redis://node"
    finally:
        daemon.stop()
