"""A daemon under test (design specification sections 10 and 13.3).

The daemon runs in the foreground with state, runtime and log directories
of its own, and the tests drive it through muructl against its admin
socket. A second daemon over the same runtime directory and port re-adopts
what the first left running.
"""

from __future__ import annotations

import http.client
import json
import os
import socket
import ssl
import subprocess
import sys
import time
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path

import pytest

from support import server as support

SHOP = support.ROOT / "tests" / "fixtures" / "projects" / "shop"
FACTORY = support.ROOT / "tests" / "fixtures" / "projects" / "factory"
TUTORIAL_RELEASES = support.ROOT / "docs" / "tutorials" / "code" / "releases"


def tutorial_site(directory: Path, code: Path = TUTORIAL_RELEASES) -> Path:
    """A deploy tutorial's `site` directory: a copy of each release the
    page includes, a directory under `code`, beside a `.venv` that is this
    interpreter's, which each release's `[tool.muru]` names as
    `../.venv/bin/python`."""

    site = directory / "site"
    site.mkdir()
    (site / ".venv").symlink_to(Path(sys.prefix), target_is_directory=True)

    releases = [path for path in sorted(code.iterdir()) if path.is_dir()]

    for release in releases:
        target = site / release.name
        target.mkdir()

        for name in ["app.py", "pyproject.toml"]:
            (target / name).write_text((release / name).read_text())

    return site


def stamp(at: float) -> str:
    """A wall-clock time as the daemon's logs write it, in UTC."""

    return datetime.fromtimestamp(at, UTC).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


