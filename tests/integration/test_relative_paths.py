"""What a relative path means on a muructl command line (design
specification section 13, issue 1160): every command here is started
from the directory above the project, with the project and its paths
given as relative ones.

A relative path is relative to what it names. A directory that belongs
to the release (a static entry's, a file hint root) is in the source,
and `..` and an absolute path are refused. A file or directory muructl
reads for the project (`--python` with a directory in it, `--env-file`,
`--tls-cert`, `--reload-dir`, `--access-log-file`, `--data-dir`) is the
project's, and `..` and an absolute path are allowed. Which project,
where the machine keeps things and where a command writes its output
are taken from the directory the command runs in. Each flag has a row
here, with the variable and the serve table key that stand for it."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest
from support import server as support

APP = """\
import json
import os


def app(environ, start_response):
    if environ["PATH_INFO"] == "/file":
        path = os.path.join(os.getcwd(), "files", "hello.txt")
        start_response("200 OK", [("X-Muru-Sendfile", path)])
        return [b""]

    if environ["PATH_INFO"] == "/given":
        names = ["MURU_DATA_DIR", "MURU_MEDIA_DIR", "FROM_ENV_FILE"]
        start_response("200 OK", [("Content-Type", "application/json")])
        return [json.dumps({name: os.environ.get(name) for name in names}).encode()]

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


# The three ways a path is written, each with the directory it names for
# a flag that is the project's: `here` is the directory the commands run
# in and the project is `here/proj`.

FORMS = ["relative", "dotdot", "absolute"]


def written(form: str, here: Path, name: str) -> tuple[str, Path]:
    """`name` written in `form`, and the path a flag that is the
    project's means by it."""

    if form == "relative":
        return name, here / "proj" / name

    if form == "dotdot":
        return f"../{name}", here / "proj" / ".." / name

    return str(here / name), here / name


def serve_setting(here: Path, how: str, name: str, value: str) -> tuple[list[str], dict[str, str]]:
    """A setting of `muructl serve` given by its flag, its variable or its
    key in the serve table: the arguments and the environment."""

    if how == "flag":
        return [f"--{name.replace('_', '-')}", value], {}

    if how == "variable":
        return [], {f"MURU_SERVE_{name.upper()}": value}

    with (here / "proj" / "pyproject.toml").open("a") as file:
        file.write(f'\n[tool.muru.serve]\n{name} = "{value}"\n')

    return [], {}


# Each row is a command that reads one file of the project and says
# which file it could not read: the command's arguments, with VALUE where
# the path goes, and what follows the directory in the path it names.

READS = {
    "run --python": (
        ["run", "proj", "--python", "VALUE/bin/python", "--print-config"],
        "bin/python",
    ),
    "run --env-file": (["run", "proj", "--env-file", "VALUE/.env", "--print-config"], ".env"),
    "run --tls-cert": (
        ["run", "proj", "--tls-cert", "VALUE/c.pem", "--tls-key", "VALUE/k.pem", "--port", "auto"],
        "c.pem",
    ),
    "check --python": (["check", "proj", "--python", "VALUE/bin/python"], "bin/python"),
    "check --env-file": (["check", "proj", "--env-file", "VALUE/.env"], ".env"),
    "exec --python": (
        ["exec", "--chdir", "proj", "--python", "VALUE/bin/python", "--", "python", "-c", "pass"],
        "bin/python",
    ),
}


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize("row", READS)
def test_a_file_read_for_the_project_is_the_projects(project: Path, row: str, form: str) -> None:
    arguments, rest = READS[row]
    value, path = written(form, project, "absent")
    command = [argument.replace("VALUE", value) for argument in arguments]

    if "--python" not in command:
        command += ["--python", sys.executable]

    completed = run(project, *command)
    assert completed.returncode != 0, completed.stdout
    assert str(path / rest) in completed.stdout + completed.stderr, completed.stderr


# The interpreter is an option and a variable, and no key of the serve
# table (issue 1158).

SERVE_SETTINGS = [
    ("python", "flag"),
    ("python", "variable"),
    ("data_dir", "flag"),
    ("data_dir", "variable"),
    ("data_dir", "key"),
]


@pytest.mark.parametrize("form", FORMS)
@pytest.mark.parametrize(("name", "how"), SERVE_SETTINGS)
def test_a_serve_setting_that_is_the_projects_is_one_by_flag_variable_and_key(
    project: Path, name: str, how: str, form: str
) -> None:
    value, path = written(form, project, "absent")
    rest = "bin/python" if name == "python" else ""
    setting, variables = serve_setting(project, how, name, f"{value}/{rest}".rstrip("/"))
    command = ["serve", "--chdir", "proj", "--run-dir", str(support.short_dir("muru-serve-"))]

    if name != "python":
        command += ["--python", sys.executable]

    completed = run(project, *command, "--listen", "127.0.0.1:0", *setting, env=variables)
    assert completed.returncode != 0, completed.stdout
    assert str(path / rest).rstrip("/") in completed.stdout + completed.stderr, completed.stderr


