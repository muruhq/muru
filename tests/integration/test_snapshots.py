"""Snapshot deploys and the daemon's source store (design specification
section 8.8): `muructl deploy --snapshot` packs the source, the daemon
stores it and the release runs from the stored copy, which does not
change when the source directory does."""

from __future__ import annotations

import json
import os
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pytest
from support import provisioning as prov
from support import server as support
from support.daemon import Daemon, start_daemon

APP = """\
def application(environ, start_response):
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [b"{text}"]
"""

# A server for the generic profile that needs nothing the standard
# library lacks: it binds the port the daemon gives it and answers with
# the environment it runs in.

SERVER = """\
import http.server
import os
import sys


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = sys.prefix.encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


http.server.HTTPServer(("127.0.0.1", int(os.environ["PORT"])), Handler).serve_forever()
"""


@pytest.fixture
def offline_daemon(tmp_path: Path):
    """A daemon with the network off limits and a wheel directory holding
    the runtime library for this interpreter."""

    wheels = prov.build_wheel(tmp_path, prov.muructl_version())
    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(
        tmp_path / "daemon",
        config_extra=(
            f"\n[daemon]\ndetours = true\n\n[tools]\noffline = true\nwheel_dir = '{wheels}'\n"
        ),
        env={"MURU_OFFLINE": "1", "UV_NO_GROUP": ""},
    )

    try:
        yield daemon
    finally:
        daemon.stop()


def write_app(source: Path, text: str) -> None:
    (source / "app.py").write_text(APP.format(text=text))


def snapshot(daemon: Daemon, source: Path, *arguments: str) -> tuple[str, str]:
    """Deploy a snapshot of the source, and give what muructl printed on
    standard output and on standard error."""

    completed = daemon.muructl(
        "deploy", "hello", str(source), "--python", sys.executable, "--snapshot", *arguments
    )
    return completed.stdout.strip(), completed.stderr.strip()


def stored(daemon: Daemon) -> list[dict]:
    """What `muructl source stored` lists."""

    listed = daemon.muructl("source", "stored", "--json").stdout
    return json.loads(listed).get("sources", [])


def body(daemon: Daemon, **headers: str) -> str:
    return daemon.request("/", headers=headers).body.decode()


