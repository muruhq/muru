"""A stand-in for cloudflared, for tests that cannot reach Cloudflare.

It takes the arguments Muru starts cloudflared with, answers `/ready` and
`/quicktunnel` on the `--metrics` address, and stands in for Cloudflare's
network with a loopback port of its own: a request to that port is sent on
to the address `--url` names, with the public host and the forwarding
headers Cloudflare adds.

Started with `run` as its last argument it is a named tunnel's agent. It
has no `--url` and answers no `/quicktunnel`. It takes its token from
`TUNNEL_TOKEN` and exits with status 1 without one. Where it sends
requests is what Cloudflare would have told it: the Unix socket named by
`FAKE_CLOUDFLARED_ORIGIN`, a variable only this stand-in reads, under the
public host `FAKE_CLOUDFLARED_HOSTNAME` names (`tunnel.example.com`
without it). `token.sha256` in the state directory is the digest of the
token it was given. With `FAKE_CLOUDFLARED_LAST_REQUEST` set, SIGTERM
makes it send one more request to its origin, after that many seconds, as
a request in flight would finish, and write the status to `last` before
it exits.

These variables set how it behaves:

- `FAKE_CLOUDFLARED_STATE` names a directory it writes what a test reads:
  `starts`, a line for each start with the name that start was given,
  `args.json`, the arguments of the last start, `env.json`, the names of
  the variables cloudflared reads that the last start had, `pid`, and
  `port`, the loopback port that stands in for the public address.

- `FAKE_CLOUDFLARED_MODE` is `ready` (the default), `never-ready`, which
  serves the metrics address but answers `/ready` with 503 for ever,
  `ready-when-told`, which answers `/ready` with 503 until the state
  directory has a file `ready`, or `exit`, which writes the lines of a
  refused quick tunnel and exits with status 1. A file `mode` in the
  state directory, read at the start, stands over the variable, so that
  a test gives the next agent started another mode than the one that
  runs.
"""

from __future__ import annotations

import hashlib
import http.client
import json
import os
import signal
import socket
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

CLIENT = "203.0.113.7"
HOP_BY_HOP = {"connection", "keep-alive", "transfer-encoding", "host", "content-length"}


def option(arguments: list[str], name: str) -> str:
    """The value that follows `name` among the arguments."""

    return arguments[arguments.index(name) + 1]


def split_address(address: str) -> tuple[str, int]:
    host, _, port = address.rpartition(":")
    return host, int(port)


class Quiet(BaseHTTPRequestHandler):
    """A handler that writes no request lines to standard error."""

    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: object) -> None:
        pass

    def answer(self, status: int, body: bytes, headers: list[tuple[str, str]]) -> None:
        self.send_response_only(status)

        for name, value in headers:
            self.send_header(name, value)

        self.send_header("Content-Length", str(len(body)))
        self.end_headers()

        if self.command != "HEAD":
            self.wfile.write(body)


class UnixConnection(http.client.HTTPConnection):
    """An HTTP connection to a Unix socket."""

    def __init__(self, path: str, timeout: float) -> None:
        super().__init__("localhost", timeout=timeout)
        self.path = path

    def connect(self) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)


def connect(origin: tuple[str, int] | str) -> http.client.HTTPConnection:
    """A connection to the origin: an address, or a Unix socket's path."""

    if isinstance(origin, str):
        return UnixConnection(origin, timeout=30)

    return http.client.HTTPConnection(*origin, timeout=30)


def metrics_handler(hostname: str, told: Path | None, quick: bool) -> type[Quiet]:
    """The metrics server's answers. The tunnel is ready when no file is
    waited for, or once the file `told` is there."""

    class Metrics(Quiet):
        def do_GET(self) -> None:
            json_type = [("Content-Type", "application/json")]
            ready = told is None or told.exists()

            if self.path == "/ready":
                status = 200 if ready else 503
                body = json.dumps({"status": status, "readyConnections": int(ready)})
                self.answer(status, body.encode(), json_type)
            elif self.path == "/quicktunnel" and quick:
                body = json.dumps({"hostname": hostname if ready else ""})
                self.answer(200, body.encode(), json_type)
            else:
                self.answer(404, b"", [])

    return Metrics


