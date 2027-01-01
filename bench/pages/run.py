"""The measurements behind the documentation's Performance page and those under it.

Nineteen scenarios, each run against Muru and against gunicorn, uvicorn and
Granian where the comparison applies:

    hello    a 14 byte response: back to back on one connection, at 300
             requests a second, and at the most the server gives
    share    Muru alone: a handler burning 0, 1, 5 or 20 ms of Python at
             50, 75 and 90 percent of its capacity, with the request phases
    uneven   1 ms of Python a request, and the same with 2 requests in 100
             burning 50 ms more, at 50 and 75 percent of capacity, as
             visits; the second again at 75 percent as visits of 1 and of
             6, and over connections kept open
    sharing  how evenly each server shares requests among its workers, on
             its own and behind nginx: visits that arrive at random moments,
             2 requests in 100 of them slow, to a handler that computes and
             to one that also waits, at 50 and 75 percent of capacity;
             after uneven
    workers  the peak of the hello, of 5 ms of Python, and of 3 ms in a
             request of 30 ms, with 1, 2, 3 and 4 workers
    cores    the peak of the hello and of 5 ms of Python with 4 workers, as
             the server is given from 3 cores to all of --server-cpus
    rates    the hello at 300, 1000, 3000 and 10000 requests a second, for
             what a request costs as the load grows
    loops    Muru ASGI alone, on asyncio and on uvloop: the hello, 1 ms of
             Python, and a request of 30 ms that waits for most of them
    pool     a handler that blocks, run on a pool of 8 threads in each
             process, at 50, 75 and 90 percent of capacity, as visits
    accept   the pool loads on gunicorn and uvicorn again, as they come and
             with their connections spread: gunicorn with limits on the
             connections a process holds, from its number of threads to four
             times that, and uvicorn with a listening socket for each process
             (uvicorn_sockets.py); gunicorn behind nginx with the limits as
             well; after pool
    proxy    hello again, each server behind nginx, over TCP and over a Unix
             socket, with and without a pool of upstream connections that
             nginx keeps open
    proxy-visits
             the uneven loads behind nginx in each arrangement as visits,
             after uneven
    tls      the peak and the uneven visits with TLS, each server
             terminating it itself and behind nginx terminating it, with a
             self-signed ECDSA P-256 certificate; and the peak with a
             connection for each request, with TLS and without; after uneven
    keys     the CPU of a request on a new HTTPS connection at 300 a second,
             with an ECDSA P-256, an ECDSA P-384 and an RSA 2048 bit key,
             with a full handshake and with a session resumed, for Muru and
             for nginx in front of uvicorn
    sites    each server with TLS as its documentation has it deployed, with 1
             worker and with 4: Muru and Granian terminating it themselves,
             gunicorn and uvicorn behind nginx on a Unix socket, with a
             connection for each request and with connections kept open; the
             peak of the hello, of 5 ms of Python and of 3 ms in a request of
             30 ms; and the uneven visits for the arrangement that tls
             leaves out; after uneven
    idle     the uneven visits at half load, each leaving its connection
             open for 5 seconds after its last request; after uneven
    slowest  requests of 1 ms of Python to one worker that always has a
             slow one of 50 to 500 ms to run beside them, on the event loop
             and through asyncio.to_thread under ASGI, and under WSGI, each on
             a new connection and beside the longest over open ones too
    groups   Muru with the slow requests of the uneven mix on a path of
             their own, run by the workers that run the quick ones or by a
             worker group of their own, and with fewer but longer slow
             requests; after uneven
    mixed    CPU views beside long-lived event streams (mixed_app.py): a
             WSGI application handing the streams to ASGI, an ASGI one
             running its CPU views through asyncio.to_thread or handing
             them to WSGI, Granian ASGI, and the streams in a worker group;
             each run on a start of the server of its own; with the
             streams' places limited; a view that awaits I/O at
             each concurrency from 8 to 1000; and how many streams 4
             workers hold. The streams are held by the Rust client in
             held/, built with `cargo build --release` there

A visit is a connection that carries a page view's requests for the
application and closes: two requests, one after another, unless a scenario
says otherwise. Visits arrive at a steady rate from the Rust client in
held/ (visits.rs), which resumes TLS sessions as a returning browser does,
unless keys tells it not to.
Connections a load generator keeps for a whole run stay with the worker
process that accepted them, which no browser's do, and make a server whose
processes accept connections themselves queue requests behind a busy
process; only hello, proxy, workers, cores, rates and the peaks use them.

Each run of visits says how the server shared the requests out, from what
the application answers of each (records.py), and --records keeps a line
for every request.

Muru is measured three ways: under `muructl run`, the development command,
under `muructl serve`, the command a container runs, and under the daemon
(`muructl daemon run` with the application applied), the arrangement on a
machine; the scenarios that send visits run it under the daemon alone.
In the proxy scenario it runs under the command --proxy-muru names.

Every ASGI server is told to use uvloop, which has to be installed, so that
they are compared alike and none depends on what it finds. It is not
Muru's default, which is asyncio.

Muru is run from target/pgo/muructl, which `just pgo` builds with
profile-guided optimization as a release is, or from the path in MURUCTL.

Run it on Linux (`just vm-bench-pages`): macOS shares connections unevenly
among processes that accept on one socket, which distorts every server
whose workers do. The server, and nginx in front of it, are kept to some
CPUs and the load generator to others with taskset, when --server-cpus and
--load-cpus are given. A load generator can hold back the fastest servers
at the peak of a hello, so --peak-server-cpus and --peak-load-cpus give
hello, workers, cores and the peaks of tls another division, with more for
it, as far as the CPUs go. Behind nginx tls uses it for the peaks with a
connection for each request alone.

A scenario said to come after another takes its rates from that one's
results, in the same directory or in the one --earlier names, which can be
the results kept in the repository. --servers leaves servers out of the
scenarios that its help names.

Results go to bench/results/pages-<time>/ as one JSON file a scenario and
a manifest. charts.py draws the pages' charts and prints their tables from
such a directory.
"""

from __future__ import annotations

import argparse
import gzip
import itertools
import json
import os
import platform
import re
import resource
import shutil
import signal
import socket
import ssl
import statistics
import subprocess
import sys
import time
import urllib.request
from collections.abc import Iterator
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass, replace
from functools import cache
from importlib import metadata
from pathlib import Path
from typing import Any, NamedTuple

import records

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]

# Muru as a release has it, built with profile-guided optimization by
# `just pgo`, so that the pages say what an installed one does. It has a
# path of its own, which a plain release build never takes.

MURUCTL = Path(os.environ.get("MURUCTL", ROOT / "target" / "pgo" / "muructl"))
PORT = 18080
DASHBOARD = 18081
BACKEND = 18082
WORKERS = 4

# Where a server behind nginx listens when the two speak over a Unix
# socket, and where the daemon and nginx keep their files. Each is made
# afresh for every server started.

WORK = Path("/tmp/muru-bench-pages")
SOCKET = WORK / "app.sock"
DAEMON = WORK / "daemon"
NGINX = WORK / "nginx"
NGINX_WORKERS = 6

PER_MS_FILE = Path("/tmp/muru-bench-iterations-per-ms")

# Self-signed certificates for the servers and nginx that terminate TLS, by
# the type of their key, each with how openssl is told to make one. They are
# made once and kept apart from WORK, which each server start empties. Every
# scenario but keys uses ECDSA P-256. Certbot made P-384 its default for new
# ECDSA keys in December 2026, so a full run is to move to it.

TLS = Path("/tmp/muru-bench-tls")
CERTIFICATES = {
    "P-256": ["ec", "-pkeyopt", "ec_paramgen_curve:P-256"],
    "P-384": ["ec", "-pkeyopt", "ec_paramgen_curve:P-384"],
    "RSA-2048": ["rsa:2048"],
}

# The readiness check trusts that certificate as the load generator does,
# without verifying it.

UNVERIFIED = ssl.create_default_context()
UNVERIFIED.check_hostname = False
UNVERIFIED.verify_mode = ssl.CERT_NONE

# nginx in front of a server: over loopback TCP or a Unix socket, and
# either a new connection to the server for each request (nginx's default
# before 1.29.7, and what uvicorn's example configures with any version) or a
# pool of connections it keeps open.

FRONTS = ("nginx-unix-keepalive", "nginx-unix-close", "nginx-tcp-keepalive", "nginx-tcp-close")

OPTIONS: dict[str, str] = {
    "server_cpus": "",
    "load_cpus": "",
    "peak_server_cpus": "",
    "peak_load_cpus": "",
    "quick": "",
    "proxy_muru": "daemon",
    "fronts": ",".join(FRONTS),
    "mixed_parts": "load,limit,concurrency,capacity",
    "tls_parts": "alone-new,alone-rest,behind-new,behind-rest",
    "slowest_parts": "new,kept",
    "records": "",
    "servers": "muru,gunicorn,uvicorn,granian",
    "earlier": "",
}


