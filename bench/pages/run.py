"""The measurements behind the documentation's Performance and WSGI vs ASGI pages.

Five scenarios, each run against Muru and against gunicorn, uvicorn and
Granian where the comparison applies:

    hello    a 14 byte response: back to back on one connection, at 300
             requests a second, and at the most the server gives
    share    Muru alone: a handler burning 0, 1, 5 or 20 ms of Python at
             50, 75 and 90 percent of its capacity, with the request phases
    uneven   1 ms of Python a request, and the same with 2 requests in 100
             burning 50 ms more, at 50 and 75 percent of capacity
    pool     a handler that blocks, run on a pool of 8 threads in each
             process, at 50, 75 and 90 percent of capacity
    proxy    hello and uneven again, each server behind nginx, over TCP and
             over a Unix socket, with and without a pool of upstream
             connections that nginx keeps open; uneven at the rates the
             uneven scenario used, so it runs after that one

Muru is measured three ways: under `muructl run`, the development command,
under `muructl serve`, the command a container runs, and under the daemon
(`muructl daemon run` with the application applied), the arrangement on a
machine. Behind nginx it runs under the command --proxy-muru names.

Run it on Linux (`just vm-bench-pages`): macOS shares connections unevenly
among processes that accept on one socket, which distorts every server
whose workers do. The server, and nginx in front of it, are kept to some
CPUs and the load generator to others with taskset, when --server-cpus and
--load-cpus are given.

Results go to bench/results/pages-<time>/ as one JSON file a scenario and
a manifest. charts.py draws the pages' charts and prints their tables from
such a directory.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import time
import urllib.request
from dataclasses import dataclass, replace
from importlib import metadata
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MURUCTL = Path(os.environ.get("MURUCTL", ROOT / "target" / "release" / "muructl"))
PORT = 18080
DASHBOARD = 18081
BACKEND = 18082
WORKERS = 4
BASE = f"http://127.0.0.1:{PORT}"

# Where a server behind nginx listens when the two speak over a Unix
# socket, and where the daemon and nginx keep their files. Each is made
# afresh for every server started.

WORK = Path("/tmp/muru-bench-pages")
SOCKET = WORK / "app.sock"
DAEMON = WORK / "daemon"
NGINX = WORK / "nginx"
NGINX_WORKERS = 6

# nginx in front of a server: over loopback TCP or a Unix socket, and
# either a new connection to the server for each request (nginx's default,
# and what gunicorn's and uvicorn's examples configure) or a pool of
# connections it keeps open.

FRONTS = ("nginx-unix-keepalive", "nginx-unix-close", "nginx-tcp-keepalive", "nginx-tcp-close")

OPTIONS: dict[str, str] = {
    "server_cpus": "",
    "load_cpus": "",
    "quick": "",
    "proxy_muru": "daemon",
    "fronts": ",".join(FRONTS),
}


@dataclass(frozen=True)
class Variant:
    """One server in one configuration."""

    key: str
    label: str
    server: str
    interface: str
    threads: int = 4
    concurrency: int = 0
    mode: str = ""
    front: str = ""

    @property
    def unix(self) -> bool:
        """Whether the server listens on a Unix socket, for nginx."""

        return self.front.startswith("nginx-unix")

    def address(self) -> str:
        """Where the server listens: the public port, or nginx's upstream."""

        if not self.front:
            return f"127.0.0.1:{PORT}"

        return f"unix:{SOCKET}" if self.unix else f"127.0.0.1:{BACKEND}"

    def command(self) -> tuple[list[str], dict[str, str]]:
        """The command line that starts it, and what it adds to the environment."""

        python = sys.executable
        environment: dict[str, str] = {}

        if self.server == "muru":
            return self.muru(python), environment

        if self.server == "gunicorn":
            return [
                python,
                "-m",
                "gunicorn",
                "--chdir",
                str(HERE),
                "--workers",
                str(WORKERS),
                "--worker-class",
                "gthread",
                "--threads",
                str(self.threads),
                "--bind",
                self.address(),
                "--log-level",
                "warning",
                "pages_app:wsgi",
            ], environment

        if self.unix:
            bind = ["--uds", str(SOCKET)]
        else:
            host, port = self.address().rsplit(":", 1)
            bind = ["--host", host, "--port", port]

        if self.server == "uvicorn":
            environment["PAGES_POOL"] = str(self.threads)
            return [
                python,
                "-m",
                "uvicorn",
                "--app-dir",
                str(HERE),
                "--workers",
                str(WORKERS),
                *bind,
                "--no-access-log",
                "--log-level",
                "warning",
                "pages_app:asgi",
            ], environment

        command = [
            python,
            "-m",
            "granian",
            "--interface",
            self.interface,
            "--workers",
            str(WORKERS),
            *bind,
            "--log-level",
            "warning",
        ]

        if self.interface == "wsgi":
            command += ["--blocking-threads", str(self.threads)]
        else:
            environment["PAGES_POOL"] = str(self.threads)

        environment["PYTHONPATH"] = str(HERE)
        return [*command, f"pages_app:{self.interface}"], environment

    def muru(self, python: str) -> list[str]:
        """The muructl command line for the mode the variant names."""

        pool = "--threads" if self.interface == "wsgi" else "--sync-threads"

        if self.mode == "daemon":
            return [
                str(MURUCTL),
                "daemon",
                "run",
                "--config",
                str(DAEMON / "daemon.toml"),
                "--run-dir",
                str(DAEMON / "run"),
                "--state-dir",
                str(DAEMON / "state"),
                "--log-dir",
                str(DAEMON / "log"),
                "--cache-dir",
                str(DAEMON / "cache"),
                "--label",
                "pages",
                "--apply",
                str(DAEMON / "pages.toml"),
            ]

        if self.mode == "serve":
            command = [
                str(MURUCTL),
                "serve",
                f"pages_app:{self.interface}",
                "--interface",
                self.interface,
                "--python",
                python,
                "--chdir",
                str(HERE),
                "--listen",
                self.address(),
                "--admin-listen",
                f"127.0.0.1:{DASHBOARD}",
                "--run-dir",
                str(WORK / "serve"),
                "--label",
                "pages",
                "--processes",
                str(WORKERS),
                pool,
                str(self.threads),
                "--access-log",
                "off",
                "--no-compression",
                "--max-connections-per-client",
                "0",
            ]
        else:
            if self.unix:
                raise ValueError("muructl run listens on TCP alone")

            command = [
                str(MURUCTL),
                "run",
                f"pages_app:{self.interface}",
                "--python",
                python,
                "--chdir",
                str(HERE),
                "--bind",
                self.address(),
                "--dashboard",
                f"127.0.0.1:{DASHBOARD}",
                "--label",
                "pages",
                "--processes",
                str(WORKERS),
                pool,
                str(self.threads),
                "--access-log",
                "off",
                "--no-reload",
                "--no-toolbar",
                "--no-tracing",
                "--no-import-report",
                "--no-https",
            ]

        if self.concurrency:
            command += ["--concurrency", str(self.concurrency)]

        return command

    def daemon_files(self) -> None:
        """Write the daemon's configuration and the file it applies at start."""

        listener = self.address()
        (DAEMON / "daemon.toml").write_text(
            "\n".join(
                [
                    "[[listener]]",
                    f'address = "{listener}"',
                    "",
                    "[metrics]",
                    f'listen = "127.0.0.1:{DASHBOARD}"',
                    "",
                    "[compression]",
                    "enabled = false",
                    "",
                    "[limits]",
                    "max_connections_per_client = 0",
                    "",
                    "[logs]",
                    'access_log = "off"',
                    "",
                ]
            )
        )
        pool = "threads" if self.interface == "wsgi" else "sync_threads"
        release = [
            "deployment = 'pages'",
            "",
            "[app.pages.release.r1]",
            f"source = '{HERE}'",
            f"entrypoint = 'pages_app:{self.interface}'",
            f"interface = '{self.interface}'",
            f"python = '{sys.executable}'",
            f"processes = {WORKERS}",
            f"{pool} = {self.threads}",
        ]

        if self.concurrency:
            release.append(f"concurrency = {self.concurrency}")

        release += [
            "",
            "[host.pages]",
            "default = true",
            "",
            "[[route]]",
            "host = 'pages'",
            "path = '/'",
            "app = 'pages'",
            "",
        ]
        (DAEMON / "pages.toml").write_text("\n".join(release))


