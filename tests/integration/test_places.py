"""Named places (issue 1030, design specification sections 4.9, 8.7 and
13.8, ADR 0096).

A project declares the directories it needs by name in
`[tool.muru.places]`, each way Muru runs binds them, and settings and
processes refer to them by name. Under `muructl run` the project's run
table, `muru.local.toml` and `--place` bind them, each over the one
before; under the daemon an application's `[app.NAME.places]` table in an
applied file does, over the machine-wide `[places]` of the daemon's own
file. `muructl serve` has its own test beside its others.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import textwrap
from pathlib import Path

import pytest
from support import server as support
from support.daemon import start_daemon

APP = textwrap.dedent(
    """
    import json
    import os


    def application(environ, start_response):
        path = environ["PATH_INFO"]

        if path.startswith("/hint/"):
            hinted = os.path.join(os.environ["MURU_PLACE_REPORTS"], path[6:])
            start_response("200 OK", [("Content-Type", "text/plain"), ("X-Muru-Sendfile", hinted)])
            return [b""]

        if path.startswith("/datasets/"):
            start_response("404 Not Found", [("Content-Type", "text/plain")])
            return [b"from the application\\n"]

        given = {
            name: value
            for name, value in os.environ.items()
            if name.startswith("MURU_PLACE_") or name in ("HF_HOME", "DB_DIR", "HANDBOOK_DIR")
        }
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
    sendfile_roots = ["reports:"]

    [tool.muru.places]
    datasets = {}
    reports = { default = "media:reports", create = "dir", mode = 0o750 }
    archive = { default = "reports:archive", create = "dir" }
    fixtures = "tests/fixtures"
    models = { default = "data:models", create = "parents" }

    [tool.muru.env]
    HF_HOME = { place = "models:hf" }
    DB_DIR = { place = "data" }

    [[tool.muru.static]]
    path = "/datasets/"
    dir = "datasets:public"
    """
)


def write_project(project: Path, extra: str = "") -> None:
    project.mkdir(parents=True, exist_ok=True)
    (project / "app.py").write_text(APP)
    (project / "tests" / "fixtures").mkdir(parents=True, exist_ok=True)
    (project / "pyproject.toml").write_text(PROJECT + extra)


def write_datasets(directory: Path, text: str) -> None:
    (directory / "public").mkdir(parents=True, exist_ok=True)
    (directory / "public" / "a.txt").write_text(text)


def refused_run(project: Path, *args: str) -> str:
    """What `muructl run` says when it refuses to start."""

    with pytest.raises(RuntimeError) as refused:
        support.start(None, workers=1, threads=1, chdir=project, args=args)

    return str(refused.value)


def test_a_run_binds_the_projects_places_and_gives_them_to_the_application(
    tmp_path: Path,
) -> None:
    project = tmp_path / "shop"
    write_project(project)
    write_datasets(project / "sample", "sample\n")
    write_datasets(tmp_path / "local", "local\n")
    write_datasets(tmp_path / "flag", "outside\n")

    # A place with no default must be bound, and a binding that nothing
    # declares or uses is a misspelling.

    said = refused_run(project)
    assert (
        "place datasets has no directory: bind it with [places] in muru.local.toml or "
        "--place datasets=DIR"
    ) in said, said
    said = refused_run(project, "--place", "datasets=sample", "--place", "dataset=sample")
    assert (
        'place "dataset" is bound but nothing declares or uses it; did you mean "datasets"?'
    ) in said, said

    # Rule 3: an absolute path is a binding's to give, and the table
    # committed with the project names none.

    (project / "pyproject.toml").write_text(
        PROJECT.replace('["reports:"]', f'["reports:", "{tmp_path}"]')
    )
    said = refused_run(project, "--place", "datasets=sample")
    assert f'[tool.muru] sendfile_roots: "{tmp_path}" is an absolute path; declare a place' in said
    write_project(project, f'\n[tool.muru.run.places]\ndatasets = "{tmp_path / "local"}"\n')
    said = refused_run(project)
    assert "[tool.muru.run.places]: place datasets:" in said and "is an absolute path" in said

    # A place in the data directory is given to the application and
    # never served, and places that refer to each other in a circle are
    # refused by the chain.

    write_project(project, "")
    (project / "pyproject.toml").write_text(PROJECT.replace('["reports:"]', '["models:"]'))
    said = refused_run(project, "--place", "datasets=sample")
    assert "is in the data directory outside its media part, which is never served" in said, said
    write_project(project)
    said = refused_run(project, "--place", "datasets=sample", "--place", "reports=archive:")
    assert "place archive refers to itself: archive -> reports -> archive" in said, said

    # The run table binds the place for every checkout, from the project.

    write_project(project, '\n[tool.muru.run.places]\ndatasets = "sample"\n')
    server = support.start(
        None, workers=1, threads=1, chdir=project, env={"MURU_PLACE_STALE": "/somewhere/else"}
    )

    try:
        given = json.loads(server.get("/").body)
        data = Path(given["DB_DIR"])
        assert data.parent.parent == Path(os.environ["MURU_STATE_DIR"]) / "runs"
        assert given == {
            "MURU_PLACE_DATASETS": str(project.resolve() / "sample"),
            "MURU_PLACE_REPORTS": str(data / "media" / "reports"),
            "MURU_PLACE_ARCHIVE": str(data / "media" / "reports" / "archive"),
            "MURU_PLACE_FIXTURES": str(project.resolve() / "tests" / "fixtures"),
            "MURU_PLACE_MODELS": str(data / "models"),
            "HF_HOME": str(data / "models" / "hf"),
            "DB_DIR": str(data),
        }, "an inherited MURU_PLACE_ variable does not reach the application"

        # What asked for its directory has it, with its mode where one
        # is given, and the run says where each place is.

        assert (data / "media" / "reports").stat().st_mode & 0o7777 == 0o750
        assert (data / "media" / "reports" / "archive").is_dir()
        assert (data / "models").is_dir()
        log = server.log()
        assert f"place datasets  {project.resolve() / 'sample'}" in log, log
        assert f"place reports   {data / 'media' / 'reports'}" in log, log

        # A root and a static entry in a place serve from where it is.

        (data / "media" / "reports" / "r.txt").write_text("a report\n")
        assert server.get("/hint/r.txt").body == b"a report\n"
        assert server.get("/datasets/a.txt").body == b"sample\n"
    finally:
        server.stop()

    # muru.local.toml replaces the run table's binding for this machine
    # and --place replaces both. A relative path is the project's in
    # each, wherever the command runs, and an absolute one is allowed.

    write_datasets(project / "local", "local\n")
    write_datasets(project / "flag", "flag\n")
    (project / "muru.local.toml").write_text('[places]\ndatasets = "local"\n')
    server = support.start(None, workers=1, threads=1, chdir=project)

    try:
        assert server.get("/datasets/a.txt").body == b"local\n"
        assert json.loads(server.get("/").body)["MURU_PLACE_DATASETS"] == str(
            project.resolve() / "local"
        )
    finally:
        server.stop()

    for flag, body in [
        ("datasets=flag", b"flag\n"),
        (f"datasets={tmp_path / 'flag'}", b"outside\n"),
    ]:
        server = support.start(None, workers=1, threads=1, chdir=project, args=["--place", flag])

        try:
            assert server.get("/datasets/a.txt").body == body
        finally:
            server.stop()

    # A relative path that leaves the project is refused, saying what to
    # write instead.

    said = refused_run(project, "--place", "datasets=../flag")
    assert (
        '--place: place datasets: "../flag" has a .. in it; a relative path is a directory in '
        "the project: give an absolute path for a directory elsewhere"
    ) in said, said

    # A command run on its own for the project has the run's places.

    alone = subprocess.run(
        [
            str(support.muructl_path()),
            "exec",
            "--python",
            sys.executable,
            "--",
            "python",
            "-c",
            "import os; print(os.environ['MURU_PLACE_DATASETS'], os.environ['HF_HOME'])",
        ],
        cwd=project,
        capture_output=True,
        text=True,
        check=True,
    )
    assert alone.stdout.split() == [str(project.resolve() / "local"), str(data / "models" / "hf")]

    # A missing directory that nothing asked to be made stops the start.

    said = refused_run(project, "--place", f"datasets={tmp_path / 'nowhere'}")
    assert (
        f"place datasets: the directory {tmp_path / 'nowhere'} does not exist; make "
        "it, or set create on the place"
    ) in said, said


def test_the_daemon_binds_an_applications_places_from_applied_files(tmp_path: Path) -> None:
    site = tmp_path / "site"
    project = site / "app"
    write_project(project)
    write_datasets(site / "datasets", "beside the file\n")
    write_datasets(tmp_path / "research" / "datasets", "machine-wide\n")
    (tmp_path / "handbook").mkdir()
    (tmp_path / "daemon").mkdir()

    daemon = start_daemon(
        tmp_path / "daemon", config_extra=f"[places]\nresearch = '{tmp_path / 'research'}'\n"
    )
    state = tmp_path / "daemon" / "state"
    data = state / "data" / "shop"
    release = textwrap.dedent(
        f"""
        [app.shop.release.r1]
        source = "app"
        python = "{sys.executable}"
        """
    )
    file = site / "shop.toml"

    def apply(places: str, releases: str = release) -> tuple[int, str]:
        file.write_text(places + releases)
        done = daemon.muructl("apply", "-f", str(file), check=False)
        return done.returncode, done.stdout + done.stderr

    try:
        # A place with no default must be bound, a misspelled binding is
        # refused with the name it is closest to, and nothing is applied.

        code, said = apply("")
        assert code != 0
        assert (
            "shop@r1: place datasets has no directory: bind it with [app.shop.places] in a "
            'file muructl apply reads (datasets = "DIR"), or [places] in the daemon\'s '
            "configuration file"
        ) in said, said
        code, said = apply('[app.shop.places]\ndatasets = "datasets"\ndataset = "/srv/x"\n')
        assert (
            '[app.shop.places]: place "dataset" is bound but nothing declares or uses it; did '
            'you mean "datasets"?'
        ) in said, said
        assert daemon.releases("shop") == []

        # A relative binding is beside the file, as the release's source
        # is, and the operator may bind a place of their own for a
        # variable the file adds.

        code, said = apply(
            f'[app.shop.places]\ndatasets = "datasets"\nhandbook = "{tmp_path / "handbook"}"\n\n'
            '[app.shop.env]\nHANDBOOK_DIR = { place = "handbook" }\n'
        )
        assert code == 0, said
        daemon.wait_for_routing("shop")
        given = json.loads(daemon.get("/").body)
        assert given == {
            "MURU_PLACE_DATASETS": str(site / "datasets"),
            "MURU_PLACE_HANDBOOK": str(tmp_path / "handbook"),
            "MURU_PLACE_REPORTS": str(data / "media" / "reports"),
            "MURU_PLACE_ARCHIVE": str(data / "media" / "reports" / "archive"),
            "MURU_PLACE_FIXTURES": str(project / "tests" / "fixtures"),
            "MURU_PLACE_MODELS": str(data / "models"),
            "HF_HOME": str(data / "models" / "hf"),
            "DB_DIR": str(data),
            "HANDBOOK_DIR": str(tmp_path / "handbook"),
        }
        assert (data / "media" / "reports").stat().st_mode & 0o7777 == 0o750
        (data / "media" / "reports" / "r.txt").write_text("a report\n")
        assert daemon.get("/hint/r.txt").body == b"a report\n"
        assert daemon.get("/datasets/a.txt").body == b"beside the file\n"

        # A command sees the places the release sees.

        shown = daemon.muructl(
            "exec", "shop", "--", "python", "-c", "import os; print(os.environ['HF_HOME'])"
        ).stdout
        assert shown.strip() == str(data / "models" / "hf")

        # A deploy's plan says which place a variable is given.

        planned = daemon.muructl(
            "deploy", "shop", str(project), "--python", sys.executable, "--dry-run"
        ).stdout
        assert "env HF_HOME = the place models:hf ([tool.muru.env])" in planned, planned
        assert "env DB_DIR = the place data ([tool.muru.env])" in planned, planned

        # The export writes the references as they were written and the
        # application's bindings with its table, and applies back.

        exported = daemon.muructl("deployment", "export").stdout
        assert f'[app.shop.places]\ndatasets = "{site / "datasets"}"' in exported, exported
        assert 'sendfile_roots = ["reports:"]' in exported, exported
        assert 'dir = "datasets:public"' in exported, exported
        assert '[app.shop.env.HANDBOOK_DIR]\nplace = "handbook"' in exported, exported
        assert str(data) not in exported, exported
        again = tmp_path / "exported.toml"
        again.write_text(exported)
        unchanged = daemon.muructl("apply", "-f", str(again), "--dry-run").stdout
        assert "no changes" in unchanged, unchanged

        # A binding a release still needs cannot be dropped, and an
        # absolute path is refused in a release's own table.

        code, said = apply("")
        assert "shop@r1: place datasets has no directory" in said, said
        code, said = apply(
            '[app.shop.places]\ndatasets = "datasets"\n',
            release + f'sendfile_roots = ["{tmp_path}"]\n',
        )
        assert "is an absolute path; declare a place in [tool.muru.places]" in said, said

        # The application's binding may refer to a machine-wide place of
        # the daemon's own file; the releases started after it follow.

        code, said = apply(
            '[app.shop.places]\ndatasets = "research:datasets"\n'
            f'handbook = "{tmp_path / "handbook"}"\n\n'
            '[app.shop.env]\nHANDBOOK_DIR = { place = "handbook" }\n',
            release + release.replace("r1", "r2") + "\n[app.shop]\nserving = 'r2'\n",
        )
        assert code == 0, said
        daemon.wait_for_state("shop@r2", "ready")
        daemon.wait_for_routing("shop")
        given = json.loads(daemon.get("/").body)
        assert given["MURU_PLACE_DATASETS"] == str(tmp_path / "research" / "datasets")
        assert daemon.get("/datasets/a.txt").body == b"machine-wide\n"
    finally:
        daemon.stop()