@dataclass
class Daemon:
    """A daemon running in the foreground with directories of its own."""

    process: subprocess.Popen[bytes]
    port: int
    base: Path
    run_dir: Path
    log_path: Path
    listeners: list[tuple[int, bool | str]]

    @property
    def files_dir(self) -> Path:
        """The daemon's runtime files: every regular file it keeps while
        it runs, in `run` under its state directory (section 13.8)."""

        return self.base / "state" / "run"

    def release_number(self, release: str) -> int:
        """The number of `app@release`, which names its host's directories."""

        shown = json.loads(self.muructl("release", "show", release, "--json").stdout)
        return int(shown["number"])

    def host_sockets(self, release: str) -> Path:
        """The directory of the sockets of the host of `app@release`."""

        return self.run_dir / "h" / str(self.release_number(release))

    def host_files(self, release: str) -> Path:
        """The directory of the files of the host of `app@release`."""

        return self.files_dir / "h" / str(self.release_number(release))

    # What a failing test's report shows (issue 734): each command and
    # request with when it began and how long it took, and the daemon's
    # state as it was stopped while an exception was on its way out.

    timeline: list[str] = field(default_factory=list)
    state_at_stop: str = ""

    def muructl(
        self,
        *arguments: str,
        check: bool = True,
        stdin: str | None = None,
        cwd: Path | None = None,
        git_metadata: bool = False,
        env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        """Run a muructl command against this daemon, with `stdin` as its input, in `cwd`.

        `env` is added to the environment the command runs with.

        Commands that work from the daemon's files rather than its socket
        (the secret commands) get the daemon's locations instead. A deploy
        records nothing from git unless `git_metadata` says to, since the
        fixtures are in Muru's own checkout, whose commit and changes would
        follow every deploy line.
        """

        muructl = support.muructl_path()
        assert muructl is not None

        if arguments and arguments[0] == "secret":
            where = [
                "--config",
                str(self.base / "muru.toml"),
                "--state-dir",
                str(self.base / "state"),
                "--run-dir",
                str(self.run_dir),
                "--log-dir",
                str(self.base / "logs"),
            ]
        else:
            where = ["--socket", str(self.run_dir / "admin.sock")]

        if arguments and arguments[0] == "deploy" and not git_metadata:
            where = [*where, "--no-git-metadata"]

        # A command after -- belongs to the server a deploy runs, so the
        # daemon's own options go before it.

        if "--" in arguments:
            split = arguments.index("--")
            full = [*arguments[:split], *where, *arguments[split:]]
        else:
            full = [*arguments, *where]

        began = time.time()

        try:
            completed = subprocess.run(
                [str(muructl), *full],
                capture_output=True,
                text=True,
                check=False,
                timeout=180,
                input=stdin,
                cwd=cwd,
                env={**os.environ, **env} if env else None,
            )
        except subprocess.TimeoutExpired as error:
            self.timeline.append(f"{stamp(began)} muructl {' '.join(arguments)}: hung")
            listing = subprocess.run(
                ["ps", "-ax", "-o", "pid,ppid,stat,command"], capture_output=True, text=True
            ).stdout
            ours = [line for line in listing.splitlines() if "muru" in line]
            raise RuntimeError(
                f"muructl {' '.join(arguments)} hung for 180 seconds\n"
                f"--- daemon log tail\n{self.log()[-4000:]}\n--- processes\n" + "\n".join(ours)
            ) from error

        self.timeline.append(
            f"{stamp(began)} muructl {' '.join(arguments)}: "
            f"exit {completed.returncode} after {time.time() - began:.3f} s"
        )

        if check and completed.returncode != 0:
            raise RuntimeError(
                f"muructl {' '.join(arguments)} failed:\n{completed.stdout}{completed.stderr}"
            )

        return completed

    def deploy(self, app: str, source: Path, *arguments: str, git_metadata: bool = False) -> str:
        """Deploy and return the line muructl printed."""

        completed = self.muructl(
            "deploy",
            app,
            str(source),
            "--python",
            sys.executable,
            *arguments,
            git_metadata=git_metadata,
        )
        return completed.stdout.strip()

    def get(self, path: str = "/") -> support.Response:
        return self.request(path)

    def request(
        self,
        path: str = "/",
        host: str | None = None,
        port: int | None = None,
        cafile: Path | None = None,
        server_hostname: str | None = None,
        headers: dict[str, str] | None = None,
        method: str = "GET",
    ) -> support.Response:
        """One request, with a Host header and, given a CA file, over TLS.

        The TLS connection carries `server_hostname` (else `host`) as SNI
        and the certificate is checked against it. `headers` are sent as
        given, beside the Host header.
        """

        port = port or self.port
        headers = {**(headers or {}), **({"Host": host} if host else {})}
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

        if cafile is not None:
            context = ssl.create_default_context(cafile=cafile)
            connection.sock = context.wrap_socket(
                socket.create_connection(("127.0.0.1", port), timeout=30),
                server_hostname=server_hostname or host or "localhost",
            )

        began = time.time()
        outcome = "failed"

        try:
            connection.request(method, path, headers=headers)
            raw = connection.getresponse()
            response = support.Response(raw.status, raw.reason, raw.getheaders(), raw.read())
            outcome = f"{response.status}, request id {response.header('x-request-id')}"
            return response
        finally:
            connection.close()
            self.timeline.append(
                f"{stamp(began)} {method} {host or ''}{path}: "
                f"{outcome} after {time.time() - began:.3f} s"
            )

    @staticmethod
    def request_static(port: int, path: str = "/") -> support.Response:
        """One request to a daemon this test did not start, by port."""

        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

        try:
            connection.request("GET", path)
            raw = connection.getresponse()
            return support.Response(raw.status, raw.reason, raw.getheaders(), raw.read())
        finally:
            connection.close()

    @property
    def https_port(self) -> int | None:
        """The first TLS listener's port, when the daemon has one."""

        return next((port for port, tls in self.listeners if tls), None)

    def preview(self, release: str) -> str:
        """The value that previews a release, named as APP@RELEASE: its ID
        and its preview secret, as `muructl preview --header` gives it."""

        printed = self.muructl("preview", release, "--header").stdout.strip()
        name, _, value = printed.partition(": ")
        assert name == "Muru-Preview" and value, printed
        return value

    def preview_header(self, release: str) -> dict[str, str]:
        """The request header that previews a release, named as APP@RELEASE."""

        return {"Muru-Preview": self.preview(release)}

    def releases(self, app: str = "") -> list[dict[str, str]]:
        """The release table as muructl prints it, parsed by column."""

        lines = self.muructl("release", "list", *([app] if app else [])).stdout.splitlines()
        rows = []

        for line in lines[1:]:
            parts = line.split()
            if not parts or "@" not in parts[0]:
                continue
            rows.append(
                {
                    "release": parts[0],
                    "state": parts[1],
                    "serving": "yes" if "yes" in parts[2:3] else "",
                }
            )

        return rows

    def events(self) -> list[str]:
        return [line.split(None, 4)[3] for line in self.muructl("events").stdout.splitlines()]

    def snapshot_version(self) -> int:
        """The version of the snapshot the edge was last given, from the metrics."""

        text = self.muructl("metrics").stdout
        return next(
            int(line.split()[1])
            for line in text.splitlines()
            if line.startswith("muru_snapshot_version ")
        )

    def wait_for_snapshot_after(self, version: int, timeout: float = 20.0) -> None:
        """Wait until the edge serves a snapshot later than `version`, the
        one the daemon last sent.

        A daemon that takes over an edge answers its socket while it is
        still taking over the hosts, and the edge keeps the previous
        daemon's routing until the first snapshot of the new one; a test
        of the restored routing waits for it.
        """

        deadline = time.monotonic() + timeout

        while True:
            sent = json.loads(self.muructl("status", "--json").stdout).get("snapshot_version", 0)
            served = self.snapshot_version()

            if served > version and served == sent:
                return

            if time.monotonic() > deadline:
                raise AssertionError(
                    f"the edge serves snapshot {served}, the daemon sent {sent}, "
                    f"and neither is past {version}"
                )

            time.sleep(0.05)

    def wait_for_state(self, release: str, state: str, timeout: float = 20.0) -> None:
        """Wait until the release is in the state, as `release list` shows it.

        A release a deploy replaces stops beside the daemon's other work,
        so it can still be stopping when the deploy has answered.
        """

        app = release.split("@", 1)[0]
        deadline = time.monotonic() + timeout

        while True:
            rows = self.releases(app)

            if any(row["release"] == release and row["state"] == state for row in rows):
                return

            if time.monotonic() > deadline:
                raise AssertionError(f"{release} is not {state}: {rows}")

            time.sleep(0.1)

    def wait_for_routing(self, app: str, timeout: float = 20.0) -> None:
        """Wait until the host says the edge routes to every worker of the
        application's serving release.

        The daemon takes the host's first announcement, and acknowledges
        it, just after a deploy answers; a test that then reasons about
        snapshots or stops a worker waits for that to have happened.
        """

        deadline = time.monotonic() + timeout

        while True:
            status = json.loads(self.muructl("debug", "status", app, "--json").stdout)
            workers = status["workers"]

            if workers and all(worker["result"]["routed"] for worker in workers):
                return

            if time.monotonic() > deadline:
                raise AssertionError(f"the edge does not route to every worker of {app}: {status}")

            time.sleep(0.1)

    def log(self) -> str:
        return self.log_path.read_text(errors="replace")

    def wait_for_log(self, *texts: str, timeout: float = 20.0) -> str:
        """Wait until the log holds one of the texts, and return it.

        The admin socket answers before the daemon has re-adopted what a
        previous one left running, so a test that reads the log for the
        outcome waits for it. On a timeout the log is returned as it is,
        for the test's own assertion to show.
        """

        deadline = time.monotonic() + timeout

        while True:
            log = self.log()

            if any(text in log for text in texts) or time.monotonic() > deadline:
                return log

            time.sleep(0.1)

    def stop(self, shutdown: bool = True) -> None:
        """Stop the daemon through its API, or kill it if that fails.

        With shutdown, every release and the edge stop with it, which is
        what a test's clean-up wants; without it the daemon detaches.
        """

        if self.process.poll() is None:
            # A test that fails stops its daemon on the way out, so what
            # its report shows of the releases is taken now.

            if sys.exc_info()[1] is not None:
                self.state_at_stop = self.state()

            arguments = ["daemon", "stop", "--shutdown"] if shutdown else ["daemon", "stop"]
            completed = self.muructl(*arguments, check=False)

            try:
                self.process.wait(timeout=60)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()

            if completed.returncode != 0:
                raise RuntimeError(
                    f"muructl daemon stop failed: {completed.stdout}{completed.stderr}"
                )

    def state(self) -> str:
        """The releases and the daemon's events, as muructl prints them,
        for a failing test's report. Quick to give up, since a daemon in
        trouble may not answer."""

        muructl = support.muructl_path()
        socket = str(self.run_dir / "admin.sock")
        shown = []

        for arguments in (["release", "list"], ["events"]):
            try:
                completed = subprocess.run(
                    [str(muructl), *arguments, "--socket", socket],
                    capture_output=True,
                    text=True,
                    check=False,
                    timeout=10,
                )
                answer = completed.stdout + completed.stderr
            except subprocess.TimeoutExpired:
                answer = "no answer in 10 s"

            shown.append(f"$ muructl {' '.join(arguments)} (at {stamp(time.time())})\n{answer}")

        return "\n".join(shown)

    def failure_report(self) -> list[tuple[str, str]]:
        """Sections for the report of a test that failed with this daemon:
        its timeline, its state, and the end of each of its logs (the
        daemon's, the edge's, the access log and each release's, which
        carries its host's and workers' lines)."""

        where = self.base.name
        state = self.state() if self.process.poll() is None else self.state_at_stop
        sections = [
            (f"daemon {where}: commands and requests", "\n".join(sorted(self.timeline))),
            (f"daemon {where}: state", state or "not taken: the daemon had stopped"),
        ]

        logs = [self.log_path, *sorted((self.base / "logs").rglob("*.log"))]

        for path in logs:
            if path.is_file():
                sections.append(
                    (f"daemon {where}: {path.relative_to(self.base)}", support.tail(path))
                )

        return sections


# The daemons started and still to be reported on, for the conftest hook
# that adds their sections to a failing test's report. One that has
# stopped is dropped as its test ends; one a module's fixture keeps
# running stays for the module's later tests.

STARTED: list[Daemon] = []


def inherited() -> dict[str, str]:
    """The environment a test daemon starts with: the test run's, less what
    would change how its releases run. PYTHONDONTWRITEBYTECODE in a
    developer's shell would reach what the daemon runs outside a release's
    bytecode setting (issue #472); a test that wants it passes it itself."""

    return {name: value for name, value in os.environ.items() if name != "PYTHONDONTWRITEBYTECODE"}


def listener_tls(tls: bool | str) -> str:
    """A listener's `tls` line: none for a plain listener, `true`, or a
    certificate of the listener's own as the file writes it, such as
    `certs:localhost`."""

    if isinstance(tls, str):
        return f'tls = "{tls}"\n'

    return "tls = true\n" if tls else ""


def start_daemon(
    base: Path,
    run_dir: Path | None = None,
    port: int | None = None,
    listeners: list[tuple[int, bool | str]] | None = None,
    config_extra: str = "",
    arguments: list[str] | None = None,
    env: dict[str, str] | None = None,
    wrap: Callable[[list[str]], list[str]] | None = None,
) -> Daemon:
    """Start a daemon in the foreground with directories under `base`.

    With `listeners`, pairs of port and whether it carries TLS, the daemon
    reads them from a configuration file written under `base`, and
    `config_extra` is appended to that file (the `[proxy]` table, say);
    otherwise it serves plain HTTP on `port`. `arguments` are passed to
    `muructl daemon run` as given, and `env` is added to its environment. A second daemon over the
    same `run_dir` and listeners re-adopts what the first left running.
    `wrap` runs the command line through another, which execs it.
    """

    muructl = support.muructl_path()
    if muructl is None:
        support.unavailable("muructl is not built (cargo build -p muructl)")
    if not support.extension_available():
        support.unavailable("the muru extension is not built into this interpreter (just dev)")

    # The runtime directory holds the admin socket, whose path is limited
    # to about a hundred bytes, so it goes under /tmp rather than pytest's
    # deep temporary directory.

    run_dir = run_dir or support.short_dir("muru-run-")

    # The configuration file and the cache directory are always named,
    # under `base`, so that no test daemon reads the configuration of the
    # user running the tests or writes into their cache (issue #570). With
    # --listen alone the file is not written, and none is read.

    config = base / "muru.toml"

    if listeners is None and not config_extra:
        port = port or support.free_port()
        listeners = [(port, False)]
        where = ["--listen", f"127.0.0.1:{port}", "--config", str(config)]
    else:
        listeners = listeners or [(port or support.free_port(), False)]
        port = listeners[0][0]
        config.write_text(
            "".join(
                f"[[listener]]\naddress = '127.0.0.1:{port}'\n" + listener_tls(tls)
                for port, tls in listeners
            )
            + config_extra
        )
        where = ["--config", str(config)]

    log_path = base / "daemon.out"

    with log_path.open("ab") as handle:
        command = [
            str(muructl),
            "daemon",
            "run",
            "--state-dir",
            str(base / "state"),
            "--run-dir",
            str(run_dir),
            "--log-dir",
            str(base / "logs"),
            "--cache-dir",
            str(base / "cache"),
            *where,
            *(arguments or []),
        ]
        process = subprocess.Popen(
            wrap(command) if wrap else command,
            stdout=handle,
            stderr=subprocess.STDOUT,
            env={**inherited(), **(env or {})},
        )

    daemon = Daemon(process, port, base, run_dir, log_path, listeners)
    STARTED.append(daemon)

    deadline = time.monotonic() + 30

    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"the daemon exited early:\n{daemon.log()}")

        if (run_dir / "admin.sock").exists() and daemon.muructl(
            "status", check=False
        ).returncode == 0:
            return daemon

        time.sleep(0.1)

    raise RuntimeError(f"the daemon did not answer:\n{daemon.log()}")


@pytest.fixture
def daemon(tmp_path: Path) -> Iterator[Daemon]:
    """A daemon that is shut down, releases and all, when the test ends."""

    instance = start_daemon(tmp_path)

    try:
        yield instance
    finally:
        instance.stop()