def variants(threads: int) -> list[Variant]:
    """The six servers every comparison runs, with that many threads where they have them."""

    return [
        Variant("muru-wsgi", "Muru WSGI", "muru", "wsgi", threads, mode="run"),
        Variant("gunicorn", "gunicorn", "gunicorn", "wsgi", threads),
        Variant("granian-wsgi", "Granian WSGI", "granian", "wsgi", threads),
        Variant("muru-asgi", "Muru ASGI", "muru", "asgi", threads, mode="run"),
        Variant("uvicorn", "uvicorn", "uvicorn", "asgi", threads),
        Variant("granian-asgi", "Granian ASGI", "granian", "asgi", threads),
    ]


def as_mode(variant: Variant, mode: str) -> Variant:
    """The same Muru variant under another command; other servers are returned as they are."""

    if variant.server != "muru" or mode == variant.mode:
        return variant

    return replace(
        variant, key=f"{variant.key}-{mode}", label=f"{variant.label} ({mode})", mode=mode
    )


def with_modes(tested: list[Variant]) -> list[Variant]:
    """The servers, with each Muru variant under serve and the daemon as well as run."""

    found = []

    for variant in tested:
        found.append(variant)

        if variant.server == "muru":
            found += [as_mode(variant, "serve"), as_mode(variant, "daemon")]

    return found


