"""The training load of muructl's profile-guided optimization (ADR 0157).

`maturin build --pgo` builds muructl so that it records which of its code
runs, runs this with that build first on PATH, and builds it again with what
was recorded:

    python packaging/pgo/train.py

It runs the application beside it, app.py, under `muructl run`, over WSGI and
then over ASGI, and sends it requests as clients of several kinds do. The
compiler takes what none of them reaches to be hardly ever run and makes it
small instead of fast, so what a busy edge does belongs here: HTTP/1.1 with
and without TLS, on connections kept open and on new ones, HTTP/2,
WebSockets, posted forms, static files and compressed responses.

Compressing is kept to a few requests. It runs its inner loops so many
times that, at the rate of the rest, the compiler would take little else to
be worth making fast.

It needs Python and nothing from PyPI. When the interpreter running it has
no runtime library, it is built from this source with maturin and unpacked
into that interpreter's environment, which is the temporary one maturin made.

A response with the wrong status, a client that fails or a muructl that does
not stop cleanly fails the training, and the build with it.
"""

from __future__ import annotations

import argparse
import functools
import importlib.util
import multiprocessing
import os
import shutil
import signal
import socket
import ssl
import struct
import subprocess
import sys
import sysconfig
import tempfile
import threading
import time
import zipfile
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import NoReturn

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]

# How many processes send requests, and how many connections each keeps.

CLIENTS = 4
CONNECTIONS = 16

START_SECONDS = 60
STOP_SECONDS = 60
REPLY_SECONDS = 30

# What a browser sends with a request, besides the host.

BROWSER = (
    ("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
    ("accept-language", "en-US,en;q=0.5"),
    ("cookie", "session=0123456789abcdef; csrftoken=fedcba9876543210; theme=dark"),
    ("referer", "https://localhost/page"),
    ("sec-fetch-mode", "navigate"),
    ("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0"),
)

FORM = b"name=" + b"x" * 2000


@dataclass(frozen=True)
class Load:
    """One kind of request, sent by every connection for some seconds."""

    path: str
    seconds: float
    protocol: str = "http/1.1"
    tls: bool = False
    status: int = 200
    headers: tuple[tuple[str, str], ...] = ()
    body: bytes = b""

    # Whether a connection is kept for the next request.

    kept: bool = True

    # Seconds a connection waits between its requests.

    pause: float = 0.0

    # The most requests a connection sends, or 0 for no limit.

    most: int = 0


COMPRESSED = (*BROWSER, ("accept-encoding", "gzip, deflate, br, zstd"))
GZIPPED = (*BROWSER, ("accept-encoding", "gzip"))
POSTED = (*BROWSER, ("content-type", "application/x-www-form-urlencoded"))

LOADS = (
    Load("/hello", 5),
    Load("/hello", 2, pause=0.05),
    Load("/hello", 2, kept=False),
    Load("/items", 3, headers=BROWSER),
    Load("/page", 2, headers=BROWSER),
    Load("/page", 2, headers=COMPRESSED, most=5),
    Load("/page", 2, headers=GZIPPED, most=5),
    Load("/form", 2, headers=POSTED, body=FORM),
    Load("/missing", 1, headers=BROWSER, status=404),
    Load("/stream", 1, headers=BROWSER),
    Load("/static/app.py", 1, headers=BROWSER),
    Load("/hello", 3, tls=True),
    Load("/hello", 2, tls=True, kept=False),
    Load("/items", 2, tls=True, headers=BROWSER),
    Load("/hello", 2, "h2", tls=True),
    Load("/items", 2, "h2", tls=True, headers=BROWSER),
    Load("/page", 1, "h2", tls=True, headers=BROWSER),
    Load("/form", 1, "h2", tls=True, headers=POSTED, body=FORM),
)

SOCKETS = (Load("/echo", 2, "websocket"), Load("/echo", 1, "websocket", tls=True))


def fail(message: str) -> NoReturn:
    """Stop the training, and the build that waits for it."""

    raise SystemExit(f"train.py: {message}")


@functools.cache
def tls(protocol: str) -> ssl.SSLContext:
    """Return what a TLS connection that asks for a protocol is made with."""

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    context.set_alpn_protocols([protocol])
    return context


class Connection:
    """A connection to the edge, read as a stream of bytes."""

    def __init__(self, port: int, load: Load) -> None:
        self.load = load
        self.sock = socket.create_connection(("127.0.0.1", port), REPLY_SECONDS)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)

        if load.tls:
            context = tls("h2" if load.protocol == "h2" else "http/1.1")
            self.sock = context.wrap_socket(self.sock, server_hostname="localhost")

        self.file = self.sock.makefile("rb")

    def exactly(self, size: int) -> bytes:
        """Read that many bytes."""

        data = self.file.read(size)

        if len(data) != size:
            raise ConnectionError("the edge closed the connection")

        return data

    def close(self) -> None:
        """Close the connection."""

        self.file.close()
        self.sock.close()


