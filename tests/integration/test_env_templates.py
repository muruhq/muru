"""Templates in `env` tables (issue 1031, design specification section
8.7.1, ADR 0097).

A value written as `{ template = "..." }` is built from places and other
variables each time a process starts, while a value written as a string
stays as it is. `muructl run` resolves a project's templates against the
environment it was started with; the daemon resolves a release's against
the clean environment it builds, with an application's entry laid over
the project's. `muructl serve` builds its environment as a run does.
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

NAMES = ("SITE_HOST", "REPORT_URL", "MODEL_CACHE", "PATH", "GREETING_LINE", "LITERAL", "APP_IS")

APP = textwrap.dedent(
    f"""
    import json
    import os


    def application(environ, start_response):
        given = {{name: os.environ.get(name) for name in {NAMES!r}}}
        start_response("200 OK", [("Content-Type", "application/json")])
        return [json.dumps(given).encode()]
    """
)

PROJECT = textwrap.dedent(
    '''
    [project]
    name = "shop"
    version = "0"

    [tool.muru]
    entrypoint = "app:application"
    processes = 1

    [tool.muru.places]
    tools = "tools"
    models = { default = "data:models", create = "parents" }
    reports = { default = "data:reports", create = "parents" }

    [tool.muru.commands.report]
    run = [
        "python", "-c",
        """import os, sys; shown = os.environ['SHOWN'].split(); \
        print(*(os.environ[name] for name in shown), *sys.argv[1:], sep='|')""",
        "${place:reports}/daily/${input:name}-${env:SITE_HOST}",
        "{name} $$",
    ]
    inputs.name = { required = true }

    [tool.muru.commands.report.env]
    SHOWN = "REPORT_DIR REPORT_FILE REPORT_FOR REPORT_URL REPORT_AS REPORT_NAME"
    REPORT_DIR = { place = "reports" }
    REPORT_FILE = { template = "${place:reports}/daily/${input:name}.txt" }
    REPORT_FOR = { template = "${input:name} for $$SITE_HOST" }
    REPORT_URL = { template = "${env:REPORT_URL}/${input:name}" }
    REPORT_AS = "{name} for $SITE_HOST"
    REPORT_NAME = { input = "name" }

    [tool.muru.services.note]
    command = ["python", "note.py"]
    readiness = { after = "200ms" }

    [tool.muru.services.note.env]
    NOTE = { template = "${env:REPORT_URL} ${service:index}" }
    NOTE_FILE = { template = "${place:tools}/note-${service:index}" }

    [tool.muru.vars]
    prefix = "${app:name}/${app:release}"

    [tool.muru.env]
    SITE_HOST = "shop.example.com"
    REPORT_URL = { template = "https://${env:SITE_HOST}/reports/$$" }
    MODEL_CACHE = { template = "${place:models}/cache/${env:MURU_PLACE_TOOLS}" }
    PATH = { template = "${place:tools}/bin:${env:PATH}" }
    LITERAL = "${env:SITE_HOST} $HOME"
    APP_IS = { template = "${var:prefix}/${app:deployment}/[${app:revision}]" }
    '''
)

NOTE = textwrap.dedent(
    """
    import os
    import time

    with open(os.environ["NOTE_FILE"] + ".part", "w") as handle:
        handle.write(os.environ["NOTE"])

    os.rename(os.environ["NOTE_FILE"] + ".part", os.environ["NOTE_FILE"])
    time.sleep(600)
    """
)


def write_project(project: Path, extra: str = "") -> None:
    project.mkdir(parents=True, exist_ok=True)
    (project / "app.py").write_text(APP)
    (project / "note.py").write_text(NOTE)
    (project / "tools" / "bin").mkdir(parents=True, exist_ok=True)
    (project / "pyproject.toml").write_text(PROJECT + extra)


def noted(project: Path) -> str:
    """What the project's service wrote of its own variables, once it has."""

    note = project / "tools" / "note-0"
    deadline = time.monotonic() + 20

    while not note.exists() and time.monotonic() < deadline:
        time.sleep(0.05)

    return note.read_text()


