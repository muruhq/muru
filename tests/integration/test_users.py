"""Per-application users (design specification section 10.9 and ADR
0026): an application's user, group and umask are declared and exported,
a daemon that is not root reports them as not applied, and a root daemon
runs the edge and every application as the service user unless the
application names a user of its own, warning when that user is root."""

from __future__ import annotations

import json
import os
import pwd
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

import pytest
from support import server as support
from support.daemon import Daemon, start_daemon

PLAIN = support.FIXTURES
FILES = support.ROOT / "tests" / "fixtures" / "projects" / "files"


def test_a_declared_user_is_recorded_and_reported_as_not_applied_without_root(
    tmp_path: Path,
) -> None:
    daemon = start_daemon(tmp_path)

    try:
        config = tmp_path / "plain.toml"
        config.write_text(
            "[app.plain]\n"
            "user = 'nobody'\n"
            "umask = '027'\n\n"
            "[app.plain.release.r1]\n"
            f"source = '{PLAIN}'\n"
            "entrypoint = 'plain_wsgi:application'\n"
            f"python = '{sys.executable}'\n"
            "processes = 1\n"
        )
        planned = daemon.muructl("apply", "-f", str(config), "--dry-run", check=False)
        assert "set-identity" in planned.stdout and "user nobody, umask 027" in planned.stdout
        applied = daemon.muructl("apply", "-f", str(config), check=False)
        assert applied.returncode == 0, applied.stdout + applied.stderr
        assert "set-identity    plain                    set" in applied.stdout

        # Without root the host runs as the daemon's user, and says so.

        assert json.loads(daemon.get("/info").body)["uid"] == os.getuid()
        events = daemon.muructl("events").stdout
        assert "app.user_not_applied" in events
        assert "user nobody not applied: the daemon is not root" in events
        listed = daemon.muructl("app", "list").stdout
        assert "nobody umask 027" in listed

        exported = daemon.muructl("deployment", "export").stdout
        assert "user = 'nobody'" in exported or 'user = "nobody"' in exported
        assert "umask = '027'" in exported or 'umask = "027"' in exported
        assert daemon.muructl("deployment", "diff", "-f", str(config), check=False).returncode == 0

        # Applying the same again changes nothing; a bad mask is refused.

        again = daemon.muructl("apply", "-f", str(config), check=False)
        assert again.returncode == 0 and "set-identity" not in again.stdout
        config.write_text("[app.plain]\numask = '9z'\n")
        refused = daemon.muructl("apply", "-f", str(config), check=False)
        assert refused.returncode != 0
        assert "umask must be octal digits" in refused.stdout + refused.stderr
    finally:
        daemon.stop()


def test_a_service_user_is_reported_as_not_applied_without_root(tmp_path: Path) -> None:
    daemon = start_daemon(tmp_path, arguments=["--user", "nobody"])

    try:
        assert daemon.get("/").status == 503
        assert "service user nobody not applied: the daemon is not root" in daemon.log()
    finally:
        daemon.stop()


def root_prerequisites() -> Path:
    """What the root scenarios need: muructl, sudo without a password, and
    a base directory other users can traverse."""

    muructl = support.muructl_path()
    assert muructl is not None
    assert shutil.which("sudo"), "sudo is needed"
    assert subprocess.run(["sudo", "-n", "true"], check=False).returncode == 0, "sudo -n"
    return muructl


