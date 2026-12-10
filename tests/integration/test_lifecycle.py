"""Preload modes and lifecycle hooks (design specification sections 6.1 to 6.3)."""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import sysconfig
import time
from collections.abc import Iterator
from pathlib import Path

import pytest
from support import server as support

WORKERS = 2


@pytest.fixture
def hooked() -> Iterator[support.Server]:
    instance = support.start(
        "preload_wsgi:application", workers=WORKERS, args=["--hooks", "hooks_log"]
    )

    try:
        yield instance
    finally:
        instance.stop()


def hook_lines(server: support.Server, name: str) -> list[dict[str, str]]:
    """The fields of each `HOOK name` line, which workers' lines carry after their tag."""

    marker = f"HOOK {name} "
    lines = []

    for line in server.log().splitlines():
        at = line.find(marker)
        if at >= 0:
            lines.append(dict(word.split("=", 1) for word in line[at:].split()[2:]))

    return lines


def import_pids(server: support.Server, count: int) -> set[int]:
    return {json.loads(server.get("/").body)["import_pid"] for _ in range(count)}


def test_hooks_run_in_the_host_and_in_each_worker(hooked: support.Server) -> None:
    host = str(hooked.host_pid())
    for name in ("post_fork", "on_ready"):
        assert hooked.wait_for_log(f"HOOK {name} "), name
    on_load = hook_lines(hooked, "on_load")
    pre_fork = hook_lines(hooked, "pre_fork")
    post_fork = hook_lines(hooked, "post_fork")
    assert [line["pid"] for line in on_load] == [host]
    assert [line["pid"] for line in pre_fork] == [host]
    assert on_load[0]["worker"] == "None"
    assert on_load[0]["app"] == "preload-wsgi"
    assert len(post_fork) == WORKERS
    assert {line["worker"] for line in post_fork} == {"0", "1"}
    assert all(line["pid"] != host for line in post_fork)
    assert len(hook_lines(hooked, "on_ready")) == WORKERS

    # Issue 846: the import's line comes before on_load runs, and each of
    # the host's hooks has its own line once it returns.

    lines = hooked.log().splitlines()

    def first(text: str) -> int:
        return next(at for at, line in enumerate(lines) if text in line)

    order = [
        first("preloaded preload_wsgi:application in "),
        first("HOOK on_load "),
        first("on_load hook ran in "),
        first("HOOK pre_fork "),
        first("pre_fork hook ran in "),
    ]
    assert order == sorted(order), lines

    # Preloaded: every worker runs the application the host imported.

    assert import_pids(hooked, WORKERS * 8) == {int(host)}
    info = json.loads(hooked.get("/").body)
    assert info["worker_id"] in (0, 1)
    assert info["app"] == "preload-wsgi"

    # The workers run this interpreter fresh, so the build decides, not
    # whether an extension re-enabled the GIL in this process.

    free_threaded = sysconfig.get_config_var("Py_GIL_DISABLED") == 1
    assert info["process_model"] == ("free-threaded" if free_threaded else "threaded")


def test_worker_output_is_tagged_with_the_worker(hooked: support.Server) -> None:
    # Section 11.2: a worker's stderr lines carry its index; its stdout
    # lines name the stream as well. What a hook writes in the host is
    # tagged as the host's.

    assert hooked.wait_for_log("HOOK post_fork ")
    log = hooked.log()
    assert any(line.startswith("muru.worker[0]: HOOK post_fork ") for line in log.splitlines())
    assert any(line.startswith("muru.worker[1]: HOOK post_fork ") for line in log.splitlines())
    host = f"muru.host[{hooked.host_pid()}]: HOOK on_load "
    assert any(line.startswith(host) for line in log.splitlines())
    hooked.mark_log()
    assert hooked.get("/print").status == 200
    assert hooked.wait_for_log(".stdout: printed by the application")