def behind(variant: Variant, front: str) -> Variant:
    """The variant behind nginx, arranged as front names."""

    return replace(variant, key=f"{variant.key}@{front}", front=front)


def pinned(cpus: str, command: list[str]) -> list[str]:
    """The command kept to those CPUs, where taskset exists and CPUs were given."""

    if cpus and shutil.which("taskset"):
        return ["taskset", "-c", cpus, *command]

    return command


NGINX_CONF = """\
worker_processes {workers};
pid {dir}/nginx.pid;
error_log {dir}/error.log warn;
daemon off;
events {{ worker_connections 8192; }}
http {{
    access_log off;
    client_body_temp_path {dir}/body;
    proxy_temp_path {dir}/proxy;
    fastcgi_temp_path {dir}/fastcgi;
    uwsgi_temp_path {dir}/uwsgi;
    scgi_temp_path {dir}/scgi;
    upstream app {{
        server {upstream};
        {keepalive}
    }}
    server {{
        listen 127.0.0.1:{port};
        location / {{
            proxy_pass http://app;
            proxy_set_header Host $host;
            proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
            proxy_set_header X-Forwarded-Proto $scheme;
            {http}
        }}
    }}
}}
"""


class Running:
    """A started server, and nginx when the variant has it in front, stopped when the block ends."""

    def __init__(self, variant: Variant, logs: Path) -> None:
        self.variant = variant
        self.nginx: subprocess.Popen[bytes] | None = None
        shutil.rmtree(WORK, ignore_errors=True)
        WORK.mkdir(parents=True)

        if variant.mode == "daemon":
            DAEMON.mkdir()
            variant.daemon_files()

        command, environment = variant.command()
        self.log = (logs / f"{variant.key}.log").open("a")
        self.process = self.start(command, environment)

        if variant.front:
            NGINX.mkdir()
            keepalive = variant.front.endswith("keepalive")
            (NGINX / "nginx.conf").write_text(
                NGINX_CONF.format(
                    workers=NGINX_WORKERS,
                    dir=NGINX,
                    upstream=variant.address(),
                    port=PORT,
                    keepalive="keepalive 64;" if keepalive else "",
                    http='proxy_http_version 1.1; proxy_set_header Connection "";'
                    if keepalive
                    else "",
                )
            )
            self.nginx = self.start(
                ["nginx", "-p", str(NGINX), "-c", str(NGINX / "nginx.conf")], {}
            )

    def start(self, command: list[str], environment: dict[str, str]) -> subprocess.Popen[bytes]:
        """Start a process of the server's, kept to the server's CPUs."""

        return subprocess.Popen(
            pinned(OPTIONS["server_cpus"], command),
            env={**os.environ, **environment},
            stdout=self.log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )

    def __enter__(self) -> Running:
        try:
            self.wait_until_serving()
        except BaseException:
            self.__exit__()
            raise

        return self

    def wait_until_serving(self) -> None:
        """Wait for the server to answer, then warm every worker up."""

        for _ in range(240):
            try:
                urllib.request.urlopen(f"{BASE}/hello", timeout=2).read()
                break
            except OSError:
                time.sleep(0.25)
        else:
            raise RuntimeError(f"{self.variant.key} did not start; see its log")

        # Every worker has imported the application and calibrated its loop
        # before anything is measured.

        oha("/hello", 16, 0, 3)

    def __exit__(self, *exc: object) -> None:
        if self.nginx:
            stop(self.nginx, signal.SIGQUIT)

        # A daemon stopped by a signal leaves its edge and hosts serving
        # for the next daemon to take over; told to shut down, it stops
        # them too.

        if self.variant.mode == "daemon":
            subprocess.run(
                [str(MURUCTL), "daemon", "stop", "--shutdown", "--run-dir", str(DAEMON / "run")],
                stdout=self.log,
                stderr=subprocess.STDOUT,
                timeout=60,
                check=False,
            )

        stop(self.process, signal.SIGINT)
        self.log.close()
        time.sleep(2)

    def descendants(self) -> dict[int, float]:
        """CPU seconds used so far by each process below the server and nginx."""

        parents: dict[int, int] = {}
        seconds: dict[int, float] = {}
        tick = os.sysconf("SC_CLK_TCK")

        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue

            try:
                fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
            except OSError:
                continue

            parents[int(entry.name)] = int(fields[1])
            seconds[int(entry.name)] = (int(fields[11]) + int(fields[12])) / tick

        found = {self.process.pid}

        if self.nginx:
            found.add(self.nginx.pid)

        grew = True

        while grew:
            more = {pid for pid, parent in parents.items() if parent in found} - found
            grew = bool(more)
            found |= more

        return {pid: seconds[pid] for pid in found if pid in seconds}

    def connections(self) -> list[int]:
        """Established connections on the port held by each process, most first."""

        listing = subprocess.run(
            ["ss", "-Htnp", "state", "established", "sport", "=", f":{PORT}"],
            capture_output=True,
            text=True,
            check=False,
        ).stdout
        counts: dict[str, int] = {}

        for line in listing.splitlines():
            found = re.search(r"pid=(\d+)", line)

            if found:
                counts[found.group(1)] = counts.get(found.group(1), 0) + 1

        return sorted(counts.values(), reverse=True)