def detoured(daemon: Daemon, project: Path) -> str:
    """What a detour of the project serves to a preview of it, the
    detour closed again once it has answered."""

    # The run builds the project's environment and takes the runtime
    # library from the wheel directory the daemon's fixture made, since
    # the interpreter may not have muru installed.

    muructl = support.muructl_path()
    assert muructl is not None
    log_path = project.parent / "detour.out"

    with log_path.open("ab") as log:
        process = subprocess.Popen(
            [
                str(muructl),
                "detour",
                "run",
                "--socket",
                str(daemon.run_dir / "admin.sock"),
                "--python",
                sys.executable,
                "--processes",
                "1",
                "--no-reload",
            ],
            cwd=project,
            stdout=log,
            stderr=subprocess.STDOUT,
            env={
                **os.environ,
                "MURU_RUN_DIR": str(daemon.run_dir),
                "MURU_OFFLINE": "1",
                "MURU_WHEEL_DIR": str(project.parent / "wheels"),
                "MURU_CACHE_DIR": str(project.parent / "cache"),
                "UV_NO_GROUP": "",
            },
        )

    try:
        deadline = time.monotonic() + 60

        while "on detour hello@" not in log_path.read_text(errors="replace"):
            assert process.poll() is None, log_path.read_text(errors="replace")
            assert time.monotonic() < deadline, log_path.read_text(errors="replace")
            time.sleep(0.1)

        header = daemon.muructl("preview", "--header", cwd=project).stdout.strip()
        name, value = header.split(": ", 1)
        return body(daemon, **{name: value})
    finally:
        process.send_signal(signal.SIGINT)

        try:
            process.wait(timeout=30)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def test_a_snapshot_release_runs_from_a_fixed_copy_that_goes_with_its_last_release(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    daemon = offline_daemon
    source = prov.locked_project(tmp_path / "hello")
    sources = tmp_path / "daemon" / "state" / "sources" / "hello"
    write_app(source, "one")

    # The release runs from the copy the daemon stored, which nobody may
    # write to, in an environment built from the lock.

    out, err = snapshot(daemon, source)
    assert out == "muru: release hello@r1 is ready and serving"
    assert "3 file(s)" in err and ", stored" in err, err
    assert body(daemon) == "one"

    [first] = stored(daemon)
    tree = Path(first["path"])
    assert tree.parent == sources and first["releases"] == ["r1"]
    assert first["packed_from"] == str(source.resolve())
    assert sorted(path.name for path in tree.iterdir()) == ["app.py", "pyproject.toml", "uv.lock"]
    assert stat.S_IMODE(tree.stat().st_mode) == 0o555
    assert stat.S_IMODE((tree / "app.py").stat().st_mode) == 0o444
    assert (tmp_path / "daemon" / "state" / "envs" / "hello" / "r1" / "bin" / "python").is_file()

    shown = daemon.muructl("release", "show", "hello@r1").stdout
    assert f"source       {tree}" in shown
    assert f"stored       {first['digest']}, 3 file(s)" in shown
    assert f"packed from  {source.resolve()}" in shown
    listed = daemon.muructl("release", "list", "hello").stdout
    assert f"stored {first['digest'][:19]}" in listed

    # Nothing writes into the stored copy, the release's own commands
    # included.

    written = daemon.muructl(
        "exec", "hello", "--", "python", "-c", "open('db.sqlite3', 'w')", check=False
    )
    assert written.returncode != 0
    assert "db.sqlite3" in written.stdout + written.stderr
    assert not (tree / "db.sqlite3").exists()

    # Editing the source directory changes nothing of the release, a
    # detour over it serves the directory as it is now, and the same
    # files deployed again are stored once.

    write_app(source, "two")
    assert body(daemon) == "one"
    assert detoured(daemon, source) == "two"
    assert body(daemon) == "one"
    write_app(source, "one")

    out, err = snapshot(daemon, source)
    assert out == "muru: release hello@r2 is ready and serving"
    assert "which the daemon holds already" in err, err
    [first] = stored(daemon)
    assert first["releases"] == ["r1", "r2"]
    shown = daemon.muructl("release", "show", "hello@r2").stdout
    assert "shared with  r1" in shown

    # An exported file names the stored source by its digest, and
    # applied again it declares the releases the daemon has.

    exported = daemon.muructl("deployment", "export").stdout
    assert f'[app.hello.release.r2.source]\nstored = "{first["digest"]}"' in exported, exported
    (tmp_path / "exported.toml").write_text(exported)
    again = daemon.muructl("apply", "-f", str(tmp_path / "exported.toml"), "--dry-run", check=False)
    assert again.returncode == 0, again.stdout + again.stderr

    # Changed files are another source, and a rollback returns to the
    # earlier release's code, whatever the directory holds by then.

    write_app(source, "two")
    out, err = snapshot(daemon, source)
    assert out == "muru: release hello@r3 is ready and serving"
    assert body(daemon) == "two"
    write_app(source, "three")

    daemon.muructl("rollback", "hello")
    daemon.wait_for_routing("hello")
    assert body(daemon) == "one"
    assert len(stored(daemon)) == 2

    # A stored source stays while a release runs from it, and goes with
    # the last one that does, its bytes counted in what a prune frees.

    out, err = snapshot(daemon, source)
    assert out == "muru: release hello@r4 is ready and serving"
    assert body(daemon) == "three"
    daemon.muructl("drain", "hello@r3")
    daemon.wait_for_state("hello@r3", "stopped")

    plan = json.loads(
        daemon.muructl("release", "prune", "hello", "--keep", "0", "--dry-run", "--json").stdout
    )
    removed = {release["id"]: int(release.get("disk_bytes", 0)) for release in plan["removed"]}
    assert sorted(removed) == ["r1", "r3"]
    two = next(source for source in stored(daemon) if source["releases"] == ["r3"])
    assert removed["r3"] - removed["r1"] >= int(two["disk_bytes"]) > 0

    daemon.muructl("release", "prune", "hello", "--keep", "0", "--yes")
    left = stored(daemon)
    assert sorted(tuple(source["releases"]) for source in left) == [("r2",), ("r4",)]
    assert not Path(two["path"]).exists()
    assert body(daemon) == "three"

    events = daemon.muructl("events", "--json").stdout
    messages = [
        (event["type"], event["message"])
        for event in json.loads(events)["events"]
        if event["type"].startswith("source.")
    ]
    assert [kind for kind, _ in messages] == ["source.stored"] * 3 + ["source.removed"]
    assert two["digest"] in messages[-1][1]
    assert "the last release that ran from it was removed" in messages[-1][1]

    # Removing the application removes every source held for it.

    daemon.muructl("app", "remove", "hello", "--yes")
    assert stored(daemon) == []
    assert not sources.exists()


def test_what_a_snapshot_cannot_be_is_refused_and_a_dry_run_stores_nothing(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    daemon = offline_daemon
    sources = tmp_path / "daemon" / "state" / "sources"
    python = ["--python", sys.executable]

    def refused(*arguments: str, cwd: Path) -> str:
        completed = daemon.muructl("deploy", *python, *arguments, cwd=cwd, check=False)
        assert completed.returncode != 0, completed.stdout
        return completed.stdout + completed.stderr

    # A snapshot's environment is built from the lock, so a source with
    # none and a build that is turned off are refused, each naming the
    # deploy in place.

    unlocked = prov.project(tmp_path / "unlocked")
    said = refused("--snapshot", cwd=unlocked)
    assert "has no uv.lock" in said and "uv lock" in said and "--no-snapshot" in said, said

    project = prov.locked_project(
        tmp_path / "hello",
        "\n[tool.muru.places]\nfixtures = 'fixtures'\nreports = {}\n",
    )
    write_app(project, "one")
    (project / "fixtures").mkdir()
    (project / "fixtures" / "one.json").write_text("{}\n")
    (project / "var" / "reports").mkdir(parents=True)

    said = refused("--snapshot", "--build", "never", cwd=project)
    assert "--build never leaves a snapshot with no environment" in said, said
    assert not sources.exists()

    # The key in muru.deploy.toml makes a snapshot the project's way of
    # deploying. A dry run says what would be packed and where each
    # place would be: the project's default in the stored copy, and the
    # file's relative binding beside the file. Nothing is stored.

    file = project / "muru.deploy.toml"
    file.write_text("snapshot = true\n\n[app.hello.places]\nreports = 'var/reports'\n")

    plan = daemon.muructl("deploy", *python, "--dry-run", cwd=project).stdout
    packed = json.loads(
        subprocess.run(
            [
                str(support.muructl_path()),
                "source",
                "pack",
                "-o",
                str(tmp_path / "t.tar"),
                "--json",
            ],
            cwd=project,
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    tree = sources / "hello" / packed["digest"].removeprefix("sha256:")
    assert f"a snapshot of {project.resolve()} would be stored: 5 file(s)" in plan, plan
    assert packed["digest"] in plan and f"the release would run from {tree}" in plan, plan
    assert f"fixtures  {tree / 'fixtures'} (the project)" in plan, plan
    assert f"reports   {project.resolve() / 'var' / 'reports'} ([app.hello.places])" in plan, plan
    assert not sources.exists() and daemon.releases("hello") == []

    # A directory a [[static]] entry serves that .gitignore leaves out
    # of the snapshot is found before anything is sent.

    settings = project / "pyproject.toml"
    before = settings.read_text()
    settings.write_text(before + "\n[[tool.muru.static]]\npath = '/static/'\ndir = 'built'\n")
    (project / ".gitignore").write_text("built/\n")
    (project / "built").mkdir()
    (project / "built" / "site.css").write_text("body {}\n")

    said = refused(cwd=project)
    assert "the [[static]] entry for /static/ names built" in said, said
    assert "[tool.muru.pack]" in said and not sources.exists(), said
    said = refused("--dry-run", cwd=project)
    assert "the [[static]] entry for /static/ names built" in said, said
    settings.write_text(before)

    # muructl apply takes a file with the key, and does nothing with it.

    applied = daemon.muructl("apply", "-f", str(file), "--dry-run", check=False)
    assert "snapshot = true is read by muructl deploy alone" in applied.stderr, applied.stderr

    # --no-snapshot deploys the directory in place for one deploy.

    placed = daemon.muructl("deploy", *python, "--no-snapshot", "--build", "never", cwd=project)
    assert "release hello@r1 is ready and serving" in placed.stdout, placed.stdout
    shown = daemon.muructl("release", "show", "hello@r1").stdout
    assert f"source       {project.resolve()}" in shown and "stored " not in shown, shown
    assert not sources.exists()

    # A source larger than the daemon takes is refused as it arrives,
    # and leaves nothing behind.

    config = tmp_path / "daemon" / "muru.toml"
    config.write_text(
        config.read_text().replace("detours = true", "detours = true\nmax_source_size = '1KB'")
    )
    daemon.muructl("daemon", "reload")
    (project / "large.txt").write_text("x" * 4096)
    said = refused(cwd=project)
    assert "the largest the daemon takes is 1.0KB" in said and "max_source_size" in said, said
    assert not (sources / "hello").exists()
    assert [release["release"] for release in daemon.releases("hello")] == ["hello@r1"]


def test_a_managed_server_runs_from_a_snapshot_on_the_environment_built_for_it(
    offline_daemon: Daemon, tmp_path: Path
) -> None:
    # Issues 1209 and 1215: a bare python in the command is the built
    # environment's, first on the instances' PATH.

    daemon = offline_daemon
    source = prov.locked_project(tmp_path / "hello")
    (source / "server.py").write_text(SERVER)

    out = daemon.muructl(
        "deploy",
        "hello",
        str(source),
        "--snapshot",
        "--server",
        "generic",
        "--bind",
        "port",
        "--stop-signal",
        "TERM",
        "--",
        "python",
        "server.py",
    ).stdout.strip()
    assert out == "muru: release hello@r1 is ready and serving", out

    environment = tmp_path / "daemon" / "state" / "envs" / "hello" / "r1"
    assert Path(body(daemon)).resolve() == environment.resolve()
    shown = daemon.muructl("release", "show", "hello@r1").stdout
    assert f"environment  {environment}" in shown, shown


@pytest.mark.requires_root
def test_a_root_daemons_release_user_reads_a_snapshot_and_cannot_write_to_it() -> None:
    import pwd
    import shutil

    from test_users import RootDaemon, root_prerequisites

    muructl = root_prerequisites()
    release_user = pwd.getpwnam("daemon")
    holder = Path(tempfile.mkdtemp(prefix="muru-snapshot-", dir="/tmp"))
    os.chmod(holder, 0o755)
    wheels = prov.build_wheel(holder, prov.muructl_version())

    # sudo gives the daemon its own PATH, so uv is named to it.

    uv = shutil.which("uv")
    assert uv is not None, "uv is needed to lock and build"
    daemon = RootDaemon(
        muructl,
        "--user",
        "nobody",
        config=f"[tools]\noffline = true\nwheel_dir = '{wheels}'\nuv = '{uv}'\n",
        env={"MURU_OFFLINE": "1", "UV_NO_GROUP": ""},
    )

    try:
        daemon.wait()

        # The project is the invoking user's, in a directory the daemon's
        # users cannot read: only muructl reads it.

        source = prov.locked_project(holder / "hello")
        (source / "muru.deploy.toml").write_text("[app.hello]\nuser = 'daemon'\n")
        os.chmod(source, 0o700)

        deployed = daemon.muru(
            "deploy", "hello", str(source), "--python", sys.executable, "--snapshot"
        )
        assert deployed.returncode == 0, deployed.stdout + deployed.stderr + daemon.output()
        assert ", stored" in deployed.stderr, deployed.stderr

        # The workers run as the application's user, from the stored
        # copy, which that user reads and does not own.

        info = daemon.info()
        assert info["uid"] == release_user.pw_uid, info
        tree = daemon.base / "state" / "sources" / "hello"
        owned = subprocess.run(
            ["sudo", "-n", "find", str(tree), "-user", "daemon"],
            capture_output=True,
            text=True,
            check=True,
        )
        assert owned.stdout == "", owned.stdout
        writable = subprocess.run(
            ["sudo", "-n", "find", str(tree), "-mindepth", "2", "-perm", "/222"],
            capture_output=True,
            text=True,
            check=True,
        )
        assert writable.stdout == "", writable.stdout

        # A command of the release runs there as that user and may not
        # write.

        refused = daemon.muru("exec", "hello", "--", "python", "-c", "open('written', 'w')")
        assert refused.returncode != 0, refused.stdout
        assert "Permission denied" in refused.stdout + refused.stderr, refused.stderr

        # Issue 1257: the build used that user's uv cache, which the
        # daemon cleans as that user, so what uv leaves stays theirs.

        cache = daemon.base / "state" / "uv-cache" / str(release_user.pw_uid)
        cleaned = daemon.muru("cache", "prune", "daemon", "--uv=all", "--yes", "--json")
        assert cleaned.returncode == 0, cleaned.stdout + cleaned.stderr
        entries = json.loads(cleaned.stdout)["daemon"]["removed"]
        entry = next(item for item in entries if item["kind"] == "uv_cache")
        assert entry["name"] == f"uv-cache/{cache.name}" and not entry.get("error"), entry
        others = subprocess.run(
            ["sudo", "-n", "find", str(cache), "!", "-user", "daemon"],
            capture_output=True,
            text=True,
            check=False,
        )
        assert others.stdout == "", others.stdout
    finally:
        daemon.stop()
        subprocess.run(["sudo", "-n", "rm", "-rf", str(daemon.base)], check=False)
        shutil.rmtree(holder, ignore_errors=True)
