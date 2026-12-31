"""The run table and muru.local.toml (design specification section 13.1):
the settings only `muructl run` has live in the project's `[tool.muru.run]`
table, a developer's own `muru.local.toml` lays over it, and a flag wins
over both."""

from __future__ import annotations

import json
import re
import shutil
import subprocess
import sys
import time
import tomllib
from pathlib import Path

import pytest
from support import server as support


def project(directory: Path, run_table: str = "", local: str = "") -> Path:
    """A project serving the plain WSGI fixture, with a run table."""

    directory.mkdir(exist_ok=True)
    shutil.copy(support.FIXTURES / "plain_wsgi.py", directory / "app.py")
    (directory / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'app:application'\n\n[tool.muru.run]\n" + run_table
    )

    if local:
        (directory / "muru.local.toml").write_text(local)

    return directory


def muructl() -> Path:
    path = support.muructl_path()

    if path is None or not support.extension_available():
        pytest.skip("muructl and the extension must be built")

    return path


def start(directory: Path, *args: str, dashboard: bool = True) -> support.Server:
    """Start `muructl run` on the project with no --bind, so the table's
    ports are the ones served, and find them in the serving line. The
    dashboard is on a free port unless `dashboard` is False, which leaves
    it to the table."""

    log = support.temporary_log("muru-run-settings-")
    dashboard_options, dashboard_port = support.dashboard_args(args) if dashboard else ([], None)

    with log.open("wb") as handle:
        process = subprocess.Popen(
            [
                str(muructl()),
                "run",
                str(directory),
                "--python",
                sys.executable,
                "--processes",
                "1",
                *dashboard_options,
                *args,
            ],
            stdout=handle,
            stderr=subprocess.STDOUT,
        )

    server = support.Server(0, process, log, 1, 1, None, dashboard_port)
    deadline = time.monotonic() + 30

    while time.monotonic() < deadline:
        text = server.log()
        serving = re.search(r"muru: serving .* on (.*) with", text)

        if serving:
            http = re.search(r"http://127\.0\.0\.1:(\d+)", serving.group(1))
            https = re.search(r"https://127\.0\.0\.1:(\d+)", serving.group(1))
            assert http is not None, text
            server.port = int(http.group(1))
            server.https_port = int(https.group(1)) if https else None
            return server

        if process.poll() is not None:
            server.stop()
            raise RuntimeError(f"muructl exited:\n{text}")

        time.sleep(0.05)

    server.stop()
    raise RuntimeError(f"muructl did not announce its listeners:\n{server.log()}")


