"""Host process entry point, run as ``python -m muru.host``.

The host preloads the application, forks and supervises workers (design
specification sections 6.1 to 6.3). It starts no thread, event loop or
Rust runtime of its own before the first fork: the extension's threads start
in a worker, when it serves, so the threads a preloading host can have when
it forks are ones started where the import check of section 6.2 does not
look, such as an instrumentation module's. Each worker enables garbage
collection after fork and serves the worker link on its own Unix socket
through the native extension.

Preload has three modes. With auto, the default, the host imports the
application and runs the import check of section 6.2; if the import left
behind something fork cannot share, the host logs what it found and
re-executes itself with per-worker imports. With true such a finding is a
failure, and with false every worker imports for itself and the check is
skipped. Hooks come from the module named with --hooks.

Each worker writes to pipes the host created at fork. The host keeps their
read ends and never reads them: it passes them to the release's log relay
over a Unix socket (section 11.3, ADR 0059), and the relay tags every line
with the worker's index and stream, so output from different workers can
be told apart, and writes it wherever it goes.

One application, a fixed number of workers restarted when they die, and
shutdown on SIGTERM, SIGINT or when standard input closes, which is how the
parent `muructl` signals that it has gone away. SIGUSR2 passes SIGUSR1 on
to every worker, whose on_reopen_logs hook handles the application's own
files (section 11.3).

Each worker reports to the host once a second over a pipe: requests in
flight, the age of the oldest, requests served, and at intervals its
memory. From those the host enforces the hard timeout of section 7.6 and
the recycling and memory limits of section 7.7: a worker past its limit
is replaced by a fresh one on a new socket,
and the supervisor (the daemon, or `muructl run`) learns the new socket
over the host's control socket, named with --control, so the edge routes
to it before the old worker is told to stop.
"""

from __future__ import annotations

import argparse
import atexit
import contextlib
import faulthandler
import functools
import gc
import importlib
import inspect
import io
import json
import os
import random
import selectors
import signal
import socket
import sys
import time
import traceback
from collections import deque
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field, replace
from types import ModuleType
from typing import Any, TextIO

from muru import (
    RequestTimeout,
    _asgi,
    _imports,
    _inspect,
    _instrumentation,
    _outside,
    _signals,
    preload,
)
from muru import logging as muru_logging
from muru._context import Context
from muru._context import _set as set_context
from muru._context import context as muru_context
from muru._instrumentation import Entry, InstrumentationError, Instruments, Target
from muru.hooks import HookFailed, Hooks

WSGIApplication = Callable[..., Any]

RESTART_DELAY_SECONDS = 0.5

# Section 13.3: the file in the run directory saying when a shutdown wants
# the workers gone, written by the supervisor before it signals the host
# (the name is STOP_BY_FILE in the supervisor too).

STOP_BY_FILE = "stop-by"

# What the worker keeps back from lifespan shutdown of the time it has
# left, so a slow application is reported rather than ending with SIGKILL.

EXIT_REPORT_SECONDS = 0.25

# How long a replacement waits for the supervisor to say the edge routes
# to the new worker before the old one is told to stop regardless, and
# how long after that word the old worker is left alone, so a request
# the edge had already dispatched to it by the old routing is served.

ACK_TIMEOUT_SECONDS = 5.0
ROUTE_SETTLE_SECONDS = 1.0

# How long a stalled worker already being replaced gets to give up its
# requests before it is killed.

STALLED_KILL_SECONDS = 1.0

# How long after a forced restart takes a worker out of routing it is
# killed: time enough for its stacks to be taken.

FORCE_KILL_SECONDS = 1.0

# How often the supervision loop runs when timeouts or recycling are on.

TICK_SECONDS = 0.5

# Issue 1303: the supervisor is told what the workers report at most
# this often, and a status that says what the last said only this often.

STATUS_SECONDS = 1.0
STATUS_REPEAT_SECONDS = 5.0

# How often a worker's native side writes a report, as the link has it:
# a worker is silent once a report is this much later than due.

REPORT_INTERVAL_SECONDS = 1.0

# Section 7.6: a request past its deadline the worker has stopped
# reporting for this many report intervals is forgotten.

PAST_DEADLINE_FORGET_REPORTS = 3

# Issue 706: the innermost frames of a thread's stack kept in the evidence
# a capture gives a development run's request records.

STACK_FRAMES = 64

# How long a worker is given to answer a control request before the
# host answers for it.

CONTROL_TIMEOUT_SECONDS = 5.0

# Memory recycles of one worker index within this window raise a leak
# warning, once per window.

LEAK_WINDOW_SECONDS = 3600.0
LEAK_RECYCLES = 3

# Sections 7.7 and 13.9: the causes of a replacement for memory, a
# worker's own limits and the memory guard's, either of which stops the
# worker first when the cgroup has no room for its successor beside it.

MEMORY_CAUSES = ("memory", "container_memory")

# Section 7.8: the two orders of a swap. Surge first forks the replacement
# beside the old worker; drain first forks it once the old worker has
# exited.

SURGE_FIRST = "surge_first"
DRAIN_FIRST = "drain_first"

# Section 7.9: the limits of the node's budget that can leave a group's
# surge allowance short, as the daemon names them and as a message does.

BUDGET_LIMITS = {"workers": "worker", "memory": "memory", "cpu": "CPU"}

# Section 10.14: the cause, as one word, of a worker replaced by the
# restart of every worker on request.

RESTART_CAUSE = "restart"

# Section 7.7 (issue 624): the score every worker raises its own
# /proc/self/oom_score_adj to after the fork, so the kernel picks a worker,
# which its host replaces, before a host, the edge or another service.

WORKER_OOM_SCORE_ADJ = 500

# A worker exiting with an error this soon after its fork failed to start.

STARTUP_WINDOW_SECONDS = 5.0

# Section 7.6 (issues 1128 and 1130): a worker that has not sent its
# first status report within its group's start timeout of its fork has
# its stacks written to the log and is killed this much later, as a start
# that failed.

START_KILL_SECONDS = 1.0

# Consecutive start failures of one worker before the host gives up.

MAX_START_FAILURES = 3
PRELOAD_MODES = ("auto", "true", "false")
READ_SIZE = 65536

# Section 6.18: the import report goes to the supervisor in parts of at
# most this many characters, so no one line holds the host's loop for
# long; and a report made before a fallback to per-worker imports waits
# in the run directory, under this name, for the host started again.

IMPORTS_PART = 1 << 20
IMPORTS_FILE = "imports.json"

# Section 11.3: how many exited workers' pipes are kept for a relay that
# has not read them yet: 64 workers' worth.

MAX_EXITED_PIPES = 128


# Set in a worker, whose lines the host relays with the worker's own tag,
# so the host prefix is for the host alone.

_in_worker = False


# Lines of the host's own that found its output pipe full, not yet
# reported.

_dropped_own = 0


def log(message: str) -> None:
    """Write one line to standard error, prefixed so it can be told from application output.

    The line goes in one write, directly to the descriptor. Under a relay
    the host's standard error is a non-blocking pipe, since nothing in its
    loop may wait on output: a line that finds the pipe full (no relay is
    reading it) is dropped and counted, and the count is said in front of
    the next line that fits.
    """

    global _dropped_own

    prefix = "" if _in_worker else f"muru.host[{os.getpid()}]: "
    line = f"{prefix}{message}\n"

    if _dropped_own:
        noun = "line" if _dropped_own == 1 else "lines"
        line = f"{prefix}dropped {_dropped_own} {noun} of the host's own output\n{line}"

    # The parent that reads this stream may already be gone, and a log line
    # lost then must not stop the host from stopping its workers.

    flush_streams()

    try:
        os.write(2, line.encode("utf-8", "replace"))
    except BlockingIOError:
        _dropped_own += 1
    except OSError:
        pass
    else:
        _dropped_own = 0


class TaggedStream(io.TextIOBase):
    """Standard output or error of the host, each line tagged as the host's.

    The host's standard output and error are one pipe, which the relay
    writes as it reads it, since Muru's own lines from the host carry
    their tag already (section 11.3). What the application writes in the
    host, at import under preload or from a hook the host runs, goes
    through these, so it is tagged as a worker's is: ``muru.host[PID]:``
    for standard error and ``muru.host[PID].stdout:`` for standard output
    (issue 672). A forked worker's output is tagged by the relay, so a
    stream still held there, by a logging handler made in the host say,
    writes through untouched.
    """

    def __init__(self, stream: TextIO, suffix: str) -> None:
        self.stream = stream
        self.pid = os.getpid()
        self.tag = f"muru.host[{self.pid}]{suffix}: "
        self.at_line_start = True

    @property
    def encoding(self) -> str:  # type: ignore[override]
        """The wrapped stream's encoding."""

        return self.stream.encoding

    @property
    def errors(self) -> str | None:  # type: ignore[override]
        """The wrapped stream's error handler."""

        return self.stream.errors

    def fileno(self) -> int:
        """Return the wrapped stream's descriptor."""

        return self.stream.fileno()

    def isatty(self) -> bool:
        """Return whether the wrapped stream is a terminal."""

        return self.stream.isatty()

    def writable(self) -> bool:
        """Return True: the stream is written."""

        return True

    def flush(self) -> None:
        """Flush the wrapped stream."""

        self.stream.flush()

    def close(self) -> None:
        """Leave the wrapped stream open, which is not this wrapper's to close.

        The wrapper's own finalizer calls this, and would otherwise flush
        a stream that may already be closed.
        """

    @property
    def closed(self) -> bool:
        """Return whether the wrapped stream is closed."""

        return self.stream.closed

    def __getattr__(self, name: str) -> Any:
        return getattr(self.stream, name)

    def write(self, text: str) -> int:
        """Write ``text``, with the host's tag in front of each line it starts."""

        if _in_worker or os.getpid() != self.pid:
            return self.stream.write(text)

        pieces: list[str] = []
        lines = text.split("\n")

        for index, line in enumerate(lines):
            last = index == len(lines) - 1

            if last and not line:
                break

            if self.at_line_start:
                pieces.append(self.tag)

            pieces.append(line)

            if last:
                self.at_line_start = False
            else:
                pieces.append("\n")
                self.at_line_start = True

        self.stream.write("".join(pieces))
        return len(text)


def tag_host_streams() -> None:
    """Put the host's tag on what Python writes to standard output and error.

    Standard output is a pipe, which Python block-buffers, so it is made
    line-buffered, as a worker's is, for its lines to keep their place
    among standard error's.
    """

    try:
        sys.stdout.reconfigure(line_buffering=True)  # type: ignore[union-attr]
    except (AttributeError, ValueError):
        pass

    if not isinstance(sys.stdout, TaggedStream):
        sys.stdout = TaggedStream(sys.stdout, ".stdout")

    if not isinstance(sys.stderr, TaggedStream):
        sys.stderr = TaggedStream(sys.stderr, "")


def untag_host_streams() -> None:
    """Put back the streams the host's tagging wraps, in a worker."""

    if isinstance(sys.stdout, TaggedStream):
        sys.stdout = sys.stdout.stream

    if isinstance(sys.stderr, TaggedStream):
        sys.stderr = sys.stderr.stream


# The file a host held before its fork writes among its files, which
# tells the daemon its before_fork gates may run (issue 266).

GATES_FILE = "gates"


def hold_for_gates(run_dir: str) -> bool:
    """Wait, once preloaded, for the daemon to run the release's gates.

    The host says it is ready by writing the file `gates` in its files
    directory, whole, and then reads a line from standard input: `fork`
    goes on to fork the workers, and anything else, or the end of the
    stream because the daemon went away, stops the host.
    """

    os.makedirs(run_dir, exist_ok=True)
    path = os.path.join(run_dir, GATES_FILE)
    partial = f"{path}.partial"

    with open(partial, "w") as file:
        file.write(f"{os.getpid()}\n")

    os.rename(partial, path)
    log("waiting for the release's before_fork gates")
    flush_streams()

    word = sys.stdin.buffer.readline().strip()

    try:
        os.unlink(path)
    except OSError:
        pass

    if word == b"fork":
        return True

    log("stopping: the release's before_fork gates did not pass")
    return False


def flush_streams() -> None:
    """Flush standard output and standard error, as before a fork or an exec.

    A line that could not be written (a full disk, say) stays in the
    stream's buffer, and the error its flush raises again must not stop
    the host.
    """

    for stream in (sys.stdout, sys.stderr):
        try:
            stream.flush()
        except (OSError, ValueError):
            pass


_fork_prepared = False


def prepare_fork() -> None:
    """Make the host safe to fork its workers from, once, before the first.

    On macOS a forked child is killed with SIGKILL by libSystem's own fork
    handler when another thread of the host (an instrumentation module's,
    or one a library started after the import check, never Muru's own)
    was setting libnotify up at the moment of the fork, as a first account
    lookup does (issue 1021). The extension sets it up first, on this
    thread and starting none, so no fork finds it half done (issue 1063).
    Elsewhere nothing is called.
    """

    global _fork_prepared

    # The platform is tested on its own, so that a type checker run for
    # another platform reads the body as that platform's and not as dead
    # code after a return.

    if sys.platform == "darwin":
        if _fork_prepared:
            return

        from muru import _native

        _native.before_fork()
        _fork_prepared = True


INTERFACES = ("auto", "wsgi", "asgi", "grpc")
HANDOFFS = ("asgi", "wsgi")

# The longest a Unix socket path may be, its NUL included: sun_path is 104
# bytes on macOS and 108 on Linux.

SOCKET_PATH_LIMIT = 104 if sys.platform == "darwin" else 108
FACTORY_PHASES = ("worker", "host")
LOG_LEVELS = ("DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL")


def resolve_app(
    spec: str, import_module: Callable[[str], ModuleType] = importlib.import_module
) -> Any:
    """Import ``module:attribute`` and return the callable.

    The attribute defaults to ``application``. The result is the application
    itself, or a factory when the release says so.
    """

    module_name, _, attribute = spec.partition(":")
    if not module_name:
        raise ValueError(f"invalid application {spec!r}: expected module:callable")
    attribute = attribute or "application"
    target: Any = import_module(module_name)
    for part in attribute.split("."):
        target = getattr(target, part)
    if not callable(target):
        raise TypeError(f"{spec!r} is not callable")
    return target


# Section 11.7: the events whose logged line does not name the kind, the
# start-up lines of every worker.

UNNAMED_EVENTS = frozenset({"worker.started", "worker.ready"})

# Issue 511: the reasons of the events a worker raises through the host,
# and those of them that say how the worker was doing.

STALL_EVENTS = frozenset({"worker.loop_stalled", "worker.gil_stalled"})
REPORTED_REASONS = {
    "worker.loop_stalled": "loop_stalled",
    "worker.gil_stalled": "gil_stalled",
    "request.soft_timeout": "soft_timeout",
}

# Section 11.5: how many events a host holds that no supervisor has said
# it recorded, for the one that connects next. Past it the oldest held
# goes.

HELD_EVENTS = 256


def run_exit_callbacks() -> None:
    """Run the callbacks registered with ``atexit`` in this worker, on this thread.

    A worker ends with ``os._exit``, which runs none of them. This clears
    the list, so a second call runs nothing and a process that goes on to
    finalize runs them once (section 6.3).
    """

    try:
        atexit._run_exitfuncs()
    except BaseException:
        traceback.print_exc()


def detect_interface(app: Any) -> str:
    """Return ``asgi`` for a coroutine function or an awaitable ``__call__``, else ``wsgi``."""

    if inspect.iscoroutinefunction(app):
        return "asgi"
    call = getattr(app, "__call__", None)  # noqa: B004  (a bound method, not the type's slot)
    if call is not None and inspect.iscoroutinefunction(call):
        return "asgi"
    return "wsgi"


# The sides of a worker in its report (section 11.7): its application
# threads, its event loop, the fullest of the pools synchronous code
# runs on for the loop, and each of those pools by name.

SIDES = ("threads", "loop", "sync", "sync_pools")


def sync_pools(sides: dict[str, Any]) -> dict[str, Any]:
    """Return a worker's pools for synchronous code, for the status sent to the supervisor.

    Each by name with its busy threads and its threads; empty for a
    worker without an event loop, which has no such pool.
    """

    pools = sides.get("sync_pools")

    if not isinstance(pools, dict):
        return {}

    return {"sync_pools": pools}


def interface_name(interface: str) -> str:
    """Return an interface as messages name it: WSGI, ASGI or gRPC."""

    return "gRPC" if interface == "grpc" else interface.upper()


# What a call passes: environ and start_response, or scope, receive and send.

ARGUMENTS = {"wsgi": 2, "asgi": 3}


def positional_shape(app: Any) -> tuple[int, int, str | None] | None:
    """Return the positional arguments ``app`` needs and takes, and a required keyword-only name.

    The signature is the callable's own: a class is read through its
    constructor, since calling it is what serves a request, and an object
    through its ``__call__``. ``*args`` takes any number. None when Python
    cannot tell, as for some callables written in C, which are then taken
    as they are.
    """

    try:
        signature = inspect.signature(app)
    except (TypeError, ValueError):
        return None

    required = accepted = 0
    keyword = None

    for parameter in signature.parameters.values():
        if parameter.kind in (parameter.POSITIONAL_ONLY, parameter.POSITIONAL_OR_KEYWORD):
            accepted += 1

            if parameter.default is parameter.empty:
                required += 1
        elif parameter.kind is parameter.VAR_POSITIONAL:
            accepted = sys.maxsize
        elif parameter.kind is parameter.KEYWORD_ONLY and parameter.default is parameter.empty:
            keyword = keyword or parameter.name

    return required, accepted, keyword


def check_arguments(spec: str, app: Any, interface: str, declared: bool) -> None:
    """Refuse ``app`` when it cannot be called as a ``interface`` application is.

    A WSGI application is called with two positional arguments and an
    ASGI application with three. A callable with no required positional
    parameters is most likely an application factory named without the
    factory setting, which would otherwise fail on every request; one
    that fits the other interface is refused rather than guessed at.
    """

    shape = positional_shape(app)

    if shape is None:
        return

    required, accepted, keyword = shape
    wanted = ARGUMENTS[interface]
    name = interface_name(interface)

    if keyword is None and required <= wanted <= accepted:
        return

    if keyword is not None:
        raise RuntimeError(
            f"{spec} has a required keyword-only parameter {keyword!r}, which a {name} "
            "application is never passed"
        )

    if required == 0 and accepted < wanted:
        raise RuntimeError(
            f"{spec} takes no required arguments, so it cannot be a {name} application; if it "
            "is an application factory, set factory = true in [tool.muru], or give --factory "
            "when the entrypoint is named on the command line"
        )

    other = "asgi" if interface == "wsgi" else "wsgi"
    other_name = interface_name(other)
    takes = f"takes {ARGUMENTS[other]} arguments, as an {other_name} application does"

    if required <= ARGUMENTS[other] <= accepted:
        if declared:
            raise RuntimeError(f"{spec} is declared {name} but {takes}; declare it as {other}")

        if interface == "asgi":
            raise RuntimeError(
                f"{spec} is a coroutine function, so it cannot be served as WSGI, but {takes}"
            )

        raise RuntimeError(
            f"{spec} {takes}, but is not a coroutine function, so it was detected as WSGI; "
            "declare interface = 'asgi' if it is one"
        )

    if accepted == sys.maxsize:
        count = f"at least {required}"
    elif required == accepted:
        count = str(required)
    else:
        count = f"{required} to {accepted}"

    raise RuntimeError(
        f"{spec} takes {count} positional arguments, where a {name} application is passed {wanted}"
    )


def resolve_interface(spec: str, app: Any, interface: str) -> str:
    """Return the interface the application is served with: ``wsgi``, ``asgi`` or ``grpc``.

    ``auto`` detects WSGI or ASGI from the callable; ``grpc`` is never
    detected, since its entrypoint is a registration function (section
    6.13). A declared interface is trusted, except that an application
    declared WSGI whose callable is a coroutine function cannot be served
    that way and is refused. Either way the callable must take the
    arguments the interface passes, which catches a factory named without
    the factory setting at load rather than on every request.
    """

    if interface == "grpc":
        return interface

    detected = detect_interface(app)

    if interface == "wsgi" and detected == "asgi":
        raise RuntimeError(
            f"{spec} is declared WSGI but is a coroutine function; declare it as asgi or "
            "leave the interface to be detected"
        )

    resolved = detected if interface == "auto" else interface
    check_arguments(spec, app, resolved, declared=interface != "auto")
    return resolved


WORKER_ID_VARIABLE = "MURU_WORKER_ID"
"""The worker's index within its group, set in each worker (issue 852)."""

DEVELOPMENT_VARIABLE = "MURU_DEVELOPMENT"
"""``1`` in the host and workers of a development run (issue 852)."""


def worker_environment(group: str, within: int) -> None:
    """Name the worker's group and its index within it in its environment, after the fork.

    The index is the one ``muru.context().worker_id`` gives, reused when
    the worker is replaced, so code that does not import ``muru`` (a
    settings module read at import, a subprocess) can tell the workers
    apart.
    """

    os.environ["MURU_GROUP"] = group
    os.environ[WORKER_ID_VARIABLE] = str(within)


def is_development() -> bool:
    """Whether the host runs a development run, as its environment says."""

    return os.environ.get(DEVELOPMENT_VARIABLE) == "1"


def app_name(spec: str) -> str:
    """Name the application after the top-level module of its entrypoint."""

    module_name = spec.partition(":")[0]
    return module_name.split(".")[0] or "default"


def set_title(title: str, short: str) -> None:
    """Set the process title `ps` shows (section 2.1).

    On Linux the short name `top` shows is set too, so the host and each
    worker tell themselves apart. The instance the process belongs to, as
    `MURU_INSTANCE_TAG` names it, follows in parentheses (section 13.10).
    """

    from muru import _native

    tag = os.environ.get("MURU_INSTANCE_TAG")
    _native.set_title(f"{title} ({tag})" if tag else title, short)


def process_model(threads: int, interface: str = "wsgi") -> str:
    """Name the process model of section 6.4 for a release."""

    if interface in ("asgi", "grpc"):
        return "async"

    gil_enabled = getattr(sys, "_is_gil_enabled", lambda: True)()
    if not gil_enabled:
        return "free-threaded"
    return "process-per-request" if threads == 1 else "threaded"


@dataclass
class Release:
    """What the host runs: the application and its hooks, loaded or still to load."""

    spec: str
    hooks_module: str | None
    context: Context
    threads: int = 1
    interface: str = "auto"
    factory: bool = False
    factory_phase: str = "worker"
    target: Any = None
    app: Any = None
    hooks: Hooks | None = None
    resolved: str | None = None
    """The interface the application is served with, once it is known."""

    # Section 6.15: the instrumentation modules, imported before the
    # hooks module.

    instruments: Instruments = field(default_factory=Instruments)

    # Section 6.1: the modules imported after the entrypoint and the
    # mounts, before the on_load hook.

    preload_modules: list[str] = field(default_factory=list)

    @property
    def preloaded(self) -> bool:
        """Whether the entrypoint was imported in the host."""

        return self.target is not None

    def load(
        self,
        recorder: preload.ImportRecorder | None = None,
        *,
        instruments: Instruments | None = None,
        context: Context | None = None,
        mount: str | None = None,
    ) -> Hooks:
        """Import the hooks module and the entrypoint, in that order.

        A factory with factory_phase ``host`` is called here (section 6.8);
        one with phase ``worker`` waits for `realize` in each worker. The
        instrumentation modules' before_import and after_import bracket
        each import (section 6.15), the factory call inside the
        entrypoint's; `mount` names the mount this is the entry point of.
        """

        import_module = recorder.import_module if recorder else importlib.import_module
        instruments = instruments or Instruments()
        context = context or self.context

        if self.hooks_module:
            with instruments.importing(context, Target("hooks", "", self.hooks_module)):
                import_module(self.hooks_module)
                self.hooks = Hooks.load(self.hooks_module)
        else:
            self.hooks = Hooks.load(None)

        target = (
            Target("entrypoint", "", self.spec)
            if mount is None
            else Target("mount", mount, self.spec)
        )

        with instruments.importing(context, target):
            self.target = resolve_app(self.spec, import_module)

            if not self.factory:
                self.accept(self.target)
            elif self.factory_phase == "host":
                self.accept(self.target())

        return self.hooks

    def load_modules(
        self,
        recorder: preload.ImportRecorder | None = None,
        *,
        instruments: Instruments | None = None,
        context: Context | None = None,
    ) -> None:
        """Import the release's ``preload_modules``, in order, after the entrypoint and mounts.

        Each import is bracketed by the instrumentation modules' before_import
        and after_import, as a target of kind ``module``, and goes through
        the import check's recorder when there is one. A module that cannot
        be imported raises, which fails the load.
        """

        import_module = recorder.import_module if recorder else importlib.import_module
        instruments = instruments or Instruments()
        context = context or self.context

        for name in self.preload_modules:
            with instruments.importing(context, Target("module", "", name)):
                import_module(name)

    def accept(self, app: Any) -> None:
        """Keep the application and settle the interface it is served with.

        A gRPC entrypoint is called now with the server it registers its
        services on (section 6.13), which is what is served.
        """

        self.resolved = resolve_interface(self.spec, app, self.interface)

        if self.resolved == "grpc":
            from muru import _grpc

            app = _grpc.register(app)

        self.app = app

        # The context tells hooks and the application what they run under.

        self.context = replace(
            self.context,
            interface=self.resolved,
            process_model=process_model(self.threads, self.resolved),
        )

    def realize(self) -> Any:
        """Return the application to serve, calling a per-worker factory now.

        An exception the factory raises is raised again as `FactoryFailed`,
        naming it, with the exception as its cause (issue 1091).
        """

        if self.app is None:
            if self.target is None:
                raise RuntimeError(f"{self.spec} was not loaded")

            try:
                app = self.target()
            except Exception as error:
                raise FactoryFailed(self.spec) from error

            self.accept(app)

        return self.app


class FactoryFailed(Exception):
    """A factory called in a worker raised an exception, which is the ``__cause__``.

    Issue 1091: the worker's line says which factory failed, as it says
    which hook did, and shows the cause's traceback.
    """

    def __init__(self, spec: str) -> None:
        super().__init__(f"the factory {spec} failed")
        self.spec = spec


def start_failure(error: Exception) -> tuple[str, BaseException]:
    """Say why a worker failed to start, and give the exception whose traceback shows where.

    Issue 1091: a hook or factory that raised is named, as ``the post_fork
    hook failed: RuntimeError: boom``, and the traceback is its cause's,
    so the output has no second, chained traceback for the wrapper.
    """

    cause = error.__cause__

    if isinstance(error, HookFailed | FactoryFailed) and cause is not None:
        return f"{error}: {cause.__class__.__name__}: {cause}", cause

    return f"{error.__class__.__name__}: {error}", error


@dataclass
class HeldPipe:
    """The read end of a pipe the host holds for its relay and never reads.

    The relay is sent a copy; the host keeps this one so that a relay
    started later can be given it too, until a relay has read the pipe
    to its end.
    """

    number: int
    fd: int
    worker: int | None
    stream: str
    exited: bool = False