def test_what_the_import_writes_in_the_host_is_tagged_with_the_host(tmp_path: Path) -> None:
    # Section 11.3: under preload the import runs in the host, and what
    # it writes is tagged as a worker's is, standard output by name,
    # without a second tag on the host's own lines.

    (tmp_path / "noisy_wsgi.py").write_text(
        "import sys\n"
        "print('to standard output')\n"
        "print('to standard error', file=sys.stderr)\n"
        "def application(environ, start_response):\n"
        "    start_response('200 OK', [])\n"
        "    return [b'']\n"
    )
    server = support.start("noisy_wsgi:application", workers=1, chdir=tmp_path)

    try:
        tag = f"muru.host[{server.host_pid()}]"
        lines = server.log().splitlines()
        assert f"{tag}.stdout: to standard output" in lines
        assert f"{tag}: to standard error" in lines
        assert any(line.startswith(f"{tag}: preloaded noisy_wsgi") for line in lines)
        assert not any(f"{tag}: {tag}" in line for line in lines)
    finally:
        server.stop()


def test_sigusr1_runs_on_reopen_logs(hooked: support.Server) -> None:
    assert hooked.wait_for_log("HOOK on_ready ")
    pid = hooked.worker_pids()[0]
    hooked.mark_log()
    os.kill(pid, signal.SIGUSR1)
    assert hooked.wait_for_log(f"HOOK on_reopen_logs pid={pid} worker=0")
    assert hooked.get("/").status == 200


def test_drain_and_exit_run_on_shutdown(hooked: support.Server) -> None:
    assert hooked.wait_for_log("HOOK on_ready ")
    hooked.stop()
    assert len(hook_lines(hooked, "on_drain")) == WORKERS
    assert len(hook_lines(hooked, "on_exit")) == WORKERS

    for name in ("on_drain", "on_exit"):
        for line in hook_lines(hooked, name):
            assert line["pid"] != str(hooked.host_pid())


def test_unsafe_import_falls_back_to_per_worker_imports() -> None:
    server = support.start(
        "unsafe_import_wsgi:application", workers=WORKERS, args=["--hooks", "hooks_log"]
    )

    try:
        log = server.log()
        assert "preload: the import of unsafe_import_wsgi left a connected socket" in log
        assert "falling back to per-worker imports" in log
        pids = import_pids(server, WORKERS * 8)
        assert pids == set(server.worker_pids().values())
        assert server.host_pid() not in pids

        # on_load and pre_fork ran once in the host before the check, then
        # run again in each worker, before its post_fork.

        for name in ("on_load", "pre_fork"):
            # A worker's lines reach the log through its relay, a moment
            # after the worker has written them.

            deadline = time.monotonic() + 10

            while len(hook_lines(server, name)) < WORKERS + 1 and time.monotonic() < deadline:
                time.sleep(0.05)

            lines = hook_lines(server, name)
            assert lines[0] == {
                "pid": str(server.host_pid()),
                "worker": "None",
                "app": "unsafe-import-wsgi",
            }, name
            assert sorted(line["worker"] for line in lines[1:]) == ["0", "1"], name
    finally:
        server.stop()


def test_preload_true_fails_on_an_unsafe_import() -> None:
    with pytest.raises(RuntimeError) as excinfo:
        support.start("unsafe_import_wsgi:application", args=["--preload", "true"])
    message = str(excinfo.value)
    assert "left a connected socket" in message
    assert "preload is true" in message


def test_what_pre_fork_closes_passes_the_import_check() -> None:
    # Section 6.2: pre_fork runs before the check, so a socket the import
    # left open and pre_fork closes is no finding, even with preload true.

    server = support.start(
        "unsafe_import_wsgi:application",
        workers=WORKERS,
        args=["--preload", "true", "--hooks", "hooks_reopen_socket"],
    )

    try:
        assert "preload:" not in server.log()
        assert import_pids(server, WORKERS * 8) == {server.host_pid()}
    finally:
        server.stop()


def test_preload_false_imports_in_each_worker() -> None:
    server = support.start("preload_wsgi:application", workers=WORKERS, args=["--preload", "false"])

    try:
        assert "preloaded" not in server.log()
        assert import_pids(server, WORKERS * 8) == set(server.worker_pids().values())
    finally:
        server.stop()


INSTRUMENT = """
import json, os, sys


def configure(settings):
    print(f"INSTRUMENT configure {__name__} pid={os.getpid()} {json.dumps(settings)}",
          file=sys.stderr, flush=True)


def before_import(context, target):
    print(f"INSTRUMENT before {__name__} {target.kind}", file=sys.stderr, flush=True)


def load_finished(context, outcome):
    print(f"INSTRUMENT finished {__name__} {outcome}", file=sys.stderr, flush=True)
"""