def test_the_run_table_sets_how_the_project_is_served(tmp_path: Path) -> None:
    port = support.free_port()
    https_port = support.free_port()
    directory = project(
        tmp_path / "project",
        f"port = {port}\nhttps = true\nhttps_port = {https_port}\nhosts = ['shop.localhost']\n"
        "reload = false\naccess_log = 'http-errors'\naccess_log_file = 'errors.jsonl'\n"
        "dashboard = 'off'\n",
    )
    server = start(directory, dashboard=False)

    try:
        assert server.port == port
        assert server.https_port == https_port
        assert server.get("/").status == 200
        assert server.wait_for_log("shop.localhost")
        assert "watching" not in server.log()
        assert "dashboard" not in server.log()

        # HTTP errors, to a file in the project: a 200 is not logged, a 404 is,
        # and the terminal has no access lines.

        log = directory / "errors.jsonl"
        assert server.get("/missing").status == 404
        deadline = time.monotonic() + 5

        while time.monotonic() < deadline and not (log.exists() and log.read_text()):
            time.sleep(0.05)

        records = [json.loads(line) for line in log.read_text().splitlines()]
        assert [(record["status"], record["target"]) for record in records] == [(404, "/missing")]
        assert not re.search(
            r"^(?:\d{4}-\d\d-\d\dT)?\d\d:\d\d:\d\d\.\d{3}Z? \d{3} ",
            server.timed_log(),
            re.MULTILINE,
        )
    finally:
        server.stop()

    # --print-config writes the table as the run would use it.

    completed = subprocess.run(
        [
            str(muructl()),
            "run",
            str(directory),
            "--print-config",
            "--python",
            sys.executable,
        ],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    table = tomllib.loads(completed.stdout)["run"]
    assert (table["port"], table["https_port"], table["https"]) == (port, https_port, True)
    assert f"# The interpreter is Python {sys.version_info[0]}." in completed.stdout
    assert f" at {sys.executable} (from --python)." in completed.stdout


def test_the_local_file_lays_over_the_table_and_a_flag_over_both(tmp_path: Path) -> None:
    table_port = support.free_port()
    local_port = support.free_port()
    flag_port = support.free_port()
    directory = project(
        tmp_path / "project",
        f"port = {table_port}\nhosts = ['table.localhost']\nreload = false\n",
        local=f"[run]\nport = {local_port}\nhosts = ['local.localhost']\nhttps = true\n",
    )
    server = start(directory)

    try:
        assert server.port == local_port
        assert server.https_port is not None
        assert server.wait_for_log("muru: using [run] from")
        assert server.wait_for_log("table.localhost, local.localhost")
        assert "not covered" not in server.log(), "no .gitignore, nothing to say"
    finally:
        server.stop()

    # A .gitignore that does not name the file is said once; one that
    # does is not.

    (directory / ".gitignore").write_text(".venv/\n")
    server = start(directory, "--port", str(flag_port), "--no-https")

    try:
        assert server.port == flag_port
        assert server.https_port is None
        assert server.wait_for_log("muru.local.toml is not covered by the project's .gitignore")
    finally:
        server.stop()

    (directory / ".gitignore").write_text(".venv/\nmuru.local.toml\n")
    server = start(directory)

    try:
        assert server.wait_for_log("muru: using [run] from")
        assert "not covered" not in server.log()
    finally:
        server.stop()


def test_print_config_says_where_each_setting_came_from(tmp_path: Path) -> None:
    # Section 13.1: the settings the run would use, in the shape of the
    # project's file, each with the layer that set it.

    directory = project(
        tmp_path / "project",
        "port = 8123\nhosts = ['table.localhost']\naccess_log = 'all'\n",
        local="[run]\nhosts = ['local.localhost']\naccess_log = ['errors', 'slow:2s']\n",
    )
    pyproject = directory / "pyproject.toml"
    pyproject.write_text(
        pyproject.read_text().replace("[tool.muru.run]", "threads = 6\n\n[tool.muru.run]")
        + "\n[tool.muru.serve]\nprocesses = 9\n\n[tool.muru.env]\nNAME = 'value'\n"
    )
    flags = ["--processes", "2", "--host", "flag.localhost", "--no-reload"]
    completed = subprocess.run(
        [str(muructl()), "run", str(directory), "--print-config", *flags],
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    )
    printed = completed.stdout
    table = f"[tool.muru] in {pyproject}"
    run_table = f"[tool.muru.run] in {pyproject}"
    local = f"[run] in {directory / 'muru.local.toml'}"

    def source(key: str) -> str:
        lines = [line for line in printed.splitlines() if line.startswith(f"{key} = ")]
        assert len(lines) == 1, printed
        return lines[0].split("# ", 1)[1]

    assert printed.startswith(
        "# The settings this muructl run would use, and where each came from.\n"
    ), printed
    assert source("entrypoint") == table
    assert source("threads") == table
    assert source("processes") == "command line"
    assert source("sync_threads") == "default"
    assert source("loop") == "default"
    assert source("port") == run_table
    assert source("access_log") == local
    assert source("reload") == "command line"
    assert source("hosts") == f"{run_table}, then {local}, then command line"
    assert f"# Used as {pyproject} has them: env." in printed
    assert "# The serve table is muructl serve's, and is not read here." in printed

    # It reads as the project's file does: the application's settings,
    # then the run table, and nothing of the daemon's format.

    document = tomllib.loads(printed)
    assert document["processes"] == 2 and document["threads"] == 6
    assert document["run"]["port"] == 8123 and document["run"]["access_log"] == [
        "errors",
        "slow:2s",
    ]
    assert document["run"]["hosts"] == ["table.localhost", "local.localhost", "flag.localhost"]
    assert "listener" not in document and "app" not in document


def test_the_run_table_turns_tracing_on_for_runs_alone(tmp_path: Path) -> None:
    # The run table's tracing takes the place of the project's for a run;
    # muru.local.toml's, then a flag, take the place of the run table's.

    directory = project(tmp_path / "project", "tracing = true\n")
    pyproject = directory / "pyproject.toml"
    pyproject.write_text(
        pyproject.read_text().replace("[tool.muru.run]", "tracing = false\n\n[tool.muru.run]")
    )

    def tracing(*flags: str) -> tuple[str, str]:
        completed = subprocess.run(
            [str(muructl()), "run", str(directory), "--print-config", *flags],
            capture_output=True,
            text=True,
            check=True,
            timeout=30,
        )
        lines = [line for line in completed.stdout.splitlines() if line.startswith("tracing = ")]
        assert len(lines) == 1, completed.stdout
        value, source = lines[0].removeprefix("tracing = ").split("# ", 1)
        return value.strip(), source

    assert tracing() == ("true", f"[tool.muru.run] in {pyproject}")

    local = directory / "muru.local.toml"
    local.write_text("[run]\ntracing = false\n")
    assert tracing() == ("false", f"[run] in {local}")

    local.write_text("tracing = false\n")
    assert tracing() == ("false", str(local))
    assert tracing("--tracing") == ("true", "command line")


def test_the_run_table_turns_the_import_report_on_for_runs_alone(tmp_path: Path) -> None:
    # As tracing does: the run table's import_report takes the place of
    # the project's for a run, and muru.local.toml's, then a flag, take
    # the place of the run table's.

    directory = project(tmp_path / "project", "import_report = true\n")
    pyproject = directory / "pyproject.toml"
    pyproject.write_text(
        pyproject.read_text().replace("[tool.muru.run]", "import_report = false\n\n[tool.muru.run]")
    )

    def import_report(*flags: str) -> tuple[str, str]:
        completed = subprocess.run(
            [str(muructl()), "run", str(directory), "--print-config", *flags],
            capture_output=True,
            text=True,
            check=True,
            timeout=30,
        )
        lines = [
            line for line in completed.stdout.splitlines() if line.startswith("import_report = ")
        ]
        assert len(lines) == 1, completed.stdout
        value, source = lines[0].removeprefix("import_report = ").split("# ", 1)
        return value.strip(), source

    assert import_report() == ("true", f"[tool.muru.run] in {pyproject}")

    local = directory / "muru.local.toml"
    local.write_text("[run]\nimport_report = false\n")
    assert import_report() == ("false", f"[run] in {local}")

    local.write_text("import_report = false\n")
    assert import_report() == ("false", str(local))
    assert import_report("--import-report") == ("true", "command line")

    local.unlink()
    assert import_report("--no-import-report") == ("false", "command line")


def test_mistakes_name_the_file_they_are_in(tmp_path: Path) -> None:
    directory = project(tmp_path / "project", "port = 'free'\n")
    refused = subprocess.run(
        [str(muructl()), "run", str(directory), "--python", sys.executable],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    assert refused.returncode != 0
    assert 'pyproject.toml: [run] port = "free" is not a port number or auto' in refused.stderr

    project(directory, "", local="entrypoint = 'other:application'\n")
    refused = subprocess.run(
        [str(muructl()), "run", str(directory), "--python", sys.executable],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    assert refused.returncode != 0
    assert "entrypoint is not a key of muru.local.toml" in refused.stderr
    assert "belong in" in refused.stderr and "pyproject.toml" in refused.stderr


def test_a_named_env_file_overrides_the_table_and_is_shown_as_a_layer(tmp_path: Path) -> None:
    directory = project(tmp_path / "project", "env_file = 'settings.env'\n")
    (directory / "app.py").write_text(
        "import json, os\n"
        "def application(environ, start_response):\n"
        "    start_response('200 OK', [('Content-Type', 'application/json')])\n"
        "    names = ('FROM_TABLE', 'FROM_BOTH', 'FROM_FILE')\n"
        "    return [json.dumps({name: os.environ.get(name) for name in names}).encode()]\n"
    )
    pyproject = directory / "pyproject.toml"
    pyproject.write_text(
        pyproject.read_text() + "\n[tool.muru.env]\nFROM_TABLE = 'table'\nFROM_BOTH = 'table'\n"
    )
    (directory / "settings.env").write_text(
        "export FROM_BOTH='file'\nFROM_FILE=\"hidden\" # note\n"
    )
    (directory / ".env").write_text("FROM_FILE=picked up by itself\n")

    def printed(*flags: str) -> str:
        return subprocess.run(
            [str(muructl()), "run", str(directory), "--print-config", *flags],
            capture_output=True,
            text=True,
            check=True,
            timeout=30,
        ).stdout

    # The table's file is one layer and a flag's is the one above it, and
    # the report names the variables but never their values.

    # The comments are aligned by the longest key, so the spacing before
    # them is not compared.

    def setting(output: str, line: str) -> bool:
        return line in [re.sub(r" {2,}#", " #", each) for each in output.splitlines()]

    output = printed()
    named = directory.resolve() / "settings.env"
    assert setting(output, f'env_file = "{named}" # [tool.muru.run] in {pyproject}'), output
    assert "settings.env sets FROM_BOTH, FROM_FILE. Over [tool.muru.env]: FROM_BOTH." in output
    assert "hidden" not in output, output

    (directory / "other.env").write_text("FROM_FILE=other\n")
    output = printed("--env-file", "other.env")
    other = directory.resolve() / "other.env"
    assert setting(output, f'env_file = "{other}" # command line'), output

    # The run starts with the file over the table, and only a named file
    # is read, so .env beside it changes nothing.

    server = start(directory, "--port", str(support.free_port()))

    try:
        seen = json.loads(server.get("/").body)
    finally:
        server.stop()

    assert seen == {"FROM_TABLE": "table", "FROM_BOTH": "file", "FROM_FILE": "hidden"}


def test_an_env_file_that_cannot_be_read_stops_the_run(tmp_path: Path) -> None:
    directory = project(tmp_path / "project")
    (directory / "bad.env").write_text("GOOD=1\nNO EQUALS SIGN\n")

    def refused(name: str) -> str:
        completed = subprocess.run(
            [str(muructl()), "run", str(directory), "--env-file", name, "--print-config"],
            capture_output=True,
            text=True,
            check=False,
            timeout=30,
        )
        assert completed.returncode != 0, completed.stdout
        return completed.stderr

    assert "bad.env: line 2: expected NAME=VALUE" in refused("bad.env")
    assert "missing.env" in refused("missing.env")