class Group(NamedTuple):
    """A worker group that serves some paths in processes of its own, beside the others."""

    name: str
    path: str
    processes: int
    threads: int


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
    entry: str = ""
    handoff: str = ""
    group: Group | None = None
    switch_interval: str = ""
    backpressure: int = 0
    tls: bool = False
    certificate: str = "P-256"
    worker_connections: int = 0
    max_queued: int | None = None
    limit_concurrency: int = 0
    own_sockets: bool = False
    loop: str = "uvloop"
    processes: int = WORKERS
    python: str = sys.executable

    @property
    def target(self) -> str:
        """The application the server loads, as module:callable."""

        return self.entry or f"pages_app:{self.interface}"

    @property
    def event_loop(self) -> str:
        """The event loop the application runs on, where any of it runs on one."""

        return self.loop if self.interface == "asgi" or self.handoff == "asgi" else ""

    @property
    def base(self) -> str:
        """Where the load generator sends requests: the server, or nginx in front."""

        return f"{'https' if self.tls else 'http'}://127.0.0.1:{PORT}"

    @property
    def edge_tls(self) -> bool:
        """Whether the server itself terminates TLS, with nothing in front of it."""

        return self.tls and not self.front

    @property
    def certificate_file(self) -> Path:
        """The certificate that terminates its TLS, for the type of key it has."""

        return TLS / f"{self.certificate}-cert.pem"

    @property
    def key_file(self) -> Path:
        """The private key of that certificate."""

        return TLS / f"{self.certificate}-key.pem"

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

        python = self.python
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
                str(self.processes),
                "--worker-class",
                "gthread",
                "--threads",
                str(self.threads),
                "--bind",
                self.address(),
                *(
                    ["--certfile", str(self.certificate_file), "--keyfile", str(self.key_file)]
                    if self.edge_tls
                    else []
                ),
                *(
                    ["--worker-connections", str(self.worker_connections)]
                    if self.worker_connections
                    else []
                ),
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

            if self.own_sockets:
                launcher = str(HERE / "uvicorn_sockets.py")
                return [
                    python,
                    launcher,
                    *bind[1::2],
                    str(self.processes),
                    self.loop,
                    "pages_app:asgi",
                ], environment

            return [
                python,
                "-m",
                "uvicorn",
                "--app-dir",
                str(HERE),
                "--workers",
                str(self.processes),
                *bind,
                *(
                    [
                        "--ssl-certfile",
                        str(self.certificate_file),
                        "--ssl-keyfile",
                        str(self.key_file),
                    ]
                    if self.edge_tls
                    else []
                ),
                "--loop",
                self.loop,
                "--no-access-log",
                *(
                    ["--limit-concurrency", str(self.limit_concurrency)]
                    if self.limit_concurrency
                    else []
                ),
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
            str(self.processes),
            *bind,
            "--log-level",
            "warning",
        ]

        if self.interface == "wsgi":
            command += ["--blocking-threads", str(self.threads)]
        else:
            command += ["--loop", self.loop]
            environment["PAGES_POOL"] = str(self.threads)

        if self.backpressure:
            command += ["--backpressure", str(self.backpressure)]

        if self.edge_tls:
            command += ["--ssl-certificate", str(self.certificate_file)]
            command += ["--ssl-keyfile", str(self.key_file)]

        environment["PYTHONPATH"] = str(HERE)
        return [*command, self.target], environment

    def muru(self, python: str) -> list[str]:
        """The muructl command line for the mode the variant names."""

        pool = "--threads" if self.interface == "wsgi" else "--sync-threads"

        if self.edge_tls and self.mode != "daemon":
            raise ValueError("Muru terminates TLS here under the daemon alone")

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
                self.target,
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
                str(self.processes),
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
                self.target,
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
                str(self.processes),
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

        if self.event_loop:
            command += ["--loop", self.event_loop]

        if self.concurrency:
            command += ["--concurrency", str(self.concurrency)]

        if self.max_queued is not None:
            command += ["--max-queued-requests", str(self.max_queued)]

        return command

    def daemon_files(self) -> None:
        """Write the daemon's configuration and the file it applies at start."""

        listener = self.address()
        (DAEMON / "daemon.toml").write_text(
            "\n".join(
                [
                    "[[listener]]",
                    f'address = "{listener}"',
                    *(
                        [
                            f'tls = {{ certificate = "{self.certificate_file}",'
                            f' key = "{self.key_file}" }}'
                        ]
                        if self.edge_tls
                        else []
                    ),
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
                    'access_log = "none"',
                    "",
                ]
            )
        )

        # An ASGI application that hands requests to WSGI runs them on the
        # release's threads; one that does not runs its synchronous code on
        # the event loop's pool.

        threaded = self.interface == "wsgi" or self.handoff == "wsgi"
        release = [
            "deployment = 'pages'",
            "",
            "[app.pages.release.r1]",
            f"source = '{HERE}'",
            f"entrypoint = '{self.target}'",
            f"interface = '{self.interface}'",
            f"python = '{self.python}'",
            f"processes = {self.processes}",
            f"{'threads' if threaded else 'sync_threads'} = {self.threads}",
        ]

        if self.event_loop:
            release.append(f"loop = '{self.event_loop}'")

        if self.concurrency:
            release.append(f"concurrency = {self.concurrency}")

        if self.handoff:
            release.append(f"handoff = '{self.handoff}'")

        if self.switch_interval:
            release.append(f"switch_interval = '{self.switch_interval}'")

        if self.group:
            release += [
                "",
                f"[app.pages.release.r1.groups.{self.group.name}]",
                f"paths = ['{self.group.path}']",
                f"processes = {self.group.processes}",
                f"{'threads' if threaded else 'sync_threads'} = {self.group.threads}",
            ]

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


def chosen(tested: list[Variant]) -> list[Variant]:
    """Those of the servers that --servers names."""

    return [variant for variant in tested if variant.server in OPTIONS["servers"].split(",")]


def results_of(logs: Path, scenario: str) -> list[dict[str, Any]]:
    """Another scenario's results, from this run or else from the one that --earlier names."""

    for place in (logs, Path(OPTIONS["earlier"] or logs)):
        if (place / f"{scenario}.json").is_file():
            found: list[dict[str, Any]] = json.loads((place / f"{scenario}.json").read_text())
            return found

    sys.exit(f"this needs the results of {scenario}: run it first, or name a run with --earlier")


@cache
def version(server: str, python: str) -> str:
    """The version of a server that an interpreter runs."""

    if server == "muru":
        command = [str(MURUCTL), "--version"]
    else:
        command = [
            python,
            "-c",
            f"from importlib.metadata import version as v; print(v('{server}'))",
        ]

    said = subprocess.run(command, capture_output=True, text=True, check=True).stdout
    return said.split()[-1]


def behind(variant: Variant, front: str) -> Variant:
    """The variant behind nginx, arranged as front names."""

    return replace(variant, key=f"{variant.key}@{front}", front=front)


@contextmanager
def peak_cpus() -> Iterator[None]:
    """Run what is inside on the division of CPUs for peaks, where one was given."""

    usual = {name: OPTIONS[name] for name in ("server_cpus", "load_cpus")}
    OPTIONS.update({name: OPTIONS[f"peak_{name}"] or cpus for name, cpus in usual.items()})

    try:
        yield
    finally:
        OPTIONS.update(usual)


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
        listen 127.0.0.1:{port}{ssl};
        {tls}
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


# nginx terminating TLS as Mozilla's intermediate configuration has it:
# TLS 1.2 and 1.3, and a shared cache of sessions to resume without
# session tickets.

NGINX_TLS = """\
ssl_certificate {certificate};
        ssl_certificate_key {key};
        ssl_protocols TLSv1.2 TLSv1.3;
        ssl_session_cache shared:MozSSL:10m;
        ssl_session_timeout 1d;
        ssl_session_tickets off;"""


def make_certificate(variant: Variant) -> None:
    """Make the self-signed certificate that the variant or its nginx serves, once."""

    if variant.certificate_file.exists() and variant.key_file.exists():
        return

    TLS.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            *CERTIFICATES[variant.certificate],
            "-nodes",
            "-days",
            "30",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            str(variant.key_file),
            "-out",
            str(variant.certificate_file),
        ],
        check=True,
        capture_output=True,
    )


def answering(port: int) -> bool:
    """Whether something accepts connections on that loopback port."""

    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.5):
            return True
    except OSError:
        return False


class Process(NamedTuple):
    """One process as /proc shows it."""

    name: str
    parent: int
    seconds: float


def processes() -> dict[int, Process]:
    """Every process there is, with the CPU seconds it has used so far."""

    table: dict[int, Process] = {}
    tick = os.sysconf("SC_CLK_TCK")

    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue

        try:
            start, rest = (entry / "stat").read_text().rsplit(")", 1)
        except OSError:
            continue

        fields = rest.split()
        used = (int(fields[11]) + int(fields[12])) / tick
        table[int(entry.name)] = Process(start.split("(", 1)[1], int(fields[1]), used)

    return table


def below(table: dict[int, Process], roots: set[int]) -> set[int]:
    """The processes in `roots` and all that descend from them."""

    found = set(roots)
    grew = True

    while grew:
        more = {pid for pid, process in table.items() if process.parent in found} - found
        grew = bool(more)
        found |= more

    return found & set(table)


def disturbances(
    before: dict[int, Process], after: dict[int, Process], ours: set[int], elapsed: float
) -> dict[str, float]:
    """Processes outside the measurement that took CPU from it, in CPUs used.

    The servers and the load generator descend from this process or are in
    `ours`. Kernel threads, which do the servers' network work, descend from
    process 2. Anything else that used a tenth of a CPU or more is named.
    """

    expected = below(after, ours | {os.getpid(), 2})
    found: dict[str, float] = {}

    for pid, process in after.items():
        if pid in expected:
            continue

        used = process.seconds - (before[pid].seconds if pid in before else 0.0)

        if used / elapsed >= 0.1:
            found[process.name] = round(found.get(process.name, 0.0) + used / elapsed, 2)

    return found