SEES = """
import json, os


def application(environ, start_response):
    body = json.dumps({"listed": "MURU_INSTRUMENTATION" in os.environ}).encode()
    start_response("200 OK", [("Content-Type", "application/json")])
    return [body]
"""


def test_instrumentation_modules_listed_in_the_project_run_before_the_application(
    tmp_path: Path,
) -> None:
    # Section 6.15: muru.local.toml's module first, then the project's,
    # each configured with its own settings in the host, before the hooks
    # module; the application never sees the list.

    (tmp_path / "local_tool.py").write_text(INSTRUMENT)
    (tmp_path / "project_tool.py").write_text(INSTRUMENT)
    (tmp_path / "sees.py").write_text(SEES)
    shutil.copy(support.FIXTURES / "hooks_log.py", tmp_path)
    (tmp_path / "pyproject.toml").write_text(
        "[tool.muru]\n"
        "entrypoint = 'sees:application'\n"
        "hooks = 'hooks_log'\n\n"
        "[[tool.muru.instrumentation]]\n"
        "module = 'project_tool'\n"
        "settings = { output = 'times.json', top = 5 }\n"
    )
    (tmp_path / "muru.local.toml").write_text("[[instrumentation]]\nmodule = 'local_tool'\n")
    server = support.start(None, chdir=tmp_path, workers=WORKERS)

    try:
        host = server.host_pid()
        lines = [
            line[line.find("INSTRUMENT ") :]
            if "INSTRUMENT " in line
            else line[line.find("HOOK ") :]
            for line in server.log().splitlines()
            if "INSTRUMENT " in line or "HOOK on_load" in line
        ]
        assert lines[:9] == [
            f"INSTRUMENT configure local_tool pid={host} {{}}",
            f'INSTRUMENT configure project_tool pid={host} {{"output": "times.json", "top": 5}}',
            "INSTRUMENT before local_tool hooks",
            "INSTRUMENT before project_tool hooks",
            "INSTRUMENT before local_tool entrypoint",
            "INSTRUMENT before project_tool entrypoint",
            f"HOOK on_load pid={host} worker=None app=sees",
            "INSTRUMENT finished project_tool fork",
            "INSTRUMENT finished local_tool fork",
        ], server.log()
        assert json.loads(server.get("/").body) == {"listed": False}
    finally:
        server.stop()


WRAP_TOOL = """
import os, sys


def wrap_application(context, target, application, interface):
    print(f"WRAP {target.kind} {target.name or '-'} {interface} pid={os.getpid()}",
          file=sys.stderr, flush=True)

    if interface == "wsgi":
        def wrapped(environ, start_response):
            def starting(status, headers, exc_info=None):
                return start_response(status, [*headers, ("X-Wrapped", "wsgi")], exc_info)

            return application(environ, starting)

        return wrapped

    async def wrapped_asgi(scope, receive, send):
        if scope["type"] == "lifespan":
            print("WRAP lifespan", file=sys.stderr, flush=True)
            return await application(scope, receive, send)

        async def sending(message):
            if message["type"] == "http.response.start":
                headers = [*message.get("headers", []), (b"x-wrapped", b"asgi")]
                message = {**message, "headers": headers}

            await send(message)

        return await application(scope, receive, sending)

    return wrapped_asgi


def load_finished(context, outcome):
    print(f"WRAP load_finished {outcome} pid={os.getpid()}", file=sys.stderr, flush=True)
"""

WRAPPED_APP = """
def make():
    def application(environ, start_response):
        start_response("200 OK", [("Content-Type", "text/plain")])
        return [b"plain"]

    return application


async def api(scope, receive, send):
    if scope["type"] == "lifespan":
        while True:
            message = await receive()

            if message["type"] == "lifespan.startup":
                await send({"type": "lifespan.startup.complete"})
            else:
                await send({"type": "lifespan.shutdown.complete"})
                return

    await send({"type": "http.response.start", "status": 200, "headers": []})
    await send({"type": "http.response.body", "body": b"api"})
"""


def wrap_lines(server: support.Server) -> list[str]:
    return [line[line.find("WRAP ") :] for line in server.log().splitlines() if "WRAP " in line]