def test_a_run_resolves_a_projects_templates_against_its_own_environment(
    tmp_path: Path,
) -> None:
    project = tmp_path / "shop"
    tools = project.resolve() / "tools"

    # What a template cannot be is refused before anything starts: a
    # reference to a variable that is not set, a $ that begins none, and
    # templates that refer to each other.

    def refused(extra: str) -> str:
        write_project(project, extra)

        with pytest.raises(RuntimeError) as failure:
            support.start(None, workers=1, threads=1, chdir=project)

        return str(failure.value)

    greeting = 'GREETING_LINE = { template = "${env:MURU_TEST_GREETING}, ${env:SITE_HOST}" }\n'
    said = refused(greeting)
    assert (
        'env GREETING_LINE: the template "${env:MURU_TEST_GREETING}, ${env:SITE_HOST}" refers '
        "to ${env:MURU_TEST_GREETING}, which is not set"
    ) in said, said
    said = refused('HOME_DIR = { template = "$HOME/x" }\n')
    assert (
        'env HOME_DIR: the template "$HOME/x" has a $ that begins no reference (write $$ for '
        "a dollar sign) at character 1"
    ) in said, said
    said = refused('A = { template = "${env:B}" }\nB = { template = "${env:A}" }\n')
    assert "env A: its template refers to itself through other templates: A -> B -> A" in said

    # A run resolves each template when it starts: a place, another
    # variable of the table, one Muru sets, one the shell gave, and the
    # variable's own value as it was inherited. Text is left as written.

    write_project(project, greeting)
    server = support.start(
        None,
        workers=1,
        threads=1,
        chdir=project,
        env={"MURU_TEST_GREETING": "hello"},
        reload=True,
    )

    try:
        given = json.loads(server.get("/").body)
        path = given.pop("PATH")
        cache = given.pop("MODEL_CACHE")
        assert given == {
            "SITE_HOST": "shop.example.com",
            "REPORT_URL": "https://shop.example.com/reports/$",
            "GREETING_LINE": "hello, shop.example.com",
            "LITERAL": "${env:SITE_HOST} $HOME",
            "APP_IS": "shop/r1/shop/[]",
        }

        # Issue 1246: the application is named by a template and by a
        # var alike. A run has no deployments, so the deployment is the
        # application's name, and the project is in no git checkout, so
        # the revision is empty, which the start says.

        assert (
            "note: the revision is unknown, so ${app:revision} is empty: the project is in "
            "no git checkout with a commit"
        ) in server.log(), server.log()

        # The interpreter's directory is put first, over what the
        # template gives, as under the daemon (issue 1055).

        assert path.startswith(f"{os.path.dirname(sys.executable)}:{tools}/bin:"), path
        assert path.endswith(os.environ["PATH"]), path
        assert cache.endswith(f"/data/models/cache/{tools}"), cache

        # A service's templates are over the project's variables, with
        # its placeholders filled once they are resolved.

        assert noted(project) == "https://shop.example.com/reports/$ 0"

        # A reload starts the next release, which its templates name.

        (project / "app.py").write_text(APP + "\n# changed\n")
        deadline = time.monotonic() + 30
        named = ""

        while not named.startswith("shop/r2/") and time.monotonic() < deadline:
            time.sleep(0.1)
            named = json.loads(server.get("/").body)["APP_IS"]

        assert named == "shop/r2/shop/[]"
    finally:
        server.stop()

    # A command run on its own for the project has the same values.

    alone = subprocess.run(
        [
            str(support.muructl_path()),
            "exec",
            "--python",
            sys.executable,
            "--",
            "python",
            "-c",
            "import os; print(os.environ['GREETING_LINE'], os.environ['MODEL_CACHE'])",
        ],
        cwd=project,
        env={**os.environ, "MURU_TEST_GREETING": "hi"},
        capture_output=True,
        text=True,
        check=True,
    )
    assert alone.stdout.strip() == f"hi, shop.example.com {cache}"

    # Issue 1034: a declared command's own table takes the same forms,
    # over the project's variables: a place only the command uses, a
    # template with a place and an input, text with an input, in which a
    # dollar sign begins nothing, and a template that adds to the
    # project's value of its own variable.

    declared = subprocess.run(
        [
            str(support.muructl_path()),
            "command",
            "run",
            "report",
            "--input",
            "name=june",
            "--python",
            sys.executable,
        ],
        cwd=project,
        env={**os.environ, "MURU_TEST_GREETING": "hi"},
        capture_output=True,
        text=True,
        check=False,
    )
    assert declared.returncode == 0, declared.stderr
    reports = cache.split("/models/cache/")[0] + "/reports"
    assert declared.stdout.strip().split("|") == [
        reports,
        f"{reports}/daily/june.txt",
        "june for $SITE_HOST",
        "https://shop.example.com/reports/$/june",
        "{name} for $SITE_HOST",
        "june",
        f"{reports}/daily/june-shop.example.com",
        "{name} $",
    ]