class Running:
    """A started server, and nginx when the variant has it in front, stopped when the block ends."""

    def __init__(self, variant: Variant, logs: Path) -> None:
        self.variant = variant
        self.nginx: subprocess.Popen[bytes] | None = None
        shutil.rmtree(WORK, ignore_errors=True)
        WORK.mkdir(parents=True)

        # A server left from an earlier run would answer in this one's
        # place, and its figures would be taken for this server's.

        for port in (PORT, DASHBOARD, BACKEND):
            if answering(port):
                raise RuntimeError(f"something already listens on port {port}; stop it first")

        if variant.tls:
            make_certificate(variant)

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
                    ssl=" ssl" if variant.tls else "",
                    tls=NGINX_TLS.format(certificate=variant.certificate_file, key=variant.key_file)
                    if variant.tls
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
                urllib.request.urlopen(
                    f"{self.variant.base}/hello", timeout=2, context=UNVERIFIED
                ).read()
                break
            except OSError:
                time.sleep(0.25)
        else:
            raise RuntimeError(f"{self.variant.key} did not start; see its log")

        # Every worker has imported the application and calibrated its loop
        # before anything is measured.

        oha(self.variant, "/hello", 16, 0, 3)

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

        table = processes()
        roots = {self.process.pid}

        if self.nginx:
            roots.add(self.nginx.pid)

        return {pid: table[pid].seconds for pid in below(table, roots)}

    def usage(self) -> dict[tuple[str, str], float]:
        """CPU seconds used so far, by the part each process plays and each thread's name.

        A server can do some of its work outside Python on threads of its
        own inside a worker, so the workers' time is not all time that
        holds the GIL or the event loop: the threads tell the two apart.
        """

        used: dict[tuple[str, str], float] = {}
        tick = os.sysconf("SC_CLK_TCK")

        for pid in self.descendants():
            try:
                command = Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode()
                threads = [
                    (path / "stat").read_text() for path in Path(f"/proc/{pid}/task").iterdir()
                ]
            except OSError:
                continue

            part = role(self.variant, command)

            for thread in threads:
                start, rest = thread.rsplit(")", 1)
                fields = rest.split()
                place = (part, start.split("(", 1)[1])
                used[place] = used.get(place, 0.0) + (int(fields[11]) + int(fields[12])) / tick

        return used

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


def role(variant: Variant, command: str) -> str:
    """The part a process with that command line plays in serving requests.

    A server's parent process runs the same command as its workers, but
    uses next to no CPU once it has started them.
    """

    if "nginx" in command.split(" ", 1)[0]:
        return "proxy"

    if variant.server != "muru":
        return "worker"

    if "muru edge" in command:
        return "edge"

    return "worker" if "muru worker" in command else "other"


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


def oha_command(
    variant: Variant,
    path: str,
    connections: int,
    rate: float,
    seconds: int,
    reuse: bool = True,
) -> list[str]:
    """The load generator's command line for that load.

    With `reuse` false, each request is sent on a connection of its own, so
    that over TLS every request pays for a handshake.
    """

    command = ["oha", "-z", f"{seconds}s", "-c", str(connections), "--no-tui"]
    command += ["--output-format", "json", "--stats-success-breakdown"]

    if rate:
        command += ["-q", str(max(1, round(rate)))]

    if variant.tls:
        command.append("--insecure")

    if not reuse:
        command.append("--disable-keepalive")

    return pinned(OPTIONS["load_cpus"], [*command, variant.base + path])