def test_wrap_application_wraps_every_entry_point_in_each_worker(tmp_path: Path) -> None:
    # Section 6.15: a host-phase factory and an ASGI mount, preloaded,
    # then a worker-phase factory imported in each worker; each entry
    # point's application is wrapped in the worker, lifespan included.

    (tmp_path / "wrap_tool.py").write_text(WRAP_TOOL)
    (tmp_path / "wrapped_app.py").write_text(WRAPPED_APP)
    project = (
        "[tool.muru]\nentrypoint = 'wrapped_app:make'\nfactory = true\n"
        "factory_phase = '{phase}'\npreload = '{preload}'\n{mount}"
        "[[tool.muru.instrumentation]]\nmodule = 'wrap_tool'\n"
    )
    mount = (
        "[tool.muru.mounts.api]\npath = '/api'\nentrypoint = 'wrapped_app:api'\n"
        "interface = 'asgi'\n"
    )
    (tmp_path / "pyproject.toml").write_text(
        project.format(phase="host", preload="auto", mount=mount)
    )
    server = support.start(None, chdir=tmp_path, workers=WORKERS)

    try:
        assert server.get("/").header("X-Wrapped") == "wsgi"
        assert server.get("/api/").header("X-Wrapped") == "asgi"
        workers = {f"pid={pid}" for pid in server.worker_pids().values()}

        # A worker's lines can reach the log after it is ready and has
        # answered (issue 1285), so they are waited for: each worker's
        # last is that of its lifespan.

        waited = time.monotonic() + 5

        while wrap_lines(server).count("WRAP lifespan") < WORKERS and time.monotonic() < waited:
            time.sleep(0.02)

        lines = wrap_lines(server)
        entrypoints = [line for line in lines if line.startswith("WRAP entrypoint - wsgi")]
        mounts = [line for line in lines if line.startswith("WRAP mount api asgi")]
        assert {line.split()[-1] for line in entrypoints} == workers, lines
        assert {line.split()[-1] for line in mounts} == workers, lines
        assert lines.count("WRAP lifespan") == WORKERS, lines
        assert lines[0] == f"WRAP load_finished fork pid={server.host_pid()}", lines
    finally:
        server.stop()

    (tmp_path / "pyproject.toml").write_text(
        project.format(phase="worker", preload="false", mount="")
    )
    server = support.start(None, chdir=tmp_path, workers=1)

    try:
        assert server.get("/").header("X-Wrapped") == "wsgi"
        worker = server.worker_pids()[0]

        # The worker imports on its first request, and its lines can reach
        # the log after the response does (issue 904).

        assert server.wait_for_log("WRAP entrypoint - wsgi")
        assert wrap_lines(server) == [
            f"WRAP load_finished serve pid={worker}",
            f"WRAP entrypoint - wsgi pid={worker}",
        ]
    finally:
        server.stop()


def test_failing_on_load_hook_stops_the_host(tmp_path: os.PathLike[str]) -> None:
    with pytest.raises(RuntimeError) as excinfo:
        support.start("preload_wsgi:application", args=["--hooks", "hooks_failing_load"])
    assert "the on_load hook failed" in str(excinfo.value)
    assert "load-boom" in str(excinfo.value)


LINGERING_TOOL = """
import threading

STOP = threading.Event()


def sample():
    STOP.wait()


def load_started(context):
    threading.Thread(target=sample, name="lingering-sampler", daemon=True).start()
"""


def test_the_warning_before_a_fork_names_an_instrumentation_modules_thread(
    tmp_path: Path,
) -> None:
    # Issue 1065: a tool that does not stop the thread it started in
    # load_started forks every worker with it running, and the warning
    # says it is the tool's to stop, not the application's to move.

    (tmp_path / "lingering_tool.py").write_text(LINGERING_TOOL)
    shutil.copy(support.FIXTURES / "plain_wsgi.py", tmp_path)
    (tmp_path / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'plain_wsgi:application'\n\n"
        "[[tool.muru.instrumentation]]\nmodule = 'lingering_tool'\n"
    )
    server = support.start(None, chdir=tmp_path, workers=1)

    try:
        assert (
            "forking worker 0 while 1 other thread is running; it does not exist in the worker: "
            "instrumentation module lingering_tool's thread lingering-sampler should be stopped "
            "in its load_finished, before the fork"
        ) in server.log(), server.log()
        assert "post_fork" not in server.log()
    finally:
        server.stop()


