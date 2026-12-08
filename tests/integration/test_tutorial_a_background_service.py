"""The steps of the background service tutorial, with its own files.

docs/tutorials/a-background-service.md includes the project under
docs/tutorials/code/jobs, and this test takes the page's steps with it:
the worker runs the jobs the application queues under `muructl run`,
then under the daemon with the key from a store, and carries on across
two deploys, the default stop-first one and a start-first one, so a
change that breaks a step fails here rather than for a reader.
"""

from __future__ import annotations

import shutil
import time
import urllib.request
from collections.abc import Callable
from pathlib import Path

from support import server as support
from support.daemon import Daemon, start_daemon

CODE = support.ROOT / "docs" / "tutorials" / "code" / "jobs"


def wait_for(condition: Callable[[], bool], timeout: float = 30) -> None:
    deadline = time.monotonic() + timeout

    while not condition():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.2)


def queue(port: int, text: str) -> str:
    """POST a job, as the page's curl -d does, and return the answer."""

    request = urllib.request.Request(f"http://127.0.0.1:{port}/", data=text.encode())

    with urllib.request.urlopen(request, timeout=30) as response:
        return response.read().decode()


def jobs(port: int) -> str:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/", timeout=30) as response:
        return response.read().decode()


def worker_log(daemon: Daemon) -> str:
    return daemon.muructl("service", "logs", "jobs/worker").stdout


def test_the_background_service_tutorial(tmp_path: Path) -> None:
    project = tmp_path / "jobs"
    project.mkdir()

    for name in ["tasks.py", "app.py", "worker.py", "pyproject.toml"]:
        shutil.copy(CODE / name, project)

    (project / ".env").write_text("JOBS_KEY=a-key-for-development\n")

    # Under muructl run the worker starts beside the application, with the
    # place and the key from .env, runs a job and stops with the run.

    run = support.start(None, workers=None, threads=None, chdir=project)

    try:
        assert queue(run.port, "hello world") == "queued job 1\n"
        wait_for(lambda: jobs(run.port) == "job 1: HELLO WORLD (by jobs@r1)\n")
        assert "service worker instance 0 started" in run.log()
        assert "muru.service.worker[0]: job 1 done: HELLO WORLD" in run.log()
    finally:
        run.stop()

    assert "worker for jobs@r1 stopped" in run.log(), run.log()

    # Under the daemon the key comes from a file store, through the
    # application's settings, and the job queue is the daemon's.

    (tmp_path / "daemon").mkdir()
    daemon = start_daemon(tmp_path / "daemon")

    try:
        daemon.muructl("daemon", "config", "set", "secrets.store.local.kind", "file")
        daemon.muructl("daemon", "config", "set", "secrets.store.local.writable", "true")
        daemon.muructl("secret", "set", "local", "jobs-key", stdin="a-key-from-the-store\n")
        daemon.muructl("app", "set", "jobs", "--secret", "JOBS_KEY=local:jobs-key")
        deployed = daemon.deploy("jobs", project, "--wait-services")
        assert deployed == "muru: release jobs@r1 is ready and serving"
        listed = daemon.muructl("service", "list", "--app", "jobs").stdout
        assert "jobs/worker  running   1/1" in listed, listed
        assert queue(daemon.port, "hello world") == "queued job 1\n"
        wait_for(lambda: "job 1: HELLO WORLD (by jobs@r1)" in jobs(daemon.port))

        # Stop-first: the old worker finishes the job in hand and exits,
        # and the new release's worker runs the rest.

        shutil.copy(CODE / "counted.py", project / "worker.py")

        for text in ["first job", "second job", "third job"]:
            queue(daemon.port, text)

        wait_for(lambda: "job 2: working" in jobs(daemon.port))
        assert daemon.deploy("jobs", project, "--wait-services").endswith(
            "jobs@r2 is ready and serving"
        )
        wait_for(lambda: "job 4: THIRD JOB (9 characters) (by jobs@r2)" in jobs(daemon.port))
        assert "job 2: FIRST JOB (by jobs@r1)" in jobs(daemon.port), jobs(daemon.port)
        log = worker_log(daemon)
        assert log.index("worker for jobs@r1 stopped") < log.index("worker for jobs@r2 is waiting")

        # Start-first: the new worker starts before the old one stops.

        pyproject = project / "pyproject.toml"
        settings = pyproject.read_text()
        command = 'command = ["python", "-u", "worker.py"]\n'
        assert command in settings
        pyproject.write_text(settings.replace(command, command + 'switch = "start-first"\n'))
        queue(daemon.port, "fourth job")
        assert daemon.deploy("jobs", project, "--wait-services").endswith(
            "jobs@r3 is ready and serving"
        )
        wait_for(lambda: "worker for jobs@r2 stopped" in worker_log(daemon))
        log = worker_log(daemon)
        assert log.index("worker for jobs@r3 is waiting") < log.index("worker for jobs@r2 stopped")
        wait_for(lambda: "job 5: FOURTH JOB (10 characters)" in jobs(daemon.port))
    finally:
        daemon.stop()