class Http1(Connection):
    """A connection that speaks HTTP/1.1."""

    def __init__(self, port: int, load: Load) -> None:
        super().__init__(port, load)
        headers = [("host", "localhost"), *load.headers]

        if load.body:
            headers.append(("content-length", str(len(load.body))))

        if not load.kept:
            headers.append(("connection", "close"))

        method = "POST" if load.body else "GET"
        lines = [f"{method} {load.path} HTTP/1.1", *(f"{name}: {value}" for name, value in headers)]
        self.message = "\r\n".join([*lines, "", ""]).encode() + load.body

    def request(self) -> int:
        """Send the request, read its response and return the status."""

        self.sock.sendall(self.message)
        return self.response()

    def response(self) -> int:
        """Read a response and return its status."""

        status = int(self.file.readline().split()[1])
        length = 0
        chunked = False

        while (line := self.file.readline()) not in (b"\r\n", b""):
            name, _, value = line.partition(b":")

            if name.lower() == b"content-length":
                length = int(value)
            elif name.lower() == b"transfer-encoding":
                chunked = True

        if not chunked:
            self.exactly(length)
            return status

        while size := int(self.file.readline(), 16):
            self.exactly(size + 2)

        self.file.readline()
        return status


class Http2(Connection):
    """A connection that speaks HTTP/2, with one request at a time.

    The first request's headers go into the connection's table and later
    ones name them there, as a browser's do.
    """

    DATA, HEADERS, SETTINGS, PING, GOAWAY, WINDOW_UPDATE = 0, 1, 4, 6, 7, 8
    END_STREAM, END_HEADERS, ACK = 1, 4, 1

    def __init__(self, port: int, load: Load) -> None:
        super().__init__(port, load)
        self.stream = 1
        window = 2**31 - 1

        # Windows as large as they go, so that none has to be opened again.

        self.sock.sendall(
            b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"
            + self.frame(self.SETTINGS, 0, 0, struct.pack(">HI", 4, window))
            + self.frame(self.WINDOW_UPDATE, 0, 0, struct.pack(">I", window - 65535))
        )

        method = "POST" if load.body else "GET"
        headers = [
            (":method", method),
            (":scheme", "https"),
            (":authority", "localhost"),
            (":path", load.path),
            *load.headers,
        ]

        if load.body:
            headers.append(("content-length", str(len(load.body))))

        self.first = b"".join(self.literal(name, value) for name, value in headers)

        # The table's newest entry is number 62, after the 61 every
        # connection has.

        self.later = bytes(0x80 | (62 + n) for n in reversed(range(len(headers))))

    @staticmethod
    def frame(kind: int, flags: int, stream: int, payload: bytes) -> bytes:
        """Return a frame, with its header."""

        head = struct.pack(">I", len(payload))[1:] + bytes([kind, flags])
        return head + struct.pack(">I", stream) + payload

    @staticmethod
    def literal(name: str, value: str) -> bytes:
        """Return a header sent in full, to be kept in the connection's table."""

        def text(part: str) -> bytes:
            size = len(part)

            if size < 127:
                return bytes([size]) + part.encode()

            return bytes([127, size - 127]) + part.encode()

        return b"\x40" + text(name) + text(value)

    def request(self) -> int:
        """Send the request, read its response and return the status."""

        block = self.first if self.stream == 1 else self.later
        flags = self.END_HEADERS | (0 if self.load.body else self.END_STREAM)
        message = self.frame(self.HEADERS, flags, self.stream, block)

        if self.load.body:
            message += self.frame(self.DATA, self.END_STREAM, self.stream, self.load.body)

        self.sock.sendall(message)
        status = self.response()
        self.stream += 2
        return status

    def response(self) -> int:
        """Read frames to the end of the request's stream and return the status.

        A 200 is number 8 of the table every connection has, which is as far
        as the headers are read: any other status is returned as 0.
        """

        status = 0

        while True:
            head = self.exactly(9)
            size = int.from_bytes(head[:3], "big")
            kind, flags = head[3], head[4]
            stream = int.from_bytes(head[5:], "big")
            payload = self.exactly(size)

            if kind == self.SETTINGS and not flags & self.ACK:
                self.sock.sendall(self.frame(self.SETTINGS, self.ACK, 0, b""))
            elif kind == self.PING and not flags & self.ACK:
                self.sock.sendall(self.frame(self.PING, self.ACK, 0, payload))
            elif kind == self.GOAWAY:
                raise ConnectionError("the edge ended the HTTP/2 connection")
            elif stream == self.stream:
                if kind == self.HEADERS and b"\x88" in payload[:4]:
                    status = 200

                if kind in (self.DATA, self.HEADERS) and flags & self.END_STREAM:
                    return status


