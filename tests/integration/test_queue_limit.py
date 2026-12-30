"""How many requests may wait for a worker (design specification section
4.18, issue 1509).

A request that finds every worker busy waits, unless as many wait already
as its worker group, its application or the whole edge allows: it is then
answered 503 queue_full at once. While the workers are behind it may wait
for less than its queue timeout, and is answered 503 queue_too_slow.
"""

from __future__ import annotations

import asyncio
import json
import re
import shutil
import socket
import subprocess
import time
import urllib.request
from collections import Counter
from collections.abc import Callable
from pathlib import Path

from support import server as support
from support.daemon import Daemon, start_daemon

LEAVING = support.FIXTURES / "leaving.py"
HOLD = 3


def send(port: int, target: str, method: str = "GET") -> socket.socket:
    """Send a request and leave its response unread."""

    client = socket.create_connection(("127.0.0.1", port), timeout=20)
    head = f"{method} {target} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n"
    client.sendall(head.encode())
    return client


def status_of(client: socket.socket) -> bytes:
    with client:
        return client.recv(12)[9:]


def project(directory: Path, own: str = "", posts: str = "", scaling: str = "") -> Path:
    """The application, with one place for a request in each of its two
    groups, `posts` for the POST requests and the default for the others;
    `own` and `posts` are further keys of the one's table and the
    other's."""

    directory.mkdir(exist_ok=True)
    shutil.copy(LEAVING, directory / "leaving.py")
    (directory / "pyproject.toml").write_text(
        f"""[project]
name = 'leaving'
version = '1'

[tool.muru]
entrypoint = 'leaving:wsgi'
processes = 1
threads = 1
{own}
{scaling}
[tool.muru.groups.posts]
paths = ['/']
match = {{ method = ['POST'] }}
processes = 1
threads = 1
{posts}
"""
    )
    return directory


def run_metrics(server: support.Server) -> str:
    url = f"http://127.0.0.1:{server.dashboard_port}/metrics"

    with urllib.request.urlopen(url, timeout=10) as response:
        body: bytes = response.read()

    return body.decode()


def value(text: str, name: str, *labels: str) -> float | None:
    """The one sample of `name` with these labels, if it is there."""

    for line in text.splitlines():
        if re.match(rf"{name}[{{ ]", line) and all(label in line for label in labels):
            return float(line.rsplit(" ", 1)[1])

    return None


def requests_of(server: support.Server) -> str:
    """What `muructl requests` shows of the run."""

    socket_path = server.admin_socket()
    command = [str(support.muructl_path()), "requests", "--socket", str(socket_path)]
    shown: str = subprocess.run(
        command, capture_output=True, text=True, check=True, timeout=20
    ).stdout
    return shown


def wait_for(predicate: Callable[[], bool], timeout: float = 15.0) -> None:
    deadline = time.monotonic() + timeout

    while not predicate():
        assert time.monotonic() < deadline, "timed out"
        time.sleep(0.05)


def test_a_request_over_the_limit_is_answered_at_once() -> None:
    server = support.start(
        "leaving:wsgi",
        workers=1,
        threads=1,
        args=["--max-queued-requests", "2", "--timeout", "queue=20s"],
    )

    try:
        server.mark_log()
        clients = [send(server.port, f"/{HOLD}?running")]
        assert server.wait_for_log("began running")
        clients += [send(server.port, f"/0?waiting{n}") for n in range(2)]
        wait_for(lambda: value(run_metrics(server), "muru_queue_depth") == 2)

        started = time.monotonic()
        refused = server.get("/0?refused", headers={"Accept": "application/json"})
        assert time.monotonic() - started < 1
        assert refused.status == 503
        assert json.loads(refused.body)["reason"] == "queue_full"
        assert refused.header("Retry-After") == "1"

        # The log says why, and that it did not wait.

        assert server.wait_for_log("reason=queue_full")
        line = next(line for line in server.log().splitlines() if "reason=queue_full" in line)
        assert "/0?refused" in line and "worker=" not in line, line
        queue = re.search(r" queue=([0-9.]+)(ms|us|s) ", line)
        assert queue is None or queue[2] != "s", line

        text = run_metrics(server)
        assert value(text, "muru_queue_limit", 'limit="edge"') == 2, text
        assert value(text, "muru_queue_limit", 'limit="group"') is None, text
        assert value(text, "muru_queue_refused_total", 'limit="edge"') == 1, text
        assert value(text, "muru_queue_refused_total", 'limit="group"') == 0, text

        # Those that waited are served, and there is room again.

        assert [status_of(client) for client in clients] == [b"200"] * 3
        assert "began refused" not in server.log()
        assert server.get("/0?after").status == 200
    finally:
        server.stop()