@pytest.mark.parametrize("how", ["flag", "variable"])
@pytest.mark.parametrize("name", ["run_dir", "runtime_dir"])
def test_a_serve_location_is_taken_from_the_directory_the_command_runs_in(
    project: Path, name: str, how: str
) -> None:
    # Neither is a key of the serve table (issue 1169), so each is a line
    # after the table --print-config prints, with what named it.

    setting, variables = serve_setting(project, how, name, "sub/dir")
    shown = run(
        project, "serve", "--chdir", "proj", "--python", sys.executable, "--print-config", *setting,
        env=variables,
    )  # fmt: skip

    what = name.removesuffix("_dir")
    source = "command line" if how == "flag" else f"MURU_SERVE_{name.upper()}"
    assert shown.returncode == 0, shown.stdout + shown.stderr
    assert f"# The {what} directory is {project / 'sub' / 'dir'} ({source})." in shown.stdout
    assert f"{name} =" not in shown.stdout, shown.stdout


def test_print_config_shows_a_path_of_the_projects_as_the_absolute_one(project: Path) -> None:
    # Issue 1170: what the path names, whether a flag or a key gave it,
    # with a part of the data directory from the data directory and a
    # request for an interpreter as written. A place keeps its reference
    # beside the directory it is.

    here = project / "proj"

    with (here / "pyproject.toml").open("a") as file:
        file.write('\n[tool.muru.run]\ndata_dir = "var"\nreload_dirs = ["lib"]\n')
        file.write('\n[tool.muru.serve]\ndata_dir = "var"\nmedia_dir = "m"\n')
        file.write('\n[tool.muru.places]\nreports = "media:reports"\nold = "reports:old"\n')

    (here / ".env").write_text("")
    ran = run(project, "run", "proj", "--python", "python3", "--env-file", ".env", "--print-config")
    assert ran.returncode == 0, ran.stdout + ran.stderr

    for line in (
        'python = "python3"',
        f'env_file = "{here / ".env"}"',
        f'data_dir = "{here / "var"}"',
        f'reload_dirs = ["{here / "lib"}"]',
    ):
        assert line in ran.stdout, ran.stdout

    # Serve names the interpreter it found, and what named it.

    (here / "venv" / "bin").mkdir(parents=True)
    (here / "venv" / "bin" / "python").symlink_to(sys.executable)
    served = run(
        project, "serve", "--chdir", "proj", "--print-config",
        env={"MURU_SERVE_PYTHON": "venv/bin/python"},
    )  # fmt: skip
    assert served.returncode == 0, served.stdout + served.stderr
    assert "# The interpreter is Python " in served.stdout, served.stdout
    assert "(from MURU_SERVE_PYTHON)." in served.stdout, served.stdout

    assert "python =" not in served.stdout, served.stdout

    for line in (
        f'data_dir = "{here / "var"}"',
        f'media_dir = "{here / "var" / "m"}"',
        f'static_dir = "{here / "staticfiles"}"',
        f"place reports is {here / 'var' / 'm' / 'reports'} "
        "(its default in [tool.muru.places]; as media:reports).",
        f"place old is {here / 'var' / 'm' / 'reports' / 'old'} "
        "(its default in [tool.muru.places]; as reports:old).",
    ):
        assert line in served.stdout, served.stdout


@pytest.mark.parametrize("name", ["python", "run_dir", "runtime_dir"])
def test_the_serve_table_takes_no_interpreter_or_location(project: Path, name: str) -> None:
    setting, variables = serve_setting(project, "key", name, "/somewhere")
    refused = run(project, "serve", "--chdir", "proj", "--print-config", *setting, env=variables)

    said = refused.stdout + refused.stderr
    option = "--" + name.replace("_", "-")
    assert refused.returncode != 0, said
    assert f"{name} is not a key of the serve table" in said, said
    assert option in said and f"MURU_SERVE_{name.upper()}" in said, said