def stop(process: subprocess.Popen[bytes], how: signal.Signals) -> None:
    """Stop a process group started for a server, killing it if it lingers."""

    try:
        os.killpg(process.pid, how)
    except ProcessLookupError:
        pass

    try:
        process.wait(15)
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()


def oha_command(path: str, connections: int, rate: float, seconds: int) -> list[str]:
    """The load generator's command line for that load."""

    command = ["oha", "-z", f"{seconds}s", "-c", str(connections), "--no-tui"]
    command += ["--output-format", "json"]

    if rate:
        command += ["-q", str(max(1, round(rate)))]

    return pinned(OPTIONS["load_cpus"], [*command, BASE + path])


def oha(path: str, connections: int, rate: float, seconds: int) -> dict[str, Any]:
    """Load the path and return oha's report."""

    completed = subprocess.run(
        oha_command(path, connections, rate, seconds), capture_output=True, text=True, check=True
    )
    report: dict[str, Any] = json.loads(completed.stdout)
    return report


Histograms = dict[tuple[str, str], dict[str, float]]
FAMILIES = ("muru_request_phase_seconds", "muru_request_wait_seconds")
SAMPLE = re.compile(r"^(\w+?)_(bucket|sum|count)\{([^}]*)\} (\S+)$")


def scrape() -> Histograms:
    """Muru's request histograms, summed over everything but the phase."""

    text = urllib.request.urlopen(f"http://127.0.0.1:{DASHBOARD}/metrics", timeout=5).read()
    found: Histograms = {}

    for line in text.decode().splitlines():
        sample = SAMPLE.match(line)

        if not sample or sample.group(1) not in FAMILIES:
            continue

        labels = dict(re.findall(r'(\w+)="([^"]*)"', sample.group(3)))
        series = found.setdefault((sample.group(1), labels.get("phase", "")), {})
        name = sample.group(2) if sample.group(2) != "bucket" else labels["le"]
        series[name] = series.get(name, 0.0) + float(sample.group(4))

    return found


