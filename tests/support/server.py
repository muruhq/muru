"""Start `muructl run` for a fixture application and talk to it over HTTP."""

from __future__ import annotations

import contextlib
import fcntl
import functools
import http.client
import importlib.util
import os
import pwd
import re
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import sysconfig
import tempfile
import time
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import IO

import pytest

ROOT = Path(__file__).resolve().parents[2]
FIXTURES = ROOT / "tests" / "fixtures" / "apps"

LOG_TAIL_LINES = 80  # how much of the log a timed-out `wait_for_log` prints
REPORT_TAIL_LINES = 200  # how much of each log a failing test's report keeps

# The full UTC time a line written to a file starts with (section 11.8 of
# the specification): muructl's output goes to a file here, so every line
# carries one.

TIMED = re.compile(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z ", re.MULTILINE)


def untimed(text: str) -> str:
    """Return text with the time each line starts with taken off."""

    return TIMED.sub("", text)


def muructl_path() -> Path | None:
    """Return the muructl binary to test, or None when it is not built."""

    candidate = Path(os.environ.get("MURUCTL", ROOT / "target" / "debug" / "muructl"))
    return candidate if candidate.is_file() else None


def free_threaded_build() -> bool:
    """Whether this interpreter is a free-threaded build.

    The build, not the process: `sys._is_gil_enabled()` is the process's
    state, and importing an extension that does not declare free-threading
    support, as grpc's does not, turns the lock on for the rest of the run.
    """

    return sysconfig.get_config_var("Py_GIL_DISABLED") == 1


def workers_have_a_gil() -> bool:
    """Whether the workers a test starts run with an interpreter lock: on a
    build with one, or on a free-threaded build that PYTHON_GIL=1 turns it
    on for."""

    return not free_threaded_build() or os.environ.get("PYTHON_GIL") == "1"


def extension_available() -> bool:
    """Whether the native extension is importable in this interpreter."""

    try:
        from muru import _native  # noqa: F401
    except ImportError:
        return False

    return True


def unavailable(reason: str) -> None:
    """Skip the test for a missing binary or extension, or fail it under CI.

    CI builds both before the suite runs, so there a skip would hide a
    broken build (as when the extension was built for the wrong ABI).
    """

    if os.environ.get("CI"):
        pytest.fail(f"{reason}; CI must not skip the server tests")
    pytest.skip(reason)


# The directories short_dir has made. Some outlive the test that made them,
# for a module's daemon or a second daemon on the first one's run
# directory, so tests/conftest.py removes them when the session ends.

_short_dirs: list[Path] = []
_temporary_files: list[Path] = []


def short_dir(prefix: str) -> Path:
    """Return a new directory under /tmp, for sockets: a socket's path is
    limited to about a hundred bytes, which pytest's temporary directories
    on macOS come close to. It is removed when the test session ends."""

    directory = Path(tempfile.mkdtemp(prefix=prefix, dir="/tmp"))
    _short_dirs.append(directory)
    return directory


@functools.cache
def fixtures_copy() -> Path:
    """Return this session's own copy of the fixture applications, for an
    instance that commands of another session must not find by its
    project."""

    directory = short_dir("muru-apps-").resolve() / "apps"
    shutil.copytree(FIXTURES, directory, ignore=shutil.ignore_patterns("__pycache__"))
    return directory


def temporary_log(prefix: str) -> Path:
    """Return a new file for a server's output, kept after the server
    stops for the test to read and removed when the session ends."""

    # mkstemp opens the file it makes, and only its path is wanted here:
    # left open, the descriptor is held to the end of the session, one
    # for every server started (issue 979).

    descriptor, path = tempfile.mkstemp(prefix=prefix, suffix=".log")
    os.close(descriptor)
    log = Path(path)
    _temporary_files.append(log)
    return log


def tail(path: Path) -> str:
    """The end of a log, for a failing test's report, saying how much of
    it was left out."""

    lines = path.read_text(errors="replace").splitlines()

    if len(lines) <= REPORT_TAIL_LINES:
        return "\n".join(lines)

    left_out = len(lines) - REPORT_TAIL_LINES
    return "\n".join([f"... {left_out} earlier lines", *lines[-REPORT_TAIL_LINES:]])


def user_registry() -> Path:
    """The user's instance registry (design specification section 13.8),
    in the account's state location, which depends on the user alone: the
    home directory is the password database's, whatever HOME,
    XDG_STATE_HOME or MURU_STATE_DIR says. Root's is in the system
    runtime location."""

    if os.geteuid() == 0:
        return Path("/run/muru/registry")

    try:
        home: Path | None = Path(pwd.getpwuid(os.getuid()).pw_dir)
    except KeyError:
        home = None

    # A user with no home directory keeps it in the runtime location.

    if home is None or not home.is_dir():
        runtime = os.environ.get("XDG_RUNTIME_DIR") if sys.platform.startswith("linux") else None
        base = Path(runtime) / "muru" if runtime else Path(f"/tmp/muru-{os.getuid()}")
        return base / "registry"

    if sys.platform == "darwin":
        return home / "Library" / "Application Support" / "muru" / "registry"

    return home / ".local" / "state" / "muru" / "registry"


def still_running(pids: set[int]) -> set[int]:
    """Those of the pids that a process still has."""

    running = set()

    for pid in pids:
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            continue
        except PermissionError:
            pass

        running.add(pid)

    return running


def remove_short_dirs() -> None:
    """Remove every directory short_dir made and the temporary logs, once
    what ran from them has been stopped."""

    while _short_dirs:
        shutil.rmtree(_short_dirs.pop(), ignore_errors=True)

    while _temporary_files:
        _temporary_files.pop().unlink(missing_ok=True)


# Ports free_port has handed out. A port is free again once its probe
# socket closes, so two picks before either is bound can return the same
# one, as a dashboard port and a daemon's listener once did on Linux. A
# lock file per port does the same between processes, two checkouts' test
# runs above all: the lock is held until the process ends, and a port some
# other process holds is passed over. The files are empty and stay behind.

PORT_LOCKS = Path("/tmp/muru-test-ports")

_handed_out: set[int] = set()
_port_locks: list[IO[bytes]] = []


def _reserve_port(port: int) -> bool:
    """Take this process's lock on a port, or say that another holds it."""

    PORT_LOCKS.mkdir(exist_ok=True)

    # The directory is shared by whoever runs the tests on this machine.

    with contextlib.suppress(PermissionError):
        PORT_LOCKS.chmod(0o1777)

    try:
        lock = (PORT_LOCKS / str(port)).open("ab")
    except PermissionError:
        return False

    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        lock.close()
        return False

    _port_locks.append(lock)
    return True


def free_port() -> int:
    """Pick a port that is free right now, not handed out before and not
    reserved by another process on this machine."""

    while True:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = int(sock.getsockname()[1])

        if port not in _handed_out and _reserve_port(port):
            _handed_out.add(port)
            return port


def dashboard_args(args: Sequence[str]) -> tuple[list[str], int | None]:
    """The --dashboard arguments for a run, and the port they name.

    A run's dashboard is on 127.0.0.1:8081 unless told otherwise, so every
    run the tests start would take the same port, and fail to when a run
    outside the tests holds it (issue 378). A free port is chosen unless
    `args` set the dashboard, or --public, which turns it off.
    """

    if {"--dashboard", "--public"} & set(args):
        return [], None

    port = free_port()
    return ["--dashboard", f"127.0.0.1:{port}"], port


@dataclass
class Response:
    """One HTTP response, fully read."""

    status: int
    reason: str
    headers: list[tuple[str, str]]
    body: bytes

    def header(self, name: str) -> str | None:
        """Return the value of a header, with repeats joined by a comma."""

        values = self.header_values(name)
        return ", ".join(values) if values else None

    def header_values(self, name: str) -> list[str]:
        """Return every value of a header, in order."""

        return [value for key, value in self.headers if key.lower() == name.lower()]


def exchange(
    connection: http.client.HTTPConnection,
    method: str,
    path: str,
    body: bytes | Iterable[bytes] | None = None,
    headers: dict[str, str] | None = None,
    encode_chunked: bool = False,
) -> Response:
    """Send one request on `connection` and read the whole response.

    The edge answers a request whose declared body is over the limit
    without reading the body, and closes the connection. `http.client`
    sends the head and then the body, so the send can fail on a
    connection that already holds the answer, and `http.client` raises
    that without reading it (issue 1379). So the response is read after
    a send that failed as well, as curl does, and the send's error is
    raised only when there is no response to read.
    """

    try:
        connection.request(
            method, path, body=body, headers=headers or {}, encode_chunked=encode_chunked
        )
    except (BrokenPipeError, ConnectionResetError) as failed:
        try:
            raw = connection.getresponse()
            return Response(raw.status, raw.reason, raw.getheaders(), raw.read())
        except (OSError, http.client.HTTPException):
            raise failed from None

    raw = connection.getresponse()
    return Response(raw.status, raw.reason, raw.getheaders(), raw.read())


@dataclass
class Server:
    """A running `muructl run` serving one fixture application."""

    port: int
    process: subprocess.Popen[bytes]
    log_path: Path
    workers: int
    threads: int
    https_port: int | None = None
    dashboard_port: int | None = None
    _log_offset: int = field(default=0, repr=False)

    def __post_init__(self) -> None:
        STARTED.append(self)

    def admin_socket(self, timeout: float = 10.0) -> Path:
        """The run's admin socket, from the line it prints once it serves
        the admin protocol, in its own directory under the run directory."""

        deadline = time.monotonic() + timeout

        while True:
            for line in self.log().splitlines():
                if " admin socket " in f" {line}":
                    return Path(line.split("admin socket ", 1)[1].strip())

            if time.monotonic() > deadline:
                raise RuntimeError(f"the run named no admin socket:\n{self.log()}")

            time.sleep(0.05)

    def failure_report(self) -> list[tuple[str, str]]:
        """The section for the report of a test that failed with this
        server: the end of its log, which carries its host's and workers'
        lines and is kept after it stops."""

        if not self.log_path.is_file():
            return []

        return [(f"muructl run (pid {self.process.pid}): log", tail(self.log_path))]

    def request(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> Response:
        """Make one request on a fresh connection and read the whole response."""

        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)

        try:
            return exchange(connection, method, path, body, headers)
        finally:
            connection.close()

    def request_tls(
        self,
        method: str,
        path: str,
        cafile: Path,
        server_hostname: str = "localhost",
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> Response:
        """Make one request over HTTPS, trusting `cafile`, and read the whole response.

        The connection goes to 127.0.0.1 while the certificate is checked
        against `server_hostname`, which is also what the SNI carries.
        """

        assert self.https_port is not None, "the server was started without --https"
        context = ssl.create_default_context(cafile=cafile)
        connection = http.client.HTTPConnection("127.0.0.1", self.https_port, timeout=30)
        connection.sock = context.wrap_socket(
            socket.create_connection(("127.0.0.1", self.https_port), timeout=30),
            server_hostname=server_hostname,
        )

        try:
            return exchange(connection, method, path, body, headers)
        finally:
            connection.close()

    def get(self, path: str, headers: dict[str, str] | None = None) -> Response:
        """GET a path."""

        return self.request("GET", path, headers=headers)

    def post(self, path: str, body: bytes, headers: dict[str, str] | None = None) -> Response:
        """POST a body to a path."""

        return self.request("POST", path, body=body, headers=headers)

    def raw(self, data: bytes, timeout: float = 10.0) -> bytes:
        """Send bytes on a new connection and return everything until it closes.

        Requests should carry `Connection: close`, or the read waits for the
        timeout on a kept-alive connection.
        """

        with socket.create_connection(("127.0.0.1", self.port), timeout=timeout) as sock:
            sock.sendall(data)
            chunks = []

            while True:
                try:
                    chunk = sock.recv(65536)
                except TimeoutError:
                    break

                if not chunk:
                    break
                chunks.append(chunk)

            return b"".join(chunks)

    def log(self) -> str:
        """Return everything the server has written to its log so far, without the times."""

        return untimed(self.timed_log())

    def timed_log(self) -> str:
        """Return the log as written, each line starting with its time."""

        return self.log_path.read_text(errors="replace")

    def mark_log(self) -> None:
        """Remember the current end of the log for `log_since_mark`."""

        self._log_offset = self.log_path.stat().st_size

    def log_since_mark(self) -> str:
        """Return the log written since `mark_log`."""

        with self.log_path.open("rb") as handle:
            handle.seek(self._log_offset)
            return untimed(handle.read().decode(errors="replace"))

    def wait_for_log(self, text: str, timeout: float = 5.0) -> bool:
        """Wait until the log written since `mark_log` contains text.

        On a timeout the log since the mark is printed, which pytest shows
        with a failing test, so a wait that never ends can be diagnosed.
        """

        deadline = time.monotonic() + timeout

        while time.monotonic() < deadline:
            if text in self.log_since_mark():
                return True
            time.sleep(0.02)

        lines = self.log_since_mark().splitlines()
        print(f"{text!r} not in the log within {timeout} s; the last lines since the mark:")
        print("\n".join(lines[-LOG_TAIL_LINES:]))
        return False

    def worker_pids(self) -> dict[int, int]:
        """Return the current pid of each worker index, from the host's log."""

        pids: dict[int, int] = {}

        for line in self.log().splitlines():
            if "started as pid" in line:
                words = line.split()
                pids[int(words[words.index("worker") + 1])] = int(words[-1])

        return pids

    def host_pid(self) -> int:
        """Return the pid of the host process, from its log prefix."""

        for line in self.log().splitlines():
            if line.startswith("muru.host["):
                return int(line[len("muru.host[") : line.index("]")])

        raise AssertionError("the host has not logged anything")

    def stop(self) -> None:
        """Stop the server and its workers.

        A run that has not stopped 20 seconds after SIGINT is killed and
        the test fails for it (issue 1036): killed, it leaves its registry
        entry behind and nothing says why.
        """

        if self.process.poll() is not None:
            return

        self.process.send_signal(signal.SIGINT)

        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise RuntimeError(
                f"muructl (pid {self.process.pid}) did not stop within 20 seconds of SIGINT "
                "and was killed"
            ) from None


# The servers started and still to be reported on, for the conftest hook
# that adds their logs to a failing test's report. One that has stopped
# is dropped as its test ends; one a module's fixture keeps running stays
# for the module's later tests.

STARTED: list[Server] = []


def wait_for_port(port: int, process: subprocess.Popen[bytes], timeout: float = 60.0) -> None:
    """Wait until something accepts connections on the port."""

    deadline = time.monotonic() + timeout

    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"muructl exited early with {process.returncode}")

        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.05)

    raise RuntimeError("muructl did not start listening in time")