class RootDaemon:
    """A daemon run as root through sudo, in the Linux virtual machine: the
    interpreter and the source tree must be readable by the users chosen.
    `config` is the text of the configuration file it reads, when it has
    one, and `env` is added to its environment."""

    def __init__(
        self,
        muructl: Path,
        *arguments: str,
        config: str = "",
        env: dict[str, str] | None = None,
    ) -> None:
        self.muructl = muructl
        self.base = Path(tempfile.mkdtemp(prefix="muru-root-", dir="/tmp"))
        os.chmod(self.base, 0o755)
        self.port = support.free_port()
        self.run_dir = self.base / "run"

        if config:
            (self.base / "muru.toml").write_text(config)
            arguments = (*arguments, "--config", str(self.base / "muru.toml"))

        self.process = subprocess.Popen(
            [
                "sudo",
                "-n",
                "-E",
                str(muructl),
                "daemon",
                "run",
                "--state-dir",
                str(self.base / "state"),
                "--run-dir",
                str(self.run_dir),
                "--log-dir",
                str(self.base / "logs"),
                "--listen",
                f"127.0.0.1:{self.port}",
                *arguments,
            ],
            stdout=(self.base / "daemon.out").open("ab"),
            stderr=subprocess.STDOUT,
            env={**os.environ, **(env or {})},
        )

    def output(self) -> str:
        return (self.base / "daemon.out").read_text()

    def muru(self, *arguments: str) -> subprocess.CompletedProcess[str]:
        # The socket is named before a `--`, after which every word is
        # the command that `muructl exec` runs.

        split = arguments.index("--") if "--" in arguments else len(arguments)

        return subprocess.run(
            [
                "sudo",
                "-n",
                str(self.muructl),
                *arguments[:split],
                "--socket",
                str(self.run_dir / "admin.sock"),
                *arguments[split:],
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )

    def wait(self) -> None:
        deadline = time.monotonic() + 30

        while time.monotonic() < deadline and self.muru("status").returncode != 0:
            if self.process.poll() is not None:
                break

            time.sleep(0.2)

        assert self.muru("status").returncode == 0, self.output()

    def apply(self, text: str) -> None:
        config = self.base / "apply.toml"
        config.write_text(text)
        os.chmod(config, 0o644)
        applied = self.muru("apply", "-f", str(config))
        assert applied.returncode == 0, applied.stdout + applied.stderr + self.output()

    def info(self) -> dict[str, Any]:
        return json.loads(Daemon.request_static(self.port, "/info").body)

    def runtime_files(self, *tests: str) -> list[str]:
        """The paths among the daemon's runtime files, which only root can
        list, that `find` gives for `tests`."""

        found = subprocess.run(
            ["sudo", "-n", "find", str(self.base / "state" / "run"), *tests],
            capture_output=True,
            text=True,
            check=True,
        )
        return sorted(found.stdout.split())

    def stop(self) -> None:
        if self.process.poll() is None:
            self.muru("daemon", "stop", "--shutdown")
            self.process.wait(timeout=60)


def uid_of(pid: int) -> int:
    """The real uid of a process, from /proc."""

    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("Uid:"):
            return int(line.split()[1])

    raise AssertionError(f"no Uid line for {pid}")


def release_table(release: str, user: str | None = None) -> str:
    return (
        "[app.plain]\n"
        + (f"user = '{user}'\n" if user else "")
        + f"\n[app.plain.release.{release}]\n"
        f"source = '{PLAIN}'\n"
        "entrypoint = 'plain_wsgi:application'\n"
        f"python = '{sys.executable}'\n"
        "processes = 1\n"
    )


@pytest.mark.requires_root
def test_a_root_daemon_refuses_to_start_without_a_service_user() -> None:
    muructl = root_prerequisites()

    try:
        pwd.getpwnam("muru")
    except KeyError:
        pass
    else:
        pytest.skip("this machine has a muru account, so the default service user exists")

    daemon = RootDaemon(muructl)

    try:
        assert daemon.process.wait(timeout=30) != 0
        output = daemon.output()
        assert "no user named muru" in output
        assert "never as root" in output
        assert "useradd --system --no-create-home muru" in output
        assert "--user" in output and "[daemon]" in output
    finally:
        daemon.stop()

    refused = RootDaemon(muructl, "--user", "root")

    try:
        assert refused.process.wait(timeout=30) != 0
        assert "the service user root is root" in refused.output()
    finally:
        refused.stop()


@pytest.mark.requires_root
def test_a_root_daemon_runs_the_edge_and_applications_as_the_service_user() -> None:
    muructl = root_prerequisites()
    service = pwd.getpwnam("nobody")
    other = pwd.getpwnam("daemon")
    daemon = RootDaemon(
        muructl,
        "--user",
        "nobody",
        config="[secrets.store.ci]\nkind = 'env'\n",
        env={"MURU_TEST_TOKEN": "token-of-the-root-daemon"},
    )

    try:
        daemon.wait()
        assert "the edge and applications run as the service user" in daemon.output()
        status = daemon.muru("status").stdout
        edge_pid = int(
            next(line.split()[2] for line in status.splitlines() if line.startswith("edge"))
        )
        assert uid_of(edge_pid) == service.pw_uid

        # An application that names no user runs as the service user, and
        # the edge, no longer root, still reaches its sockets.

        daemon.apply(release_table("r1"))
        info = daemon.info()
        assert info["uid"] == service.pw_uid
        assert info["gid"] == service.pw_gid
        assert "app.user_not_applied" not in daemon.muru("events").stdout
        sockets = daemon.run_dir / "h" / "1"
        assert sockets.stat().st_mode & 0o7777 == 0o2750

        # One that names a user runs as that user, with its umask.

        daemon.apply(
            release_table("r2", "daemon").replace("[app.plain]\n", "[app.plain]\numask = '027'\n")
        )
        info = daemon.info()
        assert info["uid"] == other.pw_uid
        assert info["gid"] == other.pw_gid
        assert info["umask"] == "0o27"

        # Root is allowed only by name, and is warned about every time.

        daemon.apply(release_table("r3", "root"))
        assert daemon.info()["uid"] == 0
        events = daemon.muru("events").stdout
        assert "app.user_is_root" in events
        assert "runs as root, which is not recommended" in events

        # Section 4.9 (issue 848): a path hint is opened by the worker, as
        # the application's user, so a file only that user can read is
        # served though the edge, as the service user, cannot read it.

        media = daemon.base / "media"
        subprocess.run(
            ["sudo", "-n", "install", "-d", "-o", "daemon", "-m", "0700", str(media)], check=True
        )
        subprocess.run(
            [
                "sudo",
                "-n",
                "-u",
                "daemon",
                "sh",
                "-c",
                f"umask 077; printf private > {media}/own.txt",
            ],
            check=True,
        )

        # Issue 1030: the directory is a place the application's table
        # binds, and the release's root names it.

        hints = f"[app.plain.places]\nhints = '{media}'\n\n"
        daemon.apply(
            f"[app.plain]\nuser = 'daemon'\n\n{hints}[app.plain.release.r4]\n"
            f"source = '{FILES}'\n"
            "entrypoint = 'files:wsgi_app'\n"
            f"python = '{sys.executable}'\n"
            "processes = 1\n"
            "sendfile_roots = ['hints:']\n"
            f"env = {{ FILES_DIR = '{media}' }}\n"
        )
        hinted = Daemon.request_static(daemon.port, f"/sendfile-path?path={media}/own.txt")
        assert (hinted.status, hinted.body) == (200, b"private"), hinted
        refused = Daemon.request_static(daemon.port, "/sendfile-path?path=/etc/passwd")
        assert refused.status == 500

        # Issues 849 and 850: a data directory moved by the application's
        # table is made for its user, its media part a hint root with
        # nothing configured; the release's static directory is its
        # user's with the edge's group alone, setgid.

        data = daemon.base / "plain-data"
        daemon.apply(
            f"[app.plain]\nuser = 'daemon'\ndata_dir = '{data}'\n\n{hints}"
            "[app.plain.places.made]\npath = 'data:made/deep'\ncreate = 'parents'\n"
            "mode = 0o750\n\n"
            "[app.plain.release.r5]\n"
            f"source = '{FILES}'\n"
            "entrypoint = 'files:wsgi_app'\n"
            f"python = '{sys.executable}'\n"
            "processes = 1\n"
            "env = { MADE_DIR = { place = 'made' } }\n\n"
            "[[app.plain.release.r5.static]]\npath = '/assets/'\ndir = 'static:'\n"
        )

        # Issue 1030: a place that asks for its directory has it made as
        # the application's user, each directory with the place's mode.

        for part in (data / "made", data / "made" / "deep"):
            made = subprocess.run(
                ["sudo", "-n", "stat", "-c", "%u %a", str(part)],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.split()
            assert made == [str(other.pw_uid), "750"], part

        for part in (data, data / "media", data / "uploads"):
            made = subprocess.run(
                ["sudo", "-n", "stat", "-c", "%u %a", str(part)],
                capture_output=True,
                text=True,
                check=True,
            ).stdout.split()
            assert made == [str(other.pw_uid), "700"], part

        static = (daemon.base / "state" / "static" / "plain" / "r5").stat()
        assert (static.st_uid, static.st_gid) == (other.pw_uid, service.pw_gid)
        assert static.st_mode & 0o7777 == 0o2750
        subprocess.run(
            [
                "sudo",
                "-n",
                "-u",
                "daemon",
                "sh",
                "-c",
                f"umask 077; printf report > {data}/media/report.txt",
            ],
            check=True,
        )
        hinted = Daemon.request_static(daemon.port, f"/sendfile-path?path={data}/media/report.txt")
        assert (hinted.status, hinted.body) == (200, b"report"), hinted

        # A media part moved behind a link to a directory that is not the
        # application's user's is refused, so it cannot be pointed at
        # files of another user.

        foreign = daemon.base / "foreign"
        subprocess.run(["sudo", "-n", "install", "-d", "-m", "0755", str(foreign)], check=True)
        subprocess.run(
            ["sudo", "-n", "sh", "-c", f"printf root > {foreign}/report.txt"], check=True
        )
        subprocess.run(
            ["sudo", "-n", "mv", str(data / "media"), str(data / "media-before")], check=True
        )
        subprocess.run(["sudo", "-n", "ln", "-s", str(foreign), str(data / "media")], check=True)
        refused = Daemon.request_static(daemon.port, f"/sendfile-path?path={data}/media/report.txt")
        assert refused.status == 500, refused

        # Issue 1041: a secret delivered as a file is the application's
        # user's, with the directory it is in, for a release's host and
        # for each command run with the release, which has files of its
        # own that go when it ends.

        work = daemon.base / "work"
        subprocess.run(["sudo", "-n", "install", "-d", "-o", "daemon", str(work)], check=True)

        # The places the releases before use stay bound, and the data
        # directory is one of its own, clear of the link made above.

        application = (
            f"[app.plain]\nuser = 'daemon'\ndata_dir = '{daemon.base / 'ops-data'}'\n\n"
            f"{hints.rstrip()}\nwork = '{work}'\n\n"
            "[app.plain.places.made]\npath = 'data:made/deep'\ncreate = 'parents'\n\n"
        )

        def release(name: str, env: str = "") -> str:
            return (
                f"[app.plain.release.{name}]\n"
                f"source = '{FILES}'\n"
                "entrypoint = 'files:wsgi_app'\n"
                f"python = '{sys.executable}'\n"
                "processes = 1\n" + env
            )

        token = "TOKEN = { secret = { store = 'ci', key = 'MURU_TEST_TOKEN' }, as = 'file' }"
        daemon.apply(
            application
            + release(
                "r6", f"\n[app.plain.release.r6.env]\n{token}\nWORK_DIR = {{ place = 'work' }}\n"
            )
        )
        (host_token,) = daemon.runtime_files("-path", "*/h/*", "-name", "TOKEN")
        owner = subprocess.run(
            ["sudo", "-n", "stat", "-c", "%u %a", host_token, str(Path(host_token).parent)],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.split()
        assert owner == [str(other.pw_uid), "400", str(other.pw_uid), "700"]

        read = (
            "import os; path = os.environ['TOKEN_FILE']; "
            "print(path, open(path).read(), os.stat(path).st_uid, os.getuid())"
        )
        ran = daemon.muru("exec", "plain", "--", "python", "-c", read)
        assert ran.returncode == 0, ran.stdout + ran.stderr
        path, *rest = ran.stdout.split()[-4:]
        assert rest == ["token-of-the-root-daemon", str(other.pw_uid), str(other.pw_uid)]
        assert path != host_token and "/c/" in path
        assert daemon.runtime_files("-path", "*/c/*") == []

        # A run that is refused once its files are written and given to
        # that user, here because a place's directory has gone, leaves
        # none (issue 1038).

        subprocess.run(["sudo", "-n", "rmdir", str(work)], check=True)
        refused_run = daemon.muru("exec", "plain", "--", "python", "-c", read)
        assert refused_run.returncode != 0, refused_run
        assert "place work: the directory" in refused_run.stderr, refused_run.stderr
        assert daemon.runtime_files("-path", "*/c/*") == []

        # Issue 1040: nor does a release whose start is given up at the
        # same step, started again here by a rollback to it once its
        # host has stopped.

        subprocess.run(["sudo", "-n", "install", "-d", "-o", "daemon", str(work)], check=True)
        daemon.apply(application + release("r7"))
        assert daemon.muru("drain", "plain@r6").returncode == 0
        assert daemon.runtime_files("-name", "TOKEN") == []
        subprocess.run(["sudo", "-n", "rmdir", str(work)], check=True)
        rolled_back = daemon.muru("rollback", "plain")
        assert rolled_back.returncode != 0, rolled_back
        assert "place work: the directory" in rolled_back.stderr, rolled_back.stderr
        assert daemon.runtime_files("-name", "TOKEN") == []

        # A service that cannot be started, its template having no value,
        # leaves none either; once it can be, its file is its user's.

        keeper = (
            "[service.keeper]\n"
            "command = ['/bin/sh', '-c', 'cat \"$$KEEPER_TOKEN_FILE\"; echo; sleep 600']\n"
            "user = 'daemon'\n\n"
            "[service.keeper.env]\n"
            "KEEPER_TOKEN = { secret = { store = 'ci', key = 'MURU_TEST_TOKEN' }, as = 'file' }\n"
        )
        daemon.apply(keeper + 'BROKEN = { template = "${env:MURU_TEST_NEVER_SET}" }\n')
        deadline = time.monotonic() + 20

        while "service.failed" not in daemon.muru("events").stdout:
            assert time.monotonic() < deadline, daemon.muru("events").stdout
            time.sleep(0.2)

        assert daemon.runtime_files("-name", "KEEPER_TOKEN") == []

        daemon.apply(keeper)
        (keeper_token,) = daemon.runtime_files("-path", "*/s/*", "-name", "KEEPER_TOKEN")
        owner = subprocess.run(
            ["sudo", "-n", "stat", "-c", "%u %a", keeper_token],
            capture_output=True,
            text=True,
            check=True,
        ).stdout.split()
        assert owner == [str(other.pw_uid), "400"]
        deadline = time.monotonic() + 20

        while "token-of-the-root-daemon" not in daemon.muru("service", "logs", "keeper").stdout:
            assert time.monotonic() < deadline, daemon.muru("service", "logs", "keeper").stdout
            time.sleep(0.2)
    finally:
        daemon.stop()

    # A shutdown stops what ran, and none of the files is left.

    assert daemon.runtime_files("-name", "*TOKEN") == []