def summarise(before: Histograms, after: Histograms) -> dict[str, dict[str, float]]:
    """Each histogram's growth between two scrapes: its count, mean and quantiles in ms."""

    summary: dict[str, dict[str, float]] = {}

    for key, series in after.items():
        earlier = before.get(key, {})
        grown = {name: value - earlier.get(name, 0.0) for name, value in series.items()}
        count = grown.get("count", 0.0)

        if count <= 0:
            continue

        buckets = sorted(
            (float("inf") if name == "+Inf" else float(name), value)
            for name, value in grown.items()
            if name not in ("sum", "count")
        )
        entry = {"count": count, "mean_ms": grown.get("sum", 0.0) / count * 1000}

        for quantile in (0.5, 0.95, 0.99):
            entry[f"p{round(quantile * 100)}_ms"] = interpolate(buckets, quantile * count) * 1000

        name = key[1] if key[0] == "muru_request_phase_seconds" else "wait"
        summary[name] = entry

    return summary


def interpolate(buckets: list[tuple[float, float]], rank: float) -> float:
    """The value at that rank of a cumulative histogram, as Prometheus reads one."""

    lower, below = 0.0, 0.0

    for upper, cumulative in buckets:
        if cumulative >= rank:
            if upper == float("inf") or cumulative == below:
                return lower

            return lower + (upper - lower) * (rank - below) / (cumulative - below)

        lower, below = upper, cumulative

    return lower


def cell(
    server: Running,
    path: str,
    connections: int,
    rate: float,
    seconds: int,
    repeats: int,
    **axes: Any,
) -> dict[str, Any]:
    """Measure one load on a running server, repeated, and say what was seen."""

    variant = server.variant

    if OPTIONS["quick"]:
        seconds, repeats = 3, 1

    phases_before = scrape() if variant.server == "muru" else {}
    cpu_before = server.descendants()
    runs: list[dict[str, Any]] = []
    spread: list[int] = []

    for index in range(repeats):
        if index:
            time.sleep(1)

        load = subprocess.Popen(
            oha_command(path, connections, rate, seconds), stdout=subprocess.PIPE, text=True
        )

        # How the connections are shared among the server's processes, seen
        # once, part of the way through. Behind nginx the client's
        # connections are nginx's.

        if index == 0 and variant.server != "muru" and not variant.front and connections > 1:
            time.sleep(seconds * 0.6)
            spread = server.connections()

        report = json.loads(load.communicate()[0])
        latency = report["latencyPercentiles"]
        summary = report["summary"]
        responses = report.get("statusCodeDistribution", {})
        runs.append(
            {
                "rps": summary["requestsPerSec"],
                "mean_ms": summary["average"] * 1000,
                "p50_ms": latency["p50"] * 1000,
                "p90_ms": latency["p90"] * 1000,
                "p95_ms": latency["p95"] * 1000,
                "p99_ms": latency["p99"] * 1000,
                "success": summary["successRate"],
                "ok": responses.get("200", 0),
                "responses": sum(responses.values()),
                "statuses": responses,
                "errors": report.get("errorDistribution", {}),
            }
        )

    cpu_after = server.descendants()
    cpu = sum(cpu_after.get(pid, 0.0) - used for pid, used in cpu_before.items())
    cpu += sum(used for pid, used in cpu_after.items() if pid not in cpu_before)
    served = sum(run["responses"] for run in runs)
    result: dict[str, Any] = {
        "variant": variant.key,
        "label": variant.label,
        "server": variant.server,
        "interface": variant.interface,
        "threads": variant.threads,
        "concurrency": variant.concurrency,
        "mode": variant.mode,
        "front": variant.front,
        "path": path,
        "connections": connections,
        "rate": rate,
        "seconds": seconds,
        "runs": runs,
        "cpu_ms_per_request": cpu / served * 1000 if served else None,
        "valid": all(run["ok"] == run["responses"] and run["responses"] for run in runs),
        **axes,
    }

    for name in ("rps", "mean_ms", "p50_ms", "p90_ms", "p95_ms", "p99_ms"):
        result[name] = statistics.median(run[name] for run in runs)

    if spread:
        result["connections_per_process"] = spread

    if variant.server == "muru":
        result["muru"] = summarise(phases_before, scrape())

    shown = " ".join(f"{name[:-3]} {result[name]:.2f}" for name in ("p50_ms", "p90_ms", "p99_ms"))
    print(
        f"  {variant.key:<34} {path:<34} c={connections:<3} rate={rate:<7.0f}"
        f" rps {result['rps']:>8.0f}  {shown}  {'' if result['valid'] else 'INVALID'}",
        flush=True,
    )
    return result