@dataclass
class Mount:
    """A named mount (section 6.7): a path served by another entrypoint.

    The mount's application is loaded and realized like the release's own,
    without hooks of its own, and shares the worker's loop. It shares the
    worker's threads too, unless it has threads of its own: the threads
    it reserves and the most requests it runs at once. An ASGI mount may
    have limits of its own instead: the requests it runs at once and the
    open WebSockets it holds, 0 for one it does not set, which the edge
    holds the slots for.
    """

    name: str
    path: str
    release: Release
    threads: tuple[int, int] | None = None
    limits: tuple[int, int] | None = None
    handoff: str | None = None
    handoff_threads: int | None = None

    @classmethod
    def parse(cls, text: str, context: Context, threads: int) -> Mount:
        """Parse NAME=PATH=ENTRYPOINT[=INTERFACE[=RESERVED,MAX[=CONCURRENCY,CONNECTIONS]]].

        A gRPC mount's PATH is empty. RESERVED,MAX are the mount's own
        threads and may be left empty before CONCURRENCY,CONNECTIONS, an
        ASGI mount's own limits. A mount whose interface is left to be
        detected may carry limits, which its worker checks against what
        it detects.
        """

        form = "NAME=PATH=ENTRYPOINT[=INTERFACE[=RESERVED,MAX[=CONCURRENCY,CONNECTIONS]]]"
        parts = text.split("=")
        interface = parts[3] if len(parts) >= 4 else "auto"
        path_given = parts[1].startswith("/") if len(parts) > 1 else False

        if len(parts) not in (3, 4, 5, 6) or not parts[0] or path_given == (interface == "grpc"):
            raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

        if interface not in INTERFACES:
            raise argparse.ArgumentTypeError(f"{interface!r} is not an interface")

        def pair(part: str) -> tuple[int, int]:
            try:
                first, second = (int(number) for number in part.split(","))
            except ValueError:
                raise argparse.ArgumentTypeError(f"{text!r} is not {form}") from None

            return first, second

        own: tuple[int, int] | None = None
        limits: tuple[int, int] | None = None

        if len(parts) >= 5 and (parts[4] or len(parts) == 5):
            own = pair(parts[4])

            if own[0] < 0 or own[1] < max(own[0], 1):
                raise argparse.ArgumentTypeError(f"{text!r} has threads that cannot run")

        if len(parts) == 6:
            limits = pair(parts[5])

            if limits[0] < 0 or limits[1] < 0:
                raise argparse.ArgumentTypeError(f"{text!r} has limits below nothing")

            if interface in ("wsgi", "grpc"):
                raise argparse.ArgumentTypeError(f"{text!r} has limits only an ASGI mount takes")

        release = Release(parts[2], None, context, threads=threads, interface=interface)
        return cls(parts[0], parts[1], release, own, limits)


@dataclass(frozen=True)
class Group:
    """A worker group (section 7.1): its name, sizes and policies.

    The default group, named "default", carries the release's own
    settings; named groups follow it in the order given. A timeout or
    memory policy left None is the release's, filled in by the host.
    """

    name: str
    processes: int
    threads: int
    sync_threads: int
    concurrency: int
    soft_timeout: float | None = None
    hard_timeout: float | None = None
    hard_drain_grace: float | None = None
    loop_stall_timeout: float | None = None
    gil_stall_timeout: float | None = None
    start_timeout: float | None = None
    memory: MemoryPolicy | None = None
    max_requests: int | None = None
    max_lifetime: float | None = None

    # Section 6.4: the GIL switch interval of the group's workers, in
    # microseconds; the release's when None.

    switch_interval: int | None = None

    # Section 6.6: the event loop of the group's workers, asyncio or
    # uvloop; the release's when None.

    loop: str | None = None

    # Section 7.8: how many workers the group may run over and under its
    # count while workers are swapped; the release's when None.

    max_surge: int | None = None
    max_unavailable: int | None = None

    # ADR 0033: the release is ready without an optional group's workers,
    # which enter routing as each listens, and a worker of one that
    # cannot start is given up rather than stopping the host.

    optional: bool = False

    # ADR 0033: the named mounts the group's workers serve beside the
    # default mount; every mount when empty.

    mounts: tuple[str, ...] = ()

    @classmethod
    def parse(cls, text: str) -> Group:
        """Parse NAME=PROCESSES,THREADS,SYNC_THREADS,CONCURRENCY."""

        name, _, sizes = text.partition("=")

        try:
            processes, threads, sync_threads, concurrency = (int(part) for part in sizes.split(","))
        except ValueError:
            raise argparse.ArgumentTypeError(
                f"{text!r} is not NAME=PROCESSES,THREADS,SYNC_THREADS,CONCURRENCY"
            ) from None

        if not name or name == "default" or processes < 1:
            raise argparse.ArgumentTypeError(f"{text!r} is not a valid worker group")

        return cls(name, processes, threads, sync_threads, concurrency)


def parse_sendfile(text: str) -> list[tuple[str, list[str], str | None, dict[str, int]]]:
    """Parse --sendfile, each mount's path hint settings (section 4.9).

    The argument is a JSON object by mount name, each with `roots`,
    absolute directories, `owned`, the roots Muru provides that must be
    owned by a user, by path with the uid, and `header`, a second header
    honored as X-Muru-Sendfile or null.
    """

    try:
        mounts = json.loads(text)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"{text!r} is not JSON: {error}") from None

    if not isinstance(mounts, dict):
        raise argparse.ArgumentTypeError(f"{text!r} is not an object of mounts")

    parsed: list[tuple[str, list[str], str | None, dict[str, int]]] = []

    for name, settings in mounts.items():
        roots = settings.get("roots") if isinstance(settings, dict) else None
        header = settings.get("header") if isinstance(settings, dict) else None
        owned = settings.get("owned", {}) if isinstance(settings, dict) else None

        if not isinstance(roots, list) or not all(
            isinstance(root, str) and os.path.isabs(root) for root in roots
        ):
            raise argparse.ArgumentTypeError(f"mount {name!r}: roots are not absolute paths")

        if header is not None and not isinstance(header, str):
            raise argparse.ArgumentTypeError(f"mount {name!r}: header is not a header name")

        if not isinstance(owned, dict) or not all(
            root in roots and isinstance(uid, int) and not isinstance(uid, bool)
            for root, uid in owned.items()
        ):
            raise argparse.ArgumentTypeError(f"mount {name!r}: owned roots are not its roots")

        parsed.append((name, roots, header, owned))

    return parsed


def parse_mount_handoff(text: str) -> tuple[str, tuple[str, int | None]]:
    """Parse NAME=INTERFACE[,THREADS]: where a mount's requests may be handed.

    THREADS, for an ASGI mount handing to WSGI, is a pool of its own for
    the requests it hands over.
    """

    name, _, value = text.partition("=")
    interface, _, count = value.partition(",")

    try:
        threads = int(count) if count else None
    except ValueError:
        threads = 0

    if not name or interface not in HANDOFFS or (threads is not None and threads < 1):
        raise argparse.ArgumentTypeError(f"{text!r} is not NAME=asgi or NAME=wsgi[,THREADS]")

    return name, (interface, threads)


def check_handoff(owner: str, handoff: str | None, interface: str | None) -> None:
    """Section 6.14: refuse a handoff to the interface the application speaks.

    A WSGI application hands requests to ASGI and an ASGI one to WSGI; a
    gRPC application takes none. Checked once the interface is settled.
    """

    if handoff is None or interface is None:
        return

    if interface == "grpc":
        raise ValueError(f"{owner}: a gRPC application takes no handoff")

    if interface == handoff:
        raise ValueError(
            f"{owner} is {interface_name(interface)}, so handoff = {handoff!r} would hand its "
            f"requests to itself; a WSGI application hands to 'asgi', an ASGI one to 'wsgi'"
        )


def parse_group_mounts(text: str) -> tuple[str, tuple[str, ...]]:
    """Parse NAME=MOUNT,... into the group's name and the mounts it serves."""

    name, _, names = text.partition("=")
    mounts = tuple(part for part in names.split(",") if part)

    if not name or not mounts:
        raise argparse.ArgumentTypeError(f"{text!r} is not NAME=MOUNT,...")

    return name, mounts


def parse_group_timeouts(text: str) -> tuple[str, dict[str, float | None]]:
    """Parse NAME=SOFT,HARD,HARD_DRAIN_GRACE,LOOP_STALL,GIL_STALL,START, seconds or off."""

    form = "NAME=SOFT,HARD,HARD_DRAIN_GRACE,LOOP_STALL,GIL_STALL,START"
    name, _, values = text.partition("=")
    names = (
        "soft_timeout",
        "hard_timeout",
        "hard_drain_grace",
        "loop_stall_timeout",
        "gil_stall_timeout",
        "start_timeout",
    )
    parts = values.split(",")

    if not name or len(parts) != len(names):
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    try:
        parsed = {
            key: None if part == "off" else float(part)
            for key, part in zip(names, parts, strict=True)
        }
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}") from None

    return name, parsed


def parse_group_memory(text: str) -> tuple[str, MemoryPolicy]:
    """Parse NAME=MEASURE,SOFT_LIMIT,SOFT_FOR,RECLAIM_FIRST,HARD_LIMIT,CHECK_INTERVAL."""

    form = "NAME=MEASURE,SOFT_LIMIT,SOFT_FOR,RECLAIM_FIRST,HARD_LIMIT,CHECK_INTERVAL"
    name, _, values = text.partition("=")
    parts = values.split(",")

    if not name or len(parts) != 6:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    try:
        policy = MemoryPolicy(
            measure=parts[0],
            soft_limit=None if parts[1] == "off" else int(parts[1]),
            soft_for=float(parts[2]),
            reclaim_first=parts[3] == "true",
            hard_limit=None if parts[4] == "off" else int(parts[4]),
            check_interval=float(parts[5]),
        )
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}") from None

    return name, policy


def parse_group_recycle(text: str) -> tuple[str, dict[str, float | None]]:
    """Parse NAME=MAX_REQUESTS,MAX_LIFETIME, a count and seconds, or off."""

    form = "NAME=MAX_REQUESTS,MAX_LIFETIME"
    name, _, values = text.partition("=")
    parts = values.split(",")

    if not name or len(parts) != 2:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    try:
        requests = None if parts[0] == "off" else int(parts[0])
        lifetime = None if parts[1] == "off" else float(parts[1])
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}") from None

    if (requests is not None and requests < 1) or (lifetime is not None and lifetime <= 0):
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    return name, {"max_requests": requests, "max_lifetime": lifetime}


def parse_group_switch_interval(text: str) -> tuple[str, dict[str, int]]:
    """Parse NAME=MICROSECONDS, a count of at least 1."""

    name, _, value = text.partition("=")

    try:
        interval = int(value)
    except ValueError:
        interval = 0

    if not name or interval < 1:
        raise argparse.ArgumentTypeError(f"{text!r} is not NAME=MICROSECONDS")

    return name, {"switch_interval": interval}


def parse_group_loop(text: str) -> tuple[str, dict[str, str]]:
    """Parse NAME=LOOP, one of the event loops a worker can run on."""

    name, _, loop = text.partition("=")

    if not name or loop not in _asgi.EVENT_LOOPS:
        raise argparse.ArgumentTypeError(
            f"{text!r} is not NAME=LOOP, with LOOP one of {', '.join(_asgi.EVENT_LOOPS)}"
        )

    return name, {"loop": loop}


def needs_event_loop(served: Iterable[tuple[str | None, str | None]]) -> bool:
    """Return whether a worker needs an event loop for the applications it serves.

    Each is given as its interface, None while it is not known, and the
    interface it hands requests to (sections 6.6, 6.13 and 6.14).
    """

    return any(interface in ("asgi", "grpc") or handoff == "asgi" for interface, handoff in served)


def check_event_loops(args: argparse.Namespace, release: Release, mounts: list[Mount]) -> None:
    """Raise when workers are to run on uvloop and it cannot be imported.

    Section 6.6: asked once the host has loaded the applications, before
    anything is forked, so that the release fails at once and with one
    message. A group with no application on an event loop needs none,
    whatever its setting. An application the workers load, or a factory
    they call, has no interface yet, and its workers find out as they
    make their loop, as those of an optional group do, which the release
    is ready without.
    """

    loops = dict(args.group_loop)
    served = dict(args.group_mounts)
    groups = [(args.loop, ())] + [
        (loops.get(group.name, {}).get("loop", args.loop), served.get(group.name, ()))
        for group in args.group
        if group.name not in args.optional_group
    ]

    for loop, names in groups:
        if loop == "uvloop" and needs_event_loop(
            [
                (release.resolved, args.handoff),
                *(
                    (mount.release.resolved, mount.handoff)
                    for mount in mounts
                    if not names or mount.name in names
                ),
            ]
        ):
            _asgi.load_uvloop()


def switch_interval() -> int:
    """Return the GIL switch interval in force, in the whole microseconds Python keeps."""

    return round(sys.getswitchinterval() * 1e6)


def set_switch_interval(microseconds: int) -> None:
    """Set the GIL switch interval.

    Python takes seconds and cuts them to whole microseconds, so half of
    one is added to have it keep the count given.
    """

    sys.setswitchinterval((microseconds + 0.5) / 1e6)


def describe_switch_interval(microseconds: int) -> str:
    """Return a GIL switch interval as the configuration writes it, such as ``0.5ms``."""

    return f"{microseconds / 1000:.10g}ms"


def parse_group_swap(text: str) -> tuple[str, dict[str, int]]:
    """Parse NAME=MAX_SURGE,MAX_UNAVAILABLE, two counts that are not both 0."""

    form = "NAME=MAX_SURGE,MAX_UNAVAILABLE"
    name, _, values = text.partition("=")
    parts = values.split(",")

    if not name or len(parts) != 2:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    try:
        surge, unavailable = int(parts[0]), int(parts[1])
    except ValueError:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}") from None

    if surge < 0 or unavailable < 0 or surge + unavailable == 0:
        raise argparse.ArgumentTypeError(f"{text!r} is not {form}")

    return name, {"max_surge": surge, "max_unavailable": unavailable}


@dataclass
class MemoryPolicy:
    """The memory limits of section 7.7, in bytes and seconds."""

    measure: str = "uss"
    soft_limit: int | None = None
    soft_for: float = 120.0
    reclaim_first: bool = True
    hard_limit: int | None = None
    check_interval: float = 5.0

    @property
    def active(self) -> bool:
        """Whether any limit is set."""

        return self.soft_limit is not None or self.hard_limit is not None


@dataclass
class WorkerState:
    """What the host knows about one worker from its reports."""

    index: int
    pid: int
    generation: int
    path: str
    started_at: float
    report_fd: int
    requests: int = 0
    modules: int = 0
    modules_us: int = 0
    load_us: int = 0
    in_flight: int = 0
    oldest_ms: int = 0
    ready: bool = False

    # Section 11.7: what the worker's threads and loop held as of its
    # last report, for a status it cannot answer live.

    sides: dict[str, Any] = field(default_factory=dict)

    # Section 7.6: when the worker last reported, so one that has gone
    # silent altogether is noticed.

    last_report_at: float = 0.0

    # The request count and the time at which this worker is recycled,
    # jittered so workers do not all go at once, and whether it is the
    # old one of a replacement.

    recycle_after_requests: int | None = None
    recycle_at: float | None = None
    replaced: bool = False

    # Section 7.7: the last memory figures, when the worker went over the
    # soft limit, and when it was asked to reclaim.

    memory: dict[str, int] = field(default_factory=dict)
    over_soft_since: float | None = None
    reclaimed_at: float | None = None

    # Section 7.3: the last scaling signals, relayed to the supervisor as
    # the worker reported them.

    signals: dict[str, Any] = field(default_factory=dict)

    # Section 11.7: the debugger sessions open in the worker, which keep
    # it out of routing and from being replaced.

    debug_sessions: int = 0

    # Section 7.6: the requests the worker reports past their deadline,
    # by request id: what its last report said of each, when it said it,
    # and whether the event has been raised.

    past_deadline: dict[str, PastDeadline] = field(default_factory=dict)

    # Section 13.9 (issue 662): whether it has been said that this
    # worker's replacement for memory waits for another of its group to
    # be back in routing, so it is said once.

    stop_first_held: bool = False

    # Section 7.8: whether a voluntary swap of this worker waits in its
    # group's queue, so it joins once.

    queued: bool = False

    # Section 7.6 (issue 1128): when a worker that did not report within
    # the start timeout is killed, once its stacks have been asked for,
    # and whether it has been.

    start_kill_at: float | None = None
    start_killed: bool = False


@dataclass
class PastDeadline:
    """A request a worker reports past its deadline (section 7.6)."""

    method: str
    path: str
    age_ms: int
    seen_at: float
    responding: bool = False
    raised: bool = False


@dataclass
class Pending:
    """A supervisor's request to the workers, waiting for their answers."""

    id: int
    op: str
    expected: dict[int, int]  # pid to index
    answers: dict[int, dict[str, Any]] = field(default_factory=dict)
    deadline: float = 0.0

    # Section 11.7: a request the host makes for itself, whose answers go
    # here rather than to the supervisor.

    then: Callable[[Pending], None] | None = None


@dataclass
class Replacement:
    """A worker being replaced by a fresh one (sections 7.6 and 7.7)."""

    index: int
    old_pid: int
    reason: str
    kind: str  # worker.recycled or worker.timeout_killed
    cause: str = ""  # the reason as one word, for muru_worker_recycles_total
    new_pid: int | None = None

    # Section 11.7: what the worker was doing when it was replaced (its
    # stuck request's stack, or its commonest objects), for the event.

    capture: str | None = None

    # Issue 706: the same as evidence for the request records of a
    # development run: the worker, why, and its threads serving requests.

    evidence: dict[str, Any] | None = None

    # Issue 715: the requests the worker gave up for the edge to answer,
    # which it names from its native control thread, so they are known
    # when it cannot answer for its stacks.

    abandoned: list[str] = field(default_factory=list)

    # Section 9.3: a timeout kill is reported at the decision, as soon as
    # the replacement exists and the stacks asked for have been answered.

    captured: bool = False
    reported: bool = False
    announced: int | None = None
    announced_at: float | None = None

    # A stall found after the condemnation ends the grace (section 7.6).

    stalled: bool = False
    terminate_at: float | None = None
    terminated: bool = False
    kill_at: float | None = None
    killed: bool = False

    # Section 7.4: a retirement, which stops the worker without a successor.

    retire: bool = False

    # Section 13.9: short of memory, so the successor is forked only once
    # this worker has gone.

    stop_first: bool = False


@dataclass
class OutsideProfile:
    """A profile sampled from outside, with the request it answers (issue 1066)."""

    profile: _outside.Profile
    pending: Pending

    # Whether every worker of the release was asked for, so a worker that
    # enters routing while the profile runs joins it.

    whole: bool


@dataclass
class Swap:
    """A voluntary swap of a worker, waiting its turn in its group's queue (section 7.8)."""

    index: int
    pid: int
    reason: str
    kind: str
    cause: str

    # What the swap was last said to wait for, so it is said once.

    waiting_for: str = ""


@dataclass
class RestartAll:
    """A restart of every worker on request, as far as it has got (section 10.14).

    `pending` holds the pids marked and not yet being replaced, and
    `under_way` those whose replacement has started and that have not
    exited yet.
    """

    pending: set[int]
    under_way: set[int] = field(default_factory=set)
    total: int = 0
    started_at: float = 0.0
    group: str = ""
    cancelled: int | None = None
    told: tuple[int, int] | None = None


@dataclass
class Orphan:
    """A process a dead worker left behind, a child of the host now (section 6.10)."""

    pid: int
    left_by: int
    terminate_at: float
    terminated: bool = False
    kill_at: float | None = None
    killed: bool = False