def test_a_groups_limit_leaves_the_others_theirs(tmp_path: Path) -> None:
    """The release's is for each of its groups but one with its own."""

    source = project(
        tmp_path / "source", own="max_queued_requests = 1", posts="max_queued_requests = 2"
    )
    server = support.start(None, workers=None, threads=None, chdir=source)

    try:
        text = run_metrics(server)
        assert value(text, "muru_queue_limit", 'group="default"') == 1, text
        assert value(text, "muru_queue_limit", 'group="posts"') == 2, text
        assert value(text, "muru_queue_limit", 'limit="edge"') == 2500, text

        clients = [send(server.port, f"/{HOLD}?running")]
        clients.append(send(server.port, f"/{HOLD}?posted", "POST"))
        assert server.wait_for_log("began running") and server.wait_for_log("began posted")
        clients.append(send(server.port, "/0?waiting"))
        clients += [send(server.port, f"/0?posted{n}", "POST") for n in range(2)]
        wait_for(lambda: value(run_metrics(server), "muru_queue_depth", '"default"') == 1)
        wait_for(lambda: value(run_metrics(server), "muru_queue_depth", '"posts"') == 2)

        assert server.get("/0?refused").status == 503
        text = run_metrics(server)
        assert value(text, "muru_queue_refused_total", '"default"', 'limit="group"') == 1, text
        assert value(text, "muru_queue_refused_total", '"posts"', 'limit="group"') == 0, text
        assert server.post("/0?refused", b"").status == 503
        assert [status_of(client) for client in clients] == [b"200"] * 5
    finally:
        server.stop()


async def answer(port: int, target: str) -> tuple[str, float]:
    """The reason of the 503 to a request, or its status, and how long it
    took."""

    started = time.monotonic()
    reader, writer = await asyncio.open_connection("127.0.0.1", port)

    try:
        writer.write(
            f"GET {target} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\n"
            "Connection: close\r\n\r\n".encode()
        )
        response = await reader.read()
    finally:
        writer.close()

    took = time.monotonic() - started
    head, _, body = response.partition(b"\r\n\r\n")
    status = head[9:12].decode()
    return (json.loads(body)["reason"] if status == "503" else status), took


async def steadily(port: int, target: str, rate: float, seconds: float) -> list[tuple[str, float]]:
    """Send requests at this rate, whether those before are answered or
    not."""

    started = time.monotonic()
    asked = []

    for number in range(int(rate * seconds)):
        await asyncio.sleep(max(0.0, started + number / rate - time.monotonic()))
        asked.append(asyncio.create_task(answer(port, f"{target}?{number}")))

    return await asyncio.gather(*asked)