def hello_loads(server: Running) -> list[dict[str, Any]]:
    """The 14 byte response back to back, at an idle rate, and at the server's most."""

    return [
        cell(server, "/hello", 1, 0, 10, 3, load="back to back"),
        cell(server, "/hello", 8, 300, 10, 3, load="idle"),
        cell(server, "/hello", 64, 0, 10, 3, load="peak"),
    ]


def hello(logs: Path) -> list[dict[str, Any]]:
    """The 14 byte response from every server, and from Muru under each command."""

    results = []

    for variant in with_modes(variants(4)):
        with Running(variant, logs) as server:
            results += hello_loads(server)

    return results


def share(logs: Path) -> list[dict[str, Any]]:
    """Muru alone: its own time and its waits as the handler and the load grow."""

    results = []

    for variant in with_modes([v for v in variants(4) if v.server == "muru"]):
        with Running(variant, logs) as server:
            for ms in (0, 1, 5, 20):
                path = f"/cpu?ms={ms}"
                capacity = cell(server, path, 32, 0, 10, 2, cpu_ms=ms, utilisation=1.0)
                results.append(capacity)

                for utilisation in (0.5, 0.75, 0.9):
                    rate = capacity["rps"] * utilisation
                    results.append(
                        cell(server, path, 256, rate, 10, 3, cpu_ms=ms, utilisation=utilisation)
                    )

    return results


MIXES = {"even": "/cpu?ms=1", "uneven": "/cpu?ms=1&slow=0.02&slowms=50"}


def uneven_loads(server: Running, rates: dict[tuple[str, str], float]) -> list[dict[str, Any]]:
    """Each mix at half and three quarters of the capacity rates give."""

    results = []

    for mix, path in MIXES.items():
        for utilisation in (0.5, 0.75):
            rate = rates[server.variant.interface, mix] * utilisation
            results.append(cell(server, path, 256, rate, 15, 3, mix=mix, utilisation=utilisation))

    return results


def uneven(logs: Path) -> list[dict[str, Any]]:
    """Even and uneven request costs, every server of an interface at the same rates."""

    tested = with_modes(variants(4))
    results = []
    capacity: dict[tuple[str, str], float] = {}

    for variant in tested:
        with Running(variant, logs) as server:
            for mix, path in MIXES.items():
                measured = cell(server, path, 32, 0, 10, 2, mix=mix, utilisation=1.0)
                capacity[variant.interface, mix] = min(
                    measured["rps"], capacity.get((variant.interface, mix), float("inf"))
                )
                results.append(measured)

    for variant in tested:
        with Running(variant, logs) as server:
            results += uneven_loads(server, capacity)

    return results


def pool(logs: Path) -> list[dict[str, Any]]:
    """A blocking handler on 8 threads a process, every server at the same rates."""

    mixes = {"even": "/block?ms=20", "uneven": "/block?mix=uneven"}
    tested = with_modes(
        [
            *variants(8),
            Variant("muru-asgi-c8", "Muru ASGI, concurrency 8", "muru", "asgi", 8, 8, "run"),
        ]
    )
    results = []

    with Running(tested[0], logs) as server:
        measured = cell(server, mixes["even"], 64, 0, 10, 2, mix="even", utilisation=1.0)
        results.append(measured)
        capacity = measured["rps"]

    for variant in tested:
        with Running(variant, logs) as server:
            for mix, path in mixes.items():
                for utilisation in (0.5, 0.75, 0.9):
                    rate = capacity * utilisation
                    results.append(
                        cell(server, path, 256, rate, 20, 2, mix=mix, utilisation=utilisation)
                    )

    return results