@pytest.mark.parametrize(
    ("hook", "variable"),
    [("on_ready", "MURU_TEST_FAIL_ON_READY"), ("post_fork", "MURU_TEST_FAIL_POST_FORK")],
)
def test_a_worker_whose_hook_fails_names_the_hook(hook: str, variable: str) -> None:
    # Issue 1091: the worker's line names the hook, as the host's do, and
    # the traceback is the hook's own, with no second one for the wrapper.

    with pytest.raises(RuntimeError) as excinfo:
        support.start(
            "plain_wsgi:application", workers=1, args=["--hooks", "stop_hooks"], env={variable: "1"}
        )

    output = support.untimed(str(excinfo.value))
    assert (
        f"worker 0 failed to start: the {hook} hook failed: "
        "RuntimeError: this worker will not start"
    ) in output, output
    assert f"in {hook}" in output, output
    assert "direct cause" not in output and "HookFailed" not in output, output


def test_single_serves_in_the_host_process_without_forking() -> None:
    server = support.start(
        "preload_wsgi:application", workers=3, threads=4, args=["--single", "--hooks", "hooks_log"]
    )

    try:
        assert server.wait_for_log("serving in this process without forking")
        info = json.loads(server.get("/").body)
        host = server.host_pid()
        assert info["pid"] == host
        assert info["import_pid"] == host
        assert info["worker_id"] == 0
        assert info["process_model"] in ("process-per-request", "free-threaded")
        assert server.worker_pids() == {}

        # Hooks still run, in this one process; nothing forks, so pre_fork
        # has no occasion.

        for name in ("on_load", "post_fork", "on_ready"):
            assert [line["pid"] for line in hook_lines(server, name)] == [str(host)], name
        assert hook_lines(server, "pre_fork") == []
    finally:
        server.stop()


def ready_workers(log: str) -> dict[str, int]:
    """The pid of each worker the log says is ready, by its name, the last one each."""

    return {name: int(pid) for name, pid in re.findall(r"worker (\S+) \(pid (\d+)\) is ready", log)}


def test_a_worker_is_killed_past_its_groups_start_timeout_and_started_within_it(
    tmp_path: Path,
) -> None:
    # Issue 1130: the start timeout is the release's, here 1s, and a
    # group's own, here 10s. Workers started again with post_fork taking
    # three seconds: the default group's is killed as a failed start,
    # the slow group's starts.

    shutil.copy(support.FIXTURES / "plain_wsgi.py", tmp_path)
    shutil.copy(support.FIXTURES / "hooks_slow_start.py", tmp_path)
    (tmp_path / "pyproject.toml").write_text(
        "[tool.muru]\nentrypoint = 'plain_wsgi:application'\nhooks = 'hooks_slow_start'\n\n"
        "[tool.muru.timeouts]\nstart_timeout = '1s'\n\n"
        "[tool.muru.groups.slow]\npaths = ['/info']\nprocesses = 1\n"
        "timeouts = { start_timeout = '10s' }\n"
    )
    slow = tmp_path / "slow-start"
    server = support.start(None, chdir=tmp_path, workers=1, env={"MURU_TEST_SLOW_START": str(slow)})

    try:
        ready = ready_workers(server.log())
        assert set(ready) == {"0", "slow/0"}, server.log()

        slow.touch()
        server.mark_log()

        for pid in ready.values():
            os.kill(pid, signal.SIGKILL)

        # Once the default group's worker has been given up, the file
        # goes, so the one started in its place starts at once.

        assert server.wait_for_log("did not report within the start timeout of 1 s, restarting")
        slow.unlink()

        deadline = time.monotonic() + 10

        while len(ready_workers(server.log_since_mark())) < 2 and time.monotonic() < deadline:
            time.sleep(0.05)

        log = server.log_since_mark()
        again = ready_workers(log)
        assert set(again) == {"0", "slow/0"}, log
        assert re.findall(r"worker (\S+) \(pid \d+\) did not report", log) == ["0", "0"], log
        assert json.loads(server.get("/info").body)["pid"] == again["slow/0"]
    finally:
        server.stop()