def test_a_settings_file_and_a_build_target_are_taken_from_where_the_command_runs(
    project: Path,
) -> None:
    # The file --config names is read from here, not from the project,
    # and a relative path in it is the project's.

    (project / "conf").mkdir()
    (project / "conf" / "serve.toml").write_text('[serve]\ndata_dir = "var"\n')
    shown = run(
        project, "serve", "--chdir", "proj", "--config", "conf/serve.toml", "--python",
        sys.executable, "--print-config",
    )  # fmt: skip
    mounted = project / "conf" / "serve.toml"
    assert shown.returncode == 0, shown.stdout + shown.stderr
    assert f"The settings of {mounted} are read over them." in shown.stdout, shown.stdout
    assert f'data_dir = "{project / "proj" / "var"}"' in shown.stdout, shown.stdout
    assert f"# [serve] in {mounted}" in shown.stdout, shown.stdout

    # A build: uv is a stand-in that says what it was given and where it
    # ran. It is named by a relative MURU_UV (issue 1163) and runs in the
    # project, with the project and the interpreter as absolute paths and
    # the environment where --target says from here.

    stand_in = project / "tools" / "uv"
    stand_in.parent.mkdir()
    stand_in.write_text(
        "#!/bin/sh\n"
        'case "$*" in *--version*) echo "uv 0.9.9"; exit 0;; esac\n'
        'echo "given: $* in $PWD for $UV_PROJECT_ENVIRONMENT" >&2\n'
        "exit 1\n"
    )
    stand_in.chmod(0o755)
    (project / "proj" / "uv.lock").write_text("")

    built = run(
        project, "build", "proj", "--python", "py/bin/python", "--target", "out/venv",
        env={"MURU_UV": "tools/uv"},
    )  # fmt: skip
    proj = project / "proj"
    given = f"--project {proj} --python {proj / 'py' / 'bin' / 'python'} in {proj} for "
    assert given + str(project / "out" / "venv") in built.stderr, built.stderr


def test_a_directory_of_the_release_is_in_the_source_or_a_place(project: Path) -> None:
    # A static entry and a file hint root: a relative path is written as
    # it is, to be resolved against each release's source, a place
    # reference is kept, and what leaves the source is refused.

    (project / "proj" / "assets").mkdir()
    flags = ["--static", "/a=assets", "--static", "/m=media:public", "--sendfile-root", "files"]
    rendered = run(project, "render", "app", "proj", "--release", "r1", *flags)
    assert rendered.returncode == 0, rendered.stdout + rendered.stderr

    for line in ['dir = "assets"', 'dir = "media:public"', 'sendfile_roots = ["files"]']:
        assert line in rendered.stdout, rendered.stdout

    absolute = str(project / "proj" / "assets")

    for command in (
        ["render", "app", "proj", "--release", "r1"],
        ["run", "proj", "--print-config"],
    ):
        refused = run(project, *command, "--static", "/x=../shared")
        assert refused.returncode != 0, refused.stdout
        assert "leaves the release's source" in refused.stderr, refused.stderr

    # An absolute path is no part of a release, and is one machine's to
    # name: a run's option takes it (issue 1158), and a release does not.

    refused = run(project, "render", "app", "proj", "--release", "r1", "--static", f"/x={absolute}")
    assert refused.returncode != 0 and "is an absolute path" in refused.stderr, refused.stderr
    shown = run(
        project, "run", "proj", "--python", sys.executable, "--print-config",
        "--static", f"/x={absolute}",
    )  # fmt: skip
    assert shown.returncode == 0, shown.stderr
    assert f"# static /x serves {absolute} (command line)." in shown.stdout, shown.stdout

    for root, why in (
        ("../shared", "leaves the release's source"),
        (absolute, "is an absolute path"),
    ):
        refused = run(project, "render", "app", "proj", "--release", "r1", "--sendfile-root", root)
        assert refused.returncode != 0 and why in refused.stderr, refused.stderr


@pytest.mark.parametrize("form", FORMS)
def test_a_run_uses_each_directory_it_is_given_from_the_project(project: Path, form: str) -> None:
    # The flags that show only by being used, in one run for each way a
    # path is written, with a static entry in the source and one in the
    # media part beside them.

    proj = project / "proj"
    (proj / "assets").mkdir()
    (proj / "assets" / "a.txt").write_text("an asset\n")
    env_file, env_path = written(form, project, "settings.env")
    data, data_path = written(form, project, "data")
    log, log_path = written(form, project, "access.log")
    watched, watched_path = written(form, project, "watched")
    env_path.write_text("FROM_ENV_FILE=read\n")
    watched_path.mkdir()

    server = support.start(
        "proj",
        chdir=None,
        cwd=project,
        workers=1,
        reload=True,
        args=[
            "--env-file", env_file, "--data-dir", data, "--access-log-file", log,
            "--reload-dir", watched, "--static", "/a=assets", "--static", "/m=media:public",
        ],
    )  # fmt: skip

    try:
        given = json.loads(server.get("/given").body)
        assert given["FROM_ENV_FILE"] == "read"
        assert Path(given["MURU_DATA_DIR"]).resolve() == data_path.resolve()

        public = Path(given["MURU_MEDIA_DIR"]) / "public"
        public.mkdir()
        (public / "m.txt").write_text("media\n")
        assert server.get("/a/a.txt").body == b"an asset\n"
        assert server.get("/m/m.txt").body == b"media\n"
        assert f"watching {watched_path.resolve()} " in server.log(), server.log()
    finally:
        server.stop()

    assert log_path.is_file()