def proxy(logs: Path) -> list[dict[str, Any]]:
    """Every server behind nginx: the hello loads, and uneven at the uneven scenario's rates."""

    measured = json.loads((logs / "uneven.json").read_text())
    rates: dict[tuple[str, str], float] = {}

    for result in measured:
        if result["utilisation"] == 1.0:
            key = (result["interface"], result["mix"])
            rates[key] = min(result["rps"], rates.get(key, float("inf")))

    results = []

    # Each arrangement is written as it finishes, so that a run of some of
    # them leaves the others' results from an earlier run in place.

    for front in OPTIONS["fronts"].split(","):
        measured = []

        for variant in variants(4):
            placed = behind(as_mode(variant, OPTIONS["proxy_muru"]), front)

            with Running(placed, logs) as server:
                measured += hello_loads(server)
                measured += uneven_loads(server, rates)

        (logs / f"proxy-{front}.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    return results


SCENARIOS = {"hello": hello, "share": share, "uneven": uneven, "pool": pool, "proxy": proxy}


def manifest() -> dict[str, Any]:
    """What ran where: the machine, the versions and each server's command line."""

    version = subprocess.run(
        [str(MURUCTL), "--version"], capture_output=True, text=True, check=False
    ).stdout.strip()
    packages = {}

    for name in ("muru", "gunicorn", "uvicorn", "granian", "uvloop", "httptools"):
        try:
            packages[name] = metadata.version(name)
        except metadata.PackageNotFoundError:
            packages[name] = None

    tested = with_modes(
        [
            *variants(4),
            Variant("muru-asgi-c8", "Muru ASGI, concurrency 8", "muru", "asgi", 8, 8, "run"),
        ]
    )
    tested += [
        behind(as_mode(v, OPTIONS["proxy_muru"]), front) for front in FRONTS for v in variants(4)
    ]
    nginx = shutil.which("nginx")
    return {
        "started": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "cpus": os.cpu_count(),
        "python": platform.python_version(),
        "muructl": version,
        "packages": packages,
        "oha": subprocess.run(
            ["oha", "--version"], capture_output=True, text=True, check=False
        ).stdout.strip(),
        "nginx": subprocess.run(
            [nginx, "-v"], capture_output=True, text=True, check=False
        ).stderr.strip()
        if nginx
        else None,
        "nginx_workers": NGINX_WORKERS,
        "server_cpus": OPTIONS["server_cpus"],
        "load_cpus": OPTIONS["load_cpus"],
        "proxy_muru": OPTIONS["proxy_muru"],
        "commands": {
            variant.key: " ".join(variant.command()[0]).replace(str(ROOT) + "/", "")
            for variant in tested
        },
    }


def main() -> int:
    """Run the scenarios named, or all of them, and write their results."""

    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument(
        "scenarios", nargs="*", help="hello, share, uneven, pool or proxy; all by default"
    )
    parser.add_argument(
        "--server-cpus", default="", help="CPUs for the server, as taskset -c takes"
    )
    parser.add_argument("--load-cpus", default="", help="CPUs for the load generator")
    parser.add_argument("--quick", action="store_true", help="3 seconds a cell, once: a trial")
    parser.add_argument(
        "--proxy-muru",
        default="daemon",
        choices=("run", "serve", "daemon"),
        help="the command Muru runs under behind nginx",
    )
    parser.add_argument(
        "--fronts", default=",".join(FRONTS), help="the nginx arrangements proxy measures"
    )
    parser.add_argument("--out", type=Path, help="the directory to write results to")
    args = parser.parse_args()
    OPTIONS["server_cpus"], OPTIONS["load_cpus"] = args.server_cpus, args.load_cpus
    OPTIONS["quick"] = "yes" if args.quick else ""
    OPTIONS["proxy_muru"], OPTIONS["fronts"] = args.proxy_muru, args.fronts

    unknown = [name for name in args.scenarios if name not in SCENARIOS]
    unknown += [front for front in args.fronts.split(",") if front not in FRONTS]

    if unknown:
        parser.error(f"unknown scenario or front: {', '.join(unknown)}")

    if not Path("/proc/self/stat").exists():
        print("these measurements run on Linux: see the module's docstring", file=sys.stderr)
        return 2

    out = args.out or ROOT / "bench" / "results" / time.strftime(
        "pages-%Y%m%dT%H%M%SZ", time.gmtime()
    )
    out.mkdir(parents=True, exist_ok=True)
    (out / "manifest.json").write_text(json.dumps(manifest(), indent=2) + "\n")

    for name in args.scenarios or list(SCENARIOS):
        print(f"{name}:", flush=True)
        results = SCENARIOS[name](out)
        (out / f"{name}.json").write_text(json.dumps(results, indent=1) + "\n")

    print(f"results in {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