def streamed_project(directory: Path, module: str) -> Path:
    """A project in `directory` whose application takes bodies without a length.

    A request body sent without `Content-Length` is refused with 411
    unless a requests rule sets `chunked_body = 'stream'` (design
    specification section 4.6). The directory gets a copy of the fixture
    `module` and a muru.toml with that rule for every path, for a test of
    what such a body is to the application; pass it to `start` as `chdir`.
    """

    shutil.copy(FIXTURES / f"{module}.py", directory)
    (directory / "muru.toml").write_text("[[requests]]\npaths = ['/']\nchunked_body = 'stream'\n")
    return directory


# The event loops an ASGI application can run on (section 6.6), for the
# tests that hold on each.

EVENT_LOOPS = ["asyncio", "uvloop"]


def loop_args(loop: str) -> list[str]:
    """The arguments of a run or a deploy whose workers run on `loop`."""

    if loop == "uvloop" and importlib.util.find_spec("uvloop") is None:
        unavailable("uvloop is not installed (uv sync)")

    return ["--loop", loop]


def start(
    app: str | None = None,
    workers: int | None = 2,
    threads: int | None = 2,
    chdir: Path | None = FIXTURES,
    args: Sequence[str] = (),
    env: dict[str, str] | None = None,
    https: bool = False,
    host: str = "127.0.0.1",
    new_session: bool = False,
    reload: bool | None = False,
    cwd: Path | None = None,
    open_files: tuple[int, int] | None = None,
) -> Server:
    """Start muructl for `module:callable`, skipping the test when it cannot run.

    `app` may also be a project directory, or None to run the project in
    `chdir`; `workers`, `threads` and `chdir` are left to muructl's own
    defaults when None. `args` are further `muructl run` options and `env`
    extra environment variables. With `https`, a free HTTPS port is chosen
    and passed as --https-port (the caller adds --https, --https-only or
    --tls-cert). `host` is the address to bind, which is loopback unless a
    test needs the server reachable from a container (with --public
    in `args`). With `new_session`, muructl leads a session of its own, so
    a test can signal its process group as a terminal's Ctrl-C would. When
    muructl exits before its workers are ready, the RuntimeError raised
    carries its output. Reloading is off unless `reload` is True, or None
    to leave it to muructl's default; a `--reload` or `--no-reload` in
    `args` is left as given. The dashboard is on a free port, recorded as
    the server's `dashboard_port`, unless `args` set --dashboard or
    --public. `cwd` is the directory muructl is started in, for a
    test of what a relative path means. `open_files` is the soft and the
    hard limit on open files that muructl starts with, the test's own
    being left as they are.
    """

    muructl = muructl_path()
    if muructl is None:
        unavailable("muructl is not built (cargo build -p muructl)")
    if not extension_available():
        unavailable("the muru extension is not built into this interpreter (just dev)")

    port = free_port()
    https_port = free_port() if https else None
    https_args = ["--https-port", str(https_port)] if https_port is not None else []
    dashboard, dashboard_port = dashboard_args(args)
    options: list[str] = []
    if workers is not None:
        options += ["--processes", str(workers)]
    if threads is not None:
        options += ["--threads", str(threads)]
    if chdir is not None:
        options += ["--chdir", str(chdir)]
    if reload is not None and not {"--reload", "--no-reload"} & set(args):
        options += ["--reload" if reload else "--no-reload"]
    log = temporary_log("muru-test-")

    # The limits are set by a small program that then becomes muructl,
    # so the process the test watches is muructl itself.

    limited: list[str] = []

    if open_files is not None:
        limited = [
            sys.executable,
            "-c",
            "import os, resource, sys\n"
            "resource.setrlimit(resource.RLIMIT_NOFILE, (int(sys.argv[1]), int(sys.argv[2])))\n"
            "os.execv(sys.argv[3], sys.argv[3:])",
            str(open_files[0]),
            str(open_files[1]),
        ]

    with log.open("wb") as handle:
        process = subprocess.Popen(
            [
                *limited,
                str(muructl),
                "run",
                *([app] if app is not None else []),
                "--bind",
                f"{host}:{port}",
                "--python",
                sys.executable,
                *options,
                *https_args,
                *dashboard,
                *args,
            ],
            stdout=handle,
            stderr=subprocess.STDOUT,
            env={**os.environ, **(env or {})},
            start_new_session=new_session,
            cwd=cwd,
        )

    server = Server(port, process, log, workers or 0, threads or 0, https_port, dashboard_port)

    try:
        wait_for_port(port, process)

        if https_port is not None:
            wait_for_port(https_port, process)
    except RuntimeError as error:
        server.stop()
        raise RuntimeError(f"{error}\n{server.log()}") from error

    # muructl prints its startup lines once the listener accepts: serving,
    # the dashboard, then the admin socket (or "no admin socket"), with only
    # the watching line after it. Waiting for that line lets a test read
    # the startup lines whole (issue 309).

    server.wait_for_log("admin socket", timeout=10)
    return server


def text(response: Response) -> str:
    """Return the body of a fixture `respond()` reply without its `;end` marker."""

    assert response.body.endswith(b";end"), response.body
    return response.body[:-4].decode("utf-8", "surrogateescape")