def test_a_request_waits_for_less_while_the_workers_are_behind() -> None:
    """Four threads that serve 80 requests a second are sent 160. With a
    queue timeout of 4 seconds they are behind once no request has had a
    thread within 0.4 seconds for 2, and one may then wait 0.8. On a slow
    machine a sleep takes several times as long, now and then or for a
    while, so the threads are held to the time they were in use and not to
    a number of requests."""

    server = support.start("leaving:wsgi", workers=1, threads=4, args=["--timeout", "queue=4s"])

    async def overload() -> tuple[list[tuple[str, float]], str, str]:
        sending = asyncio.create_task(steadily(server.port, "/0.05", 160, 10))
        await asyncio.sleep(8)
        text = await asyncio.to_thread(run_metrics, server)
        shown = await asyncio.to_thread(requests_of, server)
        return await sending, text, shown

    try:
        server.mark_log()
        answers, text, shown = asyncio.run(overload())

        # By then those that were let in before the workers were behind,
        # to wait for the whole four seconds, are gone.

        late = answers[160 * 7 :]
        counted = Counter(reason for reason, _ in late)
        assert set(counted) == {"200", "queue_too_slow"}, counted

        # The threads are hardly ever idle in the three seconds, those who
        # are served have waited for about as long as they may at most, and
        # most of the others are told at once.

        lines = re.findall(r"200 GET /0.05\?(\d+) .* app=(\d+)ms", server.log_since_mark())
        used = sum(int(took) for number, took in lines if int(number) >= 160 * 7)
        assert used > 4 * 3000 * 0.7, (used, counted)
        served = sorted(took for reason, took in late if reason == "200")
        refused = sorted(took for reason, took in late if reason != "200")
        assert served[-1] < 2, served[-1]
        assert refused[len(refused) // 2] < 0.3, refused[len(refused) // 2]

        assert value(text, "muru_queue_behind", '"default"') == 1, text
        assert value(text, "muru_queue_refused_total", 'limit="wait"') not in (None, 0), text
        assert "WAITS-AT-MOST" in shown and "0.8s" in shown, shown
        assert server.wait_for_log("the workers are behind")
        assert server.log_since_mark().count("the workers are behind") == 1
        assert re.search(r"503 GET /0.05\?\d+ .*reason=queue_too_slow", server.log_since_mark())

        # It ends with the overload.

        wait_for(lambda: value(run_metrics(server), "muru_queue_behind", '"default"') == 0)
        assert "WAITS-AT-MOST" not in requests_of(server)
        assert asyncio.run(answer(server.port, "/0?after"))[0] == "200"
    finally:
        server.stop()


def test_a_burst_is_served_whole_when_the_workers_can_in_time() -> None:
    """The last of it waits for about two seconds of five, which is more
    than a tenth. The requests are few and long, since what a slow machine
    adds to a sleep is the same for a short one."""

    server = support.start("leaving:wsgi", workers=1, threads=4)

    async def burst() -> list[tuple[str, float]]:
        return await asyncio.gather(
            *(answer(server.port, f"/0.2?{number}") for number in range(40))
        )

    try:
        answers = asyncio.run(burst())
        assert Counter(reason for reason, _ in answers) == {"200": 40}
        assert max(took for _, took in answers) > 1.5
        assert value(run_metrics(server), "muru_queue_refused_total", 'limit="wait"') == 0
    finally:
        server.stop()


def test_a_line_shorter_than_the_shorter_wait_loses_nothing(tmp_path: Path) -> None:
    """Four threads and requests of 0.5 seconds, with eight waiting all the
    time, each for a second: more than a tenth of the queue timeout, so the
    workers are behind, and less than the 1.6 seconds a request then has,
    with room for a machine whose sleeps overrun."""

    source = project(tmp_path / "source", own="timeouts = { queue_timeout = '8s' }")
    server = support.start(None, workers=1, threads=4, chdir=source)

    async def one(name: int) -> list[str]:
        return [(await answer(server.port, f"/0.5?{name}-{n}"))[0] for n in range(8)]

    async def twelve_clients() -> tuple[list[str], float | None]:
        clients = asyncio.gather(*map(one, range(12)))
        await asyncio.sleep(8)
        behind = value(await asyncio.to_thread(run_metrics, server), "muru_queue_behind")
        return [reason for each in await clients for reason in each], behind

    try:
        reasons, behind = asyncio.run(twelve_clients())
        assert behind == 1
        assert Counter(reasons) == {"200": 96}
    finally:
        server.stop()


def daemon_metric(daemon: Daemon, name: str, *labels: str) -> float | None:
    return value(daemon.muructl("metrics").stdout, name, *labels)


def test_an_applications_limit_and_the_nodes(tmp_path: Path) -> None:
    """Both hold for the release that serves as soon as they are set."""

    source = project(tmp_path / "source", posts="max_queued_requests = 9")
    daemon = start_daemon(tmp_path, config_extra="[limits]\nmax_queued_requests = 3\n")

    def refusals(limit: str) -> float | None:
        return daemon_metric(daemon, "muru_queue_refused_total", '"default"', f'limit="{limit}"')

    def fill(waiting: int, name: str) -> list[socket.socket]:
        """Hold the one worker, and have this many wait."""

        clients = [send(daemon.port, f"/{HOLD}?{name}")]
        wait_for(lambda: daemon_metric(daemon, "muru_slots_busy", 'app="shop"', '"default"') == 1)
        clients += [send(daemon.port, f"/0?{name}{n}") for n in range(waiting)]
        wait_for(
            lambda: daemon_metric(daemon, "muru_queue_depth", 'app="shop"', '"default"') == waiting
        )
        return clients

    try:
        daemon.deploy("shop", source)
        shown = daemon.muructl("release", "show", "shop@r1").stdout
        assert "at most 9 requests waiting" in shown, shown
        said = daemon.muructl("app", "set", "shop", "--limit", "max_queued_requests=1")
        assert "limits.max_queued_requests = 1" in said.stdout, said.stdout
        wait_for(lambda: daemon_metric(daemon, "muru_queue_limit", 'limit="app"') == 1)
        status = daemon.muructl("status").stdout
        assert "queue    at most 3 requests may wait for a worker" in status, status

        clients = fill(1, "app")
        assert daemon.get("/0?refused").status == 503
        wait_for(lambda: refusals("app") == 1)
        assert [status_of(client) for client in clients] == [b"200"] * 2

        # Without one of its own the application has the node's.

        daemon.muructl("app", "unset", "shop", "limits")
        wait_for(lambda: daemon_metric(daemon, "muru_queue_limit", 'limit="app"') is None)
        assert daemon_metric(daemon, "muru_queue_limit", 'limit="edge"') == 3
        clients = fill(3, "node")
        assert daemon.get("/0?refused").status == 503
        wait_for(lambda: refusals("edge") == 1)
        assert [status_of(client) for client in clients] == [b"200"] * 4

        daemon.muructl("app", "set", "shop", "--limit", "max_queued_requests=0")
        assert "max_queued_requests = 0" in daemon.muructl("deployment", "export").stdout
        wrong = daemon.muructl(
            "app", "set", "shop", "--limit", "max_queued_requests=5s", check=False
        )
        assert "max_queued_requests is a number of requests" in wrong.stderr, wrong.stderr
    finally:
        daemon.stop()


def test_a_refused_request_wakes_its_group_all_the_same(tmp_path: Path) -> None:
    """The application's one place is taken by a request for another
    group, so one for the group with no workers is refused, and the group
    starts one for those that come next."""

    source = project(
        tmp_path / "source",
        scaling="""
[tool.muru.scaling]
mode = 'spare'
min_workers = 0
max_workers = 1
idle_reap_after = '1s'
scale_in_window = '1s'
hold_after_growth = '1s'
reap_interval = '1s'
min_lifetime = '1s'
""",
        posts="scaling = { mode = 'static' }",
    )
    daemon = start_daemon(tmp_path, config_extra="[limits]\nqueue_timeout = '30s'\n")

    def workers() -> str:
        lines = daemon.muructl("scale", "status", "shop").stdout.splitlines()
        return next(line.split()[1] for line in lines if line.startswith("default"))

    try:
        daemon.deploy("shop", source)
        daemon.muructl("app", "set", "shop", "--limit", "max_queued_requests=1")
        wait_for(lambda: workers() == "0", timeout=40)

        clients = [send(daemon.port, "/4?posted", "POST")]
        wait_for(lambda: daemon_metric(daemon, "muru_slots_busy", '"posts"') == 1)
        clients.append(send(daemon.port, "/0?waiting", "POST"))
        wait_for(lambda: daemon_metric(daemon, "muru_queue_depth", '"posts"') == 1)

        assert daemon.get("/0?refused").status == 503
        wait_for(lambda: workers() == "1", timeout=5)
        assert daemon.get("/0?served").status == 200
        assert [status_of(client) for client in clients] == [b"200"] * 2
    finally:
        daemon.stop()