def oha(variant: Variant, path: str, connections: int, rate: float, seconds: int) -> dict[str, Any]:
    """Load the path and return oha's report."""

    completed = subprocess.run(
        oha_command(variant, path, connections, rate, seconds),
        capture_output=True,
        text=True,
        check=True,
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


def summarize(before: Histograms, after: Histograms) -> dict[str, dict[str, float]]:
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


def waiting_to_be_accepted() -> int:
    """Connections in the listening sockets' queues that no process has accepted."""

    listing = subprocess.run(
        ["ss", "-Hltn", "sport", "=", f":{PORT}"], capture_output=True, text=True, check=False
    ).stdout
    return sum(int(line.split()[1]) for line in listing.splitlines() if len(line.split()) > 1)


def client_cpu(before: resource.struct_rusage) -> float:
    """CPU seconds of the load generator that has ended since `before`.

    Only children waited for are counted, so the servers, which still run,
    are not: what is left is the client's.
    """

    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    return after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime


def cell(
    server: Running,
    path: str,
    connections: int,
    rate: float,
    seconds: int,
    repeats: int,
    reuse: bool = True,
    visit: int = 0,
    idle: float = 0.0,
    slow: Slow | None = None,
    random: bool = False,
    resume: bool = True,
    **axes: Any,
) -> dict[str, Any]:
    """Measure one load on a running server, repeated, and say what was seen.

    With `reuse` false the load generator opens a connection for each request.
    With `visit` the load comes as visits of that many requests each, from
    the visits client, and `connections` is not used; with `idle` as well,
    a visit leaves its connection open that many seconds after its last
    request, with `slow` some of the requests ask for another path, and with
    `random` visits arrive at random moments. With `resume` false no visit
    resumes the TLS session of an earlier one. What the application said of
    each request a visit sent is summed up under `served` in the run.
    """

    variant = server.variant

    if OPTIONS["quick"]:
        seconds, repeats = 3, 1

    phases_before = scrape() if variant.server == "muru" else {}
    cpu_before, usage_before = server.descendants(), server.usage()
    processes_before, started = processes(), time.monotonic()
    runs: list[dict[str, Any]] = []
    spread: list[int] = []
    holding: dict[str, Any] = {}

    for index in range(repeats):
        if index:
            time.sleep(1)

        command = (
            visits_command(
                variant, path, rate, seconds, visit, idle, slow, random, index + 1, resume
            )
            if visit
            else oha_command(variant, path, connections, rate, seconds, reuse)
        )
        client_before = resource.getrusage(resource.RUSAGE_CHILDREN)
        load = subprocess.Popen(command, stdout=subprocess.PIPE, text=True)

        if visit:
            # What the server holds while visits sit idle, seen once, near
            # the end of the first run: later, the client has closed them.

            if idle and index == 0:
                time.sleep(seconds * 0.8)
                holding = {
                    "footprint": footprint(server),
                    "connections_per_process": server.connections(),
                    "waiting_to_be_accepted": waiting_to_be_accepted(),
                }
            elif index == 0 and variant.server != "muru" and not variant.front:
                time.sleep(seconds * 0.8)
                spread = server.connections()

            runs.append(visits_run(json.loads(load.communicate()[0])))
            runs[-1]["client_cpu_s"] = client_cpu(client_before)
            served = served_by(variant, f"{len(KEPT)}-{index}")

            if served:
                runs[-1]["served"] = served

            continue

        # How the connections are shared among the server's processes, seen
        # once, part of the way through. Behind nginx the client's
        # connections are nginx's.

        if index == 0 and variant.server != "muru" and not variant.front and connections > 1:
            time.sleep(seconds * 0.6)
            spread = server.connections()

        report = json.loads(load.communicate()[0])
        summary = report["summary"]
        responses = report.get("statusCodeDistribution", {})
        good = responses.get("200", 0)

        # What counts is the requests answered 200. oha's own rate counts
        # those that a server refused, and those still waiting when the time
        # was up, as well, and its times count the refusals.

        latency = report["latencyPercentilesSuccessful"]
        average = summary["average"] if good == sum(responses.values()) else None

        # A load that no response came back for has no times: oha gives
        # null for each, and so does the cell.

        def ms(seconds: float | None) -> float | None:
            return None if seconds is None else seconds * 1000

        runs.append(
            {
                "rps": good / summary["total"],
                "mean_ms": ms(average),
                "p50_ms": ms(latency["p50"]),
                "p90_ms": ms(latency["p90"]),
                "p95_ms": ms(latency["p95"]),
                "p99_ms": ms(latency["p99"]),
                "percentiles_ms": {name: ms(value) for name, value in latency.items()},
                "success": summary["successRate"],
                "ok": good,
                "responses": sum(responses.values()),
                "statuses": responses,
                "errors": report.get("errorDistribution", {}),
                "client_cpu_s": client_cpu(client_before),
            }
        )

    cpu_after, usage_after = server.descendants(), server.usage()
    KEPT.append(variant.key)
    disturbed = disturbances(
        processes_before, processes(), set(cpu_after), time.monotonic() - started
    )
    cpu = sum(cpu_after.get(pid, 0.0) - used for pid, used in cpu_before.items())
    cpu += sum(used for pid, used in cpu_after.items() if pid not in cpu_before)
    answered = sum(run["responses"] for run in runs)
    parts: dict[str, dict[str, float]] = {}

    for (part, thread), used in usage_after.items():
        spent = used - usage_before.get((part, thread), 0.0)

        if spent > 0 and answered:
            parts.setdefault(part, {})[thread] = spent / answered * 1000

    result: dict[str, Any] = {
        "variant": variant.key,
        "label": variant.label,
        "server": variant.server,
        "version": version(variant.server, variant.python),
        "interface": variant.interface,
        "threads": variant.threads,
        "concurrency": variant.concurrency,
        "mode": variant.mode,
        "loop": variant.event_loop,
        "front": variant.front,
        "tls": variant.tls,
        "certificate": variant.certificate if variant.tls else None,
        "reuse": reuse,
        "resume": resume,
        "visit": visit,
        "idle": idle,
        "path": path,
        "connections": connections,
        "rate": rate,
        "seconds": seconds,
        "runs": runs,
        "processes": variant.processes,
        "server_cpus": OPTIONS["server_cpus"],
        "load_cpus": OPTIONS["load_cpus"],
        "slow": slow._asdict() if slow else None,
        "random": random,
        "cpu_ms_per_request": cpu / answered * 1000 if answered else None,
        "cpu_ms_by_part": {part: sum(threads.values()) for part, threads in parts.items()},
        "cpu_ms_by_thread": parts,
        "valid": all(run["ok"] == run["responses"] and run["responses"] for run in runs),
        "disturbed": disturbed,
        **axes,
    }

    for name in ("rps", "mean_ms", "p50_ms", "p90_ms", "p95_ms", "p99_ms"):
        seen = [run[name] for run in runs if run[name] is not None]
        result[name] = statistics.median(seen) if seen else None

    # A visit's first request, which holds the connection and any
    # handshake, and the connection and handshake alone.

    for part in ("first", "connect"):
        for name in ("p50", "p90", "p99"):
            seen = [run[part][name] for run in runs if run.get(part)]

            if seen:
                result[f"{part}_{name}_ms"] = statistics.median(seen)

    if spread:
        result["connections_per_process"] = spread

    # A worker that ran the same Python slower than the others did, which
    # makes the server look worse than it is.

    slowest = max(
        (run["served"]["speeds"]["slowest"] or 1 for run in runs if "served" in run), default=1
    )
    result["slow_worker"] = slowest if slowest > SLOW_WORKER else None

    if holding:
        result["while_idle"] = holding

    if variant.server == "muru":
        result["muru"] = summarize(phases_before, scrape())

    shown = " ".join(
        f"{name[:-3]} {result[name]:.2f}" if result[name] is not None else f"{name[:-3]} -"
        for name in ("p50_ms", "p90_ms", "p99_ms")
    )
    print(
        f"  {variant.key:<34} {path:<34} c={connections:<3} rate={rate:<7.0f}"
        f" rps {result['rps']:>8.0f}  {shown}  {'' if result['valid'] else 'INVALID'}"
        f"{f'  DISTURBED {disturbed}' if disturbed else ''}"
        f"{f'  SLOW WORKER {slowest}' if result['slow_worker'] else ''}",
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
        with peak_cpus(), Running(variant, logs) as server:
            results += hello_loads(server)

    return results


def share(logs: Path) -> list[dict[str, Any]]:
    """Muru alone: its own time and its waits as the handler and the load grow."""

    results = []

    for variant in with_modes([v for v in variants(4) if v.server == "muru"]):
        with Running(variant, logs) as server:
            for ms in (0, 1, 5, 20):
                path = f"/cpu?ms={ms}"
                capacity = cell(server, path, 32, 0, 10, 2, cpu_ms=ms, utilization=1.0)
                results.append(capacity)

                for utilization in (0.5, 0.75, 0.9):
                    rate = capacity["rps"] * utilization
                    results.append(
                        cell(server, path, 256, rate, 10, 3, cpu_ms=ms, utilization=utilization)
                    )

    return results


MIXES = {"even": "/cpu?ms=1", "uneven": "/cpu?ms=1&slow=0.02&slowms=50"}


# A visit is a connection that carries a page view's requests for the
# application and then closes: the HTML page and a call or two from it,
# with static files served elsewhere. Two is the figure the pages give.

VISIT = 2


def visit_loads(
    server: Running,
    rates: dict[tuple[str, str], float],
    mixes: tuple[str, ...] = ("uneven",),
    others: tuple[int, ...] = (),
) -> list[dict[str, Any]]:
    """Each mix as visits at half and three quarters of capacity.

    The uneven mix at three quarters is sent again as visits of each
    number of requests in `others`, to show how much the number matters.
    """

    results = []

    for mix in mixes:
        for utilization in (0.5, 0.75):
            rate = rates[server.variant.interface, mix] * utilization
            results.append(
                cell(
                    server,
                    MIXES[mix],
                    0,
                    rate,
                    15,
                    3,
                    visit=VISIT,
                    mix=mix,
                    utilization=utilization,
                )
            )

    for visit in others:
        rate = rates[server.variant.interface, "uneven"] * 0.75
        results.append(
            cell(
                server,
                MIXES["uneven"],
                0,
                rate,
                15,
                3,
                visit=visit,
                mix="uneven",
                utilization=0.75,
            )
        )

    return results


def deployed(tested: list[Variant]) -> list[Variant]:
    """The servers, with Muru under the daemon."""

    return [as_mode(variant, "daemon") for variant in tested]


def uneven(logs: Path) -> list[dict[str, Any]]:
    """Even and uneven request costs as visits, every server of an interface at the same rates."""

    tested = deployed(variants(4))
    results = []
    capacity: dict[tuple[str, str], float] = {}

    for variant in tested:
        with Running(variant, logs) as server:
            for mix, path in MIXES.items():
                measured = cell(server, path, 32, 0, 10, 2, mix=mix, utilization=1.0)
                capacity[variant.interface, mix] = min(
                    measured["rps"], capacity.get((variant.interface, mix), float("inf"))
                )
                results.append(measured)

    for variant in tested:
        with Running(variant, logs) as server:
            results += visit_loads(server, capacity, tuple(MIXES), (1, 6))

            # The same load over connections kept open for the whole run, as
            # load generators send it unless told otherwise.

            rate = capacity[variant.interface, "uneven"] * 0.75
            results.append(
                cell(server, MIXES["uneven"], 256, rate, 15, 3, mix="uneven", utilization=0.75)
            )

    return results


class Slow(NamedTuple):
    """The path that some of a load's requests ask for instead, and how many of them do."""

    path: str
    share: float


class Mixture(NamedTuple):
    """A path most requests ask for, and the slow one that some ask for instead."""

    path: str
    slow: Slow


# The slow requests are named by the client, and not drawn by the
# application, so that every server is sent the same ones at the same
# moments. The first is the uneven mix. A request of the second waits for
# most of its time, as a view that queries a database does.

MIXTURES = {
    "computes": Mixture("/cpu?ms=1", Slow("/cpu?ms=51", 0.02)),
    "waits": Mixture("/wait?ms=30&cpu=3", Slow("/wait?ms=500&cpu=50", 0.02)),
}

# What 4 workers of 4 threads serve of the mixture that waits: each request
# holds a thread for 0.98 x 30 + 0.02 x 500 = 39.4 ms.

WAITS_CAPACITY = WORKERS * 4 / 0.0394


def sharing(logs: Path) -> list[dict[str, Any]]:
    """How evenly each server shares requests out, on its own and behind nginx.

    Each is sent the same requests at the same random moments. The records
    of the visits say which worker served each one.
    """

    measured = rates_measured(logs)
    results = []

    for front in ("", "nginx-unix-keepalive"):
        for variant in deployed(variants(4)):
            capacity = {
                "computes": measured[variant.interface, "uneven"],
                "waits": WAITS_CAPACITY,
            }

            with Running(behind(variant, front) if front else variant, logs) as server:
                for mix, (path, slow) in MIXTURES.items():
                    for utilization in (0.5, 0.75):
                        result = cell(
                            server,
                            path,
                            0,
                            capacity[mix] * utilization,
                            20,
                            3,
                            visit=VISIT,
                            slow=slow,
                            random=True,
                            mix=mix,
                            utilization=utilization,
                        )
                        results.append(result)

    return results


KINDS = {"hello": "/hello", "computes": "/cpu?ms=5", "waits": "/wait?ms=30&cpu=3"}


def workers(logs: Path) -> list[dict[str, Any]]:
    """The peak of three handlers as workers are added."""

    results = []

    for variant in deployed(variants(4)):
        for processes in range(1, WORKERS + 1):
            with peak_cpus(), Running(replace(variant, processes=processes), logs) as server:
                for kind, path in KINDS.items():
                    results.append(cell(server, path, 64, 0, 10, 2, kind=kind, load="peak"))

    return results


def cores(logs: Path) -> list[dict[str, Any]]:
    """The peak of two handlers from the same workers as they are given more cores.

    The load generator has its larger share of the CPUs for as long as the
    server's leave it free.
    """

    usual = OPTIONS["server_cpus"].split(",")
    peak = (OPTIONS["peak_server_cpus"] or OPTIONS["server_cpus"]).split(",")

    if len(usual) <= 3:
        raise SystemExit("cores needs --server-cpus with a list of more than 3 CPUs")

    results = []

    for variant in deployed(variants(4)):
        for given in range(3, len(usual) + 1):
            division = peak_cpus() if given <= len(peak) else nullcontext()

            with division:
                before = OPTIONS["server_cpus"]
                OPTIONS["server_cpus"] = ",".join(usual[:given])

                try:
                    with Running(variant, logs) as server:
                        for kind in ("hello", "computes"):
                            results.append(
                                cell(
                                    server,
                                    KINDS[kind],
                                    64,
                                    0,
                                    5,
                                    2,
                                    kind=kind,
                                    cores=given,
                                    load="peak",
                                )
                            )
                finally:
                    OPTIONS["server_cpus"] = before

    return results


def rates(logs: Path) -> list[dict[str, Any]]:
    """What a hello costs each server as the load grows, short of its peak."""

    results = []

    for variant in deployed(variants(4)):
        with Running(variant, logs) as server:
            for rate in (300, 1000, 3000, 10000):
                results.append(cell(server, "/hello", 64, rate, 10, 2, load="rate"))

    return results


def loops(logs: Path) -> list[dict[str, Any]]:
    """What uvloop saves Muru over asyncio, for three handlers."""

    paths = {"hello": "/hello", "computes": "/cpu?ms=1", "waits": KINDS["waits"]}
    uvloop = next(v for v in deployed(variants(4)) if v.key.startswith("muru-asgi"))
    asyncio = replace(
        uvloop, key=f"{uvloop.key}-asyncio", label=f"{uvloop.label}, asyncio", loop="asyncio"
    )
    results = []

    for variant in (asyncio, uvloop):
        with peak_cpus(), Running(variant, logs) as server:
            for kind, path in paths.items():
                results.append(cell(server, path, 64, 0, 10, 3, kind=kind, load="peak"))

            results.append(cell(server, "/hello", 8, 300, 10, 3, kind="hello", load="idle"))

    return results


POOL_MIXES = {"even": "/block?ms=20", "uneven": "/block?mix=uneven"}


def pool(logs: Path) -> list[dict[str, Any]]:
    """A blocking handler on 8 threads a process, every server at the same rates."""

    tested = deployed(
        [
            *variants(8),
            Variant("muru-asgi-c8", "Muru ASGI, concurrency 8", "muru", "asgi", 8, 8, "run"),
        ]
    )
    results = []

    with Running(tested[0], logs) as server:
        measured = cell(server, POOL_MIXES["even"], 64, 0, 10, 2, mix="even", utilization=1.0)
        results.append(measured)
        capacity = measured["rps"]

    for variant in tested:
        with Running(variant, logs) as server:
            for mix, path in POOL_MIXES.items():
                for utilization in (0.5, 0.75, 0.9):
                    rate = capacity * utilization
                    results.append(
                        cell(
                            server,
                            path,
                            0,
                            rate,
                            20,
                            2,
                            visit=VISIT,
                            mix=mix,
                            utilization=utilization,
                        )
                    )

    return results


# gunicorn's --worker-connections, on 8 threads: the same, one more, twice and
# four times. It keeps as many idle connections open as that is more than the
# threads, so with the same it closes each after its response.

ACCEPT_LIMITS = (8, 9, 16, 32)


def accept(logs: Path) -> list[dict[str, Any]]:
    """The pool loads on gunicorn and uvicorn, as they come and with connections spread.

    Their processes share one listening socket, and with a handler that
    waits one process accepts nearly every connection. gunicorn is run
    again with limits on the connections a process holds, from the number of
    its threads to four times that, and uvicorn with a listening socket for
    each process. Behind nginx, whose connections count toward the limit
    too, gunicorn is run at three quarters load alone. The rates are those
    the pool scenario measured.
    """

    capacity = next(c["rps"] for c in results_of(logs, "pool") if c["utilization"] == 1.0)
    plain = {variant.key: variant for variant in variants(8)}
    gunicorn, uvicorn = plain["gunicorn"], plain["uvicorn"]
    limited = {0: gunicorn}

    for limit in ACCEPT_LIMITS:
        limited[limit] = replace(
            gunicorn,
            key=f"gunicorn-wc{limit}",
            label=f"gunicorn, --worker-connections {limit}",
            worker_connections=limit,
        )

    tested = [
        *limited.values(),
        uvicorn,
        replace(
            uvicorn, key="uvicorn-sockets", label="uvicorn, a socket a process", own_sockets=True
        ),
    ]
    placed = [(variant, (0.5, 0.75, 0.9)) for variant in tested]
    placed += [
        (behind(limited[limit], front), (0.75,))
        for front in ("nginx-unix-close", "nginx-unix-keepalive")
        for limit in (0, *ACCEPT_LIMITS[:3])
    ]
    asked = {variant.server for variant in chosen(tested)}
    results = []

    for variant, loads in placed:
        if variant.server not in asked:
            continue

        with Running(variant, logs) as server:
            for mix, path in POOL_MIXES.items():
                for utilization in loads:
                    rate = capacity * utilization
                    results.append(
                        cell(
                            server,
                            path,
                            0,
                            rate,
                            20,
                            2,
                            visit=VISIT,
                            mix=mix,
                            utilization=utilization,
                        )
                    )

    return results


def proxy(logs: Path) -> list[dict[str, Any]]:
    """The hello loads with every server behind nginx."""

    results = []

    # Each arrangement is written as it finishes, so that a run of some of
    # them leaves the others' results from an earlier run in place.

    for front in OPTIONS["fronts"].split(","):
        measured = []

        for variant in variants(4):
            placed = behind(as_mode(variant, OPTIONS["proxy_muru"]), front)

            with Running(placed, logs) as server:
                measured += hello_loads(server)

        (logs / f"proxy-{front}.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    return results


def rates_measured(logs: Path) -> dict[tuple[str, str], float]:
    """The capacity the uneven scenario found for each interface and mix."""

    rates: dict[tuple[str, str], float] = {}

    for result in results_of(logs, "uneven"):
        if result["utilization"] == 1.0:
            key = (result["interface"], result["mix"])
            rates[key] = min(result["rps"], rates.get(key, float("inf")))

    return rates


def proxy_visits(logs: Path) -> list[dict[str, Any]]:
    """Uneven request costs as visits, every server behind nginx in each arrangement."""

    rates = rates_measured(logs)
    results = []

    for front in OPTIONS["fronts"].split(","):
        measured = []

        for variant in deployed(variants(4)):
            with Running(behind(variant, front), logs) as server:
                measured += visit_loads(server, rates)

        (logs / f"proxy-visits-{front}.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    return results


# What the tls scenario measures, in parts that can be run by themselves: the
# peaks with a connection for each request, and the rest, for the servers on
# their own and behind nginx.

TLS_PARTS = ("alone-new", "alone-rest", "behind-new", "behind-rest")


def tls(logs: Path) -> list[dict[str, Any]]:
    """Every server with TLS: terminating it itself, and behind nginx terminating it.

    How nginx reaches the server does not change how it terminates TLS, so
    one arrangement stands for the others. The same loads without TLS are
    in hello, uneven and proxy-visits, except the peak with a connection
    for each request, which is measured here both ways.
    """

    parts = OPTIONS["tls_parts"].split(",")
    results = []

    for where, front in (("alone", ""), ("behind", "nginx-unix-keepalive")):
        measured = []

        for variant in deployed(variants(4)):
            placed = behind(variant, front) if front else variant
            secured = replace(placed, key=f"{placed.key}+tls", tls=True)

            # A load generator does its own half of every connection and
            # handshake, so it needs its larger share of the CPUs for these,
            # with nginx in front or not.

            for arranged in (placed, secured) if f"{where}-new" in parts else ():
                with peak_cpus(), Running(arranged, logs) as server:
                    measured.append(
                        cell(
                            server,
                            "/hello",
                            64,
                            0,
                            10,
                            3,
                            reuse=False,
                            load="peak, new connections",
                        )
                    )

            if f"{where}-rest" not in parts:
                continue

            # Over connections kept open nginx, which shares the servers'
            # CPUs, and they are what limits the peak behind it, so it keeps
            # the usual division.

            with nullcontext() if front else peak_cpus(), Running(secured, logs) as server:
                measured.append(cell(server, "/hello", 64, 0, 10, 3, load="peak"))

            with Running(secured, logs) as server:
                others = () if front else (1, 6)
                measured += visit_loads(server, rates_measured(logs), others=others)

        if measured:
            (logs / f"tls-{front or 'none'}.json").write_text(json.dumps(measured, indent=1) + "\n")

        results += measured

    return results


def keys(logs: Path) -> list[dict[str, Any]]:
    """What a new HTTPS connection costs by the type of the certificate's key.

    One server that terminates TLS itself and one behind nginx are enough,
    since the handshake is done by the TLS library each was built with and
    not by what is behind it. Each request comes on a connection of its own,
    with a full handshake and then with the session of an earlier one
    resumed. The rate is low, so the cost is of a server with little to do:
    a request costs less at its peak, and the two are not to be compared.
    """

    plain = {variant.key: variant for variant in deployed(variants(4))}
    tested = [plain["muru-wsgi-daemon"], behind(plain["uvicorn"], "nginx-unix-keepalive")]
    results = []

    for variant in tested:
        for certificate in CERTIFICATES:
            secured = replace(variant, key=f"{variant.key}+tls", tls=True, certificate=certificate)

            with Running(secured, logs) as server:
                for resume in (False, True):
                    results.append(
                        cell(server, "/hello", 0, 300, 20, 3, visit=1, resume=resume, load="rate")
                    )

    return results


def sites(logs: Path) -> list[dict[str, Any]]:
    """Every server with TLS, as it would be deployed.

    gunicorn and uvicorn have nginx in front, as their documentation
    recommends, and Muru and Granian take connections themselves. All of
    them have the same CPUs, nginx's included, so the peaks can be read
    beside each other.
    """

    rates = rates_measured(logs)
    results = []

    for variant in deployed(variants(4)):
        proxied = variant.server in ("gunicorn", "uvicorn")

        for front in ("nginx-unix-close", "nginx-unix-keepalive") if proxied else ("",):
            placed = behind(variant, front) if front else variant
            secured = replace(placed, key=f"{placed.key}+tls", tls=True)

            for processes in (1, WORKERS):
                with peak_cpus(), Running(replace(secured, processes=processes), logs) as server:
                    results.append(cell(server, "/hello", 64, 0, 5, 3, kind="hello", load="peak"))

                    for kind, path in KINDS.items():
                        results.append(
                            cell(
                                server,
                                path,
                                64,
                                0,
                                5,
                                3,
                                reuse=False,
                                kind=kind,
                                load="peak, new connections",
                            )
                        )

            if front == "nginx-unix-close":
                with Running(secured, logs) as server:
                    results += visit_loads(server, rates)

    return results


def idle(logs: Path) -> list[dict[str, Any]]:
    """Visits that leave their connections open for 5 seconds after their last request.

    At half load that is about 2,000 idle connections at any moment, more
    than the processes of Granian 2.8 accept unless told to take more.
    """

    rates = rates_measured(logs)
    results = []

    for variant in chosen(deployed(variants(4))):
        for held in (0.0, 5.0):
            with Running(variant, logs) as server:
                result = cell(
                    server,
                    MIXES["uneven"],
                    0,
                    rates[variant.interface, "uneven"] * 0.5,
                    15,
                    3,
                    visit=VISIT,
                    idle=held,
                    mix="uneven",
                    utilization=0.5,
                )
                results.append(result)

    return results


class Beside:
    """One request after another for a path, until another load has been measured beside them."""

    def __init__(self, variant: Variant, path: str) -> None:
        self.process = subprocess.Popen(
            oha_command(variant, path, 1, 0, 3600), stdout=subprocess.PIPE, text=True
        )

    def finish(self) -> dict[str, Any]:
        """Stop sending them, and say how many there were and how long they took."""

        # oha reports what it has seen when it is interrupted.

        self.process.send_signal(signal.SIGINT)
        report = json.loads(self.process.communicate()[0])
        middle = report["latencyPercentilesSuccessful"]["p50"]
        return {
            "answered": report["statusCodeDistribution"].get("200", 0),
            "p50_ms": middle and middle * 1000,
        }


# How the quick requests of slowest arrive, which can be run by themselves:
# each on a new connection, or over connections kept open.

SLOWEST_PARTS = ("new", "kept")

# How long the slow request that others run beside computes, in ms. At 500 a
# thread helps and at 50 it may not: the two between them show where it turns.

LENGTHS = (50, 100, 200, 500)


def slowest(logs: Path) -> list[dict[str, Any]]:
    """Quick requests to a worker that always has one slow request to run.

    One worker process, so that no other can take the quick requests. They
    compute for 1 ms and arrive at random moments, 20 a second, each on a
    connection of its own. Under ASGI both run on the event loop, both
    through asyncio.to_thread, or only the slow one does; under WSGI every
    request has a thread. The other servers are measured beside a request of
    500 ms, and Muru beside shorter ones too, and with a shorter switch
    interval beside the shortest and the longest.

    A server that accepts connections in Python pays for that as well, so
    beside the request of 500 ms every server is measured again with the
    quick ones over connections kept open, 20 a second evenly spaced.
    """

    parts = OPTIONS["slowest_parts"].split(",")
    alone = [replace(variant, processes=1) for variant in chosen(deployed(variants(4)))]
    tested = [(variant, LENGTHS if variant.server == "muru" else LENGTHS[-1:]) for variant in alone]
    tested += [
        (
            replace(
                variant,
                key=f"{variant.key}-1ms",
                label=f"{variant.label}, switch interval 1 ms",
                switch_interval="1ms",
            ),
            (LENGTHS[0], LENGTHS[-1]),
        )
        for variant in alone
        if variant.server == "muru"
    ]
    results = []

    for variant, lengths in tested:
        ways = [("/cpu", "/cpu"), ("/thread", "/thread"), ("/cpu", "/thread")]
        ways = ways if variant.interface == "asgi" else ways[:1]
        kept = not variant.switch_interval

        for length, (quick, slow), part in itertools.product(lengths, ways, parts):
            if part == "kept" and (length != LENGTHS[-1] or not kept):
                continue

            path = f"{slow}?ms={length}"
            arriving: dict[str, Any] = {"visit": 1, "random": True} if part == "new" else {}

            # A start for each, as what one leaves waiting would be in the
            # way of the next.

            with Running(variant, logs) as server:
                beside = Beside(variant, path)
                time.sleep(2)
                measured = cell(
                    server,
                    f"{quick}?ms=1",
                    0 if part == "new" else 32,
                    20,
                    30,
                    3,
                    beside=path,
                    slow_ms=length,
                    switch_interval=variant.switch_interval,
                    **arriving,
                )
                measured["slow_requests"] = beside.finish()
                results.append(measured)

    return results


def groups(logs: Path) -> list[dict[str, Any]]:
    """Requests that compute, the slow ones in the same workers and in a worker group of their own.

    The mixture is that of sharing, at three quarters of what the ASGI
    servers serve of it, and the slow requests have a path of their own. Muru
    has 4 workers either way: all of them for every request, or 2 for the
    slow requests and 2 for the rest. Each is started three times.

    The arrangements without a group are measured again with a tenth as many
    slow requests, each ten times as long. The workers have the same work to
    do either way, so the two tell the length of the slow requests from how
    much of the work is theirs.
    """

    rate = rates_measured(logs)["asgi", "uneven"] * 0.75
    plain = {variant.interface: variant for variant in deployed(variants(4))[::3]}
    short, long = (51, 0.02), (501, 0.002)
    ways = [
        ("asgi", "/cpu", "/slow/cpu", short, False),
        ("asgi", "/thread", "/slow/thread", short, False),
        ("asgi", "/cpu", "/slow/thread", short, False),
        ("asgi", "/cpu", "/slow/cpu", short, True),
        ("wsgi", "/cpu", "/slow/cpu", short, False),
        ("wsgi", "/cpu", "/slow/cpu", short, True),
        ("asgi", "/cpu", "/slow/cpu", long, False),
        ("asgi", "/thread", "/slow/thread", long, False),
        ("asgi", "/cpu", "/slow/thread", long, False),
    ]
    starts: list[list[dict[str, Any]]] = [[] for _ in ways]

    # The starts go round the arrangements in turn, so that a slow spell
    # falls on them all.

    for _ in range(1 if OPTIONS["quick"] else 3):
        for found, (interface, quick, slow, (length, share), grouped) in zip(
            starts, ways, strict=True
        ):
            variant = plain[interface]

            if grouped:
                variant = replace(
                    variant,
                    key=f"{variant.key}-group",
                    label=f"{variant.label}, slow path in a worker group",
                    processes=2,
                    group=Group("slow", "/slow", 2, variant.threads),
                )

            with Running(variant, logs) as server:
                found.append(
                    cell(
                        server,
                        f"{quick}?ms=1",
                        0,
                        rate,
                        30,
                        1,
                        visit=VISIT,
                        slow=Slow(f"{slow}?ms={length}", share),
                        random=True,
                        utilization=0.75,
                    )
                )

    return [across_starts(found) for found in starts]


# The variant of each load measured, in order, which names the files their
# records are kept in.

KEPT: list[str] = []

# A worker whose requests take this many times the CPU of the fastest
# worker's is reported. Workers that are well agree to within a hundredth or
# two, or five in a hundred where threads take turns.

SLOW_WORKER = 1.15
RECORDS = Path("/tmp/muru-bench-records.csv")


def served_by(variant: Variant, name: str) -> dict[str, Any] | None:
    """What the visits client's records say of how the server shared the requests out.

    The records themselves are kept, compressed, where --records asks.
    """

    requests = records.read(RECORDS)

    if not requests:
        return None

    if OPTIONS["records"]:
        kept = Path(OPTIONS["records"]) / f"{name}-{variant.key}.csv.gz"
        kept.parent.mkdir(parents=True, exist_ok=True)

        with RECORDS.open("rb") as plain, gzip.open(kept, "wb", 6) as packed:
            shutil.copyfileobj(plain, packed)

    # An event loop is never full: it takes every request it is sent.

    room = variant.threads if variant.interface == "wsgi" else sys.maxsize
    grouped = variant.group.processes if variant.group and variant.group != STREAMS else 0
    return records.summarize(requests, variant.processes + grouped, room)


HELD = HERE / "held" / "target" / "release" / "held"
VISITS = HERE / "held" / "target" / "release" / "visits"


def visits_command(
    variant: Variant,
    path: str,
    rate: float,
    seconds: int,
    visit: int,
    idle: float = 0.0,
    slow: Slow | None = None,
    random: bool = False,
    seed: int = 1,
    resume: bool = True,
) -> list[str]:
    """The visits client's command line: visits of `visit` requests at `rate` a second.

    Every server is sent the same requests at the same moments for the same
    `seed`, each repeat having one of its own.
    """

    command = [str(VISITS), "--port", str(PORT), "--path", path, "--rate", f"{rate:.2f}"]
    command += ["--per-visit", str(visit), "--seconds", str(seconds)]

    command += ["--seed", str(seed), "--records", str(RECORDS)]

    if idle:
        command += ["--idle", f"{idle:g}"]

    if slow:
        command += ["--slow-path", slow.path, "--slow-share", f"{slow.share:g}"]

    if random:
        command.append("--random")

    if variant.tls:
        command.append("--tls")

    if not resume:
        command.append("--no-resume")

    return pinned(OPTIONS["load_cpus"], command)


def visits_run(report: dict[str, Any]) -> dict[str, Any]:
    """One run of the visits client, in the form a run of oha takes."""

    statuses: dict[str, int] = {}

    for line, count in report["statuses"].items():
        code = line.split()[1] if len(line.split()) > 1 else line
        statuses[code] = statuses.get(code, 0) + count

    every = report["all"] or {}
    return {
        "rps": report["rps"],
        "mean_ms": every.get("mean"),
        "p50_ms": every.get("p50"),
        "p90_ms": every.get("p90"),
        "p95_ms": every.get("p95"),
        "p99_ms": every.get("p99"),
        "success": sum(statuses.values())
        / max(1, sum(statuses.values()) + sum(report["errors"].values())),
        "ok": statuses.get("200", 0),
        "responses": sum(statuses.values()),
        "statuses": statuses,
        "errors": report["errors"],
        "visits": report["visits"],
        "resumed": report["resumed"],
        "reconnected": report["reconnected"],
        "first": report["first"],
        "rest": report["rest"],
        "connect": report["connect"],
        "late": report["late"],
    }


class Held:
    """Event streams the held client keeps open while loads run beside them."""

    def __init__(self, logs: Path, count: int, seconds: float, every: float = 1.0) -> None:
        self.out = logs / "held.txt"
        self.out.unlink(missing_ok=True)
        self.count = count
        self.seconds = seconds

        # Tens of thousands of streams come from several loopback
        # addresses, as many clients would, so that no one address runs
        # out of local ports.

        sources = max(1, min(250, count // 10000 + 1))
        ramp = max(2.0, count / 2000)
        self.ramp = ramp
        self.process = subprocess.Popen(
            pinned(
                OPTIONS["load_cpus"],
                [
                    str(HELD),
                    "--port",
                    str(PORT),
                    "--count",
                    str(count),
                    "--path",
                    f"/events?s={seconds:.0f}&every={every:g}",
                    "--ramp",
                    f"{ramp:g}",
                    "--sources",
                    str(sources),
                    "--out",
                    str(self.out),
                ],
            )
        )
        self.summary: dict[str, Any] = {}
        self.events: list[tuple[float, float]] = []

    def finish(self) -> None:
        """Wait for the streams to end and read what the client saw."""

        self.process.wait(self.seconds + self.ramp + 120)

        with self.out.open() as lines:
            self.summary = json.loads(next(lines))

            for line in lines:
                arrived, late = line.split()
                self.events.append((float(arrived), float(late)))

    def lateness(self, start: float, end: float) -> dict[str, float]:
        """How late the events that arrived between those times were, in ms."""

        late = sorted(late * 1000 for arrived, late in self.events if start <= arrived < end)

        if not late:
            return {"events": 0}

        def at(share: float) -> float:
            return late[min(len(late) - 1, int(share * len(late)))]

        return {
            "events": len(late),
            "mean_ms": statistics.fmean(late),
            "p50_ms": at(0.5),
            "p90_ms": at(0.9),
            "p99_ms": at(0.99),
            "max_ms": late[-1],
        }


def footprint(server: Running) -> dict[str, dict[str, float]]:
    """Resident memory and open descriptors of the server's processes, by role."""

    roles: dict[str, dict[str, float]] = {}

    for pid in server.descendants():
        try:
            command = Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode()
            status = Path(f"/proc/{pid}/status").read_text()
            descriptors = len(os.listdir(f"/proc/{pid}/fd"))
        except OSError:
            continue

        resident = re.search(r"VmRSS:\s+(\d+)", status)
        entry = roles.setdefault(
            role(server.variant, command), {"processes": 0, "rss_mb": 0.0, "fds": 0}
        )
        entry["processes"] += 1
        entry["rss_mb"] += int(resident.group(1)) / 1024 if resident else 0.0
        entry["fds"] += descriptors

    return roles


# The event streams in a process of their own: a WSGI view hands each to its
# worker's loop at once, so one thread does.

STREAMS = Group("streams", "/events", 1, 1)


def handoff_variants() -> list[Variant]:
    """The ways an application serves CPU views beside long-lived streams."""

    return [
        Variant(
            "muru-wsgi-handoff",
            "Muru WSGI, streams handed to ASGI",
            "muru",
            "wsgi",
            mode="daemon",
            entry="mixed_app:wsgi",
            handoff="asgi",
        ),
        Variant(
            "muru-asgi-thread",
            "Muru ASGI, CPU through to_thread",
            "muru",
            "asgi",
            mode="daemon",
            entry="mixed_app:asgi_thread",
        ),
        Variant(
            "muru-asgi-handoff",
            "Muru ASGI, CPU handed to WSGI",
            "muru",
            "asgi",
            mode="daemon",
            entry="mixed_app:asgi_handoff",
            handoff="wsgi",
        ),
        Variant(
            "granian-asgi-thread",
            "Granian ASGI, CPU through to_thread",
            "granian",
            "asgi",
            entry="mixed_app:asgi_thread",
        ),
    ]


def streams_beside(
    server: Running, held: int, loads: list[float], capacity: float, repeats: int
) -> list[dict[str, Any]]:
    """The uneven CPU mix at each load with streams open, and how late their events ran."""

    seconds = 15
    length = 10 + len(loads) * (repeats * (seconds + 2) + 6) + 10
    streams = Held(server_logs(server), held, length) if held else None
    results = []
    windows = []

    if streams:
        time.sleep(streams.ramp + 5)

    for load in loads:
        start = time.time()

        if load:
            result = cell(
                server,
                MIXES["uneven"],
                0,
                capacity * load,
                seconds,
                repeats,
                visit=VISIT,
                part="load",
                held=held,
                utilization=load,
            )
        else:
            time.sleep(seconds)
            result = {
                "variant": server.variant.key,
                "label": server.variant.label,
                "server": server.variant.server,
                "concurrency": server.variant.concurrency,
                "part": "load",
                "held": held,
                "utilization": 0.0,
                "valid": True,
            }

        windows.append((start, time.time()))
        result["footprint"] = footprint(server)
        results.append(result)

    if streams:
        streams.finish()

        for result, (start, end) in zip(results, windows, strict=True):
            result["streams"] = streams.summary
            result["lateness"] = streams.lateness(start, end)
            late = result["lateness"]
            print(
                f"    {held} streams at {result['utilization']:.0%}: {late.get('events')} events,"
                f" p50 {late.get('p50_ms', 0):.1f} p99 {late.get('p99_ms', 0):.1f} ms;"
                f" {streams.summary}",
                flush=True,
            )

    return results


def across_starts(cells: list[dict[str, Any]]) -> dict[str, Any]:
    """One load measured on several starts of a server, as one cell.

    The runs are put together and each figure is the median of the starts',
    the lateness of the streams' events included. `starts` keeps what each
    start gave.
    """

    joined = dict(cells[0])
    joined["runs"] = [run for cell in cells for run in cell.get("runs", [])]
    joined["valid"] = all(cell["valid"] for cell in cells)
    joined["disturbed"] = [cell["disturbed"] for cell in cells if cell.get("disturbed")]

    for name, value in cells[0].items():
        if name.endswith(("_ms", "_ms_per_request")) or name == "rps":
            seen = [cell[name] for cell in cells if cell[name] is not None]
            joined[name] = statistics.median(seen) if seen else value

    if "lateness" in joined:
        joined["lateness"] = {
            name: statistics.median(cell["lateness"][name] for cell in cells)
            for name in joined["lateness"]
        }

    joined["starts"] = [
        {name: cell.get(name) for name in ("p90_ms", "cpu_ms_per_request", "lateness", "muru")}
        for cell in cells
    ]
    return joined


def server_logs(server: Running) -> Path:
    """The directory the server's log is in, for the client's output beside it."""

    return Path(server.log.name).parent


def mixed(logs: Path) -> list[dict[str, Any]]:
    """CPU views beside long-lived streams, and how many streams and requests a worker takes."""

    parts = OPTIONS["mixed_parts"].split(",")
    results: list[dict[str, Any]] = []

    # The CPU traffic is the uneven mix, at shares of what Muru's WSGI
    # workers serve of it with nothing else open.

    tested = handoff_variants()

    if {"load", "limit"} & set(parts) and "muru" not in OPTIONS["servers"].split(","):
        limits = results_of(logs, "mixed-limit")
        capacity = limits[0]["rate"] / limits[0]["utilization"]
    elif {"load", "limit"} & set(parts):
        with Running(tested[0], logs) as server:
            found = cell(server, MIXES["uneven"], 32, 0, 10, 2, part="capacity", utilization=1.0)
            capacity = found["rps"]
            results.append(found)

    if "load" in parts:
        measured: list[dict[str, Any]] = []

        # The streams in a worker group of their own, beside the four the
        # CPU views keep; Granian's backpressure raised past the streams.
        # From 3.0 it limits the requests that wait for Python and not the
        # connections, so it is to be taken out when this is measured with
        # that version.

        arranged = [
            replace(tested[3], backpressure=1024) if variant.server == "granian" else variant
            for variant in tested
        ]
        arranged.append(
            replace(
                tested[0],
                key="muru-wsgi-handoff-group",
                label="Muru WSGI, streams handed to ASGI in a worker group",
                group=STREAMS,
            )
        )

        for variant in chosen(arranged):
            for held in (0, 2000):
                loads = [0.0, 0.5, 0.75, 0.9] if held else [0.5, 0.75, 0.9]

                # A start of its own for each run: one start can run the
                # same Python at half the speed of the next, as the host
                # places the virtual machine on faster or slower cores.

                starts = []

                for _ in range(1 if OPTIONS["quick"] else 3):
                    with Running(variant, logs) as server:
                        starts.append(streams_beside(server, held, loads, capacity, 1))

                measured += [across_starts(list(cells)) for cells in zip(*starts, strict=True)]

        (logs / "mixed-load.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    if "limit" in parts:
        measured = []

        # Muru's concurrency at 256 requests a process, which is how many
        # connections Granian 2.8 takes by default, with streams below, near
        # and past the 1,024 places; then at 8 a worker, as a pool of 8
        # threads would suggest.

        limited = [
            replace(variant, concurrency=256) if variant.server == "muru" else variant
            for variant in tested
        ]

        for variant in chosen(limited):
            for held in (500, 950, 1200):
                with Running(variant, logs) as server:
                    measured += streams_beside(server, held, [0.5], capacity, 2)

        for variant in chosen(tested[:3]):
            with Running(replace(variant, key=f"{variant.key}-c8", concurrency=8), logs) as server:
                measured += streams_beside(server, 200, [0.5], capacity, 2)

        (logs / "mixed-limit.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    if "concurrency" in parts:
        measured = []
        paths = {"even": "/io?ms=50&cpu=1", "uneven": "/io?ms=50&cpu=1&slow=0.02&slowms=50"}
        base = tested[1]
        rates: dict[str, float] = {}

        # What the event loop serves of a view that awaits 50 ms and then
        # computes for 1 ms, with nothing holding it back, then the same at
        # each concurrency from far too few places to the default.

        with Running(replace(base, concurrency=1000), logs) as server:
            for mix, path in paths.items():
                found = cell(
                    server, path, 1024, 0, 10, 2, part="concurrency", mix=mix, utilization=1.0
                )
                rates[mix] = found["rps"]
                measured.append(found)

        for concurrency in (8, 16, 32, 64, 128, 256, 1000):
            variant = replace(base, key=f"muru-asgi-io-c{concurrency}", concurrency=concurrency)

            with Running(variant, logs) as server:
                for mix, path in paths.items():
                    for load in (0.5, 0.9, 1.2):
                        measured.append(
                            cell(
                                server,
                                path,
                                2048,
                                rates[mix] * load,
                                15,
                                2,
                                part="concurrency",
                                mix=mix,
                                utilization=load,
                            )
                        )

        (logs / "mixed-concurrency.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    if "capacity" in parts:
        measured = []

        # How many streams 4 workers hold, an event a second on each, and
        # then an event every 10 seconds, with concurrency out of the way:
        # what each costs in memory, descriptors and CPU, and how late
        # events run once the event loops are busy.

        unlimited = replace(tested[1], key="muru-asgi-streams", concurrency=1_000_000)
        points = [(count, 1.0) for count in (1000, 5000, 10000, 20000, 40000)]
        points += [(count, 10.0) for count in (40000, 80000)]

        for count, every in points:
            with Running(unlimited, logs) as server:
                idle = footprint(server)
                streams = Held(logs, count, count / 2000 + 40, every)
                time.sleep(streams.ramp + 8)
                cpu_before = server.descendants()
                start = time.time()
                time.sleep(20)
                end = time.time()
                cpu_after = server.descendants()
                holding = footprint(server)
                streams.finish()
                used = sum(cpu_after.get(pid, 0.0) - spent for pid, spent in cpu_before.items())
                result = {
                    "variant": unlimited.key,
                    "part": "capacity",
                    "held": count,
                    "every": every,
                    "streams": streams.summary,
                    "lateness": streams.lateness(start, end),
                    "idle": idle,
                    "footprint": holding,
                    "cpu_share": used / (end - start),
                }
                print(
                    f"  {count} streams, an event every {every:g} s: {streams.summary}"
                    f" late {result['lateness']} cpu {result['cpu_share']:.2f} footprint {holding}",
                    flush=True,
                )
                measured.append(result)

        (logs / "mixed-capacity.json").write_text(json.dumps(measured, indent=1) + "\n")
        results += measured

    return results


SCENARIOS = {
    "hello": hello,
    "share": share,
    "uneven": uneven,
    "sharing": sharing,
    "workers": workers,
    "cores": cores,
    "rates": rates,
    "loops": loops,
    "pool": pool,
    "accept": accept,
    "proxy": proxy,
    "proxy-visits": proxy_visits,
    "tls": tls,
    "keys": keys,
    "sites": sites,
    "idle": idle,
    "slowest": slowest,
    "groups": groups,
    "mixed": mixed,
}


def calibrate() -> float:
    """Measure how much work a millisecond of Python is, once for every server.

    The test application reads it from a file, so that a request costs the
    same in every process of every server. The most of ten measurements is
    kept, each in a process of its own on the servers' CPUs.
    """

    PER_MS_FILE.parent.mkdir(parents=True, exist_ok=True)
    PER_MS_FILE.unlink(missing_ok=True)
    command = [sys.executable, "-c", "import pages_app; print(pages_app.PER_MS)"]
    found = []

    for _ in range(10):
        measured = subprocess.run(
            pinned(OPTIONS["server_cpus"], command),
            capture_output=True,
            text=True,
            check=True,
            cwd=HERE,
        )
        found.append(float(measured.stdout))

    PER_MS_FILE.write_text(f"{max(found)}\n")
    return max(found)


def machine() -> dict[str, Any]:
    """The processor, how its threads pair into cores, and the settings its speed depends on."""

    def says(path: str) -> str | None:
        try:
            return Path(path).read_text().strip()
        except OSError:
            return None

    cpu = "/sys/devices/system/cpu"
    model = re.search(r"^model name\s*:\s*(.+)$", says("/proc/cpuinfo") or "", re.MULTILINE)
    count = os.cpu_count() or 0
    return {
        "model": model.group(1) if model else None,
        "virtual_machine": "hypervisor" in (says("/proc/cpuinfo") or ""),
        "siblings": {n: says(f"{cpu}/cpu{n}/topology/thread_siblings_list") for n in range(count)},
        "max_mhz": {
            n: int(says(f"{cpu}/cpu{n}/cpufreq/scaling_max_freq") or 0) // 1000
            for n in range(count)
        },
        "governor": says(f"{cpu}/cpu0/cpufreq/scaling_governor"),
        "boost": says(f"{cpu}/cpufreq/boost"),
        "clock": says("/sys/devices/system/clocksource/clocksource0/current_clocksource"),
    }


def command_line(variant: Variant) -> str:
    """The command that starts a server, without where this machine keeps its files."""

    said = " ".join(variant.command()[0])
    return said.replace(f"{ROOT}/", "").replace(f"{Path.home()}/", "~/")


def check_muructl() -> None:
    """Stop when there is no muructl to measure."""

    if not MURUCTL.is_file():
        sys.exit(f"there is no {MURUCTL}: build it with `just pgo`, or name another in MURUCTL")


def manifest() -> dict[str, Any]:
    """What ran where: the machine, the versions and each server's command line."""

    version = subprocess.run(
        [str(MURUCTL), "--version"], capture_output=True, text=True, check=False
    ).stdout.strip()
    packages: dict[str, str | None] = {}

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
        "hardware": machine(),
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
        "peak_server_cpus": OPTIONS["peak_server_cpus"] or OPTIONS["server_cpus"],
        "peak_load_cpus": OPTIONS["peak_load_cpus"] or OPTIONS["load_cpus"],
        "proxy_muru": OPTIONS["proxy_muru"],
        "iterations_per_ms": calibrate(),
        "commands": {variant.key: command_line(variant) for variant in tested},
    }


def main() -> int:
    """Run the scenarios named, or all of them, and write their results."""

    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument(
        "scenarios",
        nargs="*",
        help=f"{', '.join(SCENARIOS)}; all by default",
    )
    parser.add_argument(
        "--server-cpus", default="", help="CPUs for the server, as taskset -c takes"
    )
    parser.add_argument("--load-cpus", default="", help="CPUs for the load generator")
    parser.add_argument(
        "--peak-server-cpus", default="", help="the same, for the peaks of quick responses"
    )
    parser.add_argument(
        "--peak-load-cpus", default="", help="the same, for the peaks of quick responses"
    )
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
    parser.add_argument(
        "--mixed-parts",
        default=OPTIONS["mixed_parts"],
        help="the parts of mixed to run: load, limit, concurrency, capacity",
    )
    parser.add_argument(
        "--tls-parts",
        default=OPTIONS["tls_parts"],
        help=f"the parts of tls to run: {', '.join(TLS_PARTS)}",
    )
    parser.add_argument(
        "--slowest-parts",
        default=OPTIONS["slowest_parts"],
        help="how the quick requests of slowest arrive: new connections, kept ones, or both",
    )
    parser.add_argument(
        "--records",
        default="",
        help="a directory to keep a record of every request sent as a visit in",
    )
    parser.add_argument(
        "--servers",
        default=OPTIONS["servers"],
        help="the servers that accept, idle, mixed, slowest, groups, overload and burst measure",
    )
    parser.add_argument(
        "--earlier",
        default="",
        help="the directory of an earlier run, for the rates that a scenario takes from another",
    )
    parser.add_argument("--out", type=Path, help="the directory to write results to")
    args = parser.parse_args()
    OPTIONS["server_cpus"], OPTIONS["load_cpus"] = args.server_cpus, args.load_cpus
    OPTIONS["peak_server_cpus"] = args.peak_server_cpus
    OPTIONS["peak_load_cpus"] = args.peak_load_cpus
    OPTIONS["quick"] = "yes" if args.quick else ""
    OPTIONS["proxy_muru"], OPTIONS["fronts"] = args.proxy_muru, args.fronts
    OPTIONS["mixed_parts"], OPTIONS["records"] = args.mixed_parts, args.records
    OPTIONS["tls_parts"], OPTIONS["slowest_parts"] = args.tls_parts, args.slowest_parts
    OPTIONS["servers"], OPTIONS["earlier"] = args.servers, args.earlier

    # Servers holding thousands of connections need more descriptors than
    # a login shell's 1024; the packaged systemd units give the daemon
    # 1048576, and the servers started here inherit the hard limit.

    _, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (hard, hard))

    unknown = [name for name in args.scenarios if name not in SCENARIOS]
    unknown += [front for front in args.fronts.split(",") if front not in FRONTS]
    unknown += [part for part in args.tls_parts.split(",") if part not in TLS_PARTS]
    unknown += [part for part in args.slowest_parts.split(",") if part not in SLOWEST_PARTS]
    servers = {variant.server for variant in variants(4)}
    unknown += [name for name in args.servers.split(",") if name not in servers]

    if unknown:
        parser.error(f"unknown scenario, front, part or server: {', '.join(unknown)}")

    if not Path("/proc/self/stat").exists():
        print("these measurements run on Linux: see the module's docstring", file=sys.stderr)
        return 2

    check_muructl()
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