def test_the_daemon_resolves_a_releases_templates_at_each_start(tmp_path: Path) -> None:
    site = tmp_path / "site"
    project = site / "app"
    write_project(project)
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon")
    data = tmp_path / "daemon" / "state" / "data" / "shop"
    interpreter = Path(sys.executable).parent
    file = site / "shop.toml"

    def apply(text: str) -> tuple[int, str]:
        file.write_text(text)
        done = daemon.muructl("apply", "-f", str(file), check=False)
        return done.returncode, done.stdout + done.stderr

    release = textwrap.dedent(
        f"""
        [app.shop.release.r1]
        source = "app"
        python = "{sys.executable}"
        """
    )
    application = textwrap.dedent(
        """
        [app.shop.env]
        SITE_HOST = "app.example.com"
        PATH = { template = "/opt/shop/bin:${env:PATH}" }
        """
    )

    try:
        # A template that refers to a secret is refused when the file is
        # applied, and nothing is.

        code, said = apply(
            release
            + '\n[app.shop.release.r1.env]\nKEY = { secret = { store = "s", key = "k" } }\n'
            + 'DB_URL = { template = "db://shop:${env:KEY}@db/shop" }\n'
        )
        assert code != 0
        assert "refers to ${env:KEY}, whose value is a secret; a template takes no secret" in said
        assert daemon.releases("shop") == []

        # The application's entries are over the project's: its text is
        # what another template sees, and its template of PATH adds to
        # the project's, which adds to what the daemon passes on. The
        # interpreter's directory is then put first, as for any PATH.

        code, said = apply(application + release)
        assert code == 0, said
        daemon.wait_for_routing("shop")
        given = json.loads(daemon.get("/").body)
        path = given.pop("PATH")
        assert given == {
            "SITE_HOST": "app.example.com",
            "REPORT_URL": "https://app.example.com/reports/$",
            "MODEL_CACHE": f"{data / 'models' / 'cache'}/{project / 'tools'}",
            "GREETING_LINE": None,
            "LITERAL": "${env:SITE_HOST} $HOME",
            "APP_IS": "shop/r1/shop/[]",
        }
        assert path.startswith(f"{interpreter}:/opt/shop/bin:{project / 'tools'}/bin:/"), path
        assert noted(project) == "https://app.example.com/reports/$ 0"

        # A command has the values the release has.

        shown = daemon.muructl(
            "exec", "shop", "--", "python", "-c", "import os; print(os.environ['REPORT_URL'])"
        ).stdout
        assert shown.strip() == "https://app.example.com/reports/$"

        # Issue 1034: a declared command's own table is one more over
        # the release's, with every form: a place only the command uses,
        # a template with a place and an input, text with an input, and
        # a template that adds to the release's value of its variable.

        declared = daemon.muructl("command", "run", "shop", "report", "--input", "name=june")
        assert declared.stdout.strip().split("|") == [
            str(data / "reports"),
            f"{data / 'reports'}/daily/june.txt",
            "june for $SITE_HOST",
            "https://app.example.com/reports/$/june",
            "{name} for $SITE_HOST",
            "june",
            f"{data / 'reports'}/daily/june-app.example.com",
            "{name} $",
        ]

        # A deploy's plan shows a template as written, with its value.

        planned = daemon.muructl(
            "deploy", "shop", str(project), "--python", sys.executable, "--dry-run"
        ).stdout
        assert (
            "env REPORT_URL = the template https://${env:SITE_HOST}/reports/$$ ([tool.muru.env])\n"
            "      now https://app.example.com/reports/$\n"
        ) in planned, planned
        assert "env PATH = the template /opt/shop/bin:${env:PATH} (the application)" in planned
        assert f"      now /opt/shop/bin:{project / 'tools'}/bin:/" in planned, planned

        # Issue 1246: what a template names of its application is filled
        # for the release the deploy would make, in the deployment of
        # its own name that the applied file placed the application in, and a revision that the
        # templates name and no commit gives is said to be empty.

        assert "      now shop/r2/shop/[]\n" in planned, planned
        assert (
            "the revision is unknown, so ${app:revision} is empty: the release records no commit"
        ) in planned, planned
        shown = daemon.muructl("release", "show", "shop@r1").stdout
        assert "the revision is unknown, so ${app:revision} is empty" in shown, shown

        # Issue 1053: and each command line it would run, as written and
        # as a dry run resolves it, an input left for the run.

        assert (
            "  service note, 1 instance ([tool.muru.services])\n"
            "      command python note.py\n"
            "      now python note.py\n"
        ) in planned, planned
        assert "  command report ([tool.muru.commands])\n" in planned, planned
        assert f"{data / 'reports'}/daily/${{input:name}}-app.example.com" in planned, planned
        assert "          (${input:name} is given when the command runs)" in planned, planned

        # The export writes each template as written, and applies back
        # with nothing to change: PATH is added to once.

        exported = daemon.muructl("deployment", "export").stdout
        assert '[app.shop.env.PATH]\ntemplate = "/opt/shop/bin:${env:PATH}"' in exported, exported
        again = tmp_path / "exported.toml"
        again.write_text(exported)
        unchanged = daemon.muructl("apply", "-f", str(again), "--dry-run").stdout
        assert "no changes" in unchanged, unchanged

        # A reference to a variable the daemon does not pass on fails
        # the start of the release that makes it, naming the variable.

        code, said = apply(
            application
            + release
            + release.replace("r1", "r2")
            + "\n[app.shop.release.r2.env]\n"
            + 'USER_BIN = { template = "${env:MURU_TEST_UNSET}/bin" }\n'
        )
        assert code != 0, said
        failed = said + daemon.muructl("release", "show", "shop@r2", check=False).stdout
        assert (
            'env USER_BIN: the template "${env:MURU_TEST_UNSET}/bin" refers to '
            "${env:MURU_TEST_UNSET}, which is not set"
        ) in failed, failed

        # Issue 1246: a deploy that records a commit gives the release
        # its revision, and says nothing of it.

        deployed = daemon.muructl(
            "deploy",
            "shop",
            str(project),
            "--python",
            sys.executable,
            "--metadata",
            "commit=4f2a9c1",
        )
        assert "revision is unknown" not in deployed.stdout + deployed.stderr
        serving = [row for row in daemon.releases("shop") if row["serving"]]
        newest = serving[0]["release"].split("@")[1]
        daemon.wait_for_routing("shop")
        deadline = time.monotonic() + 30
        named = ""

        while not named.endswith("[4f2a9c1]") and time.monotonic() < deadline:
            time.sleep(0.1)
            named = json.loads(daemon.get("/").body)["APP_IS"]

        assert named == f"shop/{newest}/shop/[4f2a9c1]"
    finally:
        daemon.stop()