class Host:
    """Preload once, fork workers, and keep them running until told to stop."""

    def __init__(
        self,
        release: Release,
        socket_dir: str,
        workers: int,
        threads: int,
        tcp_base_port: int | None = None,
        sync_threads: int = 8,
        concurrency: int = 1000,
        detach: bool = False,
        groups: list[Group] | None = None,
        mounts: list[Mount] | None = None,
        output_socket: str | None = None,
        output_fd: int | None = None,
        control: str | None = None,
        max_requests: int | None = None,
        max_lifetime: float | None = None,
        switch_interval: int | None = None,
        loop: str = "asyncio",
        interval_before_load: int | None = None,
        soft_timeout: float | None = None,
        hard_timeout: float | None = None,
        hard_drain_grace: float = 10.0,
        shutdown_timeout: float = 5.0,
        websocket_drain_grace: float = 0.0,
        exit_grace: float = 2.0,
        loop_stall_timeout: float = 10.0,
        gil_stall_timeout: float = 30.0,
        start_timeout: float = 120.0,
        memory: MemoryPolicy | None = None,
        reflection: bool = False,
        handoff: str | None = None,
        cgroup: str | None = None,
        sendfile: list[tuple[str, list[str], str | None, dict[str, int]]] | None = None,
        files_dir: str | None = None,
        max_surge: int = 1,
        max_unavailable: int = 0,
    ) -> None:
        self.release = release
        self.mounts = mounts or []
        self.reflection = reflection
        self.handoff = handoff

        # Section 4.9: each mount's path hint roots and second header, the
        # default mount's named "", which the workers enforce.

        self.sendfile = sendfile or []
        self.socket_dir = socket_dir

        # The host's regular files are kept apart from its sockets, which
        # are in a short location where files may be deleted by age.

        self.files_dir = files_dir or socket_dir
        self.tcp_base_port = tcp_base_port
        self.detach = detach
        self.threads = threads
        self.sync_threads = sync_threads
        self.concurrency = concurrency
        self.max_requests = max_requests
        self.max_lifetime = max_lifetime

        # Section 6.4: the switch interval the release is configured with,
        # and the one in force before the host imported the application,
        # None when each worker imports it. A worker that finds another
        # after its fork leaves it, as the application set it.

        self.switch_interval = switch_interval
        self.interval_before_load = interval_before_load
        self.loop = loop
        self.max_surge = max_surge
        self.max_unavailable = max_unavailable
        self.soft_timeout = soft_timeout
        self.hard_timeout = hard_timeout
        self.hard_drain_grace = hard_drain_grace
        self.shutdown_timeout = shutdown_timeout
        self.websocket_drain_grace = websocket_drain_grace
        self.exit_grace = exit_grace
        self.loop_stall_timeout = loop_stall_timeout
        self.gil_stall_timeout = gil_stall_timeout
        self.start_timeout = start_timeout
        self.memory = memory or MemoryPolicy()
        self.memory_recycles: dict[int, list[float]] = {}
        self.leak_warned: dict[int, float] = {}

        # Section 13.9: the cgroup the workers run in, whose count of
        # processes the kernel killed for memory tells such a worker from
        # a crash, and what is left under whose limit decides whether a
        # worker replaced for memory stops first.

        self.cgroup = cgroup
        self.oom_kills = oom_kills(cgroup)
        self.own_memory_at = -1.0
        self.status_sent_at = -STATUS_REPEAT_SECONDS
        self.status_said: list[dict[str, Any]] = []
        self.memory_measured = False
        self.own_memory_measured: dict[str, int] = {}

        # Section 6.10: whether orphaned descendants come to this process,
        # and those that have, each with when it is to be stopped.

        self.subreaper = False
        self.orphans: dict[int, Orphan] = {}

        # Workers are numbered across the groups in the order they are
        # forked: the default group first, then each named group, each
        # worker knowing its group and its index within it.

        self.groups = [Group("default", workers, threads, sync_threads, concurrency)]
        self.groups.extend(groups or [])
        self.groups = [self.settled(group) for group in self.groups]
        self.placement: list[tuple[Group, int]] = [
            (group, index) for group in self.groups for index in range(group.processes)
        ]
        self.worker_count = len(self.placement)

        # Section 2.4: a host's workers must not outlive it. Each worker
        # inherits the read end of this pipe and stops when it reaches end
        # of file, which happens only when the host, holding the write
        # end, is gone.

        self.lifeline_read, self.lifeline_write = os.pipe()
        self.workers: dict[int, int] = {}
        self.stopping = False
        self.workers_reopen_requested = False
        self.restart_after: dict[int, float] = {}
        self.spawned_at: dict[int, float] = {}
        self.start_failures: dict[int, int] = {}
        self.failed = False
        self.selector = selectors.DefaultSelector()

        # Section 11.3: the read ends of the workers' pipes and of the
        # host's own output, by number (0 is the host's), which any relay
        # that connects is given; the pipes of each worker, by pid; and
        # the relay's connection, with what is waiting to go to it.

        self.held: dict[int, HeldPipe] = {}
        self.next_pipe = 1
        self.pipes_of: dict[int, list[int]] = {}
        self.output_listener: socket.socket | None = None
        self.output_path = output_socket
        self.relay: socket.socket | None = None
        self.relay_buffer = b""
        self.relay_outgoing: deque[tuple[bytes, int | None]] = deque()

        if output_fd is not None:
            os.set_inheritable(output_fd, False)
            self.held[0] = HeldPipe(0, output_fd, None, "host")

        if output_socket is not None:
            self.output_listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)

            try:
                os.unlink(output_socket)
            except OSError:
                pass

            self.output_listener.bind(output_socket)
            self.output_listener.listen(2)
            self.output_listener.setblocking(False)

        # Sections 7.6 and 7.7: each worker's state from its reports, the
        # generation of each index's socket (a replacement takes the
        # next), the socket the edge should route each index to (None
        # while a worker is out of routing), and the replacements under
        # way.

        self.states: dict[int, WorkerState] = {}
        self.reports: dict[int, int] = {}

        # Section 11.7: each worker's control connection, by descriptor,
        # with what has arrived on it so far, and the supervisor's
        # requests awaiting answers.

        self.controls: dict[int, int] = {}
        self.control_sockets: dict[int, socket.socket] = {}
        self.control_buffers: dict[int, bytes] = {}
        self.pending: dict[int, Pending] = {}

        # The host's own requests to workers count down from -1, apart
        # from the supervisor's.

        self.own_requests = 0

        # Section 11.7: the reader of the workers' stacks from outside,
        # and the pipe a profile sampled on a thread of its own wakes the
        # loop with.

        self.outside = _outside.Reader()
        self.outside_errors: dict[int, str] = {}
        self.profiles: dict[int, OutsideProfile] = {}
        self.wake_write: int | None = None
        self.generation: dict[int, int] = {}
        self.routed: dict[int, str | None] = {}
        self.replacing: dict[int, Replacement] = {}

        # Section 7.8: the voluntary swaps of each group waiting their
        # turn, by the group's name, in the order they came.

        self.swaps: dict[str, deque[Swap]] = {}

        # Section 7.9: the surge allowance the daemon last granted each
        # group, by its name, with what left it short of the group's
        # max_surge (traffic, workers, memory or cpu) or nothing. It is
        # kept while the daemon is away; a group never granted one has
        # its max_surge.

        self.allowances: dict[str, tuple[int, str]] = {}

        # Section 10.14: the restart of every worker under way, if one is.
        # The host holds it, so it carries on while the daemon is away.

        self.restart: RestartAll | None = None

        # Section 7.4: indices forked and not yet ready, which enter routing
        # at their first report (a scale-out, an optional group's worker, a
        # worker started again after a crash, a replacement forked after
        # its predecessor stopped), and indices a scale-in emptied, to be
        # used again by the next one.

        self.starting: set[int] = set()
        self.retired: set[int] = set()

        # Section 5.9: the control socket the supervisor connects to, on
        # which the host announces its worker sockets as they change and
        # the supervisor acknowledges each announcement once the edge
        # routes by it.

        self.control_path = control
        self.control_listener: socket.socket | None = None
        self.supervisor: socket.socket | None = None
        self.supervisor_buffer = b""
        self.version = 0
        self.acked = 0

        # Issue 981: the sockets the edge routes by, as far as the host
        # knows: those of the last announcement a supervisor acknowledged,
        # by worker index, with the announcements sent and not yet
        # acknowledged, by version. With no supervisor connected nobody
        # can give the edge a new socket, so a worker that enters routing
        # then is made reachable at the path the edge has, by a second
        # name for its socket: the path the edge has, by worker index,
        # with the socket it names now.

        self.edge_routes: dict[int, str] = {}
        self.announcements: dict[int, dict[int, str]] = {}
        self.aliases: dict[int, tuple[str, str]] = {}

        # Section 6.18: the load's import report, sent to each supervisor
        # that connects.

        self.imports: str | None = None

        # Issue 753: how the host's own load went, sent to each supervisor
        # that connects, the first told it is news.

        self.loaded: dict[str, Any] | None = None
        self.loaded_sent = False

        # Section 11.5 (issue 982): the events no supervisor has said it
        # recorded, oldest first, each with the time it happened, and how
        # many more were dropped as the bound was passed, up to which
        # number. The host numbers its events from 1 and names itself by
        # the time it started, so a supervisor tells an event sent again
        # from one it has, and the events of the host that replaces this
        # one from this one's.

        self.held_events: deque[dict[str, Any]] = deque()
        self.events_dropped = 0
        self.events_dropped_through = 0
        self.event_stream = time.time_ns()
        self.event_seq = 0

        # Section 6.7: the interfaces the workers settled themselves, by
        # mount, for an application imported in each worker or made by a
        # factory there, which the host never loads.

        self.settled_by_workers: dict[str, str] = {}

        if control is not None:
            try:
                os.unlink(control)
            except OSError:
                pass

            self.control_listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.control_listener.bind(control)
            self.control_listener.listen(2)
            self.control_listener.setblocking(False)

    def settled(self, group: Group) -> Group:
        """Section 7.1: the group with the release's values where it set none."""

        return replace(
            group,
            soft_timeout=self.soft_timeout if group.soft_timeout is None else group.soft_timeout,
            hard_timeout=self.hard_timeout if group.hard_timeout is None else group.hard_timeout,
            hard_drain_grace=(
                self.hard_drain_grace if group.hard_drain_grace is None else group.hard_drain_grace
            ),
            loop_stall_timeout=(
                self.loop_stall_timeout
                if group.loop_stall_timeout is None
                else group.loop_stall_timeout
            ),
            gil_stall_timeout=(
                self.gil_stall_timeout
                if group.gil_stall_timeout is None
                else group.gil_stall_timeout
            ),
            start_timeout=(
                self.start_timeout if group.start_timeout is None else group.start_timeout
            ),
            memory=self.memory if group.memory is None else group.memory,
            max_requests=self.max_requests if group.max_requests is None else group.max_requests,
            max_lifetime=self.max_lifetime if group.max_lifetime is None else group.max_lifetime,
            switch_interval=(
                self.switch_interval if group.switch_interval is None else group.switch_interval
            ),
            loop=self.loop if group.loop is None else group.loop,
            max_surge=self.max_surge if group.max_surge is None else group.max_surge,
            max_unavailable=(
                self.max_unavailable if group.max_unavailable is None else group.max_unavailable
            ),
        )

    def group_of(self, index: int) -> Group:
        """Return the group a worker index belongs to."""

        return self.placement[index][0]

    def start_timeout_of(self, index: int) -> float:
        """Return how long a worker may take from its fork to its first report."""

        timeout = self.group_of(index).start_timeout
        return self.start_timeout if timeout is None else timeout

    # A worker is numbered across the host here, which keys its socket's
    # generation, its routing and its replacements. People name it by its
    # group and its index within the group instead, as its title and its
    # socket's name do, so every message and line that leaves the host
    # uses that.

    def worker_name(self, index: int) -> str:
        """Return a worker's name as people use it.

        It is the worker's index within its group, with the group's name
        and a slash in front outside the default group: `0`, `crawlers/0`.
        """

        group, within = self.placement[index]
        return str(within) if group.name == "default" else f"{group.name}/{within}"

    def worker_fields(self, index: int) -> dict[str, Any]:
        """Return a worker's group and its index within it, for a message."""

        group, within = self.placement[index]
        return {"index": within, "group": group.name}

    def wanted_worker(self, message: dict[str, Any]) -> tuple[int | None, str]:
        """Return the worker a request names, by its index here, and its name.

        The request names it by `group` (the default group when absent)
        and `worker`, its index within the group. None is every worker;
        a name no worker has gives -1, which matches none.
        """

        within = message.get("worker")

        if within is None:
            return None, ""

        group = str(message.get("group") or "default")
        asked = str(within) if group == "default" else f"{group}/{within}"

        for index, (placed, at) in enumerate(self.placement):
            if placed.name == group and at == within:
                return index, asked

        return -1, asked

    def public_answers(self, answers: Iterable[dict[str, Any]]) -> list[dict[str, Any]]:
        """Return workers' answers in the host's order, each named by group and index within it."""

        ordered = sorted(answers, key=lambda answer: int(answer["index"]))
        return [{**answer, **self.worker_fields(int(answer["index"]))} for answer in ordered]

    @property
    def policies(self) -> bool:
        """Whether any timeout or recycling policy is on."""

        return any(
            group.max_requests is not None
            or group.max_lifetime is not None
            or group.hard_timeout is not None
            or (group.memory is not None and group.memory.active)
            for group in self.groups
        )

    def socket_path(self, index: int) -> str:
        """Return the Unix socket path, or the TCP address, a worker listens on.

        A named group's sockets carry its place among the named groups,
        from 1, and never its name, so that no socket's path grows with a
        name; the default group's are numbered plainly. A replacement's
        socket carries its generation, so it never collides with the
        socket of the worker it replaces.
        """

        if self.tcp_base_port is not None:
            return f"127.0.0.1:{self.tcp_base_port + index}"

        group, within = self.placement[index]
        generation = self.generation.get(index, 0)
        suffix = f"-g{generation}" if generation else ""
        if group.name == "default":
            return os.path.join(self.socket_dir, f"worker-{within}{suffix}.sock")

        place = next(at for at, known in enumerate(self.groups) if known.name == group.name)
        return os.path.join(self.socket_dir, f"worker-{place}-{within}{suffix}.sock")

    def spawn(self, index: int, replacing: bool = False) -> int:
        """Fork one worker and return its pid. The child never returns.

        A worker of the first fork is routed to at once; any other, a
        replacement or a worker started again, enters routing when its
        first status report arrives.
        """

        # Issue 1066: a profile sampled from outside runs on a thread of
        # the host's, which is stopped and joined before the fork and
        # started again after it with the same state, so the host forks
        # with its main thread alone.

        paused = self.pause_profiles()

        # Issue 1065: a thread still running here does not exist in the
        # worker. An instrumentation module's is named, as the module's to
        # stop in its load_finished; the others are the application's.

        modules = [entry.module for entry in self.release.instruments.entries]
        warning = preload.fork_warning(self.worker_name(index), *preload.threads_at_fork(modules))

        if warning is not None:
            log(warning)

        # Section 11.2: the worker's stdout and stderr are pipes, whose
        # read ends go to the relay, so its lines can be told apart.

        out_read, out_write = os.pipe()
        err_read, err_write = os.pipe()

        # Sections 7.6 and 7.7: the worker reports to the host on a pipe
        # of its own.

        report_read, report_write = os.pipe()
        control_host, control_worker = socket.socketpair()
        path = self.socket_path(index)

        # Section 6.2: freeze before every fork so the collector in the
        # worker never touches the objects it inherited.

        gc.freeze()

        # Anything the host has buffered would otherwise be written twice,
        # once by each process.

        flush_streams()

        # Issue 1021: nothing of libSystem's is left half set up for the
        # fork to catch, which on macOS would kill the worker.

        prepare_fork()

        # Issue 673: the worker gets the stop, reopen and reclaim signals
        # only once its own handlers are in place.

        _signals.hold()

        try:
            pid = os.fork()
        except BaseException:
            _signals.release()
            self.resume_profiles(paused)
            raise

        if pid != 0:
            _signals.release()
            self.resume_profiles(paused)

        if pid == 0:
            status = 1

            try:
                group, within = self.placement[index]
                context = self.release.context
                set_title(
                    f"muru worker {context.app}@{context.release} {group.name}/{within}",
                    "muru-worker",
                )
                raise_oom_score()
                os.dup2(out_write, 1)
                os.dup2(err_write, 2)

                # Standard output is now a pipe, which Python block-buffers,
                # so a plain print() would wait for the buffer to fill. Line
                # buffering makes each line arrive as it is written. (The
                # typeshed TextIO has no reconfigure; the real stream does.)

                sys.stdout.reconfigure(line_buffering=True)  # type: ignore[union-attr]
                inherited = (
                    out_read,
                    out_write,
                    err_read,
                    err_write,
                    report_read,
                    *(pipe.fd for pipe in self.held.values()),
                    *self.reports,
                    *self.controls,
                )
                for fd in inherited:
                    os.close(fd)
                os.close(self.lifeline_write)
                control_host.close()
                self.close_control()
                self.close_output()
                status = self.worker(
                    index,
                    lifeline=self.lifeline_read,
                    report=report_write,
                    path=path,
                    control=control_worker.detach(),
                )
            except BaseException:
                traceback.print_exc()
            finally:
                # A failure outside the worker's own handling still runs
                # the atexit callbacks; they have already run otherwise.
                # os._exit skips the flush that a normal exit would do, so
                # whatever is still buffered would be lost.

                run_exit_callbacks()

                for stream in (sys.stdout, sys.stderr):
                    try:
                        stream.flush()
                    except (OSError, ValueError):
                        pass

                os._exit(status)

        os.close(out_write)
        os.close(err_write)
        os.close(report_write)

        self.pipes_of[pid] = [
            self.hold(out_read, index, "stdout"),
            self.hold(err_read, index, "stderr"),
        ]

        os.set_blocking(report_read, False)
        self.reports[report_read] = pid
        self.selector.register(report_read, selectors.EVENT_READ)
        control_worker.close()
        control_host.setblocking(False)
        self.controls[control_host.fileno()] = pid
        self.control_sockets[pid] = control_host
        self.control_buffers[pid] = b""
        self.selector.register(control_host, selectors.EVENT_READ)

        now = time.monotonic()
        state = WorkerState(index, pid, self.generation.get(index, 0), path, now, report_read)
        state.last_report_at = now

        group = self.group_of(index)

        if group.max_requests is not None:
            state.recycle_after_requests = group.max_requests + random.randint(
                0, group.max_requests // 10
            )

        if group.max_lifetime is not None:
            state.recycle_at = now + group.max_lifetime * random.uniform(1.0, 1.1)

        self.states[pid] = state
        self.workers[pid] = index
        self.spawned_at[pid] = now

        if not replacing:
            self.routed[index] = path

        self.emit(
            "worker.started",
            "info",
            f"worker {self.worker_name(index)} started as pid {pid}",
            data=self.worker_data(index, pid),
        )
        return pid

    def apply_switch_interval(self, group: Group) -> None:
        """Give this worker its group's GIL switch interval, unless the application set one.

        Section 6.4: called before anything of the application runs in the
        worker. What the application set while the host imported it came
        through the fork, and holds.
        """

        if group.switch_interval is None:
            return

        if self.interval_before_load in (None, switch_interval()):
            set_switch_interval(group.switch_interval)

    def note_switch_interval(self, index: int) -> None:
        """Say once for each group that the application's switch interval holds over the setting.

        Section 6.4: called when the application has loaded and its hooks
        have run. The group's first worker says it, and no replacement.
        """

        group, within = self.placement[index]
        in_force = switch_interval()

        if (
            group.switch_interval is None
            or group.switch_interval == in_force
            or within != 0
            or self.generation.get(index, 0) != 0
        ):
            return

        log(
            f"the application set the GIL switch interval to "
            f"{describe_switch_interval(in_force)}, which holds over switch_interval = "
            f"{describe_switch_interval(group.switch_interval)} of worker group {group.name}"
        )

    def worker(
        self,
        index: int,
        lifeline: int | None = None,
        report: int | None = None,
        path: str | None = None,
        control: int | None = None,
    ) -> int:
        """Run a worker, then the instrumentation modules' worker_stopped.

        Section 6.15: worker_stopped is the last thing a worker does, after
        lifespan shutdown, on_exit, the ``atexit`` callbacks and the loop
        stopping, whether the worker served, failed to start or failed
        while serving, in every worker that ran worker_started.
        """

        try:
            return self.run_worker(index, lifeline, report, path, control)
        finally:
            self.release.instruments.stop_worker(muru_context())

    def run_worker(
        self,
        index: int,
        lifeline: int | None = None,
        report: int | None = None,
        path: str | None = None,
        control: int | None = None,
    ) -> int:
        """Run a worker: enable collection, run the hooks, then serve until the server stops.

        `lifeline` is the read end of the host's pipe, which the server
        watches so the worker stops when the host is gone; `report` the
        write end of the pipe its status lines go to; `path` the socket
        to serve on, else the index's current one; `control` the worker's
        end of its control connection (section 11.7).
        """

        global _in_worker
        _in_worker = True
        untag_host_streams()
        gc.enable()

        # Section 11.1: every collection is timed by the runtime, with the
        # generation, what it freed and the requests in flight meanwhile,
        # and reported with the worker's other signals.

        from muru import _native

        gc.callbacks.append(_native.gc_callback)

        # Section 11.7: faulthandler is on in every worker, and SIGQUIT
        # writes every thread's stack to the worker's standard error (the
        # host relays it into the log), which the host uses before it
        # stops a worker past the hard timeout, since no GIL is needed.

        faulthandler.enable(all_threads=True)
        faulthandler.register(signal.SIGQUIT, all_threads=True, chain=False)

        def reclaim() -> None:
            """Section 7.7: give memory back when the host asks (SIGUSR2)."""

            collected = gc.collect()
            trimmed = malloc_trim()
            log(
                f"worker {self.worker_name(index)} reclaimed memory: collected {collected} objects"
                + (", trimmed the heap" if trimmed else "")
            )

        # Issue 673: the worker's own signal handling, before anything of
        # the application runs here: a stop while it starts unwinds it,
        # the native server acts on what arrives before it serves, and the
        # application, its hooks and the instrumentation modules cannot
        # take these signals.

        _signals.start_worker()

        # Section 7.1: MURU_GROUP, MURU_WORKER_ID and the context identify
        # the group and the worker after the fork, and the group's sizes
        # are the worker's.

        group, within = self.placement[index]
        worker_environment(group.name, within)
        release = self.release
        context = replace(release.context, worker_id=within, group=group.name)
        set_context(context)
        self.apply_switch_interval(group)

        loop: _asgi.Loop | None = None
        lifespan: _asgi.Lifespan | None = None
        lifespans: list[_asgi.Lifespan] = []
        hooks = Hooks()

        # Section 6.8: an interface not settled in the host, because the
        # workers import the application or a factory makes it, is
        # settled here, and each worker says what it serves.

        known = release.resolved is not None
        known_mounts = {mount.name for mount in self.mounts if mount.release.resolved is not None}

        # ADR 0033: a group that lists mounts serves those and the default
        # mount; the host imported every mount, so the others cost this
        # worker nothing after the fork.

        mounts = [mount for mount in self.mounts if not group.mounts or mount.name in group.mounts]

        try:
            if release.preloaded:
                hooks = release.hooks or Hooks()
            else:
                # Per-worker imports: everything the host would have done,
                # the instrumentation modules first, their load_finished
                # last (section 6.15).

                started = time.monotonic()
                instruments = release.instruments

                try:
                    instruments.load(context)
                    hooks = release.load(instruments=instruments, context=context)

                    for mount in mounts:
                        mount.release.load(
                            instruments=instruments, context=context, mount=mount.name
                        )

                    release.load_modules(instruments=instruments, context=context)
                    note_worker_loaded((time.monotonic() - started) * 1000.0)
                    log(
                        f"worker {self.worker_name(index)} "
                        f"imported {release.spec} in {elapsed_ms(started)} ms"
                    )
                    hooks.call("on_load", context)
                    hooks.call("pre_fork", context)
                except _signals.Stopped:
                    instruments.finished(context, _instrumentation.STOPPED)
                    raise
                except BaseException:
                    instruments.finished(context, _instrumentation.FAILED)
                    raise

                instruments.finished(context, _instrumentation.SERVE)

            # Issue 738: from here on, a module loaded for the first time
            # is timed, for the record of the request it ran under and the
            # worker's count of them.

            _imports.install()

            # Section 6.15: the instrumentation modules start in the worker
            # just before post_fork, before the loop exists.

            release.instruments.start_worker(context)
            hooks.call("post_fork", context)

            # Section 6.8: a factory is called per worker, after post_fork,
            # and only then is the interface known for certain.

            app = release.realize()
            context = replace(release.context, worker_id=within, group=group.name)
            set_context(context)

            if not known and release.resolved is not None:
                log(
                    f"worker {self.worker_name(index)} "
                    f"serves {release.spec} as {interface_name(release.resolved)}"
                )

            # Section 6.7: each mount's application is realized like the
            # release's own; section 6.6: one event loop per worker when
            # any of them is ASGI, started after the fork, with lifespan
            # startup for each ASGI application before the worker is ready.

            # An ASGI mount's threads are those its handoffs to WSGI run on
            # (section 6.14), declared apart from its limits.

            realized = [
                (
                    mount.name,
                    mount.release.realize(),
                    mount.release,
                    mount.threads
                    or (
                        (mount.handoff_threads, mount.handoff_threads)
                        if mount.handoff_threads
                        else None
                    ),
                )
                for mount in mounts
            ]
            limits = {mount.name: mount.limits for mount in mounts}

            # Section 6.15: each entry point's application, created here or
            # in the host, goes to the instrumentation modules to wrap
            # before the loop and lifespan start, so lifespan goes through
            # the wrapper. The interface was settled before, and is not
            # detected again from what a wrapper returns.

            instruments = release.instruments
            app = instruments.wrap(
                context, Target("entrypoint", "", release.spec), app, release.resolved or "wsgi"
            )
            realized = [
                (
                    name,
                    instruments.wrap(
                        context,
                        Target("mount", name, mounted.spec),
                        mounted_app,
                        mounted.resolved or "wsgi",
                    ),
                    mounted,
                    own,
                )
                for name, mounted_app, mounted, own in realized
            ]

            for name, _, mounted, _ in realized:
                if name not in known_mounts and mounted.resolved is not None:
                    log(
                        f"worker {self.worker_name(index)} serves mount {name}: {mounted.spec} as "
                        f"{interface_name(mounted.resolved)}"
                    )

            # What this worker settled that the host could not, the
            # default mount's under the empty name, goes to the host,
            # which announces it with its own (section 6.7).

            settled = {
                name: mounted.resolved
                for name, _, mounted, _ in realized
                if name not in known_mounts and mounted.resolved is not None
            }

            if not known and release.resolved is not None:
                settled[""] = release.resolved

            if settled and report is not None:
                try:
                    os.write(report, (json.dumps({"interfaces": settled}) + "\n").encode())
                except OSError:
                    pass

            # Section 6.14: a handoff is checked against the interface it
            # hands from, and a WSGI application that hands to ASGI needs
            # the loop as much as an ASGI one.

            handoffs = {mount.name: mount.handoff for mount in mounts}
            check_handoff("the release", self.handoff, release.resolved)

            for name, _, mounted, _ in realized:
                check_handoff(f"mount {name}", handoffs[name], mounted.resolved)

            any_asgi = needs_event_loop(
                [
                    (release.resolved, self.handoff),
                    *((mounted.resolved, handoffs[name]) for name, _, mounted, _ in realized),
                ]
            )

            for name, _, mounted, own in realized:
                if own is not None and mounted.resolved == "asgi" and handoffs[name] != "wsgi":
                    raise ValueError(
                        f"mount {name}: an ASGI mount runs on the event loop and has threads "
                        "only for the requests it hands to WSGI, with handoff = 'wsgi'"
                    )

                if own is not None and mounted.resolved == "asgi" and own[0] != own[1]:
                    raise ValueError(
                        f"mount {name}: an ASGI mount's threads are a fixed pool, a number"
                    )

                # Section 6.7: limits size a mount's place on the event
                # loop, so a mount left to be detected that turns out to
                # run on threads is refused them here, as an ASGI one is
                # refused threads above.

                if limits[name] is not None and mounted.resolved != "asgi":
                    raise ValueError(
                        f"mount {name}: concurrency and max_connections are an ASGI mount's, "
                        f"which runs on the event loop, and {mounted.spec} is "
                        f"{interface_name(mounted.resolved or 'wsgi')}, which runs on threads"
                    )

            # Section 6.5: the shared pool serves a WSGI default mount and
            # every WSGI mount that has no threads of its own or borrows;
            # section 6.14: and the requests an ASGI application without
            # threads of its own hands to WSGI.

            shared_threads = (
                group.threads
                if release.resolved not in ("asgi", "grpc")
                or self.handoff == "wsgi"
                or any(
                    (mounted.resolved not in ("asgi", "grpc") and (own is None or own[0] < own[1]))
                    or (mounted.resolved == "asgi" and handoffs[name] == "wsgi" and own is None)
                    for name, _, mounted, own in realized
                )
                else 1
            )

            if any_asgi:
                loop = _asgi.Loop(group.sync_threads, group.loop or "asyncio")
                loop.start()

                # Section 6.6: anyio and asgiref run synchronous code on
                # threads of their own, which the worker bounds and
                # counts from here on.

                loop.adopt_sync_pools()

            if loop is not None and release.resolved == "asgi":
                lifespan = _asgi.Lifespan(app, loop, release.spec)
                lifespan.startup()

            served_mounts: list[
                tuple[str, Any, Any, tuple[int, int] | None, tuple[int, int] | None, bool]
            ] = []

            # Section 6.13: a gRPC application is served by a dispatcher on
            # the loop, which runs synchronous handlers on threads of the
            # mount's own, and its methods are declared to the edge.

            grpc_servers: list[tuple[str, Any]] = []
            grpc_runner: Any = None

            if loop is not None and release.resolved == "grpc":
                from muru import _grpc

                grpc_servers.append(("", app))
                app = _grpc.Dispatcher(app, group.threads)
                grpc_runner = _asgi.runner(app, loop, {})

            for name, mounted_app, mounted, own in realized:
                if loop is not None and mounted.resolved == "grpc":
                    from muru import _grpc

                    grpc_servers.append((name, mounted_app))
                    dispatcher = _grpc.Dispatcher(
                        mounted_app, group.threads if own is None else own[0]
                    )
                    runner = _asgi.runner(dispatcher, loop, {})
                    served_mounts.append((name, dispatcher, runner, own, None, False))
                elif loop is not None and mounted.resolved == "asgi":
                    mounted_lifespan = _asgi.Lifespan(mounted_app, loop, mounted.spec)
                    mounted_lifespan.startup()
                    lifespans.append(mounted_lifespan)
                    runner = _asgi.runner(mounted_app, loop, mounted_lifespan.state)
                    served_mounts.append(
                        (name, mounted_app, runner, own, limits[name], handoffs[name] is not None)
                    )
                else:
                    served_mounts.append(
                        (name, mounted_app, None, own, None, handoffs[name] is not None)
                    )

            if grpc_servers and self.reflection:
                from muru import _grpc

                _grpc.enable_reflection([server for _, server in grpc_servers])

            grpc_methods = [
                method for name, server in grpc_servers for method in server.listing(name)
            ]

            # Section 6.14: applications registered for their lifespan,
            # most likely from post_fork, start now the loop runs.

            _asgi.start_registered(loop)
            hooks.call("on_ready", context)
            self.note_switch_interval(index)
        except _signals.Stopped as stopped:
            # Issue 673: told to stop before it served. What started is
            # shut down as a stop would, within the exit grace, and
            # worker_stopped follows in worker().

            log(f"worker {self.worker_name(index)} received {stopped.name} while starting")
            deadline = time.monotonic() + self.exit_grace
            _asgi.stop_registered(deadline)

            for started_lifespan in [*lifespans, *([lifespan] if lifespan else [])]:
                started_lifespan.shutdown(deadline)

            hooks.call_logged("on_exit", context)
            run_exit_callbacks()
            if loop is not None:
                loop.stop()
            return 0
        except Exception as error:
            why, failure = start_failure(error)
            log(f"worker {self.worker_name(index)} failed to start: {why}")
            traceback.print_exception(failure)
            run_exit_callbacks()
            if loop is not None:
                loop.stop()
            return 1

        # Issue 673: started. A stop from here is the native server's,
        # which drains as any stop does, so it no longer raises.

        _signals.started()

        from muru import _native

        def on_exit(left: float) -> None:
            """Run the worker's shutdown work in order, then stop the loop.

            Lifespan shutdown of every ASGI application, the on_exit hook
            and the ``atexit`` callbacks (section 6.3). `left` is how long
            the worker has before the host kills it. Lifespan shutdown
            stops waiting with a little to spare, so a slow application is
            reported and the rest can still run.
            """

            deadline = time.monotonic() + left - EXIT_REPORT_SECONDS
            _asgi.stop_registered(deadline)

            for mounted_lifespan in lifespans:
                mounted_lifespan.shutdown(deadline)
            if lifespan is not None:
                lifespan.shutdown(deadline)
            hooks.call_logged("on_exit", context)
            run_exit_callbacks()
            if loop is not None:
                loop.stop()

        # A worker with any ASGI application hands the extension its loop,
        # and the request runner when the default mount is ASGI.

        asgi_arguments: dict[str, Any] = {}

        if loop is not None:
            asgi_arguments = {
                "event_loop": loop.loop,
                "concurrency": group.concurrency,
                "sync_threads": max(1, group.sync_threads),
            }

        if loop is not None and lifespan is not None:
            asgi_arguments["runner"] = _asgi.runner(app, loop, lifespan.state)

        if grpc_runner is not None:
            asgi_arguments["runner"] = grpc_runner

        # Section 7.6: the soft timeout interrupts a request by raising
        # muru.RequestTimeout in its thread, or cancelling its task.

        # Told to stop, a worker keeps its open WebSockets for their grace,
        # then closes them with 1001 and gives what is left the shutdown
        # timeout, before the host kills it.

        timeout_arguments: dict[str, Any] = {
            "websocket_drain_ms": int(self.websocket_drain_grace * 1000),
            "drain_ms": int(self.shutdown_timeout * 1000),
            "exit_grace_ms": int(self.exit_grace * 1000),
        }

        if group.soft_timeout is not None:
            timeout_arguments["soft_timeout_ms"] = int(group.soft_timeout * 1000)
            timeout_arguments["timeout_error"] = RequestTimeout

        # Section 7.6: the event loop beats twice a second, and a native
        # watchdog tells the host when it has stopped beating for longer
        # than the loop stall timeout.

        if loop is not None:
            timeout_arguments["loop_stall_timeout_ms"] = int(
                (group.loop_stall_timeout or self.loop_stall_timeout) * 1000
            )
            _asgi.heartbeat(loop.loop)

        # Section 7.6: a thread attaches to the interpreter every half
        # second, and a native watchdog tells the host when none has for
        # longer than the GIL stall timeout.

        timeout_arguments["gil_stall_timeout_ms"] = int(
            (group.gil_stall_timeout or self.gil_stall_timeout) * 1000
        )

        # Section 11.7: breakpoint() waits for muructl debug attach.

        from muru import _debug

        _debug.install(self.worker_name(index), report)

        try:
            _native.serve(
                path or self.socket_path(index),
                app,
                shared_threads,
                # Section 6.5: False only for a single-process development run.
                multiprocess=self.worker_count > 1,
                on_drain=lambda: hooks.call_logged("on_drain", context),
                on_exit=on_exit,
                on_reopen_logs=lambda: hooks.call_logged("on_reopen_logs", context),
                lifeline=lifeline,
                mounts=served_mounts,
                report=report,
                on_reclaim=reclaim,
                memory_interval_ms=int((group.memory or self.memory).check_interval * 1000),
                control=control,
                on_control=lambda line, active, names: _inspect.handle(
                    line,
                    active,
                    loop.loop if loop is not None else None,
                    names,
                    threads=shared_threads + sum(own[0] for _, _, _, own in realized if own),
                    concurrency=group.concurrency if loop is not None else 0,
                ),
                grpc_methods=grpc_methods,
                handoff=self.handoff is not None,
                worker=within,
                sendfile=self.sendfile,
                **asgi_arguments,
                **timeout_arguments,
            )
        except Exception as error:
            log(f"worker {self.worker_name(index)} failed: {error}")
            run_exit_callbacks()
            return 1

        return 0

    def run(self) -> int:
        """Supervise the workers until shutdown."""

        selector = self.selector
        wake_read, wake_write = os.pipe()
        os.set_blocking(wake_write, False)
        signal.set_wakeup_fd(wake_write, warn_on_full_buffer=False)
        selector.register(wake_read, selectors.EVENT_READ)
        self.wake_write = wake_write

        def request_stop(signum: int, _frame: Any) -> None:
            # Ctrl-C sends SIGINT and muructl SIGTERM close together, and
            # the second handler may run while the first is still logging,
            # so the flag is set before the line is written.

            first = not self.stopping
            self.stopping = True

            if first:
                log(f"received {signal.Signals(signum).name}, stopping")

        def ignore(_signum: int, _frame: Any) -> None:
            pass

        def request_workers_reopen(_signum: int, _frame: Any) -> None:
            self.workers_reopen_requested = True

        _signals.install(signal.SIGTERM, request_stop)
        _signals.install(signal.SIGINT, request_stop)
        _signals.install(signal.SIGCHLD, lambda _signum, _frame: None)

        # The relay owns the release log and reopens it. A handler rather
        # than SIG_IGN, so a worker's own handling starts from the default.

        _signals.install(signal.SIGUSR1, ignore)
        _signals.install(signal.SIGUSR2, request_workers_reopen)

        # Section 13.3: a host under the daemon outlives it, so the daemon
        # can be restarted or upgraded and re-adopt it; one under muructl
        # run stops when its parent's end of stdin closes.

        watch_stdin = False

        try:
            if not self.detach and not os.isatty(0):
                selector.register(0, selectors.EVENT_READ)
                watch_stdin = True
        except OSError:
            pass

        if self.control_listener is not None:
            selector.register(self.control_listener, selectors.EVENT_READ)

        # Section 11.3: nothing in this loop may wait on output, its own
        # lines included, so its standard streams stop blocking here. With
        # --single this loop does not run: the host is the worker, whose
        # writes block as any worker's do.

        if self.output_listener is not None:
            selector.register(self.output_listener, selectors.EVENT_READ)
            os.set_blocking(2, False)

        # Section 6.10: a subreaper, so what a worker leaves running comes
        # back to the host to be stopped and collected, rather than to init.

        self.subreaper = become_subreaper()

        if not self.subreaper and os.uname().sysname == "Linux":
            log("could not become a subreaper; processes the workers leave behind go to init")

        # An optional group's workers are routed to once they listen, as
        # a scale-out's are, so the edge holds the group's requests until
        # one does rather than sending them to a socket nobody serves.

        for index in range(self.worker_count):
            if self.group_of(index).optional:
                self.starting.add(index)
                self.spawn(index, replacing=True)
            else:
                self.spawn(index)

        self.announce()

        while True:
            if self.restart_after:
                timeout: float | None = 0.1
            elif self.policies or self.replacing or self.pending or self.states or self.orphans:
                timeout = TICK_SECONDS
            else:
                timeout = None

            for key, _events in selector.select(timeout):
                if key.fd == wake_read:
                    os.read(wake_read, 4096)
                elif watch_stdin and key.fd == 0:
                    if os.read(0, 4096) == b"":
                        if not self.stopping:
                            log("parent went away, stopping")
                        self.stopping = True
                        selector.unregister(0)
                        watch_stdin = False
                elif key.fd in self.reports:
                    self.read_report(key.fd)
                elif key.fd in self.controls:
                    self.read_worker_control(key.fd)
                elif self.control_listener is not None and key.fileobj is self.control_listener:
                    self.accept_supervisor()
                elif self.supervisor is not None and key.fileobj is self.supervisor:
                    self.read_supervisor()
                elif self.output_listener is not None and key.fileobj is self.output_listener:
                    self.accept_relay()
                elif self.relay is not None and key.fileobj is self.relay:
                    self.read_relay()

            self.flush_relay()
            self.reap()
            self.reopen_if_requested()
            if self.stopping:
                break
            self.restart_due()
            self.tick()

        self.terminate_all()
        signal.set_wakeup_fd(-1)
        return 1 if self.failed else 0

    # Section 5.9: the control connection to the supervisor.

    def accept_supervisor(self) -> None:
        """Take a new supervisor connection and tell it the worker sockets.

        A new connection replaces any earlier one.
        """

        assert self.control_listener is not None

        try:
            connection, _ = self.control_listener.accept()
        except OSError:
            return

        self.drop_supervisor()
        connection.setblocking(False)
        self.supervisor = connection
        self.supervisor_buffer = b""
        self.selector.register(connection, selectors.EVENT_READ)
        self.send_workers()
        self.send_imports()

        # Section 10.14: a supervisor that connects while every worker is
        # being restarted is told how far that has got, and one that
        # connects while none is under way is told that (issue 983): its
        # last word from this host may be of a restart that has since
        # finished, which the connection it had did not live to say.

        if self.restart is not None:
            self.restart.told = None
            self.tell_restart()
        else:
            self.send_to_supervisor(
                {"type": "restart", "total": 0, "left": 0, "started_unix_ms": 0, "group": ""}
            )

        if self.loaded is not None:
            self.send_to_supervisor(
                {"type": "loaded", **self.loaded, "first": not self.loaded_sent}
            )
            self.loaded_sent = True

        self.send_held_events()

    def hold_event(self, event: dict[str, Any]) -> None:
        """Keep an event until a supervisor says it is recorded, with the time it happened.

        Only events are held: the workers, the load, the import report and
        the progress of a restart are state, which a supervisor is sent
        whole when it connects. At most `HELD_EVENTS` are held, the oldest
        going first, each without its evidence, which belongs to request
        records only a supervisor that was connected keeps. A host with no
        control socket has no supervisor to come and holds nothing.
        """

        if self.control_listener is None:
            return

        held = {key: value for key, value in event.items() if key != "evidence"}
        held["time_unix_ms"] = int(time.time() * 1000)

        if len(self.held_events) >= HELD_EVENTS:
            oldest = self.held_events.popleft()

            if self.events_dropped == 0:
                log(
                    f"more than {HELD_EVENTS} events wait to be recorded, with nothing "
                    "connected that records them: the oldest are dropped from here on"
                )

            self.events_dropped += 1
            self.events_dropped_through = oldest["seq"]

        self.held_events.append(held)

    def send_held_events(self) -> None:
        """Send a supervisor that has connected the events held for it, oldest first.

        An event saying how many were dropped goes ahead of them, since
        the ones dropped were the oldest; it takes the number of the last
        one dropped. The events stay held until the supervisor says they
        are recorded, so what a failed send leaves is sent to the next.
        """

        dropped = self.events_dropped

        if dropped:
            sent = self.send_to_supervisor(
                {
                    "type": "event",
                    "kind": "host.events_dropped",
                    "level": "warning",
                    "message": (
                        f"{dropped} event{'' if dropped == 1 else 's'} that nothing had "
                        f"recorded {'was' if dropped == 1 else 'were'} dropped, the oldest: "
                        f"{HELD_EVENTS} are held at most, and the release's log has a line "
                        "for each"
                    ),
                    "dropped": dropped,
                    "stream": self.event_stream,
                    "seq": self.events_dropped_through,
                }
            )

            if not sent:
                return

        for held in list(self.held_events):
            if not self.send_to_supervisor(held):
                return

    def events_recorded(self, seq: int) -> None:
        """Take the supervisor's word that the events up to a number are recorded.

        Issue 982: they are held no longer. The count of events dropped
        goes once the event that says it is among them.
        """

        while self.held_events and self.held_events[0]["seq"] <= seq:
            self.held_events.popleft()

        if self.events_dropped and self.events_dropped_through <= seq:
            self.events_dropped = 0

    def send_imports(self) -> None:
        """Send the load's import report to the supervisor, in parts, if there is one."""

        if self.imports is None:
            return

        text = self.imports
        parts = max(1, -(-len(text) // IMPORTS_PART))

        for part in range(parts):
            self.send_to_supervisor(
                {
                    "type": "imports",
                    "part": part,
                    "parts": parts,
                    "data": text[part * IMPORTS_PART : (part + 1) * IMPORTS_PART],
                }
            )

    def drop_supervisor(self) -> None:
        """Close the supervisor connection, if there is one."""

        if self.supervisor is None:
            return

        try:
            self.selector.unregister(self.supervisor)
        except (KeyError, ValueError):
            pass

        self.supervisor.close()
        self.supervisor = None

        # Issue 981: what was announced and not acknowledged may never
        # have reached the edge, and nobody is left to tell it.

        self.announcements.clear()
        self.alias_routes()

    def close_control(self) -> None:
        """Close the control sockets, in a worker after fork."""

        if self.control_listener is not None:
            self.control_listener.close()

        if self.supervisor is not None:
            self.supervisor.close()

    # Section 11.3: the relay's connection and the pipes it is given.

    def hold(self, fd: int, worker: int, stream: str) -> int:
        """Keep a worker pipe's read end and offer it to the relay; return its number."""

        number = self.next_pipe
        self.next_pipe += 1
        pipe = HeldPipe(number, fd, worker, stream)
        self.held[number] = pipe
        self.offer(pipe)
        return number

    def offer(self, pipe: HeldPipe) -> None:
        """Queue a pipe for the connected relay, if there is one."""

        if self.relay is None:
            return

        message: dict[str, Any] = {"pipe": pipe.number, "stream": pipe.stream}

        if pipe.worker is not None:
            message["worker"] = self.worker_name(pipe.worker)

        line = json.dumps(message, separators=(",", ":")).encode() + b"\n"
        self.relay_outgoing.append((line, pipe.number))
        self.flush_relay()

    def flush_relay(self) -> None:
        """Send what is waiting for the relay, as far as the socket takes it.

        A send never blocks: what the socket cannot take now waits for
        the next turn of the loop.
        """

        while self.relay is not None and self.relay_outgoing:
            data, number = self.relay_outgoing[0]

            # A pipe given up on since it was queued has nothing to send.

            pipe = None if number is None else self.held.get(number)

            if number is not None and pipe is None:
                self.relay_outgoing.popleft()
                continue

            try:
                if pipe is None:
                    sent = self.relay.send(data)
                else:
                    sent = socket.send_fds(self.relay, [data], [pipe.fd])
            except BlockingIOError:
                return
            except OSError:
                self.drop_relay()
                return

            if sent < len(data):
                self.relay_outgoing[0] = (data[sent:], None)
                continue

            self.relay_outgoing.popleft()

    def accept_relay(self) -> None:
        """Take a relay's connection and give it every pipe held.

        A new connection replaces any earlier one.
        """

        assert self.output_listener is not None

        try:
            connection, _ = self.output_listener.accept()
        except OSError:
            return

        self.drop_relay()
        connection.setblocking(False)
        self.relay = connection
        self.relay_buffer = b""
        self.selector.register(connection, selectors.EVENT_READ)

        for pipe in list(self.held.values()):
            self.offer(pipe)

    def drop_relay(self) -> None:
        """Close the relay's connection, if there is one."""

        if self.relay is None:
            return

        try:
            self.selector.unregister(self.relay)
        except (KeyError, ValueError):
            pass

        self.relay.close()
        self.relay = None
        self.relay_outgoing.clear()

    def read_relay(self) -> None:
        """Read which pipes the relay has read to their end, and close them.

        A flush the relay asks for is answered behind every offer already
        queued for it, so the relay has every pipe held once it reads the
        answer (issue 838).
        """

        assert self.relay is not None

        try:
            data = self.relay.recv(READ_SIZE)
        except BlockingIOError:
            return
        except OSError:
            data = b""

        if not data:
            self.drop_relay()
            return

        self.relay_buffer += data

        while b"\n" in self.relay_buffer:
            line, _, self.relay_buffer = self.relay_buffer.partition(b"\n")

            try:
                message = json.loads(line)
                number = message.get("ended")
                flush = message.get("flush")
            except (ValueError, AttributeError):
                continue

            if isinstance(number, int):
                self.release_pipe(number)

            if isinstance(flush, int):
                answer = json.dumps({"flushed": flush}, separators=(",", ":")).encode() + b"\n"
                self.relay_outgoing.append((answer, None))
                self.flush_relay()

    def release_pipe(self, number: int) -> None:
        """Close a held pipe once a relay has read it to its end."""

        pipe = self.held.pop(number, None)

        if pipe is not None:
            os.close(pipe.fd)

    def worker_pipes_ended(self, pid: int) -> None:
        """Note that a worker has exited, so its pipes will end.

        They stay held until a relay has read them, so a crash's traceback
        survives a relay that is being replaced, but only so many: with no
        relay coming, a worker that keeps failing would otherwise hold
        descriptors without end.
        """

        for number in self.pipes_of.pop(pid, []):
            pipe = self.held.get(number)

            if pipe is not None:
                pipe.exited = True

        exited = [number for number, pipe in self.held.items() if pipe.exited]

        for number in exited[: max(0, len(exited) - MAX_EXITED_PIPES)]:
            self.release_pipe(number)

    def close_output(self) -> None:
        """Close the relay's connection and the pipes held, in a worker after fork."""

        if self.output_listener is not None:
            self.output_listener.close()

        if self.relay is not None:
            self.relay.close()

    def read_supervisor(self) -> None:
        """Read the supervisor's acknowledgments and requests."""

        assert self.supervisor is not None

        try:
            data = self.supervisor.recv(READ_SIZE)
        except BlockingIOError:
            return
        except OSError:
            data = b""

        if not data:
            self.drop_supervisor()
            return

        self.supervisor_buffer += data

        while b"\n" in self.supervisor_buffer:
            line, _, self.supervisor_buffer = self.supervisor_buffer.partition(b"\n")

            try:
                message = json.loads(line)
            except ValueError:
                continue

            if message.get("type") == "applied":
                self.acked = max(self.acked, int(message.get("version", 0)))
                self.edge_applied()
            elif message.get("type") == "recorded":
                self.events_recorded(int(message.get("seq", 0)))
            elif message.get("type") == "request":
                self.take_request(message)

    def send_to_supervisor(self, message: dict[str, Any]) -> bool:
        """Send one message as a JSON line, dropping the connection if that fails.

        Returns whether it was sent: not when no supervisor is connected,
        and not when the send failed.
        """

        if self.supervisor is None:
            return False

        # Blocking for the send, with a bound, so an answer larger than
        # the socket's buffer (an inspect of many modules) gets through.

        try:
            self.supervisor.settimeout(5.0)
            self.supervisor.sendall(json.dumps(message).encode() + b"\n")
        except OSError:
            self.drop_supervisor()
            return False

        self.supervisor.setblocking(False)
        return True

    def workers_message(self) -> dict[str, Any]:
        """Build the announcement of the sockets the edge should route to, by group."""

        by_group: dict[str, list[str]] = {}

        for index, (placed, _within) in enumerate(self.placement):
            path = self.routed.get(index)

            if path is not None:
                by_group.setdefault(placed.name, []).append(path)

        return {
            "type": "workers",
            "version": self.version,
            "sockets": by_group.get("default", []),
            "groups": [
                {"name": group.name, "sockets": by_group.get(group.name, [])}
                for group in self.groups
                if group.name != "default"
            ],
            "interfaces": self.interfaces(),
            "workers": [
                {
                    **self.worker_fields(state.index),
                    "pid": state.pid,
                    "socket": state.path,
                    "state": self.worker_state(state),
                }
                for state in sorted(self.states.values(), key=lambda state: state.index)
            ],
        }

    def worker_state(self, state: WorkerState) -> str:
        """Return one word for what a worker is doing.

        It is `starting`, `ready`, `debugging` (a debugger session is
        open), `replacing` (a fresh worker takes its place) or `retiring`
        (scaled in).
        """

        leaving = self.replacing.get(state.index)

        if state.replaced:
            return "retiring" if leaving is not None and leaving.retire else "replacing"

        if state.debug_sessions:
            return "debugging"

        return "ready" if state.ready else "starting"

    def interfaces(self) -> dict[str, str]:
        """Return the interfaces settled so far, by mount, the default as ``""``.

        Those the host settled when it loaded the applications, and those
        its workers settled and reported, importing the application
        themselves or calling a factory; one no worker has reported yet
        is left out.
        """

        settled = dict(self.settled_by_workers)

        if self.release.resolved:
            settled[""] = self.release.resolved

        for mount in self.mounts:
            if mount.release.resolved:
                settled[mount.name] = mount.release.resolved

        return settled

    def settle(self, interfaces: Any) -> bool:
        """Take the interfaces a worker settled itself; say whether any is new."""

        if not isinstance(interfaces, dict):
            return False

        found = {
            str(mount): interface
            for mount, interface in interfaces.items()
            if interface in ("wsgi", "asgi", "grpc")
        }
        changed = any(self.settled_by_workers.get(mount) != found[mount] for mount in found)
        self.settled_by_workers.update(found)
        return changed

    def announce(self) -> int:
        """Tell the supervisor the worker sockets changed; return the version."""

        self.version += 1
        self.send_workers()
        return self.version

    def send_workers(self) -> None:
        """Send the supervisor the worker sockets, and keep what it was told until it answers."""

        if self.send_to_supervisor(self.workers_message()):
            self.announcements[self.version] = {
                index: path for index, path in self.routed.items() if path is not None
            }

    def edge_applied(self) -> None:
        """Take the edge to route by the newest announcement acknowledged.

        Issue 981: a second name made for a worker's socket while no
        supervisor was connected goes once the edge has the socket's own.
        """

        known = [version for version in self.announcements if version <= self.acked]

        if not known:
            return

        self.edge_routes = self.announcements[max(known)]

        for version in known:
            del self.announcements[version]

        live = {state.path for state in self.states.values()}

        for index, (alias, _path) in list(self.aliases.items()):
            if self.edge_routes.get(index) == alias:
                continue

            del self.aliases[index]

            if alias not in live:
                with contextlib.suppress(OSError):
                    os.unlink(alias)

    def alias_routes(self, unanswered: bool = False) -> None:
        """Make each worker in routing reachable at the path the edge has for it.

        Issue 981: with no supervisor connected nobody tells the edge a
        new socket, and it goes on connecting to the paths of the last
        snapshot it was given. A worker that entered routing on another
        socket has that socket given the edge's path as a second name (a
        hard link, moved into place in one step), so the edge reaches it
        and the worker before it, which still holds its own socket open,
        finishes what it has. The supervisor that connects next is told
        the sockets' own paths, and the second names go once it has
        acknowledged them.

        `unanswered` says a supervisor is connected and has not
        acknowledged an announcement in the time it is given (issue 983),
        which is treated the same: the second name does no harm if the
        edge was told after all, since the socket keeps its own.
        """

        if self.tcp_base_port is not None or self.stopping:
            return

        if self.supervisor is not None and not unanswered:
            return

        for index, path in self.routed.items():
            alias = self.edge_routes.get(index)

            if path is None or alias is None or alias == path:
                continue

            # A rename onto another name of the same file does nothing
            # and leaves both, so a path that names the socket already is
            # left alone.

            with contextlib.suppress(OSError):
                if os.path.samefile(path, alias):
                    self.aliases[index] = (alias, path)
                    continue

            partial = f"{alias}.alias"

            try:
                with contextlib.suppress(FileNotFoundError):
                    os.unlink(partial)

                os.link(path, partial)
                os.rename(partial, alias)
            except OSError as error:
                log(
                    f"worker {self.worker_name(index)}: its socket could not be given "
                    f"the path the edge routes by: {error}"
                )
                continue

            if self.aliases.get(index) != (alias, path):
                why = (
                    "no supervisor is connected to give it"
                    if self.supervisor is None
                    else "the supervisor has not said the edge has"
                )
                log(
                    f"worker {self.worker_name(index)} is reached by the edge at "
                    f"{os.path.basename(alias)}: {why} {os.path.basename(path)}"
                )

            self.aliases[index] = (alias, path)

    def edge_reaches(self, index: int) -> bool:
        """Say whether the edge reaches the worker in routing at an index with no supervisor.

        True when no supervisor is connected and the path the edge has
        names the worker's socket, its own or a second name for it.
        """

        if self.supervisor is not None:
            return False

        path = self.routed.get(index)
        route = self.edge_routes.get(index)

        if path is None or route is None:
            return False

        return route == path or self.aliases.get(index) == (route, path)

    def emit(
        self,
        kind: str,
        level: str,
        message: str,
        group: str | None = None,
        reason: str | None = None,
        evidence: dict[str, Any] | None = None,
        data: dict[str, Any] | None = None,
    ) -> None:
        """Log a worker event and pass it to the supervisor.

        `group` and `reason` are the worker's group and the event's reason
        as one word, which the supervisor counts (section 11.1); the
        message says the same in words. The line logged is the one line the
        event has in a run's terminal and a release's log, so it names the
        kind, except for the start-up lines every worker has. `evidence`
        names the requests the event is about, with the stacks of the
        threads serving them, for a development run's records (issue 706).
        `data` is what the message says as fields (issue 511), the group
        and the reason among them.
        The event is numbered and held until a supervisor says it is
        recorded, and sent again to the one that connects next if none
        does (section 11.5, issue 982): a send that succeeds says only
        that the event is in a socket's buffer, which a supervisor that
        is stopping never reads.
        """

        log(message if kind in UNNAMED_EVENTS else f"{kind}: {message}")
        self.event_seq += 1
        event: dict[str, Any] = {
            "type": "event",
            "kind": kind,
            "level": level,
            "message": message,
            "stream": self.event_stream,
            "seq": self.event_seq,
        }

        if group is not None:
            event["group"] = group

        if reason is not None:
            event["reason"] = reason

        if evidence is not None:
            event["evidence"] = evidence

        fields = {"group": group, "reason": reason, **(data or {})}
        fields = {name: value for name, value in fields.items() if value not in (None, "")}

        if fields:
            event["data"] = fields

        self.hold_event(event)
        self.send_to_supervisor(event)

    def worker_data(
        self, index: int, pid: int | None, state: WorkerState | None = None, **more: Any
    ) -> dict[str, Any]:
        """Return the fields of an event about a worker (issue 511).

        With its state, they include how long it has run, and what it
        last reported of its requests and its memory, when it has. A
        field that is None is left out of the event.
        """

        group, within = self.placement[index]
        data: dict[str, Any] = {"group": group.name, "worker": within, "pid": pid, **more}

        if state is not None:
            data["uptime_ms"] = int((time.monotonic() - state.started_at) * 1000)
            data["requests"] = state.requests if state.ready else None
            data["rss_bytes"] = state.memory.get("rss")

        return data

    # Section 11.7: the supervisor's questions, answered by the host or
    # passed to the workers.

    def take_request(self, message: dict[str, Any]) -> None:
        """Answer a request from the host's own state or ask the workers."""

        request_id = int(message.get("id", 0))
        op = str(message.get("op", ""))
        wanted, asked = self.wanted_worker(message)
        args = message.get("args") or {}
        targets = {
            state.pid: state.index
            for state in self.states.values()
            if state.ready and not state.replaced and (wanted is None or state.index == wanted)
        }

        if op == "scale":
            self.scale_group(request_id, args)
            return

        if op == "restart":
            self.restart_worker(request_id, wanted, asked, args)
            return

        if op == "recycle":
            self.recycle_worker(request_id, wanted, asked, args)
            return

        if op == "surge":
            self.take_surge(request_id, args)
            return

        if op == "restart_all":
            self.restart_all(request_id, args)
            return

        if op == "restart_cancel":
            self.cancel_restart(request_id)
            return

        if op == "status":
            self.answer_status(request_id, wanted)
            return

        if not targets:
            self.send_to_supervisor(
                {
                    "type": "response",
                    "id": request_id,
                    "workers": [],
                    "error": f"no worker {asked}" if asked else "no such worker",
                }
            )
            return

        # Section 11.7: stacks, and a profile of everything a worker runs,
        # are read from outside where the interpreter allows it and the
        # reading gives every frame, so they work on a worker whose
        # threads hold the interpreter; elsewhere the worker is asked.

        if op == "stacks" and _outside.WHOLE and self.stacks_from_outside(request_id, targets):
            return

        chosen = args.get("requests") or args.get("path")

        if (
            op == "profile"
            and not chosen
            and _outside.WHOLE
            and self.profile_from_outside(request_id, targets, args, whole=wanted is None)
        ):
            return

        pending = Pending(request_id, op, targets)
        pending.deadline = time.monotonic() + float(args.get("timeout_s", CONTROL_TIMEOUT_SECONDS))
        self.pending[request_id] = pending
        line = json.dumps({"id": request_id, "op": op, "args": args}).encode() + b"\n"

        for pid, index in list(targets.items()):
            control = self.control_sockets.get(pid)

            try:
                if control is None:
                    raise OSError("no control connection")

                control.sendall(line)
            except OSError as error:
                pending.answers[pid] = {
                    "index": index,
                    "pid": pid,
                    "ok": False,
                    "error": f"could not be asked: {error}",
                }

        self.finish_if_answered(pending)

    # Section 7.4: the supervisor's scaling of one group, carried out by
    # forking workers at new indices or draining the group's youngest; a
    # group scaled to zero keeps the host, which forks again when asked.

    def scale_group(self, request_id: int, args: dict[str, Any]) -> None:
        """Bring a group to the worker count the supervisor asks for."""

        name = str(args.get("group", "default"))
        wanted = int(args.get("processes", 0))
        group = next((candidate for candidate in self.groups if candidate.name == name), None)
        error = ""

        if group is None:
            error = f"no worker group {name}"
        elif wanted < 0:
            error = "processes must be at least 0"

        if error:
            self.send_to_supervisor(
                {"type": "response", "id": request_id, "workers": [], "error": error}
            )
            return

        assert group is not None
        current = len(self.active_indices(group))

        for _ in range(current, wanted):
            self.add_worker(group)

        for _ in range(wanted, current):
            self.retire_worker(group)

        self.send_to_supervisor({"type": "response", "id": request_id, "workers": []})

    # Section 7.6: a worker replaced because the operator asked, through
    # the path the policies use; with force, killed at once.

    def restart_worker(
        self, request_id: int, wanted: int | None, asked: str, args: dict[str, Any]
    ) -> None:
        """Replace one worker on request, gracefully or at once with force.

        `wanted` is the worker by its index here, `asked` its name.
        """

        force = bool(args.get("force"))
        state = next(
            (
                candidate
                for candidate in self.states.values()
                if candidate.index == wanted and not candidate.replaced
            ),
            None,
        )
        error = ""

        if wanted is None:
            error = "a worker index is needed"
        elif state is None:
            error = f"no worker {asked}"
        elif not state.ready:
            error = f"worker {asked} is still starting"
        elif wanted in self.replacing:
            error = f"worker {asked} is already being replaced"
        elif state.debug_sessions and not force:
            error = f"worker {asked} is being debugged; --force ends the session"
        elif self.start_failures.get(wanted, 0) >= MAX_START_FAILURES:
            error = (
                f"a replacement for worker {asked} failed to start {MAX_START_FAILURES} "
                "times and is not tried again"
            )
        elif self.control_listener is None:
            error = "workers cannot be replaced without a control socket"

        if error or state is None:
            self.send_to_supervisor(
                {"type": "response", "id": request_id, "workers": [], "error": error}
            )
            return

        if force:
            state.debug_sessions = 0
            self.replace(
                state,
                "restarted on request, killed at once",
                "worker.restarted",
                RESTART_CAUSE,
                hard=True,
            )
        else:
            self.replace(state, "restarted on request", "worker.restarted", RESTART_CAUSE)

        replacement = self.replacing[state.index]

        # A forced restart takes the stacks the way a hard timeout does,
        # then kills the worker without asking it to stop.

        if force:
            self.capture_stacks(state, replacement)
            replacement.terminated = True
            replacement.kill_at = time.monotonic() + FORCE_KILL_SECONDS

        self.send_to_supervisor(
            {
                "type": "response",
                "id": request_id,
                "workers": [
                    {
                        **self.worker_fields(state.index),
                        "pid": state.pid,
                        "ok": True,
                        "result": {
                            "old_pid": state.pid,
                            "new_pid": replacement.new_pid,
                            "forced": force,
                        },
                    }
                ],
            }
        )

    # Sections 7.7 and 13.9: the memory guard, which watches the whole
    # cgroup from the supervisor, has a worker replaced as the host's own
    # memory limits replace one.

    def recycle_worker(
        self, request_id: int, wanted: int | None, asked: str, args: dict[str, Any]
    ) -> None:
        """Replace one worker for the supervisor, with its reason and cause.

        With `retire`, the worker drains with no successor, as a scale-in
        drains one. A worker that has been replaced since it was chosen,
        so that its pid is no longer `pid`, is left alone.
        """

        pid = int(args.get("pid", 0))
        state = next(
            (
                candidate
                for candidate in self.states.values()
                if candidate.index == wanted and not candidate.replaced
            ),
            None,
        )
        error = ""

        if state is None or (pid and state.pid != pid):
            error = f"no worker {asked} with pid {pid}"
        elif not state.ready:
            error = f"worker {asked} is still starting"
        elif state.index in self.replacing:
            error = f"worker {asked} is already being replaced"
        elif (busy := self.replacing_for_memory()) is not None:
            error = (
                f"worker {self.worker_name(busy.index)} is being replaced for memory, "
                "and workers are replaced for memory one at a time"
            )
        elif state.debug_sessions:
            error = f"worker {asked} is being debugged"
        elif self.control_listener is None:
            error = "workers cannot be replaced without a control socket"

        if error or state is None:
            self.send_to_supervisor(
                {"type": "response", "id": request_id, "workers": [], "error": error}
            )
            return

        # Section 13.9: a group with a scaling policy is scaled in by the
        # worker instead, which drains with no successor.

        if args.get("retire"):
            self.retire(state, f"scaled in for memory: {args.get('reason', '')}")
        elif not self.replace(
            state,
            str(args.get("reason", "replaced on the supervisor's request")),
            "worker.recycled",
            str(args.get("cause", "")),
        ):
            self.send_to_supervisor(
                {
                    "type": "response",
                    "id": request_id,
                    "workers": [],
                    "error": f"worker {asked} would stop first and leave its group "
                    "with no worker in routing",
                }
            )
            return

        self.send_to_supervisor(
            {
                "type": "response",
                "id": request_id,
                "workers": [{**self.worker_fields(state.index), "pid": state.pid, "ok": True}],
            }
        )

    # Section 10.14: every worker of the release, or of one group, is
    # replaced on request, each in its turn in its group's queue of swaps.

    def restart_all(self, request_id: int, args: dict[str, Any]) -> None:
        """Mark every worker started before now, of every group or of one, to be replaced.

        The answer names the workers marked. A restart already under way
        takes the workers started since it began as well.
        """

        name = str(args.get("group") or "")
        error = ""

        if name and all(group.name != name for group in self.groups):
            error = f"no worker group {name}"
        elif self.control_listener is None:
            error = "workers cannot be replaced without a control socket"

        if error:
            self.send_to_supervisor(
                {"type": "response", "id": request_id, "workers": [], "error": error}
            )
            return

        known = set() if self.restart is None else self.restart.pending | self.restart.under_way
        marked = [
            state
            for state in sorted(self.states.values(), key=lambda state: state.index)
            if not state.replaced
            and state.pid not in known
            and (not name or self.group_of(state.index).name == name)
        ]

        if marked:
            if self.restart is None:
                self.restart = RestartAll(set(), started_at=time.time(), group=name)

            restart = self.restart
            restart.pending.update(state.pid for state in marked)
            restart.total += len(marked)
            restart.cancelled = None
            workers = len(marked)
            self.emit(
                "restart.started",
                "notice",
                f"{workers} worker{'' if workers == 1 else 's'} "
                + (f"of the group {name} " if name else "")
                + "started before now "
                + ("is" if workers == 1 else "are")
                + " to be replaced, each in its turn",
                group=name or None,
                data={"workers": workers},
            )
            self.advance_restart()

        self.send_to_supervisor(
            {
                "type": "response",
                "id": request_id,
                "workers": [
                    {**self.worker_fields(state.index), "pid": state.pid, "ok": True}
                    for state in marked
                ],
            }
        )

    def cancel_restart(self, request_id: int) -> None:
        """Clear the marks of a restart of every worker: those not yet replaced stay.

        A replacement that has started is finished. The answer names the
        workers left as they were.
        """

        restart = self.restart
        left: list[WorkerState] = []

        if restart is not None:
            left = [self.states[pid] for pid in sorted(restart.pending) if pid in self.states]

            # Their swaps leave the queues too.

            for queue in self.swaps.values():
                for swap in [swap for swap in queue if swap.cause == RESTART_CAUSE]:
                    queue.remove(swap)

            for state in left:
                state.queued = False

            restart.cancelled = len(left)
            restart.pending.clear()
            self.advance_restart()

        self.send_to_supervisor(
            {
                "type": "response",
                "id": request_id,
                "workers": [
                    {**self.worker_fields(state.index), "pid": state.pid, "ok": True}
                    for state in left
                ],
                **({} if restart is not None else {"error": "no restart is under way"}),
            }
        )

    def advance_restart(self) -> None:
        """Move a restart of every worker along, and say when it has finished.

        Each marked worker joins its group's queue of swaps once it is
        ready. One that goes another way (a crash, a recycle, a scale-in)
        is no longer marked, and one being debugged waits for its last
        session to end.
        """

        restart = self.restart

        if restart is None:
            return

        # The marked workers take their turns in the order of their
        # indices, whatever order their pids come in.

        def place(pid: int) -> int:
            state = self.states.get(pid)
            return -1 if state is None else state.index

        for pid in sorted(restart.pending, key=place):
            state = self.states.get(pid)

            if state is None:
                restart.pending.discard(pid)
                continue

            # A worker whose replacement keeps failing to start is left.

            if self.start_failures.get(state.index, 0) >= MAX_START_FAILURES:
                restart.pending.discard(pid)
                continue

            if state.ready and not state.replaced:
                self.swap(state, "restarted on request", "worker.restarted", RESTART_CAUSE)

            # Its swap may have started at once, and it may have been
            # replaced for another reason or scaled in.

            if state.replaced:
                restart.pending.discard(pid)
                leaving = self.replacing.get(state.index)

                if leaving is not None and leaving.old_pid == pid and not leaving.retire:
                    restart.under_way.add(pid)

        restart.under_way = {pid for pid in restart.under_way if pid in self.workers}
        self.tell_restart()

        if restart.pending or restart.under_way:
            return

        self.restart = None
        replaced = restart.total - (restart.cancelled or 0)
        scope = f" of the group {restart.group}" if restart.group else ""

        if restart.cancelled is None:
            message = (
                f"the {restart.total} worker{'' if restart.total == 1 else 's'}{scope} marked "
                "have each been replaced or have gone"
            )
        else:
            message = (
                f"cancelled: {replaced} of the {restart.total} marked workers{scope} were "
                f"replaced or have gone, and {restart.cancelled} stay as they were"
            )

        self.emit(
            "restart.finished",
            "notice",
            message,
            group=restart.group or None,
            reason="cancelled" if restart.cancelled is not None else None,
            data={"workers": restart.total},
        )

    def tell_restart(self) -> None:
        """Tell the supervisor how far a restart of every worker has got, when that is news."""

        restart = self.restart

        if restart is None:
            return

        left = len(restart.pending) + len(restart.under_way)

        if restart.told == (restart.total, left):
            return

        restart.told = (restart.total, left)
        self.send_to_supervisor(
            {
                "type": "restart",
                "total": restart.total,
                "left": left,
                "started_unix_ms": int(restart.started_at * 1000),
                "group": restart.group,
            }
        )

    # Section 7.9: the daemon grants each group a surge allowance that
    # fits the node's budget, and says again when it changes.

    def take_surge(self, request_id: int, args: dict[str, Any]) -> None:
        """Take the surge allowances the supervisor grants, by group.

        A swap that waited for an allowance starts at once when one is
        granted. A surge under way is left alone when its allowance is
        withdrawn.
        """

        granted = args.get("groups")

        if isinstance(granted, dict):
            for group in self.groups:
                given = granted.get(group.name)

                if isinstance(given, dict):
                    self.allowances[group.name] = (
                        max(0, int(given.get("allowance", 0))),
                        str(given.get("short", "")),
                    )

        self.send_to_supervisor({"type": "response", "id": request_id, "workers": []})
        self.run_swaps()

    def active_indices(self, group: Group) -> list[int]:
        """Return the group's indices with a worker that serves or is starting, in order."""

        return [
            index
            for index, (placed, _within) in enumerate(self.placement)
            if placed is group
            and index not in self.retired
            and not (index in self.replacing and self.replacing[index].retire)
        ]

    def add_worker(self, group: Group) -> int:
        """Fork one more worker for the group; it enters routing once ready.

        A retired index of the group is used again, on a socket of the
        next generation so it never collides with the old worker's.
        """

        retired = sorted(index for index in self.retired if self.placement[index][0] is group)

        if retired:
            index = retired[0]
            self.retired.discard(index)
            self.generation[index] = self.generation.get(index, 0) + 1
        else:
            index = len(self.placement)
            within = sum(1 for placed, _within in self.placement if placed is group)
            self.placement.append((group, within))
            self.worker_count = len(self.placement)

        self.starting.add(index)
        self.spawn(index, replacing=True)
        return index

    def retire_worker(self, group: Group) -> None:
        """Take the group's youngest worker out of routing and then stop it."""

        candidates = [
            state
            for state in self.states.values()
            if state.ready
            and not state.replaced
            and not state.debug_sessions
            and state.index not in self.replacing
            and self.placement[state.index][0] is group
        ]

        if not candidates:
            return

        self.retire(max(candidates, key=lambda candidate: candidate.started_at), "scaled in")

    def retire(self, state: WorkerState, why: str) -> None:
        """Take one worker out of routing and then stop it, with no successor."""

        state.replaced = True
        retirement = Replacement(
            state.index, state.pid, "scaled in", "worker.exited", "scaled_in", retire=True
        )
        self.replacing[state.index] = retirement
        self.routed[state.index] = None
        retirement.announced = self.announce()
        retirement.announced_at = time.monotonic()
        log(f"worker {self.worker_name(state.index)} (pid {state.pid}) leaves routing: {why}")

    def answer_status(self, request_id: int, wanted: int | None) -> None:
        """Answer `debug status` with each worker's state and what it holds.

        Section 11.7: a worker's report is up to a second old, so each
        worker is asked what its threads and its loop hold as of now, as
        the stacks ask for its bookkeeping; one that does not answer
        within a second, which is a hung one, is shown from its last
        report, marked stale.
        """

        chosen = [
            state
            for state in sorted(self.states.values(), key=lambda s: s.index)
            if wanted is None or state.index == wanted
        ]
        targets = {state.pid: state.index for state in chosen if state.pid in self.control_sockets}

        def answered(pending: Pending) -> None:
            workers = []

            for state in chosen:
                answer = pending.answers.get(state.pid)
                live = answer.get("result") if answer is not None and answer.get("ok") else None
                workers.append(self.status_of(state, live))

            self.send_to_supervisor({"type": "response", "id": request_id, "workers": workers})

        if not targets:
            answered(Pending(request_id, "slots", {}))
            return

        self.ask_workers(targets, "slots", {}, 1.0, answered)

    def status_of(self, state: WorkerState, live: dict[str, Any] | None) -> dict[str, Any]:
        """One worker's state as the host knows it, with what it holds.

        `live` is what the worker answered its threads and loop hold now;
        without one, its last report's figures stand, marked stale. A
        worker is routed once the host's latest announcement names it and
        the supervisor has acknowledged that announcement, so the edge
        routes to it; a replacement still warming, or a worker out of
        routing while it is debugged, is not.
        """

        sides = state.sides if live is None else live

        return {
            **self.worker_fields(state.index),
            "pid": state.pid,
            "ok": True,
            "result": {
                "group": self.placement[state.index][0].name,
                "generation": state.generation,
                "socket": state.path,
                "state": self.worker_state(state),
                "ready": state.ready,
                "routed": self.routed.get(state.index) == state.path and self.acked >= self.version,
                "debugging": state.debug_sessions > 0,
                "uptime_s": round(time.monotonic() - state.started_at, 1),
                "requests": state.requests,
                "modules": state.modules,
                **{key: sides[key] for key in SIDES if key in sides},
                "stale": live is None and bool(state.sides),
                **state.memory,
            },
        }

    def read_worker_control(self, fd: int) -> None:
        """Take a worker's answers; drop the connection at end of file."""

        pid = self.controls[fd]
        control = self.control_sockets.get(pid)

        if control is None:
            return

        try:
            data = control.recv(READ_SIZE)
        except BlockingIOError:
            return
        except OSError:
            data = b""

        if not data:
            self.selector.unregister(control)
            control.close()
            del self.controls[fd]
            del self.control_sockets[pid]
            self.control_buffers.pop(pid, None)
            return

        self.control_buffers[pid] = self.control_buffers.get(pid, b"") + data

        while b"\n" in self.control_buffers[pid]:
            line, _, self.control_buffers[pid] = self.control_buffers[pid].partition(b"\n")

            try:
                answer = json.loads(line)
            except ValueError:
                continue

            # An answer without an id (the runtime could not run the
            # handler) is for the oldest request this worker still owes.

            if answer.get("id") is None:
                pending = next(
                    (
                        candidate
                        for candidate in sorted(self.pending.values(), key=lambda p: p.id)
                        if pid in candidate.expected and pid not in candidate.answers
                    ),
                    None,
                )
            else:
                pending = self.pending.get(int(answer["id"]))

            if pending is None or pid not in pending.expected:
                continue

            pending.answers[pid] = {
                "index": pending.expected[pid],
                "pid": pid,
                "ok": bool(answer.get("ok")),
                **({"result": answer["result"]} if "result" in answer else {}),
                **({"error": answer["error"]} if "error" in answer else {}),
            }
            self.finish_if_answered(pending)

    def finish_if_answered(self, pending: Pending, expired: bool = False) -> None:
        """Send the answers on once every worker has one, or the time is up."""

        if not expired and len(pending.answers) < len(pending.expected):
            return

        for pid, index in pending.expected.items():
            if pid in pending.answers:
                continue

            # A worker that cannot be read is at least made to write its
            # stacks to the log, which needs no interpreter.

            note = ""

            if pending.op == "stacks":
                self.signal(pid, signal.SIGQUIT)
                note = "; its stacks were written to the log by faulthandler"

                # Where reading from outside stops at the first C call, the
                # worker was asked first; one that does not answer is read
                # from outside after all, since a short stack is better
                # than none.

                threads = None if _outside.WHOLE else self.read_outside(pid)

                if threads is not None:
                    pending.answers[pid] = {
                        "index": index,
                        "pid": pid,
                        "ok": True,
                        "result": _outside.stacks_result(threads, {}),
                    }
                    continue

            pending.answers[pid] = {
                "index": index,
                "pid": pid,
                "ok": False,
                "error": f"did not answer in {CONTROL_TIMEOUT_SECONDS:g} s{note}",
            }

        self.pending.pop(pending.id, None)

        if pending.op == "attach":
            for pid, answer in pending.answers.items():
                state = self.states.get(pid)

                if state is not None and answer.get("ok"):
                    self.debugging(state, 1)

        if pending.then is not None:
            pending.then(pending)
            return

        self.send_to_supervisor(
            {
                "type": "response",
                "id": pending.id,
                "workers": self.public_answers(pending.answers.values()),
            }
        )

    def debugging(self, state: WorkerState, change: int) -> None:
        """Count a debugger session opening or ending in a worker.

        Section 11.7: while any is open the worker is out of routing and
        pinned, so no policy replaces it; it serves again after the last.
        """

        before = state.debug_sessions
        state.debug_sessions = max(0, before + change)

        if state.replaced or (before > 0) == (state.debug_sessions > 0):
            return

        if state.debug_sessions:
            self.routed[state.index] = None
            log(
                f"worker {self.worker_name(state.index)} (pid {state.pid}) "
                "leaves routing while it is debugged"
            )
        else:
            self.routed[state.index] = state.path
            log(
                f"worker {self.worker_name(state.index)} (pid {state.pid}) "
                "serves again: no debugger is attached"
            )

        self.announce()

    # Sections 7.6 and 7.7: reports, policies and replacements.

    def read_report(self, fd: int) -> None:
        """Take a worker's status lines; close the pipe at end of file."""

        pid = self.reports[fd]
        state = self.states.get(pid)

        try:
            data = os.read(fd, READ_SIZE)
        except BlockingIOError:
            return
        except OSError:
            data = b""

        if not data:
            self.selector.unregister(fd)
            os.close(fd)
            del self.reports[fd]
            return

        if state is None:
            return

        measured = False
        status = False

        for line in data.splitlines():
            try:
                report = json.loads(line)
            except ValueError:
                continue

            # Section 11.7: an event the worker raises, such as a request
            # past the soft timeout with where it was.

            if "event" in report:
                kind = str(report["event"])
                self.emit(
                    kind,
                    str(report.get("level", "warning")),
                    f"worker {self.worker_name(state.index)} "
                    f"(pid {state.pid}): {report.get('message', '')}",
                    data=self.worker_data(
                        state.index,
                        state.pid,
                        state if kind in STALL_EVENTS else None,
                        reason=REPORTED_REASONS.get(kind),
                        request_id=report.get("request_id"),
                    ),
                )

                if report["event"] == "debug.detached":
                    self.debugging(state, -1)
                elif report["event"] == "worker.loop_stalled":
                    loop_stall = self.group_of(state.index).loop_stall_timeout
                    self.replace(
                        state,
                        f"its event loop stalled past the loop stall timeout of {loop_stall:g} s",
                        "worker.timeout_killed",
                        "loop_stalled",
                        abandon={
                            "which": "all",
                            "reason": "worker_stalled",
                            "error": f"the worker's event loop stalled past the loop stall "
                            f"timeout of {loop_stall:g} s",
                        },
                    )
                elif report["event"] == "worker.gil_stalled":
                    gil_stall = self.group_of(state.index).gil_stall_timeout
                    self.replace(
                        state,
                        f"no thread of it ran Python for the GIL stall timeout of {gil_stall:g} s",
                        "worker.timeout_killed",
                        "gil_stalled",
                        abandon={
                            "which": "all",
                            "reason": "worker_stalled",
                            "error": f"no thread of the worker ran Python for the GIL stall "
                            f"timeout of {gil_stall:g} s",
                        },
                    )

                continue

            # Section 7.6: a request past its deadline, a line of its own
            # with every report while it lasts; tick() raises the event.

            if "past_deadline" in report:
                self.saw_past_deadline(state, report["past_deadline"])
                continue

            # Section 6.7: what the worker settled its entrypoints as,
            # sent once before it serves; the supervisor is told when it
            # is news.

            if "interfaces" in report:
                if self.settle(report["interfaces"]):
                    self.announce()

                continue

            status = True
            state.last_report_at = time.monotonic()
            state.requests = int(report.get("requests", state.requests))
            state.modules = int(report.get("modules", state.modules))
            state.modules_us = int(report.get("modules_us", state.modules_us))
            state.load_us = int(report.get("load_us", state.load_us))
            state.in_flight = int(report.get("in_flight", state.in_flight))
            state.oldest_ms = int(report.get("oldest_ms", state.oldest_ms))
            state.sides = {key: report[key] for key in SIDES if key in report}

            if "rss" in report:
                measured = True
                self.memory_measured = True
                state.memory = {
                    key: int(report[key]) for key in ("rss", "pss", "uss") if key in report
                }

            if "cpu_ms" in report:
                state.signals = {
                    key: report[key]
                    for key in (
                        "cpu_ms",
                        "gil_enabled",
                        "switch_interval_us",
                        "gil_wait",
                        "gil_wait_us",
                        "loop_lag",
                        "loop_lag_us",
                        "handoff_wait",
                        "handoff_wait_us",
                        "threads_held_us",
                        "request_cpu_us",
                        "loop_waiting",
                        "loop_waiting_max",
                        "gc",
                    )
                    if key in report
                }

        # Issue 1128: a worker is ready at its first status line, which its
        # native report thread writes once it serves; an event or the
        # interfaces it settled come before that and say nothing of it.

        if status and not state.ready:
            state.ready = True
            self.worker_ready(state)

        self.check_requests(state)

        # Section 7.7: the limits are held to a measurement, not to the
        # last one told again.

        if measured:
            self.check_memory(state)

        # Issue 1303: the supervisor is told what the workers report at
        # the workers' own pace, a line a second each, and not at the
        # memory interval: once a second for all of them together, when
        # something of it changed, and every few seconds regardless.

        if status:
            self.status_due()

    def check_memory(self, state: WorkerState) -> None:
        """Section 7.7: hold a worker to the memory limits."""

        policy = self.group_of(state.index).memory or self.memory

        if state.replaced or state.index in self.replacing or not policy.active:
            return

        value = state.memory.get(policy.measure)
        if value is None:
            return

        now = time.monotonic()
        hard = policy.hard_limit
        soft = policy.soft_limit

        if hard is not None and value > hard:
            self.replace(
                state,
                f"{policy.measure} {format_size(value)} is over the hard limit of "
                f"{format_size(hard)}",
                "worker.recycled",
                "memory",
                hard=True,
            )
            return

        if soft is None or value <= soft:
            state.over_soft_since = None
            state.reclaimed_at = None
            return

        if state.over_soft_since is None:
            state.over_soft_since = now
            return

        if now - state.over_soft_since < policy.soft_for:
            return

        # Over the soft limit for long enough: reclaim first, then recycle
        # when the next measurement is still over.

        if policy.reclaim_first and state.reclaimed_at is None:
            state.reclaimed_at = now
            self.signal(state.pid, signal.SIGUSR2)
            return

        self.swap(
            state,
            f"{policy.measure} {format_size(value)} stayed over the soft limit of "
            f"{format_size(soft)} for {now - state.over_soft_since:.0f} s"
            + (" after reclaiming" if state.reclaimed_at is not None else ""),
            "worker.recycled",
            "memory",
        )

    def note_memory_recycle(self, index: int, pid: int) -> None:
        """Warn when one worker index keeps recycling for memory."""

        now = time.monotonic()
        recent = [
            at for at in self.memory_recycles.get(index, []) if now - at < LEAK_WINDOW_SECONDS
        ]
        recent.append(now)
        self.memory_recycles[index] = recent

        if (
            len(recent) >= LEAK_RECYCLES
            and now - self.leak_warned.get(index, -LEAK_WINDOW_SECONDS) >= LEAK_WINDOW_SECONDS
        ):
            self.leak_warned[index] = now
            self.emit(
                "memory.leak_suspected",
                "warning",
                f"worker {self.worker_name(index)} "
                f"was recycled for memory {len(recent)} times in the last hour",
                data=self.worker_data(index, pid, reason="memory"),
            )

    def status_due(self) -> None:
        """Send the status if a second has passed since the last and it has news.

        What changed is each worker's own figures, the memory it last
        measured among them; a status that would say what the last said
        is sent only once `STATUS_REPEAT_SECONDS` have passed, so the
        host's own memory stays current and an idle host costs the
        supervisor little.
        """

        now = time.monotonic()

        if now - self.status_sent_at < STATUS_SECONDS:
            return

        said = self.status_workers()

        if (
            said == self.status_said
            and not self.memory_measured
            and now - self.status_sent_at < STATUS_REPEAT_SECONDS
        ):
            return

        self.send_status()

    def status_workers(self) -> list[dict[str, Any]]:
        """Return what every worker last reported, as the status carries it."""

        return [
            {
                **self.worker_fields(state.index),
                "pid": state.pid,
                "requests": state.requests,
                "in_flight": state.in_flight,
                "oldest_ms": state.oldest_ms,
                "modules": state.modules,
                "modules_us": state.modules_us,
                "load_us": state.load_us,
                **sync_pools(state.sides),
                **state.memory,
                **state.signals,
            }
            for state in sorted(self.states.values(), key=lambda state: state.index)
            if not state.replaced
        ]

    def send_status(self) -> None:
        """Tell the supervisor what every worker last reported, and what the host holds.

        It also lists the replacements for memory under way, which the
        memory guard counts as its one at a time (section 13.9, issue
        662). `measured` says a worker measured its memory since the
        status before: each worker's memory is its last measurement,
        told again until the next.
        """

        said = self.status_workers()
        measured = self.memory_measured
        self.status_said = said
        self.status_sent_at = time.monotonic()
        self.memory_measured = False

        self.send_to_supervisor(
            {
                "type": "status",
                "host": self.own_memory(),
                "measured": measured,
                "workers": said,
                "memory_replacements": [
                    {**self.worker_fields(replacement.index), "pid": replacement.old_pid}
                    for replacement in self.replacing.values()
                    if replacement.cause in MEMORY_CAUSES
                ],
                "swaps_waiting": {
                    group.name: len(self.swaps.get(group.name, ())) for group in self.groups
                },
            }
        )

    def own_memory(self) -> dict[str, int]:
        """Return the host's own memory, measured at most once a second.

        Sections 7.7 and 13.9: the supervisor counts it once, apart from
        the workers', for the memory guard and the start warnings.
        """

        now = time.monotonic()

        if now - self.own_memory_at >= 1.0:
            from muru import _native

            self.own_memory_at = now
            self.own_memory_measured = dict(_native.memory_usage() or {})

        return self.own_memory_measured

    def worker_ready(self, state: WorkerState) -> None:
        """Note that a worker listens; a replacement enters routing and is announced."""

        self.emit(
            "worker.ready",
            "info",
            f"worker {self.worker_name(state.index)} (pid {state.pid}) is ready",
            data=self.worker_data(
                state.index,
                state.pid,
                uptime_ms=int((time.monotonic() - state.started_at) * 1000),
            ),
        )
        self.start_failures[state.index] = 0
        self.join_profiles(state)
        replacement = self.replacing.get(state.index)

        if replacement is not None and replacement.new_pid == state.pid:
            self.routed[state.index] = state.path
            replacement.announced = self.announce()
            replacement.announced_at = time.monotonic()
        elif state.index in self.starting:
            self.starting.discard(state.index)
            self.routed[state.index] = state.path
            self.announce()
        elif self.supervisor is not None:
            # A worker of the first fork was routed from the start, but
            # the supervisor reports its state.

            self.announce()

        # Issue 981: with no supervisor, the edge is not told the socket,
        # so the socket takes the path the edge has. A worker started
        # again on the path it had has a new socket there, which the
        # second name is moved to.

        self.alias_routes()

    def check_requests(self, state: WorkerState) -> None:
        """Replace a worker that has served its share of requests."""

        if state.replaced or state.index in self.replacing:
            return

        if (
            state.recycle_after_requests is not None
            and state.requests >= state.recycle_after_requests
        ):
            self.swap(
                state,
                f"served {state.requests} requests "
                f"(max_requests {self.group_of(state.index).max_requests})",
                "worker.recycled",
                "max_requests",
            )

    def saw_past_deadline(self, state: WorkerState, request: dict[str, Any]) -> None:
        """Note a request the worker reports past its deadline."""

        request_id = str(request.get("request_id", ""))
        seen = state.past_deadline.get(request_id)

        if seen is None:
            state.past_deadline[request_id] = PastDeadline(
                str(request.get("method", "")),
                str(request.get("path", "")),
                int(request.get("age_ms", 0)),
                time.monotonic(),
                bool(request.get("responding", False)),
            )
        else:
            seen.age_ms = int(request.get("age_ms", seen.age_ms))
            seen.seen_at = time.monotonic()

    def raise_past_deadline(self, state: WorkerState, now: float) -> None:
        """Raise request.past_deadline once for each request the worker reports past it.

        A request no longer reported for a few report intervals has
        finished, or its worker has gone, and is forgotten.
        """

        for request_id, request in list(state.past_deadline.items()):
            if now - request.seen_at > PAST_DEADLINE_FORGET_REPORTS * REPORT_INTERVAL_SECONDS:
                del state.past_deadline[request_id]

                if request.raised and not state.replaced:
                    self.past_deadline_ended(state, request_id, request)

                continue

            if request.raised:
                continue

            request.raised = True
            self.ask(
                state,
                "stacks",
                {},
                1.0,
                functools.partial(self.report_past_deadline, state, request_id, request),
            )

    def report_past_deadline(
        self, state: WorkerState, request_id: str, request: PastDeadline, pending: Pending
    ) -> None:
        """Raise request.past_deadline with where the request was, once the worker answered.

        Section 11.7 (issue 706): the stack of the request's thread goes
        to the event's evidence for the request's record, and where it
        was to the message. A worker that does not answer within the
        second gives neither. The client was answered 504 only if the
        response had not begun by the deadline (issue 1556).
        """

        answer = pending.answers.get(state.pid, {})
        threads = answer.get("result", {}).get("threads", []) if answer.get("ok") else []
        serving = [
            thread
            for thread in threads
            if (thread.get("request") or {}).get("request_id") == request_id
        ]
        where = f" at {place(serving[0]['frames'])}" if serving and serving[0].get("frames") else ""
        client = (
            "its response had begun by then and goes on"
            if request.responding
            else "the client was answered 504 and the request goes on in the worker"
        )
        self.emit(
            "request.past_deadline",
            "warning",
            f"worker {self.worker_name(state.index)} (pid {state.pid}): request {request_id} "
            f"{request.method} {request.path} is past its deadline, "
            f"{request.age_ms / 1000:.1f} s after the worker took it{where}; {client}",
            group=self.group_of(state.index).name,
            reason="deadline",
            evidence={
                "worker": self.worker_name(state.index),
                "pid": state.pid,
                "requests": [request_id],
                "threads": [evidence_thread(thread) for thread in serving],
            },
            data=self.worker_data(state.index, state.pid, request_id=request_id),
        )

    def past_deadline_ended(
        self, state: WorkerState, request_id: str, request: PastDeadline
    ) -> None:
        """Tell the supervisor that a request past its deadline has ended in its worker.

        Issue 706: this is no event of its own, only evidence for the
        request's record. The worker stopped reporting the request within
        the last few reports, so the end is known to that much.
        """

        self.send_to_supervisor(
            {
                "type": "capture",
                "kind": "request.ended",
                "message": (
                    f"request {request_id} {request.method} {request.path} has ended in worker "
                    f"{self.worker_name(state.index)} (pid {state.pid}); it was last seen running "
                    f"{request.age_ms / 1000:.1f} s after the worker took it"
                ),
                "evidence": {
                    "worker": self.worker_name(state.index),
                    "pid": state.pid,
                    "requests": [request_id],
                },
            }
        )

    def tick(self) -> None:
        """Apply the lifetime and hard timeout policies and advance replacements."""

        now = time.monotonic()
        self.advance_orphans(now)

        for state in list(self.states.values()):
            self.raise_past_deadline(state, now)

            if not state.ready and not state.replaced:
                self.check_start(state, now)

            if state.replaced or state.index in self.replacing or not state.ready:
                continue

            group = self.group_of(state.index)
            hard_timeout = group.hard_timeout
            gil_stall_timeout = group.gil_stall_timeout or self.gil_stall_timeout

            if hard_timeout is not None and state.oldest_ms > hard_timeout * 1000:
                self.replace(
                    state,
                    f"a request has run for {state.oldest_ms / 1000:.1f} s, past the hard "
                    f"timeout of {hard_timeout:g} s",
                    "worker.timeout_killed",
                    "hard_timeout",
                    abandon={
                        "which": "oldest",
                        "reason": "hard_timeout",
                        "error": f"the request ran for {state.oldest_ms / 1000:.1f} s, past "
                        f"the hard timeout of {hard_timeout:g} s",
                    },
                )
            elif now - state.last_report_at > gil_stall_timeout + REPORT_INTERVAL_SECONDS:
                # Section 7.6: a worker whose reports have stopped, which
                # its native threads send, is stopped or frozen whole, so
                # none of its requests can finish. The silence is counted
                # from when the next report was due, as a report interval
                # of jitter is not a stall.

                silent = now - state.last_report_at
                self.replace(
                    state,
                    f"sent no report for {silent:.0f} s, longer than "
                    f"the GIL stall timeout of {gil_stall_timeout:g} s",
                    "worker.timeout_killed",
                    "gil_stalled",
                    abandon={
                        "which": "all",
                        "reason": "worker_stalled",
                        "error": f"the worker sent no report for {silent:.0f} s, longer than "
                        f"the GIL stall timeout of {gil_stall_timeout:g} s",
                    },
                )
            elif state.recycle_at is not None and now >= state.recycle_at:
                self.swap(
                    state,
                    f"lived {now - state.started_at:.0f} s (max_lifetime {group.max_lifetime:g} s)",
                    "worker.recycled",
                    "max_lifetime",
                )

        for replacement in list(self.replacing.values()):
            self.advance(replacement, now)

        self.advance_restart()
        self.run_swaps()

        # A profile sampled from outside is answered by its thread, so it is
        # looked at here as well as when its time is up.

        for pending in list(self.pending.values()):
            self.finish_if_answered(pending, expired=now >= pending.deadline)

    def check_start(self, state: WorkerState, now: float) -> None:
        """Kill a worker that has not reported within the start timeout (issue 1128).

        Its threads' stacks go to the log first, on SIGQUIT, which
        faulthandler answers with no GIL, and it is killed a moment
        later. reap() counts the exit as a start that failed and starts
        the worker again, until it has failed too many times in a row.
        """

        if state.start_kill_at is None:
            timeout = self.start_timeout_of(state.index)

            if now - state.started_at <= timeout:
                return

            log(
                f"worker {self.worker_name(state.index)} (pid {state.pid}) did not report "
                f"within the start timeout of {timeout:g} s; "
                "writing its stacks to the log and killing it"
            )
            self.signal(state.pid, signal.SIGQUIT)
            state.start_kill_at = now + START_KILL_SECONDS
            return

        if not state.start_killed and now >= state.start_kill_at:
            state.start_killed = True
            self.signal(state.pid, signal.SIGKILL)

    def replace(
        self,
        state: WorkerState,
        reason: str,
        kind: str,
        cause: str = "",
        hard: bool = False,
        abandon: dict[str, str] | None = None,
        order: str | None = None,
    ) -> bool:
        """Start replacing a worker with a fresh one on a new socket.

        `cause` is the reason as one word, for the supervisor's counters.
        For a hard timeout the old worker leaves routing at once and its
        stacks are recorded, and `abandon` says which of its requests the
        edge answers now rather than after the grace: the oldest, which is
        the stuck one, or all of them when the whole worker is stalled. A
        worker being debugged is pinned: the policy applies once the last
        session ends. Return whether a replacement was started.

        `order` is the order the group's queue gave a voluntary swap
        (section 7.8): SURGE_FIRST forks the replacement beside the old
        worker, DRAIN_FIRST once the old worker has exited. Without it
        the replacement is involuntary, held back by no queue or slot,
        and its order follows the group's surge allowance.
        """

        if state.debug_sessions:
            return False

        # A worker condemned twice, by the silence check and then by its
        # own stall event, or by the hard timeout and then a stall, is
        # replaced once: a second replacement would start a second worker.
        # A stall's verdict still counts, though. Nothing the worker holds
        # can finish, so it is asked to give up the rest for the edge to
        # answer, and killed in a moment rather than after the drain
        # grace, since that ask may queue behind a stacks request the
        # first condemnation left blocked on the interpreter.

        if state.replaced or state.index in self.replacing:
            replacement = self.replacing.get(state.index)

            if (
                abandon is not None
                and abandon.get("which") == "all"
                and replacement is not None
                and replacement.old_pid == state.pid
                and not replacement.stalled
            ):
                replacement.stalled = True
                log(
                    f"worker {self.worker_name(state.index)} (pid {state.pid}) "
                    f"{reason} while being "
                    "replaced; nothing it holds can finish"
                )
                self.abandon_requests(state, abandon)
                now = time.monotonic()
                replacement.terminate_at = now
                replacement.terminated = True
                replacement.kill_at = now + STALLED_KILL_SECONDS
                self.signal(state.pid, signal.SIGTERM)

            return False

        if self.control_listener is None:
            if not getattr(self, "_warned_no_control", False):
                self._warned_no_control = True
                log("no control socket, so workers cannot be replaced; the policy is ignored")

            return False

        index = state.index

        # A replacement that keeps failing to start is not tried again;
        # the worker it was to replace keeps serving.

        if self.start_failures.get(index, 0) >= MAX_START_FAILURES:
            return False

        # Section 7.8: an involuntary replacement is surge first while its
        # group has a surge allowance, and otherwise the old worker has
        # exited before its successor is forked.

        group = self.group_of(index)
        allowance = self.surge_allowance(group)

        if order is None:
            order = SURGE_FIRST if allowance >= 1 else DRAIN_FIRST

        # Section 13.9: two large workers alive at once is what the kernel
        # would kill for, so with no room for a second this one leaves
        # routing and stops first, and reap() forks its successor. It does
        # not while it is the last of its group in routing and another of
        # the group is out of it, being replaced or starting (issue 662):
        # its replacement waits until that one is back. A group with no
        # surge allowance asked for the old worker to stop first, and has
        # no such floor (section 7.8).

        memory = cause in MEMORY_CAUSES
        short = self.short_of_memory(state) if memory else None
        away = self.away_from_group(index) if memory and allowance >= 1 else None

        if short is not None and away is not None:
            if not state.stop_first_held:
                state.stop_first_held = True
                log(
                    f"worker {self.worker_name(index)} (pid {state.pid}) {reason}; it is "
                    f"replaced once worker {self.worker_name(away)} is back in routing, since "
                    "it would stop first and its group would have no worker"
                )

            return False

        state.replaced = True
        state.queued = False
        self.generation[index] = self.generation.get(index, 0) + 1
        replacement = Replacement(index, state.pid, reason, kind, cause)
        self.replacing[index] = replacement

        # A worker over its hard limit leaves routing at once, but not as
        # its group's last in routing while another is away: it serves
        # until its successor is ready, as a replacement usually does.

        hard = (hard or kind == "worker.timeout_killed") and away is None
        log(f"worker {self.worker_name(index)} (pid {state.pid}) {reason}; replacing it")

        if cause == "memory":
            self.note_memory_recycle(index, state.pid)

        if cause in MEMORY_CAUSES:
            self.capture_objects(state, replacement)

        if hard:
            self.routed[index] = None
            self.announce()

            # The requests are given up before the stacks are asked for:
            # the worker's control thread takes requests in order, and
            # reading stacks from inside waits on the interpreter, which
            # the stuck code may hold for good.

            if abandon is not None:
                self.abandon_requests(state, abandon, replacement)

            if kind == "worker.timeout_killed":
                self.capture_stacks(state, replacement, self.report_timeout_kill)

            grace = self.group_of(index).hard_drain_grace
            replacement.terminate_at = time.monotonic() + (
                self.hard_drain_grace if grace is None else grace
            )

        if short is not None:
            log(
                f"worker {self.worker_name(index)} (pid {state.pid}) "
                "stops before its replacement starts: "
                f"{format_size(short)} is left under the memory limit, less than its size"
            )
            replacement.stop_first = True
            replacement.terminate_at = None
            self.routed[index] = None
            replacement.announced = self.announce()
            replacement.announced_at = time.monotonic()
            return True

        # Section 7.8: drain first. The worker leaves routing, unless the
        # hard path took it out already, and stops, after the hard drain
        # grace on that path; reap() forks its successor.

        if order == DRAIN_FIRST:
            lacking = self.surge_short(group)
            why = (
                f"max_surge of the group {group.name} is 0"
                if not group.max_surge
                else "its release takes no traffic, so it has no surge allowance"
                if allowance < 1 and lacking == "traffic"
                else f"the node's {BUDGET_LIMITS[lacking]} budget has no room for a surge"
                if allowance < 1 and lacking in BUDGET_LIMITS
                else f"the group {group.name} has no surge allowance"
                if allowance < 1
                else f"no surge slot of the group {group.name} is free"
            )
            log(
                f"worker {self.worker_name(index)} (pid {state.pid}) "
                f"stops before its replacement starts: {why}"
            )
            replacement.stop_first = True

            if not hard:
                self.routed[index] = None
                replacement.announced = self.announce()
                replacement.announced_at = time.monotonic()

            if kind == "worker.timeout_killed":
                self.report_timeout_kill(replacement)

            return True

        replacement.new_pid = self.spawn(index, replacing=True)

        if kind == "worker.timeout_killed":
            self.report_timeout_kill(replacement)

        return True

    # Section 7.8: the swaps of a group's workers, paced by its max_surge
    # and max_unavailable.

    def surge_allowance(self, group: Group) -> int:
        """Return how many workers the group may run over its count during a swap.

        Section 7.9: what the daemon last granted, never more than the
        group's max_surge, and its max_surge when nothing was granted.
        """

        granted = self.allowances.get(group.name)
        most = group.max_surge or 0
        return most if granted is None else min(most, granted[0])

    def surge_short(self, group: Group) -> str:
        """Return what left the group's allowance short of its max_surge, or nothing."""

        granted = self.allowances.get(group.name)

        if granted is None or granted[0] >= (group.max_surge or 0):
            return ""

        return granted[1]

    def unavailable_allowance(self, group: Group) -> int:
        """Return how many workers the group may run under its count during a swap.

        Section 7.9: a release that takes no traffic swaps drain first
        whatever its max_unavailable, since nobody is served by the
        worker that stops.
        """

        allowed = group.max_unavailable or 0
        return max(allowed, 1) if self.surge_short(group) == "traffic" else allowed

    def surge_in_use(self, group: Group) -> int:
        """Return how many of the group's workers have a replacement alive beside them."""

        return sum(
            1
            for replacement in self.replacing.values()
            if self.group_of(replacement.index) is group
            and not replacement.retire
            and replacement.new_pid is not None
        )

    def in_routing(self, index: int) -> bool:
        """Say whether a worker at the index is one the edge is told to route to."""

        path = self.routed.get(index)
        return path is not None and any(
            state.index == index and state.path == path for state in self.states.values()
        )

    def unavailable_in_use(self, group: Group) -> int:
        """Return how many workers of the group's count are out of routing.

        Whatever took them out counts: a drain ahead of a replacement, a
        replacement still starting, a crash to be started again and a
        scale-out not yet ready.
        """

        return sum(1 for index in self.active_indices(group) if not self.in_routing(index))

    def free_order(self, group: Group) -> str | None:
        """Return the order the group's next voluntary swap takes, or None while it waits.

        Surge first while a surge slot is free, else drain first while an
        unavailable slot is free.
        """

        if self.surge_in_use(group) < self.surge_allowance(group):
            return SURGE_FIRST

        if self.unavailable_in_use(group) < self.unavailable_allowance(group):
            return DRAIN_FIRST

        return None

    def swap(self, state: WorkerState, reason: str, kind: str, cause: str) -> None:
        """Queue a voluntary swap of a worker, and start it when its turn has come.

        Nothing is wrong with the worker yet (a recycle, a restart of
        every worker on request), so it waits its turn in its group's
        queue. A worker being debugged is pinned, and is asked again once
        its last session ends.
        """

        if state.replaced or state.queued or state.index in self.replacing:
            return

        if state.debug_sessions:
            return

        # With no control socket, or a successor that keeps failing, there
        # is nothing to wait for: replace() says why and declines.

        if (
            self.control_listener is None
            or self.start_failures.get(state.index, 0) >= MAX_START_FAILURES
        ):
            self.replace(state, reason, kind, cause)
            return

        state.queued = True
        queue = self.swaps.setdefault(self.group_of(state.index).name, deque())
        queue.append(Swap(state.index, state.pid, reason, kind, cause))
        self.run_swaps()

    def run_swaps(self) -> None:
        """Start the queued swaps whose turn has come, group by group, in order."""

        for group in self.groups:
            queue = self.swaps.get(group.name)

            if not queue:
                continue

            for swap in list(queue):
                state = self.states.get(swap.pid)

                # A worker that went another way meanwhile (a crash, an
                # involuntary replacement, a scale-in) leaves the queue.

                if state is None or state.replaced or state.index in self.replacing:
                    queue.remove(swap)

                    if state is not None:
                        state.queued = False

                    continue

                if state.debug_sessions:
                    continue

                order = self.free_order(group)

                if order is None:
                    self.note_waiting(swap, group)
                    break

                queue.remove(swap)
                state.queued = False
                self.replace(state, swap.reason, swap.kind, swap.cause, order=order)

    def waiting_for(self, group: Group) -> tuple[str, str]:
        """Return what a waiting swap of the group waits for, as one word and in words."""

        if not group.max_surge:
            return (
                "unavailable",
                f"max_unavailable {group.max_unavailable} of the group {group.name} "
                "allows no more of its workers out of routing",
            )

        # Section 7.9: the daemon granted less than max_surge.

        short = self.surge_short(group)
        allowance = self.surge_allowance(group)
        allowed = self.unavailable_allowance(group)

        if short and not allowance and allowed:
            return (
                "unavailable",
                f"the group {group.name} has no surge allowance, and {allowed} of its workers "
                "may be out of routing at once",
            )

        if short in BUDGET_LIMITS and self.surge_in_use(group) < (group.max_surge or 0):
            return (
                "budget",
                f"the node's {BUDGET_LIMITS[short]} budget has no room for another worker of the "
                f"group {group.name} over its count",
            )

        return (
            "surge",
            f"max_surge {group.max_surge} and max_unavailable {group.max_unavailable} of the "
            f"group {group.name} allow no more replacements until one under way ends",
        )

    def note_waiting(self, swap: Swap, group: Group) -> None:
        """Raise worker.swap_waiting for a swap that cannot start, once for what it waits for."""

        word, words = self.waiting_for(group)

        if swap.waiting_for == word:
            return

        swap.waiting_for = word

        # Section 10.14: the workers of a restart of every worker wait
        # their turn by design, which restart.started has said; only a
        # wait for the node's budget is news.

        if swap.cause == RESTART_CAUSE and word != "budget":
            return

        self.emit(
            "worker.swap_waiting",
            "info",
            f"worker {self.worker_name(swap.index)} (pid {swap.pid}) waits to be replaced "
            f"({swap.reason}): {words}",
            group=group.name,
            reason=swap.cause,
            data=self.worker_data(swap.index, swap.pid, waiting_for=word),
        )

    def away_from_group(self, index: int) -> int | None:
        """Return another worker of the group out of routing, when it is the group's last in.

        Section 13.9 (issue 662): the other is being replaced or is
        starting, so a worker that stopped first now would leave its
        group with no worker in routing. None when another of the group
        is in routing, or when the group has no other worker.
        """

        others = [other for other in self.active_indices(self.group_of(index)) if other != index]

        if any(self.routed.get(other) is not None for other in others):
            return None

        return next(
            (other for other in others if other in self.replacing or other in self.starting),
            None,
        )

    def replacing_for_memory(self) -> Replacement | None:
        """Return a replacement for memory under way, if there is one.

        Sections 7.7 and 13.9 (issue 662): the memory guard replaces one
        worker at a time, and a worker's own limits replacing one counts
        as that one.
        """

        return next(
            (
                replacement
                for replacement in self.replacing.values()
                if replacement.cause in MEMORY_CAUSES
            ),
            None,
        )

    def short_of_memory(self, state: WorkerState) -> int | None:
        """Return what is left under the cgroup's limit, if less than the worker's size.

        The size is the worker's own memory now, by its policy's measure,
        which its replacement may come to hold as well; with no limit, or
        before the worker has been measured, nothing is short.
        """

        policy = self.group_of(state.index).memory or self.memory
        size = state.memory.get(policy.measure)
        left = memory_left(self.cgroup)

        if left is None or size is None or left >= size:
            return None

        return left

    def report_timeout_kill(self, replacement: Replacement) -> None:
        """Raise a timeout kill's event, once, when both halves of it are known.

        Section 9.3: the host's decision to replace the worker is the
        evidence a rollout counts, so this does not wait for the old
        worker to go. The event names the new pid, known once the fork
        returns, and where the stuck request was, which the worker answers
        within the second capture_stacks allows it.
        """

        if replacement.reported or not replacement.captured:
            return

        # Section 7.8: a worker that stops first has no successor yet, and
        # the fault is still reported at the decision.

        if replacement.new_pid is None and not replacement.stop_first:
            return

        replacement.reported = True
        capture = f"; {replacement.capture}" if replacement.capture else ""
        successor = (
            "is replaced once it has stopped"
            if replacement.new_pid is None
            else f"replaced by pid {replacement.new_pid}"
        )
        self.emit(
            replacement.kind,
            "warning",
            f"worker {self.worker_name(replacement.index)} (pid {replacement.old_pid}) "
            f"{successor}: {replacement.reason}{capture}",
            group=self.group_of(replacement.index).name,
            reason=replacement.cause,
            evidence=replacement.evidence,
            data=self.worker_data(
                replacement.index,
                replacement.old_pid,
                self.states.get(replacement.old_pid),
                new_pid=replacement.new_pid,
            ),
        )

    def abandon_requests(
        self,
        state: WorkerState,
        args: dict[str, str],
        replacement: Replacement | None = None,
    ) -> None:
        """Have a condemned worker give up requests that cannot finish.

        The worker answers without its interpreter, which the stuck code
        may hold, and ends each request with the reason given, which the
        edge turns into the client's error at once (section 7.6). The IDs
        it names go to the replacement's evidence (issue 715).
        """

        def answered(pending: Pending) -> None:
            answer = pending.answers.get(state.pid) or {}
            ids = answer.get("result", {}).get("abandoned", [])

            if replacement is not None:
                replacement.abandoned = [str(request_id) for request_id in ids]
                self.complete_evidence(state, replacement)

            if ids:
                log(
                    f"worker {self.worker_name(state.index)} (pid {state.pid}) gave up "
                    f"{len(ids)} request{'s' if len(ids) != 1 else ''} for the edge to "
                    f"answer: {', '.join(ids)}"
                )

        self.ask(state, "abandon", args, 1.0, answered)

    def ask(
        self,
        state: WorkerState,
        op: str,
        args: dict[str, Any],
        timeout: float,
        then: Callable[[Pending], None],
    ) -> None:
        """Ask one worker something for the host itself; `then` gets the answer."""

        self.ask_workers({state.pid: state.index}, op, args, timeout, then)

    def ask_workers(
        self,
        targets: dict[int, int],
        op: str,
        args: dict[str, Any],
        timeout: float,
        then: Callable[[Pending], None],
    ) -> None:
        """Ask workers something for the host itself; `then` gets the answers."""

        self.own_requests -= 1
        pending = Pending(self.own_requests, op, dict(targets), then=then)
        pending.deadline = time.monotonic() + timeout
        self.pending[pending.id] = pending
        line = json.dumps({"id": pending.id, "op": op, "args": args}).encode() + b"\n"

        for pid in targets:
            control = self.control_sockets.get(pid)

            try:
                if control is None:
                    raise OSError("no control connection")

                control.sendall(line)
            except OSError as error:
                pending.answers[pid] = {"ok": False, "error": str(error)}

        self.finish_if_answered(pending)

    def read_outside(self, pid: int) -> list[_outside.Thread] | None:
        """Read a worker's threads from outside, or return None.

        The first time reading is found impossible is logged.
        """

        known = self.outside.unreadable

        try:
            return self.outside.stacks(pid)
        except _outside.Unreadable as error:
            self.outside_errors[pid] = str(error)

            if known is None and self.outside.unreadable is not None:
                # Expected on macOS, where only a signed and entitled
                # process may read another's memory, so it is said as
                # information rather than left to read as an error.

                log(
                    "stacks and profiles come from inside the workers, as reading them from "
                    f"outside is not available here ({error})"
                    + ("; that is usual on macOS" if sys.platform == "darwin" else "")
                )

            return None

    def stacks_from_outside(self, request_id: int, targets: dict[int, int]) -> bool:
        """Answer a stacks request from outside, or return False.

        Each worker's frames are read now, and its bookkeeping, which the
        runtime gives without the interpreter, names the threads and the
        requests. False means reading from outside is not possible here.
        """

        read = {pid: self.read_outside(pid) for pid in targets}

        if self.outside.unreadable is not None:
            return False

        def answered(pending: Pending) -> None:
            workers = []

            for pid, index in targets.items():
                threads = read.get(pid)
                answer = pending.answers.get(pid, {})
                bookkeeping = answer.get("result", {}) if answer.get("ok") else {}

                if threads is None:
                    error = self.outside_errors.pop(pid, "")
                    workers.append(
                        {
                            "index": index,
                            "pid": pid,
                            "ok": False,
                            "error": f"could not be read from outside: {error}",
                        }
                    )
                    continue

                workers.append(
                    {
                        "index": index,
                        "pid": pid,
                        "ok": True,
                        "result": _outside.stacks_result(threads, bookkeeping),
                    }
                )

            self.send_to_supervisor(
                {
                    "type": "response",
                    "id": request_id,
                    "workers": self.public_answers(workers),
                }
            )

        self.ask_workers(targets, "bookkeeping", {}, 1.0, answered)
        return True

    def profile_from_outside(
        self, request_id: int, targets: dict[int, int], args: dict[str, Any], whole: bool = False
    ) -> bool:
        """Sample the workers from outside, or return False.

        The sampling runs on a thread of the host's, which costs the
        workers nothing, and which is paused around every fork the host
        makes (issue 1066). `whole` says every worker of the release was
        asked for, so a worker entering routing meanwhile joins the
        profile. False means reading from outside is not possible here.
        """

        if self.read_outside(next(iter(targets))) is None and self.outside.unreadable is not None:
            return False

        duration = float(args.get("duration_s", 10.0))
        interval = float(args.get("interval_ms", 10.0)) / 1000
        pending = Pending(request_id, "profile", dict(targets))
        pending.deadline = time.monotonic() + duration + 10
        self.pending[request_id] = pending

        def done(results: dict[int, dict[str, Any]]) -> None:
            # On the sampling thread at the deadline, or on this one when
            # the fail-safe ends the profile at a resume.

            for pid, answer in results.items():
                pending.answers[pid] = {"index": pending.expected[pid], "pid": pid, **answer}

            self.profiles.pop(request_id, None)

            if self.wake_write is not None:
                try:
                    os.write(self.wake_write, b"\0")
                except OSError:
                    pass

        def named(bookkeeping: Pending) -> None:
            names = {
                pid: answer.get("result", {}).get("names", {})
                for pid, answer in bookkeeping.answers.items()
                if answer.get("ok")
            }
            profile = _outside.Profile(
                list(targets), duration, interval, names, self.outside.proc, done
            )
            self.profiles[request_id] = OutsideProfile(profile, pending, whole)
            profile.start()

        self.ask_workers(targets, "bookkeeping", {}, 1.0, named)
        return True

    def pause_profiles(self) -> list[_outside.Profile]:
        """Stop the threads of the profiles sampled from outside, before a fork.

        Issue 1066: each thread is joined, so the host forks with its
        main thread alone; the profile's state stays for `resume_profiles`.
        """

        paused = [entry.profile for entry in list(self.profiles.values())]

        for profile in paused:
            profile.pause()

        return paused

    def resume_profiles(self, paused: list[_outside.Profile]) -> None:
        """Start the profiles paused for a fork again, as the fail-safe allows."""

        for profile in paused:
            profile.resume()

    def join_profiles(self, state: WorkerState) -> None:
        """Add a worker entering routing to every profile of all the release's workers.

        Issue 1066: a replacement, a worker started again and a scale-out
        are sampled from their first report, and asked for the names of
        their threads then. A profile of named workers takes none.
        """

        for entry in list(self.profiles.values()):
            if not entry.whole or state.pid in entry.pending.expected:
                continue

            entry.pending.expected[state.pid] = state.index

            if not entry.profile.add(state.pid):
                del entry.pending.expected[state.pid]
                continue

            def named(bookkeeping: Pending, profile: _outside.Profile = entry.profile) -> None:
                for pid, answer in bookkeeping.answers.items():
                    if answer.get("ok"):
                        profile.names[pid] = answer.get("result", {}).get("names", {})

            self.ask_workers({state.pid: state.index}, "bookkeeping", {}, 1.0, named)

    def capture_stacks(
        self,
        state: WorkerState,
        replacement: Replacement,
        then: Callable[[Replacement], None] | None = None,
    ) -> None:
        """Take a worker's stacks before it is killed for the hard timeout.

        Section 11.7: the stacks go to the log and where the oldest request
        was goes to the event. They are read from outside where that gives
        every frame; otherwise the worker is asked, and one that cannot
        answer within a second gets SIGQUIT, so faulthandler writes its
        stacks to the log, and is read from outside as well where that is
        possible. `then` is called once the capture is settled, answered
        or not.
        """

        def settled() -> None:
            replacement.captured = True
            self.complete_evidence(state, replacement)

            if then is not None:
                then(replacement)

        outside = self.read_outside(state.pid) if _outside.WHOLE else None

        if outside is not None:

            def read(pending: Pending) -> None:
                answer = pending.answers.get(state.pid, {})
                bookkeeping = answer.get("result", {}) if answer.get("ok") else {}
                result = _outside.stacks_result(outside, bookkeeping)
                self.record_capture(state, replacement, result)
                settled()

            self.ask(state, "bookkeeping", {}, 1.0, read)
            return

        def answered(pending: Pending) -> None:
            answer = pending.answers.get(state.pid, {})

            if answer.get("ok"):
                self.record_capture(state, replacement, answer.get("result", {}))
            else:
                replacement.capture = "its stacks were written to the log by faulthandler"

            settled()

        self.ask(state, "stacks", {}, 1.0, answered)

    def record_capture(
        self, state: WorkerState, replacement: Replacement, result: dict[str, Any]
    ) -> None:
        """Log a worker's stacks and note where its oldest request was.

        Issue 706: the threads serving requests, and every request in
        flight, go to the replacement's evidence for the records of a
        development run.
        """

        threads: list[dict[str, Any]] = result.get("threads", [])

        for thread in threads:
            frames = "".join(
                f"\n    {frame['file']}:{frame['line']} in {frame['function']}"
                for frame in thread.get("frames", [])
            )
            log(
                f"worker {self.worker_name(state.index)} (pid {state.pid}) "
                f"{thread.get('name')}:{frames}"
            )

        stuck = max(
            (thread for thread in threads if thread.get("request")),
            key=lambda thread: thread["request"].get("elapsed_ms", 0),
            default=None,
        )

        if stuck is not None and stuck.get("frames"):
            replacement.capture = f"at {place(stuck['frames'])}"

        serving = [thread for thread in threads if thread.get("request")]
        requests = [
            str(entry["request_id"])
            for entry in result.get("active", [])
            if entry.get("request_id")
        ]
        requests += [
            str(thread["request"]["request_id"])
            for thread in serving
            if thread["request"].get("request_id")
        ]
        replacement.evidence = {
            "worker": self.worker_name(state.index),
            "pid": state.pid,
            "reason": replacement.reason,
            "requests": list(dict.fromkeys(requests)),
            "threads": [evidence_thread(thread) for thread in serving],
        }

    def complete_evidence(self, state: WorkerState, replacement: Replacement) -> None:
        """Give a timeout kill evidence that names the requests it gave up.

        Issue 715: a worker that cannot answer for its stacks, such as one
        whose thread holds the GIL in C, still named the requests it gave
        up for the edge to answer, so each of their records takes the
        capture, with the event's message, the worker, its pid and why.
        Once the stacks are settled, the evidence carries those requests
        too, after the ones the stacks named.
        """

        if not replacement.captured:
            return

        if replacement.evidence is None:
            replacement.evidence = {
                "worker": self.worker_name(state.index),
                "pid": state.pid,
                "reason": replacement.reason,
                "requests": [],
                "threads": [],
            }

        requests = replacement.evidence.setdefault("requests", [])
        requests.extend(
            request_id for request_id in replacement.abandoned if request_id not in requests
        )

    def capture_objects(self, state: WorkerState, replacement: Replacement) -> None:
        """Count a worker's commonest objects before it is recycled for memory.

        Section 11.7: the counts go to the event, so the growth is attributed.
        """

        def answered(pending: Pending) -> None:
            answer = pending.answers.get(state.pid, {})

            if answer.get("ok"):
                objects = answer.get("result", {}).get("objects", [])
                replacement.capture = "most objects: " + ", ".join(
                    f"{name} {count}" for name, count in objects
                )

        self.ask(state, "memory", {"top": 5}, 2.0, answered)

    def advance(self, replacement: Replacement, now: float) -> None:
        """Move a replacement along.

        Once the edge routes to the new worker (or the wait for that word
        is up), the old one is told to stop, and killed if it does not.
        """

        if replacement.announced is not None and replacement.terminate_at is None:
            acknowledged = self.acked >= replacement.announced or self.edge_reaches(
                replacement.index
            )
            waited = now >= (replacement.announced_at or now) + ACK_TIMEOUT_SECONDS

            # Issue 983: a supervisor that has not answered in that time
            # may not have told the edge, which then still has the old
            # worker's path, so the new worker is made reachable there as
            # it is with no supervisor connected.

            if waited and not acknowledged:
                self.alias_routes(unanswered=True)

            if acknowledged or waited:
                replacement.terminate_at = now + ROUTE_SETTLE_SECONDS

        if (
            replacement.terminate_at is not None
            and not replacement.terminated
            and now >= replacement.terminate_at
        ):
            replacement.terminated = True
            replacement.kill_at = now + self.stop_budget()
            self.signal(replacement.old_pid, signal.SIGTERM)

        self.kill_if_due(replacement, now)

    def kill_if_due(self, replacement: Replacement, now: float) -> None:
        """Kill a replaced worker that was told to stop and whose time for it is up."""

        if (
            replacement.kill_at is not None
            and not replacement.killed
            and now >= replacement.kill_at
        ):
            replacement.killed = True
            log(
                f"worker {self.worker_name(replacement.index)} (pid {replacement.old_pid}) "
                "did not stop, killing"
            )
            self.signal(replacement.old_pid, signal.SIGKILL)

    def signal(self, pid: int, signum: int) -> None:
        """Send a signal to a worker that may already be gone."""

        try:
            os.kill(pid, signum)
        except ProcessLookupError:
            pass

    def reopen_if_requested(self) -> None:
        """Carry out what SIGUSR2 asked for, outside the handler."""

        if self.workers_reopen_requested:
            self.workers_reopen_requested = False

            for pid in list(self.workers):
                try:
                    os.kill(pid, signal.SIGUSR1)
                except ProcessLookupError:
                    pass

    def reap(self) -> None:
        """Collect exited workers and schedule their replacement.

        Section 6.10: a process a dead worker left behind, the host's
        child now, is collected here too when it exits.
        """

        while True:
            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return

            if pid == 0:
                return
            index = self.workers.pop(pid, None)

            if index is None:
                self.orphans.pop(pid, None)
                continue

            spawned_at = self.spawned_at.pop(pid, 0.0)
            gone = self.states.pop(pid, None)

            if gone is not None:
                self.remove_socket(gone.path)

            self.worker_pipes_ended(pid)
            self.adopt_orphans(index, pid)
            if self.stopping:
                continue

            # Issue 1452: one that was replaced or scaled in is listed
            # until here, though the edge routes to it no longer, so the
            # supervisor hears that it has gone. The version stays, since
            # the routing does.

            if gone is not None and gone.replaced:
                self.send_workers()

            # Issue 511: the fields of whichever event says it has gone.

            ended = self.worker_data(index, pid, gone, **exit_fields(status))

            replacement = self.replacing.get(index)
            killed_here = (
                replacement is not None and replacement.old_pid == pid and replacement.killed
            )
            oom_killed = not killed_here and self.took_oom_kill(status)

            # The old worker of a replacement is done with: its event
            # says why it went, and nothing restarts it. A timeout kill's
            # event was raised at the decision, so nothing is counted here
            # unless the kernel took it first.

            if replacement is not None and replacement.old_pid == pid and replacement.retire:
                del self.replacing[index]
                self.retired.add(index)

                if oom_killed:
                    self.report_oom_kill(
                        index,
                        f"worker {self.worker_name(index)} (pid {pid}) "
                        "was killed by the kernel for memory",
                        ended,
                    )
                    continue

                self.emit(
                    "worker.exited",
                    "info",
                    f"worker {self.worker_name(index)} (pid {pid}) stopped: scaled in",
                    group=self.group_of(index).name,
                    reason="scaled_in",
                    data=ended,
                )
                continue

            if replacement is not None and replacement.old_pid == pid:
                del self.replacing[index]

                # Section 13.9: the worker was stopped first, so its
                # successor starts now and is routed to once it is ready.

                if replacement.stop_first:
                    self.starting.add(index)
                    replacement.new_pid = self.spawn(index, replacing=True)

                if oom_killed:
                    self.report_oom_kill(
                        index,
                        f"worker {self.worker_name(index)} (pid {pid}) "
                        "was killed by the kernel for memory while "
                        f"being replaced by pid {replacement.new_pid}",
                        {**ended, "new_pid": replacement.new_pid},
                    )
                    continue

                if replacement.kind == "worker.timeout_killed":
                    log(
                        f"worker {self.worker_name(index)} (pid {pid}) exited after its drain grace"
                    )
                    continue

                capture = f"; {replacement.capture}" if replacement.capture else ""
                order = (
                    "; it stopped before its replacement started" if replacement.stop_first else ""
                )
                self.emit(
                    replacement.kind,
                    "info",
                    f"worker {self.worker_name(index)} (pid {pid}) "
                    f"replaced by pid {replacement.new_pid}: "
                    f"{replacement.reason}{capture}{order}",
                    group=self.group_of(index).name,
                    reason=replacement.cause,
                    evidence=replacement.evidence,
                    data=self.worker_data(index, pid, gone, new_pid=replacement.new_pid),
                )
                continue

            # A replacement that died before it took over leaves the old
            # worker serving; it is tried again as a restart would be.

            if replacement is not None and replacement.new_pid == pid:
                del self.replacing[index]
                old = self.states.get(replacement.old_pid)

                if replacement.announced is None and old is not None:
                    old.replaced = False
                    self.start_failures[index] = self.start_failures.get(index, 0) + 1

                    if oom_killed:
                        self.report_oom_kill(
                            index,
                            f"worker {self.worker_name(index)} "
                            f"replacement (pid {pid}) was killed by the kernel "
                            f"for memory before it was ready; pid {old.pid} keeps serving",
                            ended,
                        )
                        continue

                    self.emit(
                        "worker.exited",
                        "error",
                        f"worker {self.worker_name(index)} replacement (pid {pid}) exited with "
                        f"{describe(status)} before it was ready; pid {old.pid} keeps serving",
                        group=self.group_of(index).name,
                        reason="start_failed",
                        data=ended,
                    )
                    continue

            # A worker that dies at once, again and again, is a release that
            # cannot start (a failing factory or hook): give up rather than
            # fork it forever. One killed for not reporting within the start
            # timeout failed to start however long it took (issue 1128).

            timed_out = gone is not None and gone.start_kill_at is not None

            if status != 0 and (
                timed_out or time.monotonic() - spawned_at < STARTUP_WINDOW_SECONDS
            ):
                self.start_failures[index] = self.start_failures.get(index, 0) + 1

                if self.start_failures[index] >= MAX_START_FAILURES:
                    group = self.group_of(index)

                    # ADR 0033: the release is ready without an optional
                    # group, so its worker is given up and the index left
                    # for a scale-out to try again, while the others serve.

                    if group.optional:
                        self.start_failures[index] = 0
                        self.starting.discard(index)
                        self.routed[index] = None
                        self.retired.add(index)
                        self.emit(
                            "worker.oom_killed" if oom_killed else "worker.exited",
                            "error",
                            f"worker {self.worker_name(index)} (pid {pid}) "
                            f"of the optional group {group.name} "
                            f"failed {MAX_START_FAILURES} times at start, last with "
                            f"{describe(status)}; it is given up",
                            group=group.name,
                            reason="oom_killed" if oom_killed else "start_failed",
                            data=ended,
                        )
                        self.announce()
                        continue

                    if oom_killed:
                        self.report_oom_kill(
                            index,
                            f"worker {self.worker_name(index)} (pid {pid}) "
                            "was killed by the kernel for memory",
                            ended,
                        )

                    log(
                        f"worker {self.worker_name(index)} "
                        f"failed {MAX_START_FAILURES} times at start, "
                        f"last with {describe(status)}; stopping"
                    )
                    self.failed = True
                    self.stopping = True
                    continue
            else:
                self.start_failures[index] = 0

            # Issue 1128: the worker leaves routing until the one started in
            # its place has reported, on a socket of its own.

            if self.routed.get(index) is not None:
                self.routed[index] = None
                self.announce()

            if oom_killed:
                self.report_oom_kill(
                    index,
                    f"worker {self.worker_name(index)} (pid {pid}) "
                    "was killed by the kernel for memory, restarting",
                    ended,
                )
            elif timed_out:
                self.emit(
                    "worker.exited",
                    "error",
                    f"worker {self.worker_name(index)} (pid {pid}) did not report within "
                    f"the start timeout of {self.start_timeout_of(index):g} s, restarting",
                    group=self.group_of(index).name,
                    reason="start_failed",
                    data=ended,
                )
            else:
                self.emit(
                    "worker.exited",
                    "warning",
                    f"worker {self.worker_name(index)} (pid {pid}) "
                    f"exited with {describe(status)}, restarting",
                    group=self.group_of(index).name,
                    reason="crashed",
                    data=ended,
                )

            self.restart_after[index] = time.monotonic() + RESTART_DELAY_SECONDS

    def remove_socket(self, path: str) -> None:
        """Remove the socket file of a worker that has exited (issue 987).

        A worker never removes its own, and a replacement listens on a
        path of the next generation, so the file of each worker replaced
        would stay until the host stops. It is left when the path is in
        use again: by a worker that listens on it, or as the second name
        of another worker's socket, which the edge connects to.
        """

        if self.tcp_base_port is not None:
            return

        if any(state.path == path for state in self.states.values()):
            return

        if any(alias == path for alias, _path in self.aliases.values()):
            return

        with contextlib.suppress(OSError):
            os.unlink(path)

    def took_oom_kill(self, status: int) -> bool:
        """Say whether a worker's exit is one of the kernel's kills for memory.

        Section 13.9: a SIGKILL the host did not send, while the cgroup
        counts more kills than have been put down to a worker, is the
        kernel's. Each exit uses up one kill, so workers killed together
        are each reported, whichever is reaped first.
        """

        if not os.WIFSIGNALED(status) or os.WTERMSIG(status) != signal.SIGKILL:
            return False

        kills = oom_kills(self.cgroup)

        if kills is None or self.oom_kills is None or kills <= self.oom_kills:
            return False

        self.oom_kills += 1
        return True

    def report_oom_kill(self, index: int, message: str, data: dict[str, Any]) -> None:
        """Raise the event for a worker the kernel killed for memory."""

        self.emit(
            "worker.oom_killed",
            "error",
            message,
            group=self.group_of(index).name,
            reason="oom_killed",
            data=data,
        )

    def restart_due(self) -> None:
        """Start again, once their delay has passed, the workers that exited.

        Issue 1128: a worker started again after a crash listens on a
        socket of the next generation and enters routing at its first
        status report, as a replacement does, so the edge never sends a
        request to a worker that has not said it serves.
        """

        now = time.monotonic()

        for index, when in list(self.restart_after.items()):
            if when <= now:
                del self.restart_after[index]
                self.generation[index] = self.generation.get(index, 0) + 1
                self.starting.add(index)
                self.spawn(index, replacing=True)

    def adopt_orphans(self, index: int, pid: int) -> None:
        """Take charge of what a worker that has just gone left running.

        Section 6.10: with the host a subreaper, the worker's children are
        the host's children now. Each gets the shutdown timeout to finish
        on its own, is then told to stop, and is killed after as long again.
        """

        if not self.subreaper:
            return

        left = sorted(children_of(os.getpid()) - set(self.workers) - set(self.orphans))

        if not left:
            return

        now = time.monotonic()

        for child in left:
            self.orphans[child] = Orphan(child, index, now + self.shutdown_timeout)

        pids = ", ".join(str(child) for child in left)
        log(
            f"worker {self.worker_name(index)} (pid {pid}) "
            f"left pid{'s' if len(left) != 1 else ''} {pids} running; "
            f"stopping {'them' if len(left) != 1 else 'it'} in {self.shutdown_timeout:g} s "
            f"unless {'they' if len(left) != 1 else 'it'} exit{'' if len(left) != 1 else 's'} first"
        )

    def advance_orphans(self, now: float) -> None:
        """Stop the processes dead workers left behind once their time is up."""

        for orphan in list(self.orphans.values()):
            if not orphan.terminated and now >= orphan.terminate_at:
                orphan.terminated = True
                orphan.kill_at = now + self.shutdown_timeout
                self.signal(orphan.pid, signal.SIGTERM)

            if orphan.kill_at is not None and not orphan.killed and now >= orphan.kill_at:
                orphan.killed = True
                log(
                    f"pid {orphan.pid}, left by worker {self.worker_name(orphan.left_by)}"
                    ", did not stop, killing"
                )
                self.signal(orphan.pid, signal.SIGKILL)

    def stop_orphans(self) -> None:
        """Stop and collect whatever the workers left running, as the host stops.

        Section 2.4: nothing of a release outlives its host. The leftovers
        get the shutdown timeout to stop before they are killed, and the
        pipes they inherited close with them, so relaying the workers'
        last output does not wait on them.
        """

        left = children_of(os.getpid()) - set(self.workers)

        if not left:
            self.orphans.clear()
            return

        for pid in left:
            self.signal(pid, signal.SIGTERM)

        # Reap whatever stops within the grace period.

        deadline = time.monotonic() + self.shutdown_timeout

        while left and time.monotonic() < deadline:
            try:
                pid, _status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                left.clear()
                break

            if pid == 0:
                time.sleep(0.05)
                continue

            left.discard(pid)

        # Whatever is left is killed and reaped.

        for pid in sorted(left):
            log(f"pid {pid}, left by a worker, did not stop, killing")

            try:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            except (ProcessLookupError, ChildProcessError):
                pass

        self.orphans.clear()

    def stop_budget(self) -> float:
        """Return how long a worker told to stop may take before it is killed.

        That is the WebSockets' grace, the shutdown timeout, then the
        exit grace for the worker's shutdown work.
        """

        return self.websocket_drain_grace + self.shutdown_timeout + self.exit_grace

    def time_to_stop(self) -> float:
        """Return how long the workers have to stop, in seconds.

        Their stop budget, or less when a shutdown with a budget of its
        own has said when it wants them gone (section 13.3).
        """

        budget = self.stop_budget()

        try:
            with open(os.path.join(self.files_dir, STOP_BY_FILE)) as stop_by:
                left = int(stop_by.read()) / 1000 - time.time()
        except (OSError, ValueError):
            return budget

        return max(0.0, min(left, budget))

    def tell_workers_time_left(self, left: float) -> None:
        """Tell every worker how long it has, without waiting for an answer.

        Sent before the signal: the worker's control thread takes it
        without the interpreter, and its wait for requests looks at it
        every few milliseconds, so it stops waiting in time to leave the
        exit grace for its shutdown work.
        """

        message = {"op": "stop_within", "args": {"ms": int(left * 1000)}}
        line = json.dumps(message).encode() + b"\n"

        for control in self.control_sockets.values():
            try:
                control.sendall(line)
            except OSError:
                pass

    def terminate_all(self) -> None:
        """Stop every worker: SIGTERM, the time it has, then SIGKILL.

        A worker that was being replaced and had been told to stop before
        the host was keeps the time it was given then, where that is
        less (issue 1347): one found stalled is killed a moment after,
        whatever the shutdown timeout, since nothing it holds can finish
        and it cannot answer the signal.
        """

        left = self.time_to_stop()

        if left < self.stop_budget():
            self.tell_workers_time_left(left)

        for pid in self.workers:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass

        # Reap whatever exits within the grace period.

        deadline = time.monotonic() + left

        while self.workers and time.monotonic() < deadline:
            for replacement in self.replacing.values():
                if replacement.old_pid in self.workers:
                    self.kill_if_due(replacement, time.monotonic())

            try:
                pid, status = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                self.workers.clear()
                break

            if pid == 0:
                time.sleep(0.05)
                continue

            index = self.workers.pop(pid, None)

            # A worker that stops as it should exits with status 0; one
            # that does not may have lost the requests it was finishing.

            if index is not None and status != 0:
                log(f"worker {self.worker_name(index)} (pid {pid}) exited with {describe(status)}")

        # Whatever is left is killed and reaped.

        for pid in list(self.workers):
            log(f"worker pid {pid} did not stop, killing")

            try:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            except (ProcessLookupError, ChildProcessError):
                pass

        self.workers.clear()
        self.stop_orphans()

        if self.tcp_base_port is None:
            paths = {self.socket_path(index) for index in range(self.worker_count)}
            paths.update(state.path for state in self.states.values())
            paths.update(alias for alias, _path in self.aliases.values())

            for path in paths:
                try:
                    os.unlink(path)
                except OSError:
                    pass

        self.drop_supervisor()

        if self.control_listener is not None:
            self.control_listener.close()

            try:
                os.unlink(self.control_path or "")
            except OSError:
                pass

        # The relay's connection stays open until this process exits, so
        # the relay sees the host gone only after the workers are.

        if self.output_listener is not None:
            self.output_listener.close()

            try:
                os.unlink(self.output_path or "")
            except OSError:
                pass


def raise_oom_score(path: str = "/proc/self/oom_score_adj") -> None:
    """Make this worker the kernel's first choice when memory runs out.

    Section 7.7 (issue 624): a worker the kernel kills is replaced by its
    host, where a host, a relay, the edge, the daemon or another service
    on the machine would not be. Raising the score needs no privilege; a
    score already higher, as an operator may set, is kept. Linux only.
    """

    try:
        with open(path) as current:
            score = int(current.read())

        if score < WORKER_OOM_SCORE_ADJ:
            with open(path, "w") as raised:
                raised.write(str(WORKER_OOM_SCORE_ADJ))
    except (OSError, ValueError):
        pass


def oom_kills(cgroup: str | None) -> int | None:
    """Read the kernel's count of the cgroup's processes killed for memory."""

    if cgroup is None:
        return None

    try:
        with open(os.path.join(cgroup, "memory.events")) as events:
            for line in events:
                name, _, count = line.partition(" ")

                if name == "oom_kill":
                    return int(count)
    except (OSError, ValueError):
        pass

    return None


def memory_left(cgroup: str | None) -> int | None:
    """Read what is left under the cgroup's memory limit, or None with no limit.

    Inactive file pages count as free, since the kernel reclaims those
    before it kills anything.
    """

    if cgroup is None:
        return None

    try:
        with open(os.path.join(cgroup, "memory.max")) as limit_file:
            limit = int(limit_file.read())

        with open(os.path.join(cgroup, "memory.current")) as current_file:
            current = int(current_file.read())

        inactive = 0

        with open(os.path.join(cgroup, "memory.stat")) as stat:
            for line in stat:
                name, _, count = line.partition(" ")

                if name == "inactive_file":
                    inactive = int(count)
    except (OSError, ValueError):
        return None

    return limit - max(current - inactive, 0)


def format_size(size: int) -> str:
    """Write a size in the largest unit that keeps a digit, as 1.5GB or 800MB."""

    value = float(size)

    for unit in ("B", "KB", "MB", "GB"):
        if value < 1024 or unit == "GB":
            return f"{value:.0f}{unit}" if unit == "B" or value >= 10 else f"{value:.1f}{unit}"

        value /= 1024

    return f"{size}B"


def malloc_trim() -> bool:
    """Return heap memory to the system on glibc; false where there is no malloc_trim."""

    try:
        import ctypes

        libc = ctypes.CDLL("libc.so.6")
        return bool(libc.malloc_trim(0))
    except (OSError, AttributeError):
        return False


# Section 6.10: the prctl(2) option that makes orphaned descendants
# reparent to this process rather than to init.

PR_SET_CHILD_SUBREAPER = 36


def become_subreaper() -> bool:
    """Make orphaned descendants reparent to this process, on Linux.

    Section 6.10: a worker's children that outlive it come to the host
    rather than to init, so the host can stop and collect them. Returns
    whether it took, which it never does outside Linux, where the C
    library has no prctl.
    """

    try:
        import ctypes

        libc = ctypes.CDLL(None, use_errno=True)
        return int(libc.prctl(PR_SET_CHILD_SUBREAPER, ctypes.c_ulong(1), 0, 0, 0)) == 0
    except (OSError, AttributeError):
        return False


def children_of(pid: int) -> set[int]:
    """Return the pids whose parent is `pid` now, read from /proc.

    Empty where there is no /proc, which is everywhere but Linux.
    """

    parent = str(pid).encode()
    children: set[int] = set()

    try:
        entries = os.listdir("/proc")
    except OSError:
        return children

    for entry in entries:
        if not entry.isdigit():
            continue

        try:
            with open(f"/proc/{entry}/stat", "rb") as handle:
                stat = handle.read()
        except OSError:
            continue

        # The command name may hold spaces and parentheses, so the fields
        # are read after its closing parenthesis: the state, then the
        # parent's pid.

        fields = stat[stat.rfind(b")") + 1 :].split()

        if len(fields) > 1 and fields[1] == parent:
            children.add(int(entry))

    return children


def exit_fields(status: int) -> dict[str, Any]:
    """Return a waitpid status as the fields of an event: the exit status or the signal."""

    if os.WIFEXITED(status):
        return {"exit_status": os.WEXITSTATUS(status)}
    if os.WIFSIGNALED(status):
        return {"signal": signal.Signals(os.WTERMSIG(status)).name}
    return {}


def describe(status: int) -> str:
    """Describe a waitpid status in words."""

    if os.WIFEXITED(status):
        return f"status {os.WEXITSTATUS(status)}"
    if os.WIFSIGNALED(status):
        return f"signal {signal.Signals(os.WTERMSIG(status)).name}"
    return f"status {status}"


def place(frames: list[dict[str, Any]]) -> str:
    """Say where a stack is, by its three innermost frames, as an event's message does."""

    return ", called from ".join(
        f"{os.path.basename(frame['file'])} line {frame['line']} in {frame['function']}"
        for frame in frames[-3:][::-1]
    )


def stack_text(frames: list[dict[str, Any]]) -> str:
    """Write a stack as a traceback does, outermost first, keeping the innermost frames."""

    lines = []

    if len(frames) > STACK_FRAMES:
        lines.append(f"  ... {len(frames) - STACK_FRAMES} outer frames not shown")

    for frame in frames[-STACK_FRAMES:]:
        lines.append(f'  File "{frame["file"]}", line {frame["line"]}, in {frame["function"]}')

        if frame.get("text"):
            lines.append(f"    {str(frame['text']).strip()}")

    return "\n".join(lines)


def evidence_thread(thread: dict[str, Any]) -> dict[str, Any]:
    """Give a thread of a worker's stacks as a capture's evidence has it (issue 706)."""

    request = thread.get("request") or {}
    return {
        "name": str(thread.get("name", "")),
        "request_id": str(request.get("request_id") or ""),
        "stack": stack_text(thread.get("frames", [])),
    }


def elapsed_ms(since: float) -> str:
    """Format the time since a monotonic timestamp in whole milliseconds."""

    return f"{(time.monotonic() - since) * 1000:.0f}"


def call_host_hook(hooks: Hooks, hook: str, context: Context) -> bool:
    """Run one of the host's hooks, on_load or pre_fork, and time it.

    When the hooks module defines the hook, its time is logged once it
    returns (issue 846). Returns whether the hook completed, as
    `Hooks.call_logged` does.
    """

    if not hooks.has(hook):
        return True

    started = time.monotonic()

    if not hooks.call_logged(hook, context):
        return False

    log(f"{hook} hook ran in {elapsed_ms(started)} ms")
    return True


def parse_args(argv: list[str] | None) -> argparse.Namespace:
    """Parse the host's command line."""

    parser = argparse.ArgumentParser(
        prog="python -m muru.host",
        description="The host process muructl starts for a release: it imports the application "
        "once and forks its workers.",
    )
    parser.add_argument("--app", required=True, help="application as module:callable")
    parser.add_argument(
        "--name",
        default=None,
        help="the application's name for muru.context(); the entrypoint's module otherwise",
    )
    parser.add_argument(
        "--release", default=None, help="the release's id for muru.context(); dev otherwise"
    )
    parser.add_argument("--socket-dir", required=True, help="directory for the worker sockets")
    parser.add_argument(
        "--files-dir",
        default=None,
        help="directory for the host's regular files; the socket directory otherwise",
    )
    parser.add_argument("--processes", type=int, default=1, help="worker processes to fork")
    parser.add_argument(
        "--interface",
        choices=INTERFACES,
        default="auto",
        help="the interface the entrypoint speaks; auto detects it from the callable",
    )
    parser.add_argument(
        "--reflection",
        action="store_true",
        help="serve gRPC server reflection for the registered services",
    )
    parser.add_argument(
        "--factory",
        action="store_true",
        help="the entrypoint is a factory returning the application",
    )
    parser.add_argument(
        "--factory-phase",
        choices=FACTORY_PHASES,
        default="worker",
        help="call the factory in each worker after post_fork, or once in the host",
    )
    parser.add_argument("--threads", type=int, default=4, help="application threads per worker")
    parser.add_argument(
        "--sync-threads",
        type=int,
        default=8,
        help="threads for synchronous code called from an ASGI application",
    )
    parser.add_argument(
        "--loop",
        choices=_asgi.EVENT_LOOPS,
        default="asyncio",
        help="the event loop ASGI and gRPC applications run on; uvloop must be installed",
    )
    parser.add_argument(
        "--concurrency",
        type=int,
        default=1000,
        help="requests an ASGI worker's event loop takes at once",
    )
    parser.add_argument(
        "--preload",
        choices=PRELOAD_MODES,
        default="auto",
        help="import in the host before forking: auto (with the import check), true or false",
    )
    parser.add_argument("--hooks", default=None, help="module providing the lifecycle hooks")
    parser.add_argument(
        "--preload-module",
        dest="preload_modules",
        action="append",
        default=[],
        help="a module to import after the entrypoint and mounts; repeatable",
    )
    parser.add_argument(
        "--single",
        action="store_true",
        help="serve in this process with one thread and no fork, for debuggers",
    )
    parser.add_argument(
        "--tcp-base-port",
        type=int,
        default=None,
        help="listen on loopback TCP ports from this one instead of Unix sockets (experiments)",
    )
    parser.add_argument(
        "--preload-gc-collect",
        action="store_true",
        help="run one full collection after preload",
    )
    parser.add_argument(
        "--detach",
        action="store_true",
        help="keep running when the parent goes away, for a daemon that re-adopts hosts",
    )
    parser.add_argument(
        "--hold-before-fork",
        action="store_true",
        help="once preloaded, wait for fork on standard input before forking workers",
    )
    parser.add_argument(
        "--output-socket",
        default=None,
        metavar="PATH",
        help="the Unix socket to listen on for the release's log relay",
    )
    parser.add_argument(
        "--output-fd",
        type=int,
        default=None,
        metavar="FD",
        help="the read end of the pipe standard output and error go to, kept for the relay",
    )
    parser.add_argument(
        "--group",
        action="append",
        default=[],
        type=Group.parse,
        metavar="NAME=PROCESSES,THREADS,SYNC_THREADS,CONCURRENCY",
        help="a named worker group beside the default one",
    )
    parser.add_argument(
        "--optional-group",
        action="append",
        default=[],
        metavar="NAME",
        help="a group the release is ready without; its workers join as each listens",
    )
    parser.add_argument(
        "--handoff",
        choices=HANDOFFS,
        default=None,
        help="the interface the default mount's requests may be handed to",
    )
    parser.add_argument(
        "--sendfile",
        type=parse_sendfile,
        default=[],
        metavar="JSON",
        help="each mount's path hint roots and second header, by mount name, the default mount's "
        'under ""',
    )
    parser.add_argument(
        "--mount-handoff",
        action="append",
        default=[],
        type=parse_mount_handoff,
        metavar="NAME=INTERFACE",
        help="the interface a named mount's requests may be handed to",
    )
    parser.add_argument(
        "--group-mounts",
        action="append",
        default=[],
        type=parse_group_mounts,
        metavar="NAME=MOUNT,...",
        help="the named mounts a group's workers serve beside the default; every mount without",
    )
    parser.add_argument(
        "--group-timeouts",
        action="append",
        default=[],
        type=parse_group_timeouts,
        metavar="NAME=SOFT,HARD,HARD_DRAIN_GRACE,LOOP_STALL,GIL_STALL,START",
        help="a named group's timeouts in seconds, or off; the release's without",
    )
    parser.add_argument(
        "--group-memory",
        action="append",
        default=[],
        type=parse_group_memory,
        metavar="NAME=MEASURE,SOFT_LIMIT,SOFT_FOR,RECLAIM_FIRST,HARD_LIMIT,CHECK_INTERVAL",
        help="a named group's memory policy, limits in bytes or off; the release's without",
    )
    parser.add_argument(
        "--group-recycle",
        action="append",
        default=[],
        type=parse_group_recycle,
        metavar="NAME=MAX_REQUESTS,MAX_LIFETIME",
        help="a named group's max_requests and max_lifetime in seconds, or off; the release's "
        "without",
    )
    parser.add_argument(
        "--group-switch-interval",
        action="append",
        default=[],
        type=parse_group_switch_interval,
        metavar="NAME=MICROSECONDS",
        help="a named group's GIL switch interval; the release's without",
    )
    parser.add_argument(
        "--group-loop",
        action="append",
        default=[],
        type=parse_group_loop,
        metavar="NAME=LOOP",
        help="a named group's event loop, asyncio or uvloop; the release's without",
    )
    parser.add_argument(
        "--mount",
        action="append",
        default=[],
        metavar="NAME=PATH=ENTRYPOINT[=INTERFACE[=RESERVED,MAX[=CONCURRENCY,CONNECTIONS]]]",
        help="a named mount served by another entrypoint at a path, with its own threads "
        "and, for an ASGI mount, its own limits",
    )
    parser.add_argument(
        "--log-level",
        choices=LOG_LEVELS,
        default=None,
        help="the root logger's level; Python's WARNING when not given",
    )
    parser.add_argument(
        "--log-format",
        default=None,
        metavar="FORMAT",
        help="standard, json, or a logging format string for loggers without handlers",
    )
    parser.add_argument(
        "--capture-warnings",
        action="store_true",
        help="route warnings.warn through the py.warnings logger",
    )
    parser.add_argument(
        "--logger",
        action="append",
        default=[],
        type=parse_logger_level,
        metavar="NAME=LEVEL",
        help="a named logger's level",
    )
    parser.add_argument(
        "--warning",
        action="append",
        default=[],
        metavar="FILTER",
        help="a warnings filter in -W syntax, applied in order",
    )
    parser.add_argument(
        "--control",
        default=None,
        metavar="PATH",
        help="the Unix socket the supervisor connects to for worker sockets and events",
    )
    parser.add_argument(
        "--max-requests",
        type=int,
        default=None,
        metavar="N",
        help="replace a worker after this many requests, with jitter",
    )
    parser.add_argument(
        "--max-lifetime",
        type=float,
        default=None,
        metavar="SECONDS",
        help="replace a worker after this long, with jitter",
    )
    parser.add_argument(
        "--switch-interval",
        type=int,
        default=None,
        metavar="MICROSECONDS",
        help="the GIL switch interval, unless the application sets one; Python's own without",
    )
    parser.add_argument(
        "--max-surge",
        type=int,
        default=1,
        metavar="N",
        help="workers a group may run over its count while workers are swapped",
    )
    parser.add_argument(
        "--max-unavailable",
        type=int,
        default=0,
        metavar="N",
        help="workers a group may run under its count while workers are swapped",
    )
    parser.add_argument(
        "--group-swap",
        action="append",
        default=[],
        type=parse_group_swap,
        metavar="NAME=MAX_SURGE,MAX_UNAVAILABLE",
        help="a named group's max_surge and max_unavailable; the release's without",
    )
    parser.add_argument(
        "--soft-timeout",
        type=float,
        default=None,
        metavar="SECONDS",
        help="interrupt a request that has run this long with muru.RequestTimeout",
    )
    parser.add_argument(
        "--hard-timeout",
        type=float,
        default=None,
        metavar="SECONDS",
        help="replace a worker whose request has run this long",
    )
    parser.add_argument(
        "--hard-drain-grace",
        type=float,
        default=10.0,
        metavar="SECONDS",
        help="how long a replaced worker gets to finish its other requests",
    )
    parser.add_argument(
        "--loop-stall-timeout",
        type=float,
        default=10.0,
        metavar="SECONDS",
        help="replace an ASGI worker whose event loop has not run for this long",
    )
    parser.add_argument(
        "--gil-stall-timeout",
        type=float,
        default=30.0,
        metavar="SECONDS",
        help="replace a worker in which no thread has run Python for this long, or that "
        "has not reported for this long",
    )
    parser.add_argument(
        "--start-timeout",
        type=float,
        default=120.0,
        metavar="SECONDS",
        help="kill a worker that has not reported within this long of its fork",
    )
    parser.add_argument(
        "--shutdown-timeout",
        type=float,
        default=5.0,
        metavar="SECONDS",
        help="how long a worker told to stop gets before it is killed, after its WebSockets close",
    )
    parser.add_argument(
        "--websocket-drain-grace",
        type=float,
        default=0.0,
        metavar="SECONDS",
        help="how long a worker told to stop keeps its open WebSockets before closing them",
    )
    parser.add_argument(
        "--exit-grace",
        type=float,
        default=2.0,
        metavar="SECONDS",
        help="how long a worker has for its shutdown work once its requests have had theirs",
    )
    parser.add_argument(
        "--memory-measure",
        choices=("uss", "pss", "rss"),
        default="uss",
        help="what the memory limits measure",
    )
    parser.add_argument(
        "--memory-soft-limit",
        type=int,
        default=None,
        metavar="BYTES",
        help="over this for --memory-soft-for, a worker reclaims and then is replaced",
    )
    parser.add_argument(
        "--memory-soft-for",
        type=float,
        default=120.0,
        metavar="SECONDS",
        help="how long a worker may stay over the soft limit",
    )
    parser.add_argument(
        "--memory-reclaim-first",
        choices=("true", "false"),
        default="true",
        help="collect garbage and trim the heap before replacing over the soft limit",
    )
    parser.add_argument(
        "--memory-hard-limit",
        type=int,
        default=None,
        metavar="BYTES",
        help="over this a worker leaves routing at once and is replaced",
    )
    parser.add_argument(
        "--memory-check-interval",
        type=float,
        default=5.0,
        metavar="SECONDS",
        help="how often a worker measures its memory",
    )
    parser.add_argument(
        "--cgroup",
        default=None,
        metavar="DIR",
        help="the cgroup the workers run in: what is left under its memory.max decides whether a "
        "worker replaced for memory stops first, and its memory.events counts kills for memory",
    )
    return parser.parse_args(argv)


def note_worker_loaded(ms: float) -> None:
    """Tell the runtime how long the worker took to load the application, for its reports."""

    try:
        from muru import _native

        _native.worker_loaded(ms)
    except (ImportError, AttributeError):
        pass


def imports_summary() -> dict[str, Any] | None:
    """Return the headline figures of the load's import report, when there is one."""

    module = sys.modules.get("muru._lazy_imports")
    summary: dict[str, Any] | None = module.summary() if module is not None else None
    return summary


def imports_report() -> str | None:
    """Take the import report this process's load made, as JSON, when import_report is on.

    The host keeps it as one string, which the garbage collector never
    walks, so the workers it forks share its pages rather than copying
    them as a collection touches the objects of a parsed document.
    """

    module = sys.modules.get("muru._lazy_imports")
    report: str | None = module.take_payload() if module is not None else None
    return report


def carry_imports(run_dir: str) -> None:
    """Leave the load's import report among the host's files, for the host started again."""

    report = imports_report()

    if report is None:
        return

    try:
        os.makedirs(run_dir, exist_ok=True)

        with open(os.path.join(run_dir, IMPORTS_FILE), "w", encoding="utf-8") as file:
            file.write(report)
    except OSError as error:
        log(f"the import report could not be kept for the per-worker imports: {error}")


def carried_imports(run_dir: str) -> str | None:
    """Take the import report a host that fell back left among its files, if any."""

    path = os.path.join(run_dir, IMPORTS_FILE)

    try:
        with open(path, encoding="utf-8") as file:
            report = file.read()
    except OSError:
        return None
    finally:
        with contextlib.suppress(OSError):
            os.unlink(path)

    return report or None


def parse_logger_level(text: str) -> tuple[str, str]:
    """Parse NAME=LEVEL for --logger."""

    name, separator, level = text.partition("=")

    if not separator or not name or level not in LOG_LEVELS:
        raise argparse.ArgumentTypeError(
            f"{text!r} is not NAME=LEVEL with a level of {', '.join(LOG_LEVELS)}"
        )

    return name, level


def without_preload(argv: list[str]) -> list[str]:
    """Return the arguments with any --preload option removed."""

    kept: list[str] = []
    skip = False

    for argument in argv:
        if skip:
            skip = False
            continue

        if argument == "--preload":
            skip = True
            continue

        if argument.startswith("--preload="):
            continue
        kept.append(argument)

    return kept


# The instrumentation modules of the load in progress, and its context,
# so a stop during the load runs their load_finished (issue 673).

_loading: tuple[Instruments, Context] | None = None


def main(argv: list[str] | None = None) -> int:
    """Run the host: preload, fork, supervise.

    The host's signals are taken first (issue 673), so a stop while the
    application loads ends the host cleanly: the load unwinds, the
    instrumentation modules hear it was stopped, and the host says so.
    """

    _signals.start_host()

    try:
        return _main(argv)
    except _signals.Stopped as stopped:
        log(f"received {stopped.name} while loading, stopping")

        if _loading is not None:
            instruments, context = _loading
            instruments.finished(context, _instrumentation.STOPPED)

        return 0


def _main(argv: list[str] | None) -> int:
    # The host's start: everything main() does, inside its handling of a
    # stop.

    global _loading

    arguments = list(sys.argv[1:] if argv is None else argv)
    args = parse_args(arguments)

    # Section 11.3: what Python writes in the host is tagged as the host's,
    # from before anything of the application or a logging handler holds
    # the streams.

    tag_host_streams()

    if args.processes < 1:
        print("--processes must be at least 1", file=sys.stderr)
        return 2

    # Section 6.15: the instrumentation list leaves the environment before
    # anything else is imported, so the application never sees it.

    try:
        instrumentation = Entry.take()
    except ValueError as error:
        print(f"cannot read the instrumentation list: {error}", file=sys.stderr)
        return 2

    # Issue 852: the host is no worker, whatever it inherited.

    os.environ.pop(WORKER_ID_VARIABLE, None)

    context = Context(
        app=args.name or app_name(args.app),
        release=args.release or "dev",
        process_model=process_model(args.threads),
        development=is_development(),
    )
    set_context(context)
    release = Release(
        args.app,
        args.hooks,
        context,
        threads=args.threads,
        interface=args.interface,
        factory=args.factory,
        factory_phase=args.factory_phase,
        instruments=Instruments(instrumentation),
        preload_modules=args.preload_modules,
    )

    try:
        mounts = [Mount.parse(text, context, args.threads) for text in args.mount]
    except argparse.ArgumentTypeError as error:
        print(f"--mount: {error}", file=sys.stderr)
        return 2

    mount_handoffs = dict(args.mount_handoff)
    mounts = [
        replace(
            mount,
            handoff=mount_handoffs[mount.name][0],
            handoff_threads=mount_handoffs[mount.name][1],
        )
        if mount.name in mount_handoffs
        else mount
        for mount in mounts
    ]

    # Section 11.4: the logging defaults are in place before anything of
    # the application is imported, and the workers inherit them.

    muru_logging._install(
        args.log_level,
        args.log_format,
        args.capture_warnings,
        dict(args.logger),
        args.warning,
    )

    for refused in muru_logging._refused_filters:
        log(f"warnings filter {refused} was not applied")

    # Section 6.2 step 1: no collections during preload.

    gc.disable()
    loaded_ms = 0.0
    interval_before_load: int | None = None

    if args.preload != "false":
        started = time.monotonic()

        # Section 6.4: the release's switch interval is in force before
        # anything of the application is imported, and what is in force is
        # kept, so that a worker can tell one the application set.

        if args.switch_interval is not None:
            set_switch_interval(args.switch_interval)

        interval_before_load = switch_interval()

        # Section 6.15: the instrumentation modules are in place before the
        # import check takes its baseline and before anything of the
        # application is imported.

        instruments = release.instruments
        _loading = (instruments, context)

        try:
            instruments.load(context)
        except InstrumentationError as error:
            log(str(error))
            instruments.finished(context, _instrumentation.FAILED)
            return 1

        modules = [entry.module for entry in instruments.entries]

        with preload.ImportRecorder(modules) as recorder:
            try:
                hooks = release.load(recorder, instruments=instruments, context=context)

                for mount in mounts:
                    mount.release.load(
                        recorder, instruments=instruments, context=context, mount=mount.name
                    )

                release.load_modules(recorder, instruments=instruments, context=context)
            except Exception as error:
                log(f"cannot load {args.app}: {error.__class__.__name__}: {error}")
                instruments.finished(context, _instrumentation.FAILED)
                return 1

            # Issue 846: the import's line and time come before on_load
            # runs, so the hook's output follows the line saying the
            # application is loaded, and a slow hook is not a slow import.

            log(f"preloaded {args.app} in {elapsed_ms(started)} ms")

            # A preloaded application has settled its interface by now; a
            # per-worker factory settles it in each worker.

            if release.resolved is not None:
                log(f"{args.app} is served as {interface_name(release.resolved)}")

            for mount in mounts:
                if mount.release.resolved is not None:
                    log(
                        f"mount {mount.name}: {mount.release.spec} is served as "
                        f"{interface_name(mount.release.resolved)}"
                    )

            if not call_host_hook(hooks, "on_load", context):
                instruments.finished(context, _instrumentation.FAILED)
                return 1

        # The load's time, for muru_release_load_seconds and the
        # release.loaded event, counts on_load: it is how long the host
        # took until it could fork.

        loaded_ms = (time.monotonic() - started) * 1000.0

        if release.resolved is not None:
            set_context(release.context)

        # Section 6.2: pre_fork runs once, before the import check, so
        # that what it closes is not reported as crossing the fork. With
        # --single nothing forks, so it has no occasion.

        if not args.single and not call_host_hook(hooks, "pre_fork", context):
            instruments.finished(context, _instrumentation.FAILED)
            return 1

        findings = recorder.findings()

        if findings:
            for finding in findings:
                log(f"preload: {finding.describe()}; {finding.advice}")

            if args.preload == "true":
                log("preload is true, so the import check failing stops the release")
                instruments.finished(context, _instrumentation.REFUSED)
                return 1

            log(
                "preload: falling back to per-worker imports, which costs slower worker "
                "replacement and no shared memory; set preload to false to silence this"
            )
            instruments.finished(context, _instrumentation.FALLBACK)
            flush_streams()

            # Section 6.18: the load's import report waits among the
            # host's files for the host started again, which sends it.

            carry_imports(args.files_dir or args.socket_dir)

            # The instrumentation list goes back in the environment, so
            # the host started again gives it to each worker.

            if instrumentation:
                os.environ[Entry.ENVIRONMENT] = Entry.encode(instrumentation)

            os.execv(
                sys.executable,
                [
                    sys.executable,
                    "-m",
                    "muru.host",
                    *without_preload(arguments),
                    "--preload",
                    "false",
                ],
            )

        # Section 6.6: before the gates that run ahead of the first fork,
        # which must not run for a release that cannot start.

        try:
            check_event_loops(args, release, mounts)
        except RuntimeError as error:
            log(f"cannot start: {error}")
            instruments.finished(context, _instrumentation.FAILED)
            return 1

        # Section 6.15: the load is done, after pre_fork and the import
        # check, and before the collection and the first fork.

        instruments.finished(
            context, _instrumentation.SERVE if args.single else _instrumentation.FORK
        )

        if args.preload_gc_collect:
            gc.collect()

    # Section 9.12 (issue 266): the daemon runs the release's before_fork
    # gates now, with the application imported and nothing forked.

    if args.hold_before_fork and not hold_for_gates(args.files_dir or args.socket_dir):
        return 1

    # A socket past the platform's path limit never binds, so the longest
    # a worker's socket can be is checked once here: a named group's,
    # which carries the group's place and never its name.

    longest = os.path.join(args.socket_dir, "worker-99-99-g99.sock")

    if len(longest.encode()) >= SOCKET_PATH_LIMIT:
        log(
            f"the worker socket path {longest} would be {len(longest.encode())} bytes, past "
            f"the {SOCKET_PATH_LIMIT}-byte limit of this platform; give the daemon or "
            "muructl run a shorter run directory"
        )
        return 1

    os.makedirs(args.socket_dir, exist_ok=True)

    if args.max_surge < 0 or args.max_unavailable < 0:
        log("max_surge and max_unavailable must be at least 0")
        return 1

    if args.max_surge + args.max_unavailable == 0:
        log("max_surge and max_unavailable are both 0, so no worker could be replaced")
        return 1

    host = Host(
        release,
        args.socket_dir,
        args.processes,
        args.threads,
        args.tcp_base_port,
        sync_threads=args.sync_threads,
        concurrency=args.concurrency,
        detach=args.detach,
        files_dir=args.files_dir,
        groups=[
            replace(
                group,
                **dict(args.group_timeouts).get(group.name, {}),
                memory=dict(args.group_memory).get(group.name),
                **dict(args.group_recycle).get(group.name, {}),
                **dict(args.group_swap).get(group.name, {}),
                **dict(args.group_switch_interval).get(group.name, {}),
                **dict(args.group_loop).get(group.name, {}),
                optional=group.name in args.optional_group,
                mounts=dict(args.group_mounts).get(group.name, ()),
            )
            for group in args.group
        ],
        mounts=mounts,
        output_socket=args.output_socket,
        output_fd=args.output_fd,
        control=args.control,
        max_requests=args.max_requests,
        max_lifetime=args.max_lifetime,
        switch_interval=args.switch_interval,
        interval_before_load=interval_before_load,
        loop=args.loop,
        max_surge=args.max_surge,
        max_unavailable=args.max_unavailable,
        soft_timeout=args.soft_timeout,
        hard_timeout=args.hard_timeout,
        hard_drain_grace=args.hard_drain_grace,
        shutdown_timeout=args.shutdown_timeout,
        websocket_drain_grace=args.websocket_drain_grace,
        exit_grace=args.exit_grace,
        loop_stall_timeout=args.loop_stall_timeout,
        gil_stall_timeout=args.gil_stall_timeout,
        start_timeout=args.start_timeout,
        memory=MemoryPolicy(
            measure=args.memory_measure,
            soft_limit=args.memory_soft_limit,
            soft_for=args.memory_soft_for,
            reclaim_first=args.memory_reclaim_first == "true",
            hard_limit=args.memory_hard_limit,
            check_interval=args.memory_check_interval,
        ),
        reflection=args.reflection,
        handoff=args.handoff,
        cgroup=args.cgroup,
        sendfile=args.sendfile,
    )

    # Section 6.18: the load's import report, or the one a host that fell
    # back to per-worker imports left, for the supervisor.

    if args.preload != "false":
        host.loaded = {
            "outcome": "serve" if args.single else "fork",
            "ms": round(loaded_ms, 1),
            "imports": imports_summary(),
        }

    host.imports = imports_report() or carried_imports(args.files_dir or args.socket_dir)

    # Section 2.1: the host says which release it is; each worker it
    # forks says so too, with its group and index.

    set_title(f"muru host {context.app}@{context.release}", "muru-host")

    if args.single:
        # Section 13.1: no fork, so a debugger attached to this process sees
        # the application. The hooks run as they would in a worker.

        gc.enable()
        log("serving in this process without forking (--single)")
        return host.worker(0)

    return host.run()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