class WebSocket(Http1):
    """A WebSocket, whose request is a message sent and its echo read."""

    TEXT = b"a message of a WebSocket, sent back as it came"

    def __init__(self, port: int, load: Load) -> None:
        super().__init__(port, load)
        lines = [
            f"GET {load.path} HTTP/1.1",
            "host: localhost",
            "connection: Upgrade",
            "upgrade: websocket",
            "sec-websocket-version: 13",
            "sec-websocket-key: MDEyMzQ1Njc4OWFiY2RlZg==",
        ]
        self.sock.sendall("\r\n".join([*lines, "", ""]).encode())

        if (status := self.response()) != 101:
            raise ConnectionError(f"the WebSocket was answered {status}")

        mask = bytes([1, 2, 3, 4])
        masked = bytes(byte ^ mask[n % 4] for n, byte in enumerate(self.TEXT))
        self.message = bytes([0x81, 0x80 | len(masked)]) + mask + masked

    def request(self) -> int:
        """Send the message and read it back, which counts as a 200."""

        self.sock.sendall(self.message)
        kind, size = self.exactly(2)
        text = self.exactly(size)
        return 200 if (kind, text) == (0x81, self.TEXT) else 0


KINDS: dict[str, Callable[[int, Load], Http1 | Http2]] = {
    "http/1.1": Http1,
    "h2": Http2,
    "websocket": WebSocket,
}


def visit(port: int, load: Load, until: float) -> int:
    """Send a load's requests, one at a time, and return how many there were."""

    connection: Http1 | Http2 | None = None
    count = 0

    while time.monotonic() < until and not (load.most and count >= load.most):
        if connection is None:
            connection = KINDS[load.protocol](port, load)

        status = connection.request()

        if status != load.status:
            raise ConnectionError(f"{load.path} was answered {status}, not {load.status}")

        count += 1

        if not load.kept:
            connection.close()
            connection = None

        if load.pause:
            time.sleep(load.pause)

    if connection is not None:
        connection.close()

    return count


def client(ports: tuple[int, int], loads: tuple[Load, ...]) -> None:
    """Send every load in turn over this process's connections.

    The process leaves with status 1 when one of them fails.
    """

    for load in loads:
        port = ports[1] if load.tls else ports[0]
        until = time.monotonic() + load.seconds
        counts: list[int] = []
        errors: list[str] = []

        def run(
            port: int = port,
            load: Load = load,
            until: float = until,
            counts: list[int] = counts,
            errors: list[str] = errors,
        ) -> None:
            try:
                counts.append(visit(port, load, until))
            except (OSError, ValueError, IndexError) as error:
                errors.append(f"{type(error).__name__}: {error}")

        threads = [threading.Thread(target=run) for _ in range(CONNECTIONS)]

        for thread in threads:
            thread.start()

        for thread in threads:
            thread.join()

        if errors or not sum(counts):
            what = f"{load.protocol} {load.path}{' over TLS' if load.tls else ''}"
            print(f"train.py: {what}: {errors[0] if errors else 'no requests'}", file=sys.stderr)
            sys.exit(1)


