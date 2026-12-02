"""The steps of the serving in a container tutorial, with the tutorial's own project.

docs/tutorials/serving-in-a-container.md includes the project under
docs/tutorials/code/container, and this test builds its image and runs it
through the page's steps: under `docker run`, with its health check and a
stop that lets a request in flight finish, then under Compose, and after
a rollout of the second version of the application.

The tutorial's Dockerfile installs muructl from PyPI. Here muructl and the
runtime library's wheel come from the image of images/test/Dockerfile,
built from the working tree as test_containers.py builds it, in place of
that one line; the rest of the Dockerfile is the tutorial's. The test carries the
requires_docker marker and runs with `just test-docker`.
"""

from __future__ import annotations

import hashlib
import http.client
import shutil
import subprocess
import threading
import time
from collections.abc import Callable
from pathlib import Path

import pytest

pytestmark = pytest.mark.requires_docker

ROOT = Path(__file__).resolve().parents[2]
CODE = ROOT / "docs" / "tutorials" / "code" / "container"
CHECKOUT = hashlib.sha256(str(ROOT).encode()).hexdigest()[:8]
BUILD = f"muru-test:{CHECKOUT}"
IMAGE = f"muru-tutorial-hello:{CHECKOUT}"
NAME = f"muru-tutorial-hello-{CHECKOUT}"
INSTALL = "RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install muructl\n"


def run(*command: str, cwd: Path = ROOT, timeout: float = 600) -> str:
    """Run a command, failing the test with its output if it fails."""

    completed = subprocess.run(
        command, cwd=cwd, capture_output=True, text=True, check=False, timeout=timeout
    )

    if completed.returncode != 0:
        pytest.fail(f"{' '.join(command)} failed:\n{completed.stdout}{completed.stderr[-4000:]}")

    return completed.stdout + completed.stderr


def wait_for(predicate: Callable[[], bool], what: Callable[[], str], timeout: float = 60) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        assert time.monotonic() < deadline, f"timed out:\n{what()}"
        time.sleep(0.2)


def get(port: int, path: str = "/") -> tuple[int, str]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)

    try:
        connection.request("GET", path)
        response = connection.getresponse()
        return response.status, response.read().decode()
    finally:
        connection.close()


def answers(port: int) -> bool:
    try:
        return get(port)[0] == 200
    except (OSError, http.client.HTTPException):
        return False


def published_port(mapping: str) -> int:
    """The host port of a `docker port` line such as 127.0.0.1:55001."""

    return int(mapping.strip().split("\n")[0].rsplit(":", 1)[1])


def project(directory: Path) -> Path:
    """The tutorial's project as the reader makes it, locked with uv, its
    Dockerfile taking muructl and the runtime library from the working
    tree's build, and Compose publishing on a free port under the test's
    image name."""

    if shutil.which("docker") is None or shutil.which("uv") is None:
        pytest.fail("the tutorial's container steps need docker and uv")

    hello = directory / "hello"
    hello.mkdir()

    for name in ["app.py", "pyproject.toml", "Dockerfile", ".dockerignore", "compose.yaml"]:
        shutil.copy(CODE / "v1" / name, hello / name)

    run("uv", "lock", cwd=hello)

    dockerfile = (hello / "Dockerfile").read_text()
    assert INSTALL in dockerfile
    built = (
        f"COPY --from={BUILD} /usr/local/bin/muructl /usr/local/bin/muructl\n"
        f"COPY --from={BUILD} /wheels /wheels\n"
        "ENV MURU_WHEEL_DIR=/wheels\n"
    )
    (hello / "Dockerfile").write_text(dockerfile.replace(INSTALL, built))

    compose = (hello / "compose.yaml").read_text()
    assert "image: hello\n" in compose and 'ports: ["8080:8080"]' in compose
    compose = compose.replace("image: hello\n", f"image: {IMAGE}\n")
    (hello / "compose.yaml").write_text(compose.replace("8080:8080", "127.0.0.1::8080"))

    return hello


def test_the_serving_in_a_container_tutorial(tmp_path: Path) -> None:
    run("docker", "build", "-q", "-t", BUILD, "-f", "images/test/Dockerfile", ".", timeout=3600)
    hello = project(tmp_path)
    compose = ["docker", "compose", "-p", NAME]

    def logs() -> str:
        return run("docker", "logs", NAME)

    try:
        # Build the image and run it: it serves, and its health check
        # passes once the worker is ready.

        run("docker", "build", "-q", "-t", IMAGE, ".", cwd=hello)
        run("docker", "rm", "-f", NAME)
        run("docker", "run", "-d", "--name", NAME, "-p", "127.0.0.1::8080", IMAGE)
        mapping = subprocess.run(["docker", "port", NAME, "8080"], capture_output=True, text=True)
        assert mapping.returncode == 0, f"the container is not running:\n{logs()}"
        port = published_port(mapping.stdout)
        wait_for(lambda: answers(port), logs)
        status, body = get(port)
        assert status == 200 and body.startswith("Hello from "), body

        def health() -> str:
            return run("docker", "inspect", "-f", "{{.State.Health.Status}}", NAME).strip()

        wait_for(lambda: health() == "healthy", logs)
        assert "muru: serving app:application on" in logs(), logs()
        assert "muru: static   /app/staticfiles (not there)" in logs(), logs()

        # docker stop lets a request in flight finish, and the container
        # exits 0.

        outcome: list[tuple[int, str]] = []
        slow = threading.Thread(target=lambda: outcome.append(get(port, "/slow")))
        slow.start()
        time.sleep(1)
        run("docker", "stop", NAME)
        slow.join(timeout=10)
        assert outcome and outcome[0][0] == 200, outcome
        assert run("docker", "inspect", "-f", "{{.State.ExitCode}}", NAME).strip() == "0"
        assert "muru: stopping" in logs() and "muru: stopped accepting connections" in logs()
        run("docker", "rm", NAME)

        # The same image under Compose, then a rollout of the second
        # version, built and started in the container's place.

        run(*compose, "up", "-d", "--wait", cwd=hello)
        port = published_port(run(*compose, "port", "hello", "8080", cwd=hello))
        assert get(port)[1].startswith("Hello from "), get(port)

        shutil.copy(CODE / "v2" / "app.py", hello / "app.py")
        run(*compose, "up", "-d", "--build", "--wait", cwd=hello)
        port = published_port(run(*compose, "port", "hello", "8080", cwd=hello))
        assert get(port)[1].startswith("Hello again from "), get(port)
    finally:
        subprocess.run(["docker", "rm", "-f", NAME], capture_output=True, check=False)
        subprocess.run(
            [*compose, "down", "--rmi", "all"], cwd=hello, capture_output=True, check=False
        )
        subprocess.run(["docker", "rmi", "-f", IMAGE], capture_output=True, check=False)
