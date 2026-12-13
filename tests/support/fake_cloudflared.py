"""A stand-in for cloudflared's quick tunnel, for tests that cannot reach
Cloudflare.

It takes the arguments Muru starts cloudflared with, answers `/ready` and
`/quicktunnel` on the `--metrics` address, and stands in for Cloudflare's
network with a loopback port of its own: a request to that port is sent on
to the address `--url` names, with the public host and the forwarding
headers Cloudflare adds.

Two variables set how it behaves:

- `FAKE_CLOUDFLARED_STATE` names a directory it writes what a test reads:
  `starts`, a line for each start with the name that start was given,
  `args.json`, the arguments of the last start, `env.json`, the names of
  the variables cloudflared reads that the last start had, `pid`, and
  `port`, the loopback port that stands in for the public address.

- `FAKE_CLOUDFLARED_MODE` is `ready` (the default), `never-ready`, which
  serves the metrics address but answers `/ready` with 503 for ever, or
  `exit`, which writes the lines of a refused quick tunnel and exits with
  status 1.
"""

from __future__ import annotations

import http.client
import json
import os
import signal
import sys
import threading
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


def metrics_handler(hostname: str, ready: bool) -> type[Quiet]:
    class Metrics(Quiet):
        def do_GET(self) -> None:
            json_type = [("Content-Type", "application/json")]

            if self.path == "/ready":
                status = 200 if ready else 503
                body = json.dumps({"status": status, "readyConnections": int(ready)})
                self.answer(status, body.encode(), json_type)
            elif self.path == "/quicktunnel":
                body = json.dumps({"hostname": hostname if ready else ""})
                self.answer(200, body.encode(), json_type)
            else:
                self.answer(404, b"", [])

    return Metrics


def public_handler(hostname: str, origin: tuple[str, int]) -> type[Quiet]:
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

            connection = http.client.HTTPConnection(*origin, timeout=30)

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


def main() -> int:
    arguments = sys.argv[1:]
    state = Path(os.environ["FAKE_CLOUDFLARED_STATE"])
    mode = os.environ.get("FAKE_CLOUDFLARED_MODE", "ready")
    state.mkdir(parents=True, exist_ok=True)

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

    signal.signal(signal.SIGTERM, lambda *_: os._exit(0))
    print(f"INF starting tunnel {hostname}", flush=True)

    origin = urlsplit(option(arguments, "--url"))
    assert origin.hostname is not None and origin.port is not None
    ready = mode == "ready"

    metrics = ThreadingHTTPServer(
        split_address(option(arguments, "--metrics")), metrics_handler(hostname, ready)
    )
    public = ThreadingHTTPServer(
        ("127.0.0.1", 0), public_handler(hostname, (origin.hostname, origin.port))
    )
    (state / "port").write_text(str(public.server_address[1]))

    threading.Thread(target=metrics.serve_forever, daemon=True).start()
    public.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