def free_port() -> int:
    """Return a port nothing listens on."""

    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def wait_for(process: subprocess.Popen[bytes], port: int) -> None:
    """Wait until the application answers, or fail when muructl leaves."""

    deadline = time.monotonic() + START_SECONDS

    while time.monotonic() < deadline:
        if process.poll() is not None:
            fail(f"muructl left with status {process.returncode} before it answered")

        try:
            if visit(port, Load("/hello", 1, most=1), time.monotonic() + 1) == 1:
                return
        except (OSError, ValueError, IndexError):
            time.sleep(0.1)

    fail(f"the application did not answer within {START_SECONDS} seconds")


def train(muructl: str, interface: str, work: Path) -> None:
    """Run the application over one interface and send it every load."""

    ports = (free_port(), free_port())
    command = [
        muructl,
        "run",
        f"app:{interface}",
        "--interface",
        interface,
        "--chdir",
        str(HERE),
        "--python",
        sys.executable,
        "--port",
        str(ports[0]),
        "--https",
        "--https-port",
        str(ports[1]),
        "--processes",
        "4",
        "--static",
        f"/static={HERE}",
        "--dashboard",
        "off",
        "--no-reload",
    ]

    # One of the two writes an access log and the other does not.

    if interface == "asgi":
        command += ["--access-log-file", str(work / "access.log")]
    else:
        command += ["--access-log", "none"]

    # The development certificate and the run's other files stay out of the
    # home directory.

    environment = {
        **os.environ,
        "HOME": str(work),
        "XDG_STATE_HOME": str(work / "state"),
        "XDG_CACHE_HOME": str(work / "cache"),
    }
    loads = LOADS + (SOCKETS if interface == "asgi" else ())
    began = time.monotonic()
    process = subprocess.Popen(command, env=environment)

    try:
        wait_for(process, ports[0])

        start = multiprocessing.get_context("spawn")
        clients = [start.Process(target=client, args=(ports, loads)) for _ in range(CLIENTS)]

        for one in clients:
            one.start()

        for one in clients:
            one.join()

        if any(one.exitcode for one in clients):
            fail(f"the load failed over {interface}")
    finally:
        # muructl writes what it recorded as it leaves, so it is never
        # killed unless it hangs.

        process.send_signal(signal.SIGTERM)

        try:
            process.wait(STOP_SECONDS)
        except subprocess.TimeoutExpired:
            process.kill()

    if process.returncode != 0:
        fail(f"muructl left with status {process.returncode} once it was told to stop")

    print(f"train.py: trained over {interface} in {time.monotonic() - began:.0f} s", flush=True)


def provide_runtime(work: Path) -> None:
    """Give this interpreter the runtime library, unless it has it.

    It is built from this source and unpacked into the environment.
    """

    if importlib.util.find_spec("muru") is not None:
        return

    print("train.py: building the runtime library to train with", flush=True)

    # For the machine this runs on, which in the containers that build for
    # musl is not the target muructl is built for, and without the settings
    # of the build that waits for this one.

    verbose = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=True)
    host = next(line.split()[1] for line in verbose.stdout.splitlines() if line[:5] == "host:")
    ours = ("MATURIN_", "CARGO_BUILD_TARGET", "CARGO_ENCODED_RUSTFLAGS", "LLVM_PROFILE_FILE")
    environment = {name: value for name, value in os.environ.items() if not name.startswith(ours)}

    subprocess.run(
        [
            "maturin",
            "build",
            "--release",
            "--target",
            host,
            "--interpreter",
            sys.executable,
            "--compatibility",
            "linux",
            "--out",
            str(work),
        ],
        cwd=ROOT / "packages" / "muru",
        env=environment,
        check=True,
    )

    with zipfile.ZipFile(next(work.glob("muru-*.whl"))) as wheel:
        wheel.extractall(sysconfig.get_path("platlib"))


def main() -> None:
    """Train the muructl on PATH, or the one that is named."""

    parser = argparse.ArgumentParser(description="Send muructl the training load of its build.")
    parser.add_argument("--muructl", help="the muructl to train, or the one on PATH")
    options = parser.parse_args()
    muructl = options.muructl or shutil.which("muructl")

    if muructl is None:
        fail("there is no muructl on PATH; name one with --muructl")

    # A socket's path is limited to about a hundred bytes, which macOS's own
    # temporary directory comes close to.

    with tempfile.TemporaryDirectory(prefix="muru-pgo-", dir="/tmp") as directory:
        work = Path(directory)
        provide_runtime(work)

        for interface in ("wsgi", "asgi"):
            train(muructl, interface, work)


if __name__ == "__main__":
    main()