def public_handler(hostname: str, origin: tuple[str, int] | str) -> type[Quiet]:
    class Public(Quiet):
        def forward(self) -> None:
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else None
            headers = {
                name: value
                for name, value in self.headers.items()
                if name.lower() not in HOP_BY_HOP
            }

            # What Cloudflare's network adds, over anything a client sent.

            headers["Host"] = hostname
            headers["CF-Connecting-IP"] = CLIENT
            headers["X-Forwarded-For"] = CLIENT
            headers["X-Forwarded-Proto"] = "https"

            connection = connect(origin)

            try:
                connection.request(self.command, self.path, body=body, headers=headers)
                response = connection.getresponse()
                payload = response.read()
                kept = [
                    (name, value)
                    for name, value in response.getheaders()
                    if name.lower() not in HOP_BY_HOP
                ]
                self.answer(response.status, payload, kept)
            except OSError as error:
                self.answer(502, str(error).encode(), [])
            finally:
                connection.close()

        do_GET = do_HEAD = do_POST = do_PUT = do_DELETE = forward

    return Public


def last_request(state: Path, hostname: str, origin: tuple[str, int] | str, after: float) -> None:
    """What SIGTERM does when a last request was asked for: the request
    is made after `after` seconds, its status is written, and the agent
    exits."""

    time.sleep(after)
    connection = connect(origin)

    try:
        headers = {"Host": hostname, "CF-Connecting-IP": CLIENT}
        connection.request("GET", "/", headers=headers)
        status = str(connection.getresponse().status)
    except OSError as error:
        status = f"failed: {error}"
    finally:
        connection.close()

    (state / "last").write_text(status)
    os._exit(0)


def main() -> int:
    arguments = sys.argv[1:]
    named = arguments[-1:] == ["run"]
    state = Path(os.environ["FAKE_CLOUDFLARED_STATE"])
    mode = os.environ.get("FAKE_CLOUDFLARED_MODE", "ready")
    state.mkdir(parents=True, exist_ok=True)

    if (state / "mode").exists():
        mode = (state / "mode").read_text().strip()

    with (state / "starts").open("a+") as starts:
        starts.seek(0)
        number = len(starts.readlines()) + 1
        hostname = f"fake-{number}.trycloudflare.com"
        starts.write(f"{hostname}\n")

    (state / "args.json").write_text(json.dumps(arguments))
    read = sorted(name for name in os.environ if name.startswith(("TUNNEL_", "NO_AUTOUPDATE")))
    (state / "env.json").write_text(json.dumps(read))
    (state / "pid").write_text(str(os.getpid()))

    if "--config" in arguments and option(arguments, "--config") == "/dev/null":
        # What cloudflared says of a configuration file that holds nothing.

        print("ERR Configuration file /dev/null was empty", flush=True)

    if mode == "exit":
        # What cloudflared writes when trycloudflare refuses another quick
        # tunnel from the same address.

        print("INF Requesting new quick Tunnel on trycloudflare.com...", flush=True)
        print(
            "quick tunnel provisioning failed with status 429: [10000] Tunnelstore request failed",
            file=sys.stderr,
            flush=True,
        )
        return 1

    origin: tuple[str, int] | str

    if named:
        token = os.environ.get("TUNNEL_TOKEN", "")

        if not token:
            print("ERR Provided Tunnel token is not valid.", file=sys.stderr, flush=True)
            return 1

        (state / "token.sha256").write_text(hashlib.sha256(token.encode()).hexdigest())
        hostname = os.environ.get("FAKE_CLOUDFLARED_HOSTNAME", "tunnel.example.com")
        origin = os.environ["FAKE_CLOUDFLARED_ORIGIN"]
    else:
        url = urlsplit(option(arguments, "--url"))
        assert url.hostname is not None and url.port is not None
        origin = (url.hostname, url.port)

    after = os.environ.get("FAKE_CLOUDFLARED_LAST_REQUEST")

    if after is None:
        signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
    else:
        # The handler returns at once, as the signal interrupted the main
        # thread, and the request is made from a thread of its own.

        signal.signal(
            signal.SIGTERM,
            lambda *_: threading.Thread(
                target=last_request, args=(state, hostname, origin, float(after))
            ).start(),
        )

    print(f"INF starting tunnel {hostname}", flush=True)
    told = {"ready": None, "ready-when-told": state / "ready"}.get(mode, state / "never")

    metrics = ThreadingHTTPServer(
        split_address(option(arguments, "--metrics")), metrics_handler(hostname, told, not named)
    )
    public = ThreadingHTTPServer(("127.0.0.1", 0), public_handler(hostname, origin))

    # The port is written whole, since a test may read it while another
    # agent of the same tunnel is serving.

    (state / "port.new").write_text(str(public.server_address[1]))
    os.replace(state / "port.new", state / "port")

    threading.Thread(target=metrics.serve_forever, daemon=True).start()
    public.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
